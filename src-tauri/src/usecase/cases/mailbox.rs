//! 削除・アーカイブ系の use case（Phase 4-3 Sensitive 抽出）。
//! Risk はプラン依存: mail_policy の実効プラン（サーバー反映の有無）を
//! DB から引いて決める（ADR 0004 D3）。

use serde::Deserialize;

use crate::context::Ctx;
use crate::credentials::resolve_imap_credentials;
use crate::db::{accounts, mails, settings};
use crate::error::AppError;
use crate::mail_sync::imap_client::{self, ImapCredentials};
use crate::mail_sync::mail_policy::{plan_archive, plan_delete, ArchivePlan, DeletePlan};
use crate::models::account::Account;
use crate::models::mail::{Mail, ThreadPage, UnreadCounts};
use crate::state::DbState;
use crate::usecase::{BulkResult, Registry, Risk, UseCase};

/// 対象メールのアーカイブプランから実効 Risk を求める。
/// サーバー反映（DeleteOnly / CopyThenDelete）を伴えば Sensitive。
fn archive_risk(ctx: &Ctx, account_id: &str, mail_id: &str) -> Result<Risk, AppError> {
    let (account, mail, archive_folder) = ctx.with_conn(|conn| {
        Ok((
            accounts::get_account(conn, account_id)?,
            mails::get_mail_by_id(conn, mail_id)?,
            settings::get_or_default(conn, "archive_folder", "Archive")?,
        ))
    })?;
    Ok(
        match plan_archive(
            &account.provider,
            &mail.folder,
            mail.uid_confirmed,
            &archive_folder,
        ) {
            ArchivePlan::LocalOnly => Risk::Reversible,
            ArchivePlan::DeleteOnly | ArchivePlan::CopyThenDelete(_) => Risk::Sensitive,
        },
    )
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct DeleteMailInput {
    pub account_id: String,
    pub mail_id: String,
}

/// メール削除（単体）。
pub struct DeleteMailUseCase;

#[async_trait::async_trait]
impl UseCase for DeleteMailUseCase {
    type Input = DeleteMailInput;
    type Output = ();

    fn name(&self) -> &'static str {
        "delete_mail"
    }

    /// 削除はプランによらず Sensitive。ローカル行だけの削除（Sent・Archive）も、
    /// 行は同期で戻らず案件の割り当ても CASCADE で消えるため取り消せない。
    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Sensitive)
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        let account = ctx.with_conn(|conn| accounts::get_account(conn, &input.account_id))?;
        // 資格情報は遅延解決（Sent の削除はローカルのみで IMAP 認証が不要）
        let creds = tokio::sync::OnceCell::new();
        delete_mail_inner(
            ctx.db(),
            ctx.secure_store()?,
            &account,
            &creds,
            &input.mail_id,
        )
        .await
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ArchiveMailInput {
    pub account_id: String,
    pub mail_id: String,
}

/// メールアーカイブ（単体）。
pub struct ArchiveMailUseCase;

#[async_trait::async_trait]
impl UseCase for ArchiveMailUseCase {
    type Input = ArchiveMailInput;
    type Output = ();

    fn name(&self) -> &'static str {
        "archive_mail"
    }

    fn risk(&self, input: &Self::Input, ctx: &Ctx) -> Result<Risk, AppError> {
        archive_risk(ctx, &input.account_id, &input.mail_id)
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        let (account, archive_folder) = ctx.with_conn(|conn| {
            Ok((
                accounts::get_account(conn, &input.account_id)?,
                settings::get_or_default(conn, "archive_folder", "Archive")?,
            ))
        })?;
        let creds = tokio::sync::OnceCell::new();
        archive_mail_inner(
            ctx.db(),
            ctx.secure_store()?,
            &account,
            &archive_folder,
            &creds,
            &input.mail_id,
        )
        .await
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct UnarchiveMailInput {
    pub account_id: String,
    pub mail_id: String,
}

/// アーカイブ解除（ローカルのみ。v1 制限はコマンド側ドキュメント参照）。
pub struct UnarchiveMailUseCase;

#[async_trait::async_trait]
impl UseCase for UnarchiveMailUseCase {
    type Input = UnarchiveMailInput;
    type Output = ();

    fn name(&self) -> &'static str {
        "unarchive_mail"
    }

    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Reversible)
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        ctx.with_conn(|conn| unarchive_mail_inner(conn, &input.account_id, &input.mail_id))
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct BulkDeleteMailsInput {
    pub account_id: String,
    pub mail_ids: Vec<String>,
}

/// 一括削除。1件でもサーバー削除を伴えば Sensitive。
pub struct BulkDeleteMailsUseCase;

#[async_trait::async_trait]
impl UseCase for BulkDeleteMailsUseCase {
    type Input = BulkDeleteMailsInput;
    type Output = BulkResult;

    fn name(&self) -> &'static str {
        "bulk_delete_mails"
    }

    /// 単体の削除と同じくプランによらず Sensitive。
    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Sensitive)
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        let account = ctx.with_conn(|conn| accounts::get_account(conn, &input.account_id))?;
        let secure_store = ctx.secure_store()?;
        // 資格情報は開始時に一度だけ解決して全メールで使い回す
        let creds = tokio::sync::OnceCell::new_with(Some(
            resolve_imap_credentials(&account, secure_store).await?,
        ));

        let mut result = BulkResult::new();
        for mail_id in input.mail_ids {
            let outcome =
                delete_mail_inner(ctx.db(), secure_store, &account, &creds, &mail_id).await;
            result.push(mail_id, outcome);
        }
        Ok(result)
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct BulkArchiveMailsInput {
    pub account_id: String,
    pub mail_ids: Vec<String>,
}

/// 一括アーカイブ。1件でもサーバー反映を伴えば Sensitive。
pub struct BulkArchiveMailsUseCase;

#[async_trait::async_trait]
impl UseCase for BulkArchiveMailsUseCase {
    type Input = BulkArchiveMailsInput;
    type Output = BulkResult;

    fn name(&self) -> &'static str {
        "bulk_archive_mails"
    }

    fn risk(&self, input: &Self::Input, ctx: &Ctx) -> Result<Risk, AppError> {
        // 判定できないメールも Sensitive とみなす。無視すると、判定時だけの一時的な DB エラーで
        // サーバー反映を伴う操作が承認を通らずに実行される。エラーで全体を止めないのは、
        // 見つからないメールが混ざっても残りを処理し、結果に失敗として載せるため
        let all_reversible = input.mail_ids.iter().all(|mail_id| {
            matches!(
                archive_risk(ctx, &input.account_id, mail_id),
                Ok(Risk::Reversible)
            )
        });
        Ok(if all_reversible {
            Risk::Reversible
        } else {
            Risk::Sensitive
        })
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        let (account, archive_folder) = ctx.with_conn(|conn| {
            Ok((
                accounts::get_account(conn, &input.account_id)?,
                settings::get_or_default(conn, "archive_folder", "Archive")?,
            ))
        })?;
        let secure_store = ctx.secure_store()?;
        let creds = tokio::sync::OnceCell::new_with(Some(
            resolve_imap_credentials(&account, secure_store).await?,
        ));

        let mut result = BulkResult::new();
        for mail_id in input.mail_ids {
            let outcome = archive_mail_inner(
                ctx.db(),
                secure_store,
                &account,
                &archive_folder,
                &creds,
                &mail_id,
            )
            .await;
            result.push(mail_id, outcome);
        }
        Ok(result)
    }
}

/// 削除・アーカイブ対象のアカウントとメールを読み込む。
/// アカウント不在は AccountNotFound、メール不在は MailNotFound。
fn load_mail_context(
    conn: &rusqlite::Connection,
    account_id: &str,
    mail_id: &str,
) -> Result<(Account, Mail), AppError> {
    let account = accounts::get_account(conn, account_id)?;
    let mail = mails::get_mail_by_id(conn, mail_id)?;
    Ok((account, mail))
}

/// delete_mail の本体。単体（delete_mail）と一括（bulk_delete_mails）の
/// 両方から呼ばれる。サーバー処理（\Deleted + EXPUNGE）を同期的に実行し、
/// 成功した場合のみローカル DB から行を削除する（既読と違い楽観更新しない。
/// 案件割り当て等は CASCADE で消える）。
///
/// `creds` を OnceCell で受けるのは「必要になった時点で一度だけ解決」を表すため
/// （単体は遅延解決、bulk は解決済みを事前投入して全メールで使い回す）。
async fn delete_mail_inner(
    state: &DbState,
    secure_store: &crate::secure_store::SecureStore,
    account: &Account,
    creds: &tokio::sync::OnceCell<ImapCredentials>,
    mail_id: &str,
) -> Result<(), AppError> {
    // サーバー処理中は DB ロックを保持しない
    let location = state.with_conn(|conn| mails::get_server_location(conn, mail_id))?;

    if plan_delete(&location.folder, location.uid_confirmed) == DeletePlan::Server {
        let credentials = creds
            .get_or_try_init(|| resolve_imap_credentials(account, secure_store))
            .await?;
        imap_client::delete_message_remote(account, credentials, &location).await?;
    }

    // サーバー成功後にのみローカルへ反映する（設計書「エラー・順序の原則」）
    state.with_conn(|conn| mails::delete_mail(conn, mail_id))?;
    // DB削除成功後、添付キャッシュをベストエフォートで掃除する
    // （失敗しても削除自体は成功扱い。孤児化したディスクリークの防止）
    crate::attachment_cache::remove_attachment_cache_for_mail(mail_id);
    Ok(())
}

/// archive_mail の本体。単体（archive_mail）と一括（bulk_archive_mails）の
/// 両方から呼ばれる。サーバー処理を同期的に実行し、成功した場合のみ
/// ローカルの folder を 'Archive' に更新する。行は残るため案件割り当て・
/// スレッド・検索は維持される。
async fn archive_mail_inner(
    state: &DbState,
    secure_store: &crate::secure_store::SecureStore,
    account: &Account,
    archive_folder: &str,
    creds: &tokio::sync::OnceCell<ImapCredentials>,
    mail_id: &str,
) -> Result<(), AppError> {
    let location = state.with_conn(|conn| mails::get_server_location(conn, mail_id))?;

    let plan = plan_archive(
        &account.provider,
        &location.folder,
        location.uid_confirmed,
        archive_folder,
    );
    if plan != ArchivePlan::LocalOnly {
        let copy_dest = match &plan {
            ArchivePlan::CopyThenDelete(dest) => Some(dest.as_str()),
            _ => None,
        };
        let credentials = creds
            .get_or_try_init(|| resolve_imap_credentials(account, secure_store))
            .await?;
        imap_client::archive_message_remote(account, credentials, &location, copy_dest).await?;
    }

    state.with_conn(|conn| mails::update_folder(conn, mail_id, "Archive"))
}

fn unarchive_mail_inner(
    conn: &rusqlite::Connection,
    account_id: &str,
    mail_id: &str,
) -> Result<(), AppError> {
    let (_account, mail) = load_mail_context(conn, account_id, mail_id)?;
    if mail.folder != "Archive" {
        return Err(AppError::Validation(format!(
            "アーカイブ済みでないメールは解除できません (folder: {})",
            mail.folder
        )));
    }
    mails::update_folder(conn, mail_id, "INBOX")
}

/// 一覧取得の既定ページサイズ（スレッド単位）。
/// 呼び出し側が `limit` を省略したときに適用される。
/// フロントの `src/constants/paging.ts` の `THREAD_PAGE_SIZE` と揃える。
pub const DEFAULT_THREAD_PAGE_SIZE: usize = 200;

/// 1リクエストで返せるスレッド数の上限。巨大な `limit` を投げられても
/// 全件転送に退化しないための歯止め（ADR 0006 決定5）。
///
/// usecase 層で掛けるのは、GUI だけでなく CLI / MCP から任意の `limit` が
/// 渡りうるため。バスを通る全 driver に同じ上限が効く。
pub const MAX_THREAD_PAGE_SIZE: usize = 500;

/// `limit` / `offset` の省略値と上限を解決する。3つの一覧 use case が共用する。
pub fn resolve_page_window(limit: Option<usize>, offset: Option<usize>) -> (usize, usize) {
    (
        limit
            .unwrap_or(DEFAULT_THREAD_PAGE_SIZE)
            .min(MAX_THREAD_PAGE_SIZE),
        offset.unwrap_or(0),
    )
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct GetThreadsInput {
    /// 対象アカウントの ID。
    pub account_id: String,
    /// 対象フォルダ名（例: "INBOX"）。
    pub folder: String,
    /// 返すスレッドの最大件数。省略時は 200。
    ///
    /// 上限はメールではなくスレッドに掛かる。窓に入ったスレッドは
    /// 常にメールが揃った状態で返るため、`limit: 1` でも 5 通の
    /// スレッドは 5 通すべて含んで返る。件数の見積もりには使えない。
    pub limit: Option<usize>,
    /// 読み飛ばすスレッド数。省略時は 0。
    ///
    /// 続きを取るには前回の `limit` + `offset` を渡す。
    /// `has_more` が false になるまで繰り返せば全件を走査できる。
    /// 総件数は返さない（毎回の全走査を避けるため）。
    pub offset: Option<usize>,
}

/// フォルダ内メールをスレッド化して1ページ分返す（読み取り）。
pub struct GetThreadsUseCase;

#[async_trait::async_trait]
impl UseCase for GetThreadsUseCase {
    type Input = GetThreadsInput;
    type Output = ThreadPage;

    fn name(&self) -> &'static str {
        "get_threads"
    }

    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Read)
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        let (limit, offset) = resolve_page_window(input.limit, input.offset);
        ctx.with_conn(|conn| {
            mails::get_thread_page_by_account(conn, &input.account_id, &input.folder, limit, offset)
        })
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct GetThreadsByProjectInput {
    /// 対象案件の ID。子案件のメールも集約して返す。
    pub project_id: String,
    /// 返すスレッドの最大件数。省略時は 200。
    /// 上限はスレッド単位に掛かり、窓に入ったスレッドはメールが揃って返る。
    pub limit: Option<usize>,
    /// 読み飛ばすスレッド数。省略時は 0。
    /// 続きを取るには前回の `limit` + `offset` を渡し、`has_more` が
    /// false になるまで繰り返す。
    pub offset: Option<usize>,
}

/// 案件に紐づくスレッド一覧を1ページ分返す（読み取り）。
pub struct GetThreadsByProjectUseCase;

#[async_trait::async_trait]
impl UseCase for GetThreadsByProjectUseCase {
    type Input = GetThreadsByProjectInput;
    type Output = ThreadPage;

    fn name(&self) -> &'static str {
        "get_threads_by_project"
    }

    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Read)
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        let (limit, offset) = resolve_page_window(input.limit, input.offset);
        ctx.with_conn(|conn| {
            mails::get_thread_page_by_project(conn, &input.project_id, limit, offset)
        })
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct GetUnreadCountsInput {
    pub account_id: String,
}

/// 案件毎 + 未分類の未読件数（読み取り）。
pub struct GetUnreadCountsUseCase;

#[async_trait::async_trait]
impl UseCase for GetUnreadCountsUseCase {
    type Input = GetUnreadCountsInput;
    type Output = UnreadCounts;

    fn name(&self) -> &'static str {
        "get_unread_counts"
    }

    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Read)
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        ctx.with_conn(|conn| mails::get_unread_counts(conn, &input.account_id))
    }
}

pub fn register_mailbox_cases(registry: &mut Registry) {
    registry.register(GetThreadsUseCase);
    registry.register(GetThreadsByProjectUseCase);
    registry.register(GetUnreadCountsUseCase);
    registry.register(DeleteMailUseCase);
    registry.register(ArchiveMailUseCase);
    registry.register(UnarchiveMailUseCase);
    registry.register(BulkDeleteMailsUseCase);
    registry.register(BulkArchiveMailsUseCase);
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::classifier::service::{ClassifyBatches, PendingClassifications};
    use crate::state::SyncLocks;
    use crate::test_helpers::{make_mail, setup_db};

    fn build_states() -> (DbState, PendingClassifications, ClassifyBatches, SyncLocks) {
        (
            DbState(Mutex::new(setup_db())),
            PendingClassifications::new(),
            ClassifyBatches::new(),
            SyncLocks::new(),
        )
    }

    /// テスト用の SecureStore（InMemory）。local-only 分岐では参照が取れれば
    /// 十分で、実体には触れない。実 Stronghold のスナップショット I/O を回避する。
    fn test_secure_store() -> crate::secure_store::SecureStore {
        crate::secure_store::SecureStore::in_memory()
    }

    fn insert_mail_in_folder(db: &DbState, id: &str, folder: &str) {
        let mut mail = make_mail(
            id,
            &format!("<{id}@ex.com>"),
            "Subject",
            "2026-07-15T10:00:00",
        );
        mail.folder = folder.into();
        db.with_conn(|conn| crate::db::mails::insert_mail(conn, &mail))
            .unwrap();
    }

    #[test]
    fn test_delete_is_sensitive_even_when_local_only() {
        // Sent・Archive のローカル行は同期で戻らず、案件の割り当ても CASCADE で消える。
        // サーバーに触れなくても取り消せないので、承認なしに MCP から消させない
        let (db, pending, batches, locks) = build_states();
        insert_mail_in_folder(&db, "inbox1", "INBOX");
        insert_mail_in_folder(&db, "sent1", "Sent");
        insert_mail_in_folder(&db, "arch1", "Archive");
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks);

        for id in ["inbox1", "sent1", "arch1"] {
            let input = DeleteMailInput {
                account_id: "acc1".into(),
                mail_id: id.into(),
            };
            assert_eq!(
                DeleteMailUseCase.risk(&input, &ctx).unwrap(),
                Risk::Sensitive,
                "{id}"
            );
        }
    }

    #[test]
    fn test_archive_risk_is_plan_dependent() {
        let (db, pending, batches, locks) = build_states();
        insert_mail_in_folder(&db, "inbox1", "INBOX");
        insert_mail_in_folder(&db, "sent1", "Sent");
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks);

        let input = ArchiveMailInput {
            account_id: "acc1".into(),
            mail_id: "inbox1".into(),
        };
        assert_eq!(
            ArchiveMailUseCase.risk(&input, &ctx).unwrap(),
            Risk::Sensitive
        );

        let input = ArchiveMailInput {
            account_id: "acc1".into(),
            mail_id: "sent1".into(),
        };
        assert_eq!(
            ArchiveMailUseCase.risk(&input, &ctx).unwrap(),
            Risk::Reversible
        );
    }

    #[test]
    fn test_bulk_archive_is_reversible_only_when_every_mail_is_local_only() {
        let (db, pending, batches, locks) = build_states();
        insert_mail_in_folder(&db, "inbox1", "INBOX");
        insert_mail_in_folder(&db, "sent1", "Sent");
        insert_mail_in_folder(&db, "sent2", "Sent");
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks);
        let risk = |ids: &[&str]| {
            let input = BulkArchiveMailsInput {
                account_id: "acc1".into(),
                mail_ids: ids.iter().map(|id| id.to_string()).collect(),
            };
            BulkArchiveMailsUseCase.risk(&input, &ctx).unwrap()
        };

        assert_eq!(risk(&["sent1", "sent2"]), Risk::Reversible);
        assert_eq!(risk(&["sent1", "inbox1"]), Risk::Sensitive);
    }

    #[test]
    fn test_bulk_archive_is_sensitive_when_the_risk_cannot_be_determined() {
        let (db, pending, batches, locks) = build_states();
        insert_mail_in_folder(&db, "sent1", "Sent");
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks);
        let input = BulkArchiveMailsInput {
            account_id: "acc1".into(),
            mail_ids: vec!["sent1".into()],
        };
        // 判定に使う設定を読めない状態（別プロセスの書き込みによる SQLITE_BUSY などの代わり）
        db.with_conn(|conn| Ok(conn.execute_batch("DROP TABLE settings;")?))
            .unwrap();

        assert_eq!(
            BulkArchiveMailsUseCase.risk(&input, &ctx).unwrap(),
            Risk::Sensitive
        );
    }

    #[test]
    fn test_bulk_delete_is_sensitive_even_when_local_only() {
        let (db, pending, batches, locks) = build_states();
        insert_mail_in_folder(&db, "sent1", "Sent");
        insert_mail_in_folder(&db, "arch1", "Archive");
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks);

        let input = BulkDeleteMailsInput {
            account_id: "acc1".into(),
            mail_ids: vec!["sent1".into(), "arch1".into()],
        };
        assert_eq!(
            BulkDeleteMailsUseCase.risk(&input, &ctx).unwrap(),
            Risk::Sensitive
        );
    }

    #[tokio::test]
    async fn test_delete_sent_mail_removes_local_row() {
        let (db, pending, batches, locks) = build_states();
        insert_mail_in_folder(&db, "sent1", "Sent");
        let store = test_secure_store();
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks).with_secure_store(&store);

        DeleteMailUseCase
            .run(
                DeleteMailInput {
                    account_id: "acc1".into(),
                    mail_id: "sent1".into(),
                },
                &ctx,
            )
            .await
            .expect("delete of Sent mail is local-only and should succeed");

        let result = db.with_conn(|conn| crate::db::mails::get_mail_by_id(conn, "sent1"));
        assert!(matches!(result, Err(AppError::MailNotFound(_))));
    }

    #[tokio::test]
    async fn test_delete_archived_mail_does_not_touch_the_server() {
        // 資格情報の無い InMemory ストアで成功する = IMAP に接続していない
        let (db, pending, batches, locks) = build_states();
        insert_mail_in_folder(&db, "arch1", "Archive");
        let store = test_secure_store();
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks).with_secure_store(&store);

        DeleteMailUseCase
            .run(
                DeleteMailInput {
                    account_id: "acc1".into(),
                    mail_id: "arch1".into(),
                },
                &ctx,
            )
            .await
            .expect("delete of archived mail is local-only and should succeed");

        let result = db.with_conn(|conn| crate::db::mails::get_mail_by_id(conn, "arch1"));
        assert!(matches!(result, Err(AppError::MailNotFound(_))));
    }

    #[tokio::test]
    async fn test_archive_sent_mail_updates_folder_locally() {
        let (db, pending, batches, locks) = build_states();
        insert_mail_in_folder(&db, "sent1", "Sent");
        let store = test_secure_store();
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks).with_secure_store(&store);

        ArchiveMailUseCase
            .run(
                ArchiveMailInput {
                    account_id: "acc1".into(),
                    mail_id: "sent1".into(),
                },
                &ctx,
            )
            .await
            .expect("archive of Sent mail is local-only and should succeed");

        let mail = db
            .with_conn(|conn| crate::db::mails::get_mail_by_id(conn, "sent1"))
            .unwrap();
        assert_eq!(mail.folder, "Archive");
    }

    #[tokio::test]
    async fn test_get_threads_returns_empty_for_unknown_account() {
        let (db, pending, batches, sync_locks) = build_states();
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &sync_locks);
        let uc = GetThreadsUseCase;
        let input = GetThreadsInput {
            account_id: "nope".into(),
            folder: "INBOX".into(),
            limit: None,
            offset: None,
        };
        assert_eq!(uc.risk(&input, &ctx).expect("risk"), Risk::Read);
        let out = uc.run(input, &ctx).await.expect("run");
        assert!(out.threads.is_empty());
        assert!(!out.has_more);
    }

    #[tokio::test]
    async fn test_get_unread_counts_usecase_is_read() {
        let (db, pending, batches, sync_locks) = build_states();
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &sync_locks);
        let input = GetUnreadCountsInput {
            account_id: "acc1".into(),
        };
        assert_eq!(
            GetUnreadCountsUseCase.risk(&input, &ctx).expect("risk"),
            Risk::Read
        );
        let out = GetUnreadCountsUseCase.run(input, &ctx).await.expect("run");
        assert_eq!(out.unclassified, 0);
    }

    #[tokio::test]
    async fn test_get_threads_by_project_returns_empty_for_project_without_mails() {
        let (db, pending, batches, sync_locks) = build_states();
        db.with_conn(|conn| {
            crate::db::projects::insert_project_with_id(conn, "p1", "acc1", "P", None, None, None)?;
            Ok(())
        })
        .unwrap();
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &sync_locks);
        let input = GetThreadsByProjectInput {
            project_id: "p1".into(),
            limit: None,
            offset: None,
        };
        assert_eq!(
            GetThreadsByProjectUseCase.risk(&input, &ctx).expect("risk"),
            Risk::Read
        );
        let out = GetThreadsByProjectUseCase
            .run(input, &ctx)
            .await
            .expect("run");
        assert!(out.threads.is_empty());
        assert!(!out.has_more);
    }

    #[tokio::test]
    async fn test_unarchive_moves_mail_back_to_inbox() {
        let (db, pending, batches, locks) = build_states();
        insert_mail_in_folder(&db, "m1", "Archive");
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks);

        UnarchiveMailUseCase
            .run(
                UnarchiveMailInput {
                    account_id: "acc1".into(),
                    mail_id: "m1".into(),
                },
                &ctx,
            )
            .await
            .expect("unarchive should succeed");

        let mail = db
            .with_conn(|conn| crate::db::mails::get_mail_by_id(conn, "m1"))
            .unwrap();
        assert_eq!(mail.folder, "INBOX");
    }

    // --- スレッド単位ページング（ADR 0006 決定5） ---

    /// limit / offset を省略しても既定の窓が適用される（上限なしにならない）
    #[test]
    fn test_resolve_page_window_defaults() {
        assert_eq!(
            resolve_page_window(None, None),
            (DEFAULT_THREAD_PAGE_SIZE, 0)
        );
        assert_eq!(resolve_page_window(Some(10), Some(20)), (10, 20));
    }

    /// CLI / MCP から巨大な limit が渡っても全件転送に退化しない
    #[test]
    fn test_resolve_page_window_clamps_to_max() {
        assert_eq!(
            resolve_page_window(Some(100_000), None),
            (MAX_THREAD_PAGE_SIZE, 0)
        );
    }

    /// 本 PR の設計判断の核心。スレッドは分断されない——5通のスレッドを
    /// limit=1 で取っても 5 通すべて揃って返る（メール単位LIMITなら欠ける）
    #[tokio::test]
    async fn test_get_threads_keeps_threads_whole_under_limit() {
        let (db, pending, batches, locks) = build_states();
        let root = make_mail("r1", "<r1@ex.com>", "長いスレッド", "2026-07-01T10:00:00");
        db.with_conn(|conn| crate::db::mails::insert_mail(conn, &root))
            .unwrap();
        for i in 0..4 {
            let mut reply = make_mail(
                &format!("c{i}"),
                &format!("<c{i}@ex.com>"),
                "Re: 長いスレッド",
                &format!("2026-07-01T1{}:00:00", i + 1),
            );
            reply.in_reply_to = Some("<r1@ex.com>".into());
            db.with_conn(|conn| crate::db::mails::insert_mail(conn, &reply))
                .unwrap();
        }
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks);

        let page = GetThreadsUseCase
            .run(
                GetThreadsInput {
                    account_id: "acc1".into(),
                    folder: "INBOX".into(),
                    limit: Some(1),
                    offset: None,
                },
                &ctx,
            )
            .await
            .expect("get_threads should succeed");

        assert_eq!(page.threads.len(), 1);
        assert_eq!(
            page.threads[0].mails.len(),
            5,
            "スレッドは分断されず全メールが揃う"
        );
        assert!(!page.has_more, "5通は1スレッドなので後続なし");
    }

    /// offset でページを進められ、ページ間で重複しない
    #[tokio::test]
    async fn test_get_threads_pages_without_overlap() {
        let (db, pending, batches, locks) = build_states();
        for i in 0..5 {
            let m = make_mail(
                &format!("m{i}"),
                &format!("<m{i}@ex.com>"),
                &format!("Subject {i}"),
                &format!("2026-07-01T0{i}:00:00"),
            );
            db.with_conn(|conn| crate::db::mails::insert_mail(conn, &m))
                .unwrap();
        }
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks);

        let run = |limit, offset| {
            GetThreadsUseCase.run(
                GetThreadsInput {
                    account_id: "acc1".into(),
                    folder: "INBOX".into(),
                    limit: Some(limit),
                    offset: Some(offset),
                },
                &ctx,
            )
        };

        let first = run(3, 0).await.unwrap();
        let second = run(3, 3).await.unwrap();
        assert_eq!(first.threads.len(), 3);
        assert!(first.has_more);
        assert_eq!(second.threads.len(), 2, "端数ページ");
        assert!(!second.has_more);

        let mut ids: Vec<String> = first
            .threads
            .iter()
            .chain(second.threads.iter())
            .map(|t| t.thread_id.clone())
            .collect();
        let total = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), total, "ページ間で重複しない");
        assert_eq!(total, 5);
    }

    /// 案件のスレッド一覧もスレッド単位で切れる
    #[tokio::test]
    async fn test_get_threads_by_project_pages() {
        let (db, pending, batches, locks) = build_states();
        db.with_conn(|conn| {
            crate::db::projects::insert_project_with_id(conn, "p1", "acc1", "P", None, None, None)
        })
        .unwrap();
        for i in 0..3 {
            let m = make_mail(
                &format!("m{i}"),
                &format!("<m{i}@ex.com>"),
                &format!("Subject {i}"),
                &format!("2026-07-01T0{i}:00:00"),
            );
            db.with_conn(|conn| crate::db::mails::insert_mail(conn, &m))
                .unwrap();
            db.with_conn(|conn| {
                crate::db::assignments::assign_mail(conn, &format!("m{i}"), "p1", "user", None)
            })
            .unwrap();
        }
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks);

        let page = GetThreadsByProjectUseCase
            .run(
                GetThreadsByProjectInput {
                    project_id: "p1".into(),
                    limit: Some(2),
                    offset: Some(0),
                },
                &ctx,
            )
            .await
            .expect("get_threads_by_project should succeed");

        assert_eq!(page.threads.len(), 2);
        assert!(page.has_more);
    }

    /// MCP の tools/list が返すスキーマに limit / offset が現れること。
    /// エージェントはこのスキーマだけを見てページングを組み立てる
    #[test]
    fn test_get_threads_input_schema_exposes_paging() {
        use crate::usecase::ErasedUseCase;
        let schema = ErasedUseCase::input_schema(&GetThreadsUseCase);
        let props = &schema["properties"];
        assert!(props.get("limit").is_some(), "limit がスキーマに出る");
        assert!(props.get("offset").is_some(), "offset がスキーマに出る");
        // 省略可能であること（required に含まれない）
        let required = schema["required"].as_array().cloned().unwrap_or_default();
        assert!(!required.iter().any(|v| v == "limit"));
        assert!(!required.iter().any(|v| v == "offset"));
    }

    #[test]
    fn test_load_mail_context_returns_account_and_mail() {
        let conn = setup_db();
        let mail = make_mail("m1", "<msg1@ex.com>", "Hello", "2026-07-12T10:00:00");
        mails::insert_mail(&conn, &mail).unwrap();

        let (account, loaded) = load_mail_context(&conn, "acc1", "m1").unwrap();
        assert_eq!(account.id, "acc1");
        assert_eq!(loaded.id, "m1");
        assert_eq!(loaded.folder, "INBOX");
    }

    #[test]
    fn test_load_mail_context_missing_account() {
        let conn = setup_db();
        let mail = make_mail("m1", "<msg1@ex.com>", "Hello", "2026-07-12T10:00:00");
        mails::insert_mail(&conn, &mail).unwrap();

        let result = load_mail_context(&conn, "missing", "m1");
        assert!(matches!(result, Err(AppError::AccountNotFound(_))));
    }

    #[test]
    fn test_load_mail_context_missing_mail() {
        let conn = setup_db();
        let result = load_mail_context(&conn, "acc1", "missing");
        assert!(matches!(result, Err(AppError::MailNotFound(_))));
    }

    #[test]
    fn test_unarchive_moves_archived_mail_back_to_inbox() {
        let conn = setup_db();
        let mut mail = make_mail("m1", "<msg1@ex.com>", "Hello", "2026-07-12T10:00:00");
        mail.folder = "Archive".into();
        mails::insert_mail(&conn, &mail).unwrap();

        unarchive_mail_inner(&conn, "acc1", "m1").unwrap();

        let updated = mails::get_mail_by_id(&conn, "m1").unwrap();
        assert_eq!(updated.folder, "INBOX");
        assert!(
            !updated.uid_confirmed,
            "INBOX での uid は分からないので、サーバー操作に使わせない"
        );
    }

    #[test]
    fn test_unarchive_rejects_non_archived_mail() {
        // INBOX のメールに対する解除は誤操作なので Validation エラー
        let conn = setup_db();
        let mail = make_mail("m1", "<msg1@ex.com>", "Hello", "2026-07-12T10:00:00");
        mails::insert_mail(&conn, &mail).unwrap();

        let result = unarchive_mail_inner(&conn, "acc1", "m1");
        assert!(matches!(result, Err(AppError::Validation(_))));

        // ローカル状態は変更されない
        let unchanged = mails::get_mail_by_id(&conn, "m1").unwrap();
        assert_eq!(unchanged.folder, "INBOX");
    }

    #[test]
    fn test_unarchive_missing_account() {
        let conn = setup_db();
        let mut mail = make_mail("m1", "<msg1@ex.com>", "Hello", "2026-07-12T10:00:00");
        mail.folder = "Archive".into();
        mails::insert_mail(&conn, &mail).unwrap();

        let result = unarchive_mail_inner(&conn, "missing", "m1");
        assert!(matches!(result, Err(AppError::AccountNotFound(_))));
    }

    #[test]
    fn test_unarchive_missing_mail() {
        let conn = setup_db();
        let result = unarchive_mail_inner(&conn, "acc1", "missing");
        assert!(matches!(result, Err(AppError::MailNotFound(_))));
    }
}
