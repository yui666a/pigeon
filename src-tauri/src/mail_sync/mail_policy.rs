//! サーバー反映ポリシー（削除・アーカイブ・フラグ操作をサーバーへ反映するか）。
//!
//! ドメイン知識の単一の置き場所。以前は mail_commands / bulk_commands /
//! flag_commands に同じ「Sent はローカルのみ」判定が分散していたが、
//! ここに集約した（設計書 2026-07-12-mail-delete-archive-design.md、
//! 2026-07-13-bulk-actions-design.md）。
//!
//! # v1 制限: Sent はサーバー上のフォルダが分からない
//!
//! 送信直後の Sent 行の uid は推定値で、Sent フォルダ同期
//! （2026-07-12-sent-sync-uidplus-design.md）が後追いで確定する。未確定かは
//! `uid_confirmed` で判定できるが、確定後も行が持つのは論理名 "Sent" だけで、
//! サーバーの実フォルダ名（Gmail ではロケール依存）を保存していない。別フォルダの
//! 同じ uid への誤爆を避けるため、Sent へのサーバー反映は一律スキップする。
//!
//! # v1 制限: アーカイブ済みの行はサーバー上の位置が分からない
//!
//! アーカイブ後の行の folder は論理名 "Archive" で、uid はローカルで振った未確定の
//! 空き番号になる。移動先の UID（COPYUID）は読めず、Gmail の実体は All Mail にある
//! （ADR 0005「なぜ unarchive をローカルのみにするのか」）。サーバーの "Archive" を
//! この uid で操作すると別メールに当たるため、サーバー操作は一切しない。
//! v27 より前にアーカイブした行は INBOX の uid を確定済みのまま持つので、
//! `uid_confirmed` だけでなくフォルダ名でも判定する。

use crate::error::AppError;
use crate::models::account::AccountProvider;

/// アーカイブ済みの行か（uid がサーバー上のどのメールも指していない）。
fn is_archived_folder(folder: &str) -> bool {
    folder == "Archive"
}

/// サーバー UID を信頼できず、サーバー反映を行わない行か。
/// 削除・アーカイブ・フラグ操作（\Seen / \Flagged）すべての判定の根拠。
/// `uid_confirmed=false` は送信直後の推定 uid と、UIDVALIDITY が変わったフォルダの
/// 行（ADR 0005 決定 2）で、uid がサーバー上の別メールを指しうる。
pub(crate) fn is_local_only(folder: &str, uid_confirmed: bool) -> bool {
    !uid_confirmed || folder == "Sent" || is_archived_folder(folder)
}

/// サーバーから元メール（添付・インライン画像の抽出元）を取得してよいか。
/// Sent は確定済み uid なら取得できるため拒否しない。
pub(crate) fn ensure_raw_fetchable(folder: &str, uid_confirmed: bool) -> Result<(), AppError> {
    if is_archived_folder(folder) {
        return Err(AppError::Validation(
            "アーカイブ済みメールはサーバー上の位置が分からないため、添付・インライン画像を取得できません".into(),
        ));
    }
    if !uid_confirmed {
        return Err(AppError::Validation(
            "サーバー上の位置が分からないため、添付・インライン画像を取得できません（送信直後のメールは同期後に取得できます）".into(),
        ));
    }
    Ok(())
}

/// 削除のサーバー反映方式（設計書 2026-07-12-mail-delete-archive-design.md）
#[derive(Debug, PartialEq)]
pub(crate) enum DeletePlan {
    /// サーバーで削除後にローカル行を削除する。
    /// サーバー側は \Trash フォルダがあればゴミ箱へ移動、なければ完全削除
    /// （imap_client::delete_message_remote 参照）
    Server,
    /// ローカル行の削除のみ（Sent・Archive・uid 未確定。モジュールドキュメントの v1 制限参照）
    LocalOnly,
}

pub(crate) fn plan_delete(folder: &str, uid_confirmed: bool) -> DeletePlan {
    if is_local_only(folder, uid_confirmed) {
        DeletePlan::LocalOnly
    } else {
        DeletePlan::Server
    }
}

/// アーカイブのサーバー反映方式
#[derive(Debug, PartialEq)]
pub(crate) enum ArchivePlan {
    /// COPY せず \Deleted + EXPUNGE のみ（Gmail: INBOX ラベル剥がし = アーカイブ）
    DeleteOnly,
    /// archive_folder へ UID COPY してから \Deleted + EXPUNGE（一般 IMAP）
    CopyThenDelete(String),
    /// ローカルの folder 更新のみ（Sent・Archive・uid 未確定。モジュールドキュメントの v1 制限参照）
    LocalOnly,
}

pub(crate) fn plan_archive(
    provider: &AccountProvider,
    folder: &str,
    uid_confirmed: bool,
    archive_folder: &str,
) -> ArchivePlan {
    if is_local_only(folder, uid_confirmed) {
        return ArchivePlan::LocalOnly;
    }
    match provider {
        AccountProvider::Google => ArchivePlan::DeleteOnly,
        AccountProvider::Other => ArchivePlan::CopyThenDelete(archive_folder.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_local_only_folder_sent() {
        assert!(is_local_only("Sent", true));
    }

    #[test]
    fn test_is_local_only_folder_inbox() {
        assert!(!is_local_only("INBOX", true));
    }

    #[test]
    fn test_archived_mail_is_local_only_for_delete_and_flags() {
        // アーカイブ済みの行の uid は INBOX 時代の値で、移動先の UID ではない。
        // サーバーの "Archive" で同じ uid を持つ別メールを操作してはならない
        assert!(is_local_only("Archive", true));
        assert_eq!(plan_delete("Archive", true), DeletePlan::LocalOnly);
        assert_eq!(
            plan_archive(&AccountProvider::Other, "Archive", true, "Archive"),
            ArchivePlan::LocalOnly
        );
    }

    #[test]
    fn test_plan_delete_inbox_requires_server() {
        assert_eq!(plan_delete("INBOX", true), DeletePlan::Server);
    }

    #[test]
    fn test_raw_fetch_is_refused_for_archived_mail() {
        assert!(matches!(
            ensure_raw_fetchable("Archive", true),
            Err(AppError::Validation(_))
        ));
    }

    #[test]
    fn test_raw_fetch_is_allowed_for_inbox_and_sent() {
        assert!(ensure_raw_fetchable("INBOX", true).is_ok());
        assert!(ensure_raw_fetchable("Sent", true).is_ok());
    }

    #[test]
    fn test_plan_delete_sent_is_local_only() {
        // Sent の uid は APPEND 時の推定値でサーバー UID と不一致の可能性がある
        // ため v1 ではサーバー反映しない（設計書「v1 の制限」）
        assert_eq!(plan_delete("Sent", true), DeletePlan::LocalOnly);
    }

    #[test]
    fn test_plan_archive_google_deletes_without_copy() {
        // Gmail は INBOX からの削除 = ラベル剥がしがアーカイブ相当
        assert_eq!(
            plan_archive(&AccountProvider::Google, "INBOX", true, "Archive"),
            ArchivePlan::DeleteOnly
        );
    }

    #[test]
    fn test_plan_archive_other_copies_to_archive_folder() {
        assert_eq!(
            plan_archive(&AccountProvider::Other, "INBOX", true, "MyArchive"),
            ArchivePlan::CopyThenDelete("MyArchive".to_string())
        );
    }

    #[test]
    fn test_plan_archive_sent_is_local_only() {
        assert_eq!(
            plan_archive(&AccountProvider::Google, "Sent", true, "Archive"),
            ArchivePlan::LocalOnly
        );
        assert_eq!(
            plan_archive(&AccountProvider::Other, "Sent", true, "Archive"),
            ArchivePlan::LocalOnly
        );
    }

    #[test]
    fn test_unconfirmed_uid_is_never_used_on_the_server() {
        // UIDVALIDITY が変わったフォルダの行は uid がサーバー上の別メールを指しうる
        assert!(is_local_only("INBOX", false));
        assert_eq!(plan_delete("INBOX", false), DeletePlan::LocalOnly);
        assert_eq!(
            plan_archive(&AccountProvider::Other, "INBOX", false, "Archive"),
            ArchivePlan::LocalOnly
        );
        assert!(ensure_raw_fetchable("INBOX", false).is_err());
        // 送信直後の推定 uid の Sent 行も元メールを取りに行かない
        assert!(ensure_raw_fetchable("Sent", false).is_err());
    }
}
