//! 同期オーケストレーション（同期ドメインロジック）。
//!
//! 「INBOX 同期 → フラグ再同期 → Sent 同期」の流れ、フォルダごとの
//! `MergeStrategy`・watermark の使い分け、Sent フォルダ探索フォールバックを担う。
//! Tauri には依存しない: 進捗通知はコールバック、IMAP 資格情報の解決は
//! 呼び出し側（commands 層）がクロージャで注入する。SyncLocks 制御と
//! 進捗イベントの emit は commands/mail_commands.rs 側の責務。

use std::future::Future;
use std::path::Path;

use async_imap::Session;

use crate::attachment_cache::{attachments_cache_root, remove_attachment_cache};
use crate::db::repository::{MailRepository, SqliteMailRepository};
use crate::db::sent_sync::MergeOutcome;
use crate::db::settings;
use crate::error::AppError;
use crate::mail_sync::imap_client::{ImapCredentials, ImapStream};
use crate::mail_sync::{imap_client, mime_parser};
use crate::models::account::Account;
use crate::models::mail::Mail;
use crate::state::DbState;

/// フォルダ取り込み時の DB 反映方式。
/// INBOX は挿入（uid 未確定の行があれば付け直し）、Sent は message_id マージ
/// （二重行防止・送信時ローカル行の uid 確定）を使う。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeStrategy {
    /// uid 未確定の行に同じ message_id があれば uid を付け直し、無ければ挿入する
    InsertOrRebind,
    /// message_id で既存行があれば uid を更新、無ければ挿入する（Sent 同期）
    UpsertByMessageId,
}

impl MergeStrategy {
    /// logical folder（ローカル DB 上の正規化名）から反映方式を決める。
    /// Sent のみ送信時ローカル行との照合が必要なため message_id マージ。
    pub fn for_logical_folder(logical_folder: &str) -> Self {
        if logical_folder == "Sent" {
            Self::UpsertByMessageId
        } else {
            Self::InsertOrRebind
        }
    }

    /// 取得済みメール1件を戦略に従ってリポジトリへ反映する。
    pub fn apply(&self, repo: &dyn MailRepository, mail: &Mail) -> Result<MergeOutcome, AppError> {
        match self {
            Self::InsertOrRebind => repo.insert_or_rebind_mail(mail).map(MergeOutcome::inserted),
            Self::UpsertByMessageId => repo.upsert_sent_mail(mail),
        }
    }
}

/// 差分同期の watermark（この UID より新しいメールを取得する）を読む。
/// 確定行のみで計算する。Sent の送信時の推定 uid（C1、設計書
/// 2026-07-12-sent-sync-uidplus-design.md）や、UIDVALIDITY が変わる前の uid を
/// 起点にすると、それ以下の実 UID を持つサーバー行を取り込まなくなる。
pub fn read_watermark(
    repo: &dyn MailRepository,
    account_id: &str,
    logical_folder: &str,
) -> Result<u32, AppError> {
    repo.get_max_confirmed_uid(account_id, logical_folder)
}

/// SELECT した結果の UIDVALIDITY を保存済みの値と照合する（RFC 3501 §2.3.1.1）。
/// 変わっていたらそのフォルダの行の uid を未確定にする（db::mails::apply_uid_validity）。
async fn check_uid_validity(
    state: &DbState,
    session: &mut imap_client::ImapSession,
    account_id: &str,
    server_folder: &str,
    logical_folder: &str,
) -> Result<(), AppError> {
    let mailbox = session
        .select(server_folder)
        .await
        .map_err(|e| AppError::Imap(format!("Select folder failed: {}", e)))?;
    // UIDVALIDITY を返さないサーバーでは照合できない（従来どおり uid を信じる）
    let Some(current) = mailbox.uid_validity else {
        return Ok(());
    };
    let changed = state.with_conn(|conn| {
        crate::db::mails::apply_uid_validity(conn, account_id, logical_folder, current)
    })?;
    if changed {
        eprintln!(
            "[warn] UIDVALIDITY of {} changed for account {}; re-binding uids by message_id",
            logical_folder, account_id
        );
    }
    Ok(())
}

/// Sent のサーバー実フォルダ名を決める。
/// \Sent SPECIAL-USE で見つかればそれを使い、無ければ設定値
/// （sent_folder、既定 "Sent"）へフォールバックする。
fn pick_sent_server_folder(discovered: Option<String>, configured: String) -> String {
    discovered.unwrap_or(configured)
}

/// ローカルの論理フォルダ名から、サーバーで SELECT する実フォルダ名を求める。
/// 行が持つのは論理名だけなので、Sent は \Sent SPECIAL-USE か設定から解決する
/// （Gmail ではロケール依存の "[Gmail]/送信済みメール" など）。
pub(crate) async fn server_folder_for(
    state: &DbState,
    session: &mut Session<impl ImapStream>,
    logical_folder: &str,
) -> Result<String, AppError> {
    if logical_folder != "Sent" {
        return Ok(logical_folder.to_string());
    }
    let discovered = imap_client::find_sent_folder(session).await?;
    let configured =
        state.with_conn(|conn| settings::get_or_default(conn, "sent_folder", "Sent"))?;
    Ok(pick_sent_server_folder(discovered, configured))
}

/// アカウント1件を同期する: INBOX の差分取り込み → フラグ再同期 → Sent 同期。
/// `resolve_credentials` は IMAP 資格情報の解決（OAuth リフレッシュ等）を注入する
/// クロージャ（呼び出し側が `credentials::resolve_imap_credentials` を渡す）。
/// `on_progress(done, total)` は INBOX 取り込みのバッチごとに呼ぶ。
/// 戻り値は新規取り込み件数（INBOX + Sent）。
pub async fn sync_account<F, Fut>(
    state: &DbState,
    account: &Account,
    resolve_credentials: F,
    mut on_progress: impl FnMut(usize, usize),
) -> Result<u32, AppError>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<ImapCredentials, AppError>>,
{
    let account_id = account.id.as_str();
    let initial_limit =
        state.with_conn(|conn| settings::get_u32_or(conn, "initial_sync_limit", 5000))?;

    let credentials = resolve_credentials().await?;
    let mut session = imap_client::connect(account, &credentials).await?;

    let fetch_result = sync_folder_into(
        state,
        &mut session,
        account_id,
        "INBOX",
        "INBOX",
        initial_limit,
        &mut on_progress,
    )
    .await;
    let mut count = *fetch_result.as_ref().unwrap_or(&0);

    // フラグ再同期: 既知メールの既読状態・スター状態をサーバーに合わせる
    // （他クライアントでの変更の取り込み。設計書「フラグ変更→ローカルDB更新」）。
    // 取り込み自体は成功しているため、ここの失敗は同期エラーにしない
    if fetch_result.is_ok() {
        match imap_client::fetch_flag_map(&mut session, "INBOX").await {
            Ok(flag_map) => {
                let update_result = state.with_conn(|conn| {
                    SqliteMailRepository::new(conn)
                        .update_flag_state(account_id, "INBOX", &flag_map)
                });
                if let Err(e) = update_result {
                    eprintln!("[warn] flag-state DB update failed: {}", e);
                }
            }
            Err(e) => eprintln!("[warn] flag-state resync failed: {}", e),
        }

        // Sent フォルダの同期（ベストエフォート）。送信時ローカル行の uid 確定と
        // 他クライアント送信の取り込み。失敗しても INBOX 同期の成功は覆さない
        count += sync_sent_folder(state, &mut session, account_id, initial_limit).await;
    }

    imap_client::close(session).await;
    fetch_result?;
    Ok(count)
}

/// 1フォルダ分を差分取得し、logical_folder でローカル DB に取り込む。
/// server_folder はサーバー上の実フォルダ名（Gmail の Sent 等はロケール依存）、
/// logical_folder はローカル DB 上の正規化名（"INBOX" / "Sent"）で、
/// DB 反映方式（MergeStrategy）もここから決まる。
/// 取り込んだ新規件数を返す。進捗コールバックはバッチごとに呼ぶ。
async fn sync_folder_into(
    state: &DbState,
    session: &mut imap_client::ImapSession,
    account_id: &str,
    server_folder: &str,
    logical_folder: &str,
    initial_limit: u32,
    mut on_progress: impl FnMut(usize, usize),
) -> Result<u32, AppError> {
    // watermark は UIDVALIDITY の照合（uid の未確定化）の後に決める
    check_uid_validity(state, session, account_id, server_folder, logical_folder).await?;
    let since_uid = state.with_conn(|conn| {
        read_watermark(&SqliteMailRepository::new(conn), account_id, logical_folder)
    })?;
    let strategy = MergeStrategy::for_logical_folder(logical_folder);
    let mut count = 0u32;
    imap_client::fetch_mails_batched(
        session,
        server_folder,
        since_uid,
        initial_limit,
        |batch, progress| {
            let mails = batch
                .into_iter()
                .filter_map(|m| mime_parser::parse_fetched(&m, account_id, logical_folder));
            count += store_batch(state, strategy, mails, &attachments_cache_root())?;
            on_progress(progress.done, progress.total);
            Ok(())
        },
    )
    .await?;
    Ok(count)
}

/// 取得した 1 バッチを 1 回のロック・1 トランザクションで反映し、新規に取り込んだ件数を返す
/// （既存行の無視・uid 更新のみは数えない）。1 通ずつコミットするとディスク同期が通数分走る
/// （実測で mails 100 通の挿入が 146ms、1 トランザクションなら 10ms）。バッチの大きさは
/// IMAP の取得側（`plan_batches` / `plan_backfill_batches`）が 100 UID 以下に抑えるので、
/// ここでは区切らない。重複の統合で消えた行の添付キャッシュも消す。途中で失敗しても、
/// それまでの統合は確定しているので、その分は消す。
fn store_batch(
    state: &DbState,
    strategy: MergeStrategy,
    mails: impl Iterator<Item = Mail>,
    cache_root: &Path,
) -> Result<u32, AppError> {
    let mails: Vec<Mail> = mails.collect();
    let stored = state.with_conn(|conn| store_in_tx(conn, strategy, &mails));
    let (count, removed, result) = match stored {
        Ok(s) => (s.count, s.removed, s.result),
        Err(e) => (0, Vec::new(), Err(e)),
    };
    for mail_id in &removed {
        remove_attachment_cache(cache_root, mail_id);
    }
    result.map(|()| count)
}

struct Stored {
    count: u32,
    removed: Vec<String>,
    result: Result<(), AppError>,
}

/// バッチを 1 トランザクションで反映する。1 通が失敗したら、その 1 通の書き込みだけを
/// savepoint で巻き戻し、それまでの通は確定させてからエラーを返す（1 通ずつコミットしていた
/// ときと同じ「失敗した通より前は残り、後は取り込まない」挙動）。
/// 失敗は外側の `Result` ではなく `Stored::result` で返し、確定済みの分を呼び出し側に渡す。
fn store_in_tx(
    conn: &rusqlite::Connection,
    strategy: MergeStrategy,
    mails: &[Mail],
) -> Result<Stored, AppError> {
    let tx = conn.unchecked_transaction()?;
    let repo = SqliteMailRepository::new(&tx);
    let mut stored = Stored {
        count: 0,
        removed: Vec::new(),
        result: Ok(()),
    };
    for mail in mails {
        tx.execute_batch("SAVEPOINT store_mail")?;
        match strategy.apply(&repo, mail) {
            Ok(outcome) => {
                tx.execute_batch("RELEASE store_mail")?;
                stored.count += u32::from(outcome.inserted);
                stored.removed.extend(outcome.removed_mail_id);
            }
            Err(e) => {
                // 巻き戻せないと失敗した 1 通の途中の書き込みが残る。commit せず、全体を
                // Drop に戻させて元のエラーを返す（SQLITE_FULL 等で自動で巻き戻し済みでも同じ）。
                // 失敗を無視して commit へ進む形は、途中の書き込みを確定させるので採らない
                if tx
                    .execute_batch("ROLLBACK TO store_mail; RELEASE store_mail")
                    .is_err()
                {
                    return Err(e);
                }
                stored.result = Err(e);
                break;
            }
        }
    }
    tx.commit()?;
    Ok(stored)
}

/// Sent フォルダをベストエフォートで同期する。
/// サーバー実フォルダは \Sent SPECIAL-USE で探し、無ければ settings の sent_folder。
/// ローカルは logical folder "Sent" に正規化し、message_id マージで取り込む
/// （送信時ローカル行の uid 確定・他クライアント送信の取り込み）。
/// 失敗は警告ログのみ（INBOX 同期の成功を覆さない）。取り込んだ新規件数を返す。
async fn sync_sent_folder(
    state: &DbState,
    session: &mut imap_client::ImapSession,
    account_id: &str,
    initial_limit: u32,
) -> u32 {
    let server_folder = match server_folder_for(state, session, "Sent").await {
        Ok(folder) => folder,
        Err(e) => {
            eprintln!("[warn] Sent folder discovery failed: {}", e);
            return 0;
        }
    };

    match sync_folder_into(
        state,
        session,
        account_id,
        &server_folder,
        "Sent",
        initial_limit,
        |_, _| {},
    )
    .await
    {
        Ok(n) => n,
        Err(e) => {
            eprintln!("[warn] Sent folder sync failed: {}", e);
            0
        }
    }
}

/// ローカル最古メール（INBOX）より古いメールを、新しい→古いの順に最大 limit 件
/// 遡ってサーバーから取得する（バックフィル）。Sent は対象外
/// （v1 制限、設計書 2026-07-13-mail-backfill-design.md）。
/// `resolve_credentials` は遡る対象がある場合のみ呼ばれる（ローカルが空なら接続しない）。
pub async fn backfill_account<F, Fut>(
    state: &DbState,
    account: &Account,
    resolve_credentials: F,
    limit: u32,
    mut on_progress: impl FnMut(usize, usize),
) -> Result<imap_client::BackfillResult, AppError>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<ImapCredentials, AppError>>,
{
    let account_id = account.id.as_str();
    let (min_uid, max_uid) = state.with_conn(|conn| {
        let repo = SqliteMailRepository::new(conn);
        Ok((
            repo.get_min_uid(account_id, "INBOX")?,
            repo.get_max_uid(account_id, "INBOX")?,
        ))
    })?;

    // min_uid=0 はローカルに uid 確定済みのメールが無い（初回同期・UIDVALIDITY 変化後の
    // 付け直しは差分同期に任せる範囲）。起点が無いため接続せずに終える。
    // 未確定の行だけがある（max_uid > 0）ときは、付け直しの後に遡れるので尽きたとは言わない
    if min_uid == 0 {
        return Ok(imap_client::BackfillResult {
            fetched: 0,
            exhausted: max_uid == 0,
        });
    }

    let credentials = resolve_credentials().await?;
    let mut session = imap_client::connect(account, &credentials).await?;

    let result =
        backfill_after_uid_validity_check(state, &mut session, account_id, limit, &mut on_progress)
            .await;

    imap_client::close(session).await;
    result
}

/// UIDVALIDITY を照合してからバックフィルする。変わっていたら今回は遡らない
/// （まず差分同期で新しい UID 体系に付け直し、起点となる確定行を作る）。
async fn backfill_after_uid_validity_check(
    state: &DbState,
    session: &mut imap_client::ImapSession,
    account_id: &str,
    limit: u32,
    on_progress: impl FnMut(usize, usize),
) -> Result<imap_client::BackfillResult, AppError> {
    check_uid_validity(state, session, account_id, "INBOX", "INBOX").await?;
    let min_uid =
        state.with_conn(|conn| SqliteMailRepository::new(conn).get_min_uid(account_id, "INBOX"))?;
    if min_uid == 0 {
        return Ok(imap_client::BackfillResult {
            fetched: 0,
            exhausted: false,
        });
    }
    backfill_folder_into(state, session, account_id, min_uid, limit, on_progress).await
}

/// ローカル最古 UID 未満のメールを、新しい→古いの順に limit 件まで遡って取り込む
/// （バックフィル）。sync_folder_into と異なり取得方向が逆
/// （imap_client::fetch_mails_backfill_batched を使う）。
async fn backfill_folder_into(
    state: &DbState,
    session: &mut imap_client::ImapSession,
    account_id: &str,
    min_uid_exclusive: u32,
    limit: u32,
    mut on_progress: impl FnMut(usize, usize),
) -> Result<imap_client::BackfillResult, AppError> {
    let strategy = MergeStrategy::for_logical_folder("INBOX");
    let mut fetched = 0u32;
    let result = imap_client::fetch_mails_backfill_batched(
        session,
        "INBOX",
        min_uid_exclusive,
        limit,
        |batch, progress| {
            let mails = batch
                .into_iter()
                .filter_map(|m| mime_parser::parse_fetched(&m, account_id, "INBOX"));
            fetched += store_batch(state, strategy, mails, &attachments_cache_root())?;
            on_progress(progress.done, progress.total);
            Ok(())
        },
    )
    .await?;
    Ok(imap_client::BackfillResult {
        fetched: fetched as usize,
        exhausted: result.exhausted,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::{make_mail, setup_db};
    use std::cell::RefCell;
    use std::collections::HashMap;

    /// メソッド呼び出しを記録するモックリポジトリ。
    /// 実 SQLite なしで、サービス層が「どの永続化操作を選ぶか」を検証する。
    #[derive(Default)]
    struct MockMailRepository {
        max_uid: u32,
        max_confirmed_uid: u32,
        calls: RefCell<Vec<String>>,
    }

    impl MockMailRepository {
        fn record(&self, call: impl Into<String>) {
            self.calls.borrow_mut().push(call.into());
        }
    }

    impl MailRepository for MockMailRepository {
        fn insert_mail(&self, mail: &Mail) -> Result<bool, AppError> {
            self.record(format!("insert_mail({})", mail.id));
            Ok(true)
        }

        fn insert_or_rebind_mail(&self, mail: &Mail) -> Result<bool, AppError> {
            self.record(format!("insert_or_rebind_mail({})", mail.id));
            Ok(true)
        }

        fn upsert_sent_mail(&self, mail: &Mail) -> Result<MergeOutcome, AppError> {
            self.record(format!("upsert_sent_mail({})", mail.id));
            Ok(MergeOutcome::default())
        }

        fn get_max_uid(&self, _account_id: &str, folder: &str) -> Result<u32, AppError> {
            self.record(format!("get_max_uid({})", folder));
            Ok(self.max_uid)
        }

        fn get_max_confirmed_uid(&self, _account_id: &str, folder: &str) -> Result<u32, AppError> {
            self.record(format!("get_max_confirmed_uid({})", folder));
            Ok(self.max_confirmed_uid)
        }

        fn get_min_uid(&self, _account_id: &str, folder: &str) -> Result<u32, AppError> {
            self.record(format!("get_min_uid({})", folder));
            Ok(0)
        }

        fn update_flag_state(
            &self,
            _account_id: &str,
            folder: &str,
            _flags_by_uid: &HashMap<u32, (bool, bool)>,
        ) -> Result<usize, AppError> {
            self.record(format!("update_flag_state({})", folder));
            Ok(0)
        }
    }

    #[test]
    fn test_read_watermark_inbox_reads_confirmed_uid_from_repository() {
        // UIDVALIDITY が変わった INBOX の行は未確定に落ちる。その uid を起点にすると
        // 新しい UID 体系で起点以下になった新着を取り込まない
        let repo = MockMailRepository {
            max_uid: 42,
            max_confirmed_uid: 7,
            ..Default::default()
        };
        assert_eq!(read_watermark(&repo, "acc1", "INBOX").unwrap(), 7);
        assert_eq!(*repo.calls.borrow(), vec!["get_max_confirmed_uid(INBOX)"]);
    }

    #[test]
    fn test_read_watermark_sent_reads_confirmed_uid_from_repository() {
        // Sent は確定 uid のみを watermark にする（C1）。confirmed 側だけが呼ばれること
        let repo = MockMailRepository {
            max_uid: 42,
            max_confirmed_uid: 7,
            ..Default::default()
        };
        assert_eq!(read_watermark(&repo, "acc1", "Sent").unwrap(), 7);
        assert_eq!(*repo.calls.borrow(), vec!["get_max_confirmed_uid(Sent)"]);
    }

    #[test]
    fn test_merge_strategy_apply_routes_to_insert_or_upsert() {
        let repo = MockMailRepository::default();
        let mail = make_mail("m1", "<m1@ex.com>", "A", "2026-07-13T10:00:00");

        assert!(
            MergeStrategy::InsertOrRebind
                .apply(&repo, &mail)
                .unwrap()
                .inserted
        );
        assert!(
            !MergeStrategy::UpsertByMessageId
                .apply(&repo, &mail)
                .unwrap()
                .inserted
        );
        assert_eq!(
            *repo.calls.borrow(),
            vec!["insert_or_rebind_mail(m1)", "upsert_sent_mail(m1)"]
        );
    }

    #[test]
    fn test_store_batch_removes_attachment_cache_of_merged_duplicate() {
        let sent = |id: &str, uid: u32, confirmed: bool| {
            let mut mail = make_mail(id, "<mid@ex.com>", "A", "2026-07-13T10:00:00");
            mail.folder = "Sent".into();
            mail.uid = uid;
            mail.uid_confirmed = confirmed;
            mail
        };
        // 途中で失敗しても、それまでに確定した統合の分は消す
        for fail_later in [false, true] {
            let conn = setup_db();
            crate::db::mails::insert_mail(&conn, &sent("local", 1, false)).unwrap();
            crate::db::mails::insert_mail(&conn, &sent("dup", 5000, true)).unwrap();
            conn.execute_batch(
                "CREATE TRIGGER fail_insert BEFORE INSERT ON mails WHEN NEW.id = 'bad'
                 BEGIN SELECT RAISE(ABORT, 'boom'); END;",
            )
            .unwrap();
            let state = DbState(std::sync::Mutex::new(conn));
            let cache = tempfile::tempdir().unwrap();
            for id in ["local", "dup"] {
                std::fs::create_dir_all(cache.path().join(id)).unwrap();
            }
            let mut batch = vec![sent("server", 5000, true)];
            if fail_later {
                let mut bad = sent("bad", 5001, true);
                bad.message_id = "<bad@ex.com>".into();
                batch.push(bad);
            }

            let result = store_batch(
                &state,
                MergeStrategy::UpsertByMessageId,
                batch.into_iter(),
                cache.path(),
            );

            assert_eq!(result.is_err(), fail_later);
            for id in ["local", "dup"] {
                let row_exists = state
                    .with_conn(|conn| crate::db::mails::get_mail_by_id(conn, id))
                    .is_ok();
                assert_eq!(cache.path().join(id).exists(), row_exists, "{id}");
            }
            assert_eq!(
                std::fs::read_dir(cache.path()).unwrap().count(),
                1,
                "統合で 1 行だけ残る"
            );
        }
    }

    fn inbox_mail(n: usize) -> Mail {
        let mut m = make_mail(
            &format!("m{n}"),
            &format!("<m{n}@ex.com>"),
            "A",
            "2026-07-13T10:00:00",
        );
        m.uid = n as u32 + 1;
        m.uid_confirmed = true;
        m
    }

    fn count_mails(state: &DbState) -> i64 {
        state
            .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM mails", [], |r| r.get(0))?))
            .unwrap()
    }

    #[test]
    fn test_store_batch_stores_all_mails_in_one_transaction() {
        for strategy in [
            MergeStrategy::InsertOrRebind,
            MergeStrategy::UpsertByMessageId,
        ] {
            let state = DbState(std::sync::Mutex::new(setup_db()));
            let cache = tempfile::tempdir().unwrap();

            let count =
                store_batch(&state, strategy, (0..250).map(inbox_mail), cache.path()).unwrap();

            assert_eq!(count, 250);
            assert_eq!(count_mails(&state), 250);
        }
    }

    #[test]
    fn test_store_batch_failure_keeps_earlier_mails_and_skips_later_ones() {
        let conn = setup_db();
        conn.execute_batch(
            "CREATE TRIGGER fail_insert BEFORE INSERT ON mails WHEN NEW.id = 'bad'
             BEGIN SELECT RAISE(ABORT, 'boom'); END;",
        )
        .unwrap();
        let state = DbState(std::sync::Mutex::new(conn));
        let cache = tempfile::tempdir().unwrap();
        let mails = (0..100).map(|n| {
            let mut m = inbox_mail(n);
            if n == 30 {
                m.id = "bad".into();
            }
            m
        });

        let result = store_batch(&state, MergeStrategy::InsertOrRebind, mails, cache.path());

        assert!(result.is_err());
        assert_eq!(count_mails(&state), 30);
    }

    #[test]
    fn test_store_batch_rolls_back_partial_writes_of_failed_mail() {
        let sent = |id: &str, uid: u32, confirmed: bool| {
            let mut mail = make_mail(id, "<mid@ex.com>", "A", "2026-07-13T10:00:00");
            mail.folder = "Sent".into();
            mail.uid = uid;
            mail.uid_confirmed = confirmed;
            mail
        };
        let conn = setup_db();
        crate::db::mails::insert_mail(&conn, &sent("local", 1, false)).unwrap();
        crate::db::mails::insert_mail(&conn, &sent("dup", 5000, true)).unwrap();
        // 統合は重複行の DELETE の後に uid 確定の UPDATE を行う。後半で失敗させる
        conn.execute_batch(
            "CREATE TRIGGER fail_update BEFORE UPDATE ON mails
             BEGIN SELECT RAISE(ABORT, 'boom'); END;",
        )
        .unwrap();
        let state = DbState(std::sync::Mutex::new(conn));
        let cache = tempfile::tempdir().unwrap();
        for id in ["local", "dup"] {
            std::fs::create_dir_all(cache.path().join(id)).unwrap();
        }

        let result = store_batch(
            &state,
            MergeStrategy::UpsertByMessageId,
            std::iter::once(sent("server", 5000, true)),
            cache.path(),
        );

        assert!(result.is_err());
        assert_eq!(count_mails(&state), 2, "DELETE が巻き戻される");
        for id in ["local", "dup"] {
            assert!(cache.path().join(id).exists(), "{id} のキャッシュは残る");
        }
    }

    #[test]
    fn test_merge_strategy_sent_uses_upsert_by_message_id() {
        assert_eq!(
            MergeStrategy::for_logical_folder("Sent"),
            MergeStrategy::UpsertByMessageId
        );
    }

    #[test]
    fn test_merge_strategy_inbox_rebinds_only_unconfirmed_rows() {
        assert_eq!(
            MergeStrategy::for_logical_folder("INBOX"),
            MergeStrategy::InsertOrRebind
        );
    }

    #[test]
    fn test_merge_strategy_other_folders_do_not_upsert_by_message_id() {
        // Sent 以外に message_id マージは不要（送信時ローカル行が無いため）
        assert_eq!(
            MergeStrategy::for_logical_folder("Archive"),
            MergeStrategy::InsertOrRebind
        );
    }

    #[test]
    fn test_read_watermark_inbox_excludes_unconfirmed_uid() {
        let conn = setup_db();
        let mut stale = make_mail("m1", "<m1@ex.com>", "A", "2026-07-13T10:00:00");
        stale.uid = 900;
        stale.uid_confirmed = false;
        crate::db::mails::insert_mail(&conn, &stale).unwrap();

        let repo = SqliteMailRepository::new(&conn);
        assert_eq!(read_watermark(&repo, "acc1", "INBOX").unwrap(), 0);
    }

    #[test]
    fn test_read_watermark_inbox_returns_max_uid() {
        let conn = setup_db();
        let mut m1 = make_mail("m1", "<m1@ex.com>", "A", "2026-07-13T10:00:00");
        m1.uid = 5;
        let mut m2 = make_mail("m2", "<m2@ex.com>", "B", "2026-07-13T11:00:00");
        m2.uid = 9;
        crate::db::mails::insert_mail(&conn, &m1).unwrap();
        crate::db::mails::insert_mail(&conn, &m2).unwrap();

        let repo = SqliteMailRepository::new(&conn);
        assert_eq!(read_watermark(&repo, "acc1", "INBOX").unwrap(), 9);
    }

    #[test]
    fn test_read_watermark_sent_excludes_unconfirmed_uid() {
        // 送信時ローカル行の推定 uid（uid_confirmed=0）は watermark を汚染しない（C1）
        let conn = setup_db();
        let mut estimated = make_mail("m1", "<m1@ex.com>", "A", "2026-07-13T10:00:00");
        estimated.folder = "Sent".into();
        estimated.uid = 100;
        estimated.uid_confirmed = false;
        let mut confirmed = make_mail("m2", "<m2@ex.com>", "B", "2026-07-13T11:00:00");
        confirmed.folder = "Sent".into();
        confirmed.uid = 40;
        confirmed.uid_confirmed = true;
        crate::db::mails::insert_mail(&conn, &estimated).unwrap();
        crate::db::mails::insert_mail(&conn, &confirmed).unwrap();

        let repo = SqliteMailRepository::new(&conn);
        assert_eq!(read_watermark(&repo, "acc1", "Sent").unwrap(), 40);
    }

    #[test]
    fn test_read_watermark_empty_folder_is_zero() {
        let conn = setup_db();
        let repo = SqliteMailRepository::new(&conn);
        assert_eq!(read_watermark(&repo, "acc1", "INBOX").unwrap(), 0);
        assert_eq!(read_watermark(&repo, "acc1", "Sent").unwrap(), 0);
    }

    #[test]
    fn test_pick_sent_server_folder_prefers_special_use() {
        assert_eq!(
            pick_sent_server_folder(Some("[Gmail]/送信済みメール".into()), "Sent".into()),
            "[Gmail]/送信済みメール"
        );
    }

    #[test]
    fn test_pick_sent_server_folder_falls_back_to_setting() {
        assert_eq!(pick_sent_server_folder(None, "Sent".into()), "Sent");
    }
}
