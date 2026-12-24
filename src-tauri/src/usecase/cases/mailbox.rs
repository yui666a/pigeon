//! 削除・アーカイブ系の use case（Phase 4-3 Sensitive 抽出）。
//! Risk はプラン依存: mail_policy の実効プラン（サーバー反映の有無）を
//! DB から引いて決める（ADR 0004 D3）。

use std::collections::{BTreeSet, HashMap};

use serde::Deserialize;

use crate::classifier::candidates::PendingClassifications;
use crate::context::Ctx;
use crate::credentials::resolve_imap_credentials;
use crate::db::{accounts, mails, settings};
use crate::error::AppError;
use crate::mail_sync::imap_client::{self, ImapCredentials};
use crate::mail_sync::mail_policy::{plan_archive, plan_delete, ArchivePlan, DeletePlan};
use crate::models::account::Account;
use crate::models::mail::{ServerLocation, ThreadPage, UnreadCounts};
use crate::secure_store::SecureStore;
use crate::state::DbState;
use crate::usecase::{BulkResult, Registry, Risk, UseCase};

/// 対象メールのアーカイブプランから実効 Risk を求める。
/// サーバー反映（DeleteOnly / CopyThenDelete）を伴えば Sensitive。
fn archive_risk(ctx: &Ctx, mail_id: &str) -> Result<Risk, AppError> {
    let ((account, location), archive_folder) = ctx.with_conn(|conn| {
        Ok((
            load_target(conn, mail_id)?,
            settings::get_or_default(conn, "archive_folder", "Archive")?,
        ))
    })?;
    Ok(
        match plan_archive(
            &account.provider,
            &location.folder,
            location.uid_confirmed,
            &archive_folder,
        ) {
            ArchivePlan::LocalOnly => Risk::Reversible,
            ArchivePlan::DeleteOnly | ArchivePlan::CopyThenDelete(_) => Risk::Sensitive,
        },
    )
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct DeleteMailInput {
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
        let mut creds = CredentialCache::new(ctx.secure_store()?);
        let account_id = delete_mail_inner(ctx.db(), &mut creds, &input.mail_id).await?;
        super::follow_threads(ctx, &account_id);
        Ok(())
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ArchiveMailInput {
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
        archive_risk(ctx, &input.mail_id)
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        let archive_folder =
            ctx.with_conn(|conn| settings::get_or_default(conn, "archive_folder", "Archive"))?;
        let mut creds = CredentialCache::new(ctx.secure_store()?);
        archive_mail_inner(
            ctx.db(),
            ctx.pending(),
            &archive_folder,
            &mut creds,
            &input.mail_id,
        )
        .await
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct UnarchiveMailInput {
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
        ctx.with_conn(|conn| unarchive_mail_inner(conn, &input.mail_id))
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct BulkDeleteMailsInput {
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
        let mut creds = CredentialCache::new(ctx.secure_store()?);
        let mut result = BulkResult::new();
        let mut accounts = BTreeSet::new();
        for mail_id in input.mail_ids {
            let outcome =
                delete_mail_inner(ctx.db(), &mut creds, &mail_id)
                    .await
                    .map(|account_id| {
                        accounts.insert(account_id);
                    });
            result.push(mail_id, outcome);
        }
        for account_id in &accounts {
            super::follow_threads(ctx, account_id);
        }
        creds.finish(result)
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct BulkArchiveMailsInput {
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
        let all_reversible = input
            .mail_ids
            .iter()
            .all(|mail_id| matches!(archive_risk(ctx, mail_id), Ok(Risk::Reversible)));
        Ok(if all_reversible {
            Risk::Reversible
        } else {
            Risk::Sensitive
        })
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        let archive_folder =
            ctx.with_conn(|conn| settings::get_or_default(conn, "archive_folder", "Archive"))?;
        let mut creds = CredentialCache::new(ctx.secure_store()?);
        let mut result = BulkResult::new();
        for mail_id in input.mail_ids {
            let outcome = archive_mail_inner(
                ctx.db(),
                ctx.pending(),
                &archive_folder,
                &mut creds,
                &mail_id,
            )
            .await;
            result.push(mail_id, outcome);
        }
        creds.finish(result)
    }
}

/// 操作対象のメールのサーバー上の位置と、それが属するアカウントを読み込む。
fn load_target(
    conn: &rusqlite::Connection,
    mail_id: &str,
) -> Result<(Account, ServerLocation), AppError> {
    Ok((
        accounts::get_account_of_mail(conn, mail_id)?,
        mails::get_server_location(conn, mail_id)?,
    ))
}

/// アカウントごとに一度だけ解決した IMAP 資格情報。必要になった時点で解決する
/// （ローカルだけで済む操作に認証は要らない）。失敗も覚えるのは、一括操作で
/// メールごとにトークンの更新をやり直して待たせないため。
struct CredentialCache<'a> {
    secure_store: &'a SecureStore,
    resolved: HashMap<String, Result<ImapCredentials, AppError>>,
    /// 資格情報が得られずに失敗した操作の数
    denied: usize,
}

impl<'a> CredentialCache<'a> {
    fn new(secure_store: &'a SecureStore) -> Self {
        Self {
            secure_store,
            resolved: HashMap::new(),
            denied: 0,
        }
    }

    async fn get(&mut self, account: &Account) -> Result<ImapCredentials, AppError> {
        match self.resolved.get(&account.id) {
            Some(Ok(credentials)) => return Ok(credentials.clone()),
            Some(Err(e)) => {
                self.denied += 1;
                return Err(Self::repeat(e));
            }
            None => {}
        }
        let result = resolve_imap_credentials(account, self.secure_store).await;
        let remembered = match &result {
            Ok(credentials) => Ok(credentials.clone()),
            Err(e) => {
                self.denied += 1;
                Err(Self::repeat(e))
            }
        };
        self.resolved.insert(account.id.clone(), remembered);
        result
    }

    /// 覚えた失敗をもう一度返すための複製（AppError は Clone できない）。資格情報の解決が
    /// 返す種別は保ち、同じ失敗の文言がメールによって変わらないようにする。
    fn repeat(error: &AppError) -> AppError {
        match error {
            AppError::ReauthRequired(id) => AppError::ReauthRequired(id.clone()),
            AppError::Stronghold(message) => AppError::Stronghold(message.clone()),
            AppError::OAuth(message) => AppError::OAuth(message.clone()),
            AppError::HttpRequest(message) => AppError::HttpRequest(message.clone()),
            AppError::LockError(message) => AppError::LockError(message.clone()),
            other => AppError::Imap(other.to_string()),
        }
    }

    /// 一括操作の結果を返す。1 つのアカウントの認証に失敗して何もできなかったときは
    /// 全体のエラーにする。件数だけの部分失敗にすると、再認証が要ることが伝わらない。
    fn finish(self, result: BulkResult) -> Result<BulkResult, AppError> {
        let nothing_attempted = self.resolved.len() == 1
            && result.succeeded.is_empty()
            && self.denied == result.failed.len();
        match self.resolved.into_values().next() {
            Some(Err(e)) if nothing_attempted => Err(e),
            _ => Ok(result),
        }
    }
}

/// delete_mail の本体。単体（delete_mail）と一括（bulk_delete_mails）の
/// 両方から呼ばれる。サーバー処理（\Deleted + EXPUNGE）を同期的に実行し、
/// 成功した場合のみローカル DB から行を削除する（既読と違い楽観更新しない。
/// 案件割り当て等は CASCADE で消える）。消したメールのアカウントの ID を返す。
async fn delete_mail_inner(
    state: &DbState,
    creds: &mut CredentialCache<'_>,
    mail_id: &str,
) -> Result<String, AppError> {
    // サーバー処理中は DB ロックを保持しない
    let (account, location) = state.with_conn(|conn| load_target(conn, mail_id))?;

    if plan_delete(&location.folder, location.uid_confirmed) == DeletePlan::Server {
        let credentials = creds.get(&account).await?;
        imap_client::delete_message_remote(&account, &credentials, &location).await?;
    }

    // サーバー成功後にのみローカルへ反映する（設計書「エラー・順序の原則」）
    state.with_conn(|conn| mails::delete_mail(conn, mail_id))?;
    // DB削除成功後、添付キャッシュをベストエフォートで掃除する
    // （失敗しても削除自体は成功扱い。孤児化したディスクリークの防止）
    crate::attachment_cache::remove_attachment_cache_for_mail(mail_id);
    Ok(account.id)
}

/// archive_mail の本体。単体（archive_mail）と一括（bulk_archive_mails）の
/// 両方から呼ばれる。サーバー処理を同期的に実行し、成功した場合のみ
/// ローカルの folder を 'Archive' に更新する。行は残るため案件割り当て・
/// スレッド・検索は維持される。
async fn archive_mail_inner(
    state: &DbState,
    pending: &PendingClassifications,
    archive_folder: &str,
    creds: &mut CredentialCache<'_>,
    mail_id: &str,
) -> Result<(), AppError> {
    let (account, location) = state.with_conn(|conn| load_target(conn, mail_id))?;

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
        let credentials = creds.get(&account).await?;
        imap_client::archive_message_remote(&account, &credentials, &location, copy_dest).await?;
    }

    state.with_conn(|conn| {
        mails::update_folder(conn, mail_id, "Archive")?;
        // 残すと、アーカイブを解除したときに、画面の候補に無いメールが承認で案件へ入る
        pending.remove(mail_id)
    })
}

fn unarchive_mail_inner(conn: &rusqlite::Connection, mail_id: &str) -> Result<(), AppError> {
    let folder = mails::get_server_location(conn, mail_id)?.folder;
    if folder != "Archive" {
        return Err(AppError::Validation(format!(
            "アーカイブ済みでないメールは解除できません (folder: {folder})"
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
    /// true なら、INBOX の未読メールを含むスレッドだけを返す。省略時は false。
    pub unread_only: Option<bool>,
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
            mails::get_thread_page_by_project(
                conn,
                &input.project_id,
                limit,
                offset,
                input.unread_only.unwrap_or(false),
            )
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

    use super::*;
    use crate::classifier::service::{ClassifyBatches, PendingClassifications};
    use crate::state::SyncLocks;
    use crate::test_helpers::{make_mail, setup_db, FakeImapServer};

    fn build_states() -> (DbState, PendingClassifications, ClassifyBatches, SyncLocks) {
        (
            DbState::new(setup_db()),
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
            let input = DeleteMailInput { mail_id: id.into() };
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
            mail_id: "inbox1".into(),
        };
        assert_eq!(
            ArchiveMailUseCase.risk(&input, &ctx).unwrap(),
            Risk::Sensitive
        );

        let input = ArchiveMailInput {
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
    async fn test_deleting_the_other_projects_mail_lets_the_thread_follow() {
        for (name, input) in [
            ("delete_mail", serde_json::json!({ "mail_id": "m2" })),
            (
                "bulk_delete_mails",
                serde_json::json!({ "mail_ids": ["m2"] }),
            ),
        ] {
            let (db, pending, batches, locks) = build_states();
            db.with_conn(|conn| {
                for id in ["p1", "p2"] {
                    crate::db::projects::insert_project_with_id(
                        conn, id, "acc1", id, None, None, None,
                    )?;
                }
                crate::test_helpers::insert_test_mail(conn, "m1", "件名");
                crate::test_helpers::insert_reply(conn, "m2", "m1");
                crate::test_helpers::insert_reply(conn, "m3", "m1");
                // サーバーに触れずに消せるよう、消すメールはアーカイブ済みにする
                crate::db::mails::update_folder(conn, "m2", "Archive")?;
                crate::db::assignments::assign_mail(conn, "m1", "p1", "user", None)?;
                crate::db::assignments::assign_mail(conn, "m2", "p2", "user", None)
            })
            .unwrap();
            let store = test_secure_store();
            let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks).with_secure_store(&store);
            let mut registry = Registry::new();
            register_mailbox_cases(&mut registry);

            crate::usecase::dispatch(&registry, name, input, &ctx)
                .await
                .unwrap();

            let followed = db
                .with_conn(|conn| Ok(crate::test_helpers::assigned_project(conn, "m3")))
                .unwrap();
            assert_eq!(followed.as_deref(), Some("p1"), "{name}");
        }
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
            unread_only: None,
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
    async fn test_archived_mail_leaves_the_candidate_and_does_not_come_back() {
        for (name, input) in [
            ("archive_mail", serde_json::json!({ "mail_id": "m1" })),
            (
                "bulk_archive_mails",
                serde_json::json!({ "mail_ids": ["m1"] }),
            ),
        ] {
            let (db, pending, batches, locks) = build_states();
            insert_mail_in_folder(&db, "m1", "INBOX");
            insert_mail_in_folder(&db, "m2", "INBOX");
            // サーバーに触れずにアーカイブできるようにする
            db.with_conn(|conn| Ok(conn.execute("UPDATE mails SET uid_confirmed = 0", [])?))
                .unwrap();
            let candidate = crate::test_helpers::project_candidate("c1", &["m1", "m2"]);
            pending.replace("acc1", vec![candidate]).unwrap();
            let store = test_secure_store();
            let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks).with_secure_store(&store);
            let mut registry = Registry::new();
            register_mailbox_cases(&mut registry);

            for (name, input) in [
                (name, input),
                ("unarchive_mail", serde_json::json!({ "mail_id": "m1" })),
            ] {
                crate::usecase::dispatch(&registry, name, input, &ctx)
                    .await
                    .unwrap();
            }

            assert_eq!(
                pending.mail_ids("acc1").unwrap(),
                std::collections::HashSet::from(["m2".to_string()]),
                "{name}"
            );
        }
    }

    #[tokio::test]
    async fn test_unarchive_moves_mail_back_to_inbox() {
        let (db, pending, batches, locks) = build_states();
        insert_mail_in_folder(&db, "m1", "Archive");
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks);

        UnarchiveMailUseCase
            .run(
                UnarchiveMailInput {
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
                    unread_only: None,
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
    fn test_unarchive_moves_archived_mail_back_to_inbox() {
        let conn = setup_db();
        let mut mail = make_mail("m1", "<msg1@ex.com>", "Hello", "2026-07-12T10:00:00");
        mail.folder = "Archive".into();
        mails::insert_mail(&conn, &mail).unwrap();

        unarchive_mail_inner(&conn, "m1").unwrap();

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

        let result = unarchive_mail_inner(&conn, "m1");
        assert!(matches!(result, Err(AppError::Validation(_))));

        // ローカル状態は変更されない
        let unchanged = mails::get_mail_by_id(&conn, "m1").unwrap();
        assert_eq!(unchanged.folder, "INBOX");
    }

    #[test]
    fn test_unarchive_missing_mail() {
        let conn = setup_db();
        let result = unarchive_mail_inner(&conn, "missing");
        assert!(matches!(result, Err(AppError::MailNotFound(_))));
    }

    // --- アカウントの導出（所属と違うアカウントのサーバーに uid を適用しない） ---

    /// acc1 と acc2 に、それぞれ別の IMAP サーバーと INBOX のメール（m1 / m2）を用意する。
    fn two_accounts() -> (DbState, SecureStore, [FakeImapServer; 2]) {
        let db = DbState::new(setup_db());
        let store = test_secure_store();
        let servers = [FakeImapServer::start(), FakeImapServer::start()];
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO accounts (id, name, email, imap_host, smtp_host, auth_type, provider)
                 VALUES ('acc2', 'B', 'b@example.com', '', '', 'plain', 'other')",
                [],
            )?;
            for (account_id, mail_id, server) in
                [("acc1", "m1", &servers[0]), ("acc2", "m2", &servers[1])]
            {
                conn.execute(
                    "UPDATE accounts SET imap_host = '127.0.0.1', imap_port = ?1 WHERE id = ?2",
                    rusqlite::params![server.port, account_id],
                )?;
                let mut mail = make_mail(mail_id, "<m@ex.com>", "S", "2026-07-15T10:00:00");
                mail.account_id = account_id.into();
                mails::insert_mail(conn, &mail)?;
                crate::credentials::save_password(&store, account_id, "pw")?;
            }
            Ok(())
        })
        .unwrap();
        (db, store, servers)
    }

    #[tokio::test]
    async fn test_operations_touch_only_the_server_of_the_mails_own_account() {
        // 承認キューに残る古い入力や、古い引数を渡す MCP クライアントのように、
        // 別アカウントの account_id が付いていても、メール自身のアカウントだけを使う
        let mut registry = Registry::new();
        register_mailbox_cases(&mut registry);
        crate::usecase::cases::flag::register_flag_cases(&mut registry);
        for (name, input) in [
            ("delete_mail", serde_json::json!({ "mail_id": "m2" })),
            ("archive_mail", serde_json::json!({ "mail_id": "m2" })),
            (
                "bulk_delete_mails",
                serde_json::json!({ "mail_ids": ["m2"] }),
            ),
            (
                "bulk_archive_mails",
                serde_json::json!({ "mail_ids": ["m2"] }),
            ),
            ("mark_read", serde_json::json!({ "mail_id": "m2" })),
            ("mark_unread", serde_json::json!({ "mail_id": "m2" })),
            (
                "set_flagged",
                serde_json::json!({ "mail_id": "m2", "flagged": true }),
            ),
        ] {
            for stale_account_id in [None, Some("acc1")] {
                let (db, store, [server1, server2]) = two_accounts();
                let (pending, batches, locks) = (
                    PendingClassifications::new(),
                    ClassifyBatches::new(),
                    SyncLocks::new(),
                );
                let confirmer = crate::test_helpers::FakeConfirmer::answering(true);
                // GUI 以外はフラグのサーバー反映も待つので、戻った時点で接続が済んでいる
                let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks)
                    .with_secure_store(&store)
                    .with_driver(crate::usecase::Driver::CliInteractive)
                    .with_confirmer(&confirmer);
                let mut input = input.clone();
                if let Some(id) = stale_account_id {
                    input["account_id"] = id.into();
                }

                // 偽のサーバーは接続を切るだけなので、操作は失敗する
                let _ = crate::usecase::dispatch(&registry, name, input, &ctx).await;

                assert_eq!(server1.connections(), 0, "{name} {stale_account_id:?}");
                assert_eq!(server2.connections(), 1, "{name} {stale_account_id:?}");
            }
        }
    }

    #[tokio::test]
    async fn test_bulk_operations_use_each_mails_own_account() {
        for delete in [true, false] {
            let (db, store, [server1, server2]) = two_accounts();
            let (pending, batches, locks) = (
                PendingClassifications::new(),
                ClassifyBatches::new(),
                SyncLocks::new(),
            );
            // ローカルだけで済む Sent のメールは、アカウントが認証できなくても成功する
            insert_mail_in_folder(&db, "sent1", "Sent");
            // acc1 は認証できない。acc2 のメールの処理は続ける
            crate::credentials::delete_account_secrets(&store, "acc1").unwrap();
            let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks).with_secure_store(&store);

            let mail_ids = ["m1", "m1", "sent1", "m2", "ghost"]
                .map(String::from)
                .into();
            let result = if delete {
                let input = BulkDeleteMailsInput { mail_ids };
                BulkDeleteMailsUseCase.run(input, &ctx).await.unwrap()
            } else {
                let input = BulkArchiveMailsInput { mail_ids };
                BulkArchiveMailsUseCase.run(input, &ctx).await.unwrap()
            };

            assert_eq!(result.succeeded, ["sent1"]);
            let failed: Vec<&str> = result.failed.iter().map(|(id, _)| id.as_str()).collect();
            assert_eq!(failed, ["m1", "m1", "m2", "ghost"]);
            assert_eq!(
                result.failed[0].1, result.failed[1].1,
                "同じ失敗は同じ文言で返す"
            );
            assert_eq!((server1.connections(), server2.connections()), (0, 1));

            // サーバーで失敗したメールは、ローカルでも元のまま残す
            let folder_of = |id: &str| {
                db.with_conn(|conn| mails::get_mail_by_id(conn, id))
                    .ok()
                    .map(|mail| mail.folder)
            };
            assert_eq!(folder_of("m1").as_deref(), Some("INBOX"));
            assert_eq!(folder_of("m2").as_deref(), Some("INBOX"));
            let expected = if delete { None } else { Some("Archive") };
            assert_eq!(folder_of("sent1").as_deref(), expected);
        }
    }

    #[tokio::test]
    async fn test_bulk_operation_fails_as_a_whole_when_its_only_account_cannot_authenticate() {
        let (db, store, _servers) = two_accounts();
        let (pending, batches, locks) = (
            PendingClassifications::new(),
            ClassifyBatches::new(),
            SyncLocks::new(),
        );
        db.with_conn(|conn| {
            Ok(conn.execute(
                "UPDATE accounts SET provider = 'google' WHERE id = 'acc1'",
                [],
            )?)
        })
        .unwrap();
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks).with_secure_store(&store);

        let run = |ids: &[&str]| {
            let input = BulkArchiveMailsInput {
                mail_ids: ids.iter().map(|id| id.to_string()).collect(),
            };
            BulkArchiveMailsUseCase.run(input, &ctx)
        };

        let error = run(&["m1", "m1"]).await.unwrap_err();
        assert!(matches!(error, AppError::ReauthRequired(_)), "{error}");

        // 認証以外の失敗が混ざるなら、どのメールがなぜ失敗したかを返す
        let result = run(&["m1", "m1", "ghost"]).await.unwrap();
        assert_eq!(result.failed.len(), 3);
        assert_eq!(result.failed[0].1, result.failed[1].1);
    }

    #[tokio::test]
    async fn test_credentials_are_resolved_once_per_account() {
        let (db, store, _servers) = two_accounts();
        let account = db
            .with_conn(|conn| accounts::get_account(conn, "acc1"))
            .unwrap();
        let mut creds = CredentialCache::new(&store);
        creds.get(&account).await.unwrap();

        // もう一度解決すると失敗する状態にしても、覚えたものを返す
        crate::credentials::delete_account_secrets(&store, "acc1").unwrap();
        assert!(creds.get(&account).await.is_ok());
    }

    #[test]
    fn test_mail_operations_do_not_accept_an_account() {
        let mut registry = Registry::new();
        crate::usecase::cases::register_all(&mut registry);
        for name in registry.names() {
            let schema = registry.lookup(name).unwrap().input_schema();
            let props = &schema["properties"];
            if props.get("mail_id").is_some() || props.get("mail_ids").is_some() {
                assert!(props.get("account_id").is_none(), "{name}");
            }
        }
    }
}
