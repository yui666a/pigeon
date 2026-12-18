//! アカウントの use case。UI / CLI / MCP のどの driver からも
//! 同じ dispatch バス（ADR 0004）を通す。
//!
//! CLI は `account_id`（UUID）を引数に取るコマンドが多く、その UUID を
//! 調べる手段は `get_accounts` にしか無い。作成と削除は UI 専用。

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::attachment_cache::{attachments_cache_root, remove_attachment_cache};
use crate::context::Ctx;
use crate::credentials::delete_account_secrets;
use crate::db::accounts;
use crate::error::AppError;
use crate::models::account::{Account, AccountProvider, AuthType, CreateAccountRequest};
use crate::secure_store::SecureStore;
use crate::state::DbState;
use crate::usecase::{Registry, Risk, UseCase};

#[derive(Deserialize, schemars::JsonSchema)]
pub struct GetAccountsInput {}

/// 登録済みアカウント一覧（読み取り）。
/// OAuth アカウントは SecureStore にトークンが無ければ `needs_reauth` を立てる
/// （SecureStore が初期化済みのときだけ。一覧のために初期化はしない）。
pub struct GetAccountsUseCase;

#[async_trait::async_trait]
impl UseCase for GetAccountsUseCase {
    type Input = GetAccountsInput;
    type Output = Vec<Account>;
    fn name(&self) -> &'static str {
        "get_accounts"
    }
    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Read)
    }
    async fn run(&self, _input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        let mut accounts = ctx.with_conn(accounts::list_accounts)?;
        // 起動直後の一覧表示を SecureStore の初期化で待たせない（ADR 0006 決定 1）。
        // 判定できなかったアカウントは、同期の ReauthRequired で再認証を案内する
        if let Some(secure_store) = ctx.secure_store_if_initialized() {
            check_accounts_reauth(&mut accounts, secure_store);
        }
        Ok(accounts)
    }
}

/// OAuth トークンが SecureStore から消えているアカウントに再認証フラグを立てる。
/// SecureStore の読み取り自体が失敗した場合は警告に留める——一時的な失敗で
/// 「再認証が必要」と誤表示するより、フラグを立てない方が害が小さい。
pub(crate) fn check_accounts_reauth(accounts: &mut [Account], secure_store: &SecureStore) {
    for account in accounts.iter_mut() {
        if account.provider == AccountProvider::Google {
            let key = format!("oauth_{}", account.id);
            match secure_store.get(&key) {
                Ok(Some(_)) => {}
                Ok(None) => {
                    account.needs_reauth = true;
                }
                Err(e) => {
                    eprintln!(
                        "[warn] Failed to check OAuth token for account {}: {}",
                        account.id, e
                    );
                }
            }
        }
    }
}

/// パスワードは含めない（ADR 0004 D13）。command がこの `id` で先に保存しておく。
#[derive(Serialize, Deserialize, schemars::JsonSchema)]
pub struct CreateAccountInput {
    pub id: String,
    /// `name` にしない。案件などの監査に残る `name` と分け、監査ログから除くため
    pub account_name: String,
    pub email: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub auth_type: AuthType,
    pub provider: AccountProvider,
}

pub struct CreateAccountUseCase;

#[async_trait::async_trait]
impl UseCase for CreateAccountUseCase {
    type Input = CreateAccountInput;
    type Output = Account;
    fn name(&self) -> &'static str {
        "create_account"
    }
    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Reversible)
    }
    fn ui_only(&self) -> bool {
        true
    }
    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        let request = CreateAccountRequest {
            name: input.account_name,
            email: input.email,
            imap_host: input.imap_host,
            imap_port: input.imap_port,
            smtp_host: input.smtp_host,
            smtp_port: input.smtp_port,
            auth_type: input.auth_type,
            provider: input.provider,
            password: None,
        };
        // 失敗を受けた command はパスワードを消す。行だけが残ると接続できないアカウントに
        // なるため、行を読み直せなかったときは追加も取り消す
        ctx.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            let account = accounts::insert_account_with_id(&tx, &input.id, &request)?;
            tx.commit()?;
            Ok(account)
        })
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct RemoveAccountInput {
    pub account_id: String,
}

pub struct RemoveAccountUseCase;

#[async_trait::async_trait]
impl UseCase for RemoveAccountUseCase {
    type Input = RemoveAccountInput;
    type Output = ();
    fn name(&self) -> &'static str {
        "remove_account"
    }
    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Sensitive)
    }
    fn ui_only(&self) -> bool {
        true
    }
    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        delete_account_and_local_data(
            ctx.db(),
            ctx.secure_store()?,
            &attachments_cache_root(),
            &input.account_id,
        )
    }
}

/// 秘密を消してからアカウントの行を消す。逆順だと、秘密の削除に失敗したときに
/// 行が無くなっていて、残った秘密を消し直す手段が無い。
/// 添付キャッシュは行を消した後に消す（失敗しても削除は成功とし、警告だけ残す）。
fn delete_account_and_local_data(
    db: &DbState,
    secure_store: &SecureStore,
    cache_root: &Path,
    account_id: &str,
) -> Result<(), AppError> {
    delete_account_secrets(secure_store, account_id)?;
    // 数千件の CASCADE・FTS・ベクトルの削除が走る
    let mail_ids = db.with_conn(|conn| accounts::delete_account(conn, account_id))?;
    for mail_id in &mail_ids {
        remove_attachment_cache(cache_root, mail_id);
    }
    Ok(())
}

pub fn register_account_cases(registry: &mut Registry) {
    registry.register(GetAccountsUseCase);
    registry.register(CreateAccountUseCase);
    registry.register(RemoveAccountUseCase);
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::classifier::service::{ClassifyBatches, PendingClassifications};
    use crate::credentials::{load_password, save_oauth_token, save_password};
    use crate::state::SyncLocks;
    use crate::test_helpers::setup_db;

    fn build_states() -> (DbState, PendingClassifications, ClassifyBatches, SyncLocks) {
        (
            DbState(Mutex::new(setup_db())),
            PendingClassifications::new(),
            ClassifyBatches::new(),
            SyncLocks::new(),
        )
    }

    fn request(name: &str, email: &str, provider: AccountProvider) -> CreateAccountRequest {
        let auth_type = if provider == AccountProvider::Google {
            AuthType::Oauth2
        } else {
            AuthType::Plain
        };
        CreateAccountRequest {
            name: name.to_string(),
            email: email.to_string(),
            imap_host: "imap.example.com".to_string(),
            imap_port: 993,
            smtp_host: "smtp.example.com".to_string(),
            smtp_port: 587,
            auth_type,
            provider,
            password: None,
        }
    }

    fn make_account(id: &str, provider: AccountProvider) -> Account {
        Account {
            id: id.to_string(),
            name: "Test".to_string(),
            email: "test@example.com".to_string(),
            imap_host: "imap.example.com".to_string(),
            imap_port: 993,
            smtp_host: "smtp.example.com".to_string(),
            smtp_port: 587,
            auth_type: if provider == AccountProvider::Google {
                AuthType::Oauth2
            } else {
                AuthType::Plain
            },
            provider,
            created_at: "2026-01-01".to_string(),
            needs_reauth: false,
        }
    }

    #[tokio::test]
    async fn test_get_accounts_usecase_is_read_and_lists_accounts() {
        let (db, pending, batches, locks) = build_states();
        // setup_db が acc1 を先に入れているので、別 id で足す。
        db.with_conn(|conn| {
            crate::db::accounts::insert_account_with_id(
                conn,
                "acc2",
                &request("Work", "work@example.com", AccountProvider::Other),
            )?;
            Ok(())
        })
        .expect("seed");
        let store = SecureStore::in_memory();
        let ctx = crate::context::Ctx::new_for_test(&db, &pending, &batches, &locks)
            .with_secure_store(&store);

        let input = GetAccountsInput {};
        assert_eq!(
            GetAccountsUseCase.risk(&input, &ctx).expect("risk"),
            Risk::Read
        );
        let out = GetAccountsUseCase.run(input, &ctx).await.expect("run");
        let added = out
            .iter()
            .find(|a| a.id == "acc2")
            .expect("追加したアカウントが一覧に出る");
        assert_eq!(added.email, "work@example.com");
    }

    #[tokio::test]
    async fn test_get_accounts_usecase_marks_google_without_token() {
        let (db, pending, batches, locks) = build_states();
        db.with_conn(|conn| {
            crate::db::accounts::insert_account_with_id(
                conn,
                "acc-google",
                &request("G", "g@gmail.com", AccountProvider::Google),
            )?;
            Ok(())
        })
        .expect("seed");
        let store = SecureStore::in_memory();
        let ctx = crate::context::Ctx::new_for_test(&db, &pending, &batches, &locks)
            .with_secure_store(&store);

        let out = GetAccountsUseCase
            .run(GetAccountsInput {}, &ctx)
            .await
            .expect("run");
        let google = out
            .iter()
            .find(|a| a.id == "acc-google")
            .expect("google アカウントが一覧に出る");
        assert!(
            google.needs_reauth,
            "トークンが無い Google アカウントは再認証が必要"
        );
    }

    #[tokio::test]
    async fn test_get_accounts_does_not_open_the_secure_store() {
        // 起動直後の一覧表示。開くと数十秒待ち、開けないと一覧ごとエラーになる
        let (db, pending, batches, locks) = build_states();
        let state = crate::state::SecureStoreState::lazy(|| {
            Err(AppError::Stronghold("keychain denied".into()))
        });
        let ctx = Ctx::new(&db, &state, &pending, &batches, &locks);

        let out = GetAccountsUseCase
            .run(GetAccountsInput {}, &ctx)
            .await
            .expect("SecureStore を開けなくても一覧は返る");

        assert!(!out.is_empty());
        assert!(out.iter().all(|a| !a.needs_reauth));
    }

    #[tokio::test]
    async fn test_get_accounts_checks_reauth_once_the_store_is_initialized() {
        let (db, pending, batches, locks) = build_states();
        db.with_conn(|conn| {
            crate::db::accounts::insert_account_with_id(
                conn,
                "acc-google",
                &request("G", "g@gmail.com", AccountProvider::Google),
            )
        })
        .expect("seed");
        let state = crate::state::SecureStoreState::lazy(|| Ok(SecureStore::in_memory()));
        state.get().expect("init");
        let ctx = Ctx::new(&db, &state, &pending, &batches, &locks);

        let out = GetAccountsUseCase
            .run(GetAccountsInput {}, &ctx)
            .await
            .expect("run");
        assert!(out.iter().any(|a| a.id == "acc-google" && a.needs_reauth));
    }

    #[tokio::test]
    async fn test_get_accounts_usecase_is_registered_on_the_bus() {
        let (db, pending, batches, locks) = build_states();
        let store = SecureStore::in_memory();
        let ctx = crate::context::Ctx::new_for_test(&db, &pending, &batches, &locks)
            .with_secure_store(&store);
        let mut registry = Registry::new();
        crate::usecase::cases::register_all(&mut registry);

        let out = crate::usecase::dispatch(&registry, "get_accounts", serde_json::json!({}), &ctx)
            .await
            .expect("dispatch get_accounts");
        assert!(out.is_array());
    }

    #[test]
    fn test_check_reauth_marks_google_without_token() {
        let store = SecureStore::in_memory();

        let mut accounts = vec![
            make_account("acc-google", AccountProvider::Google),
            make_account("acc-other", AccountProvider::Other),
        ];

        check_accounts_reauth(&mut accounts, &store);

        assert!(
            accounts[0].needs_reauth,
            "Google account without token should need reauth"
        );
        assert!(
            !accounts[1].needs_reauth,
            "Non-OAuth account should not need reauth"
        );
    }

    #[test]
    fn test_check_reauth_does_not_mark_google_with_token() {
        let store = SecureStore::in_memory();

        let token_data = crate::models::account::OAuthTokenData {
            access_token: "at".to_string(),
            refresh_token: "rt".to_string(),
            expires_at: 9999999999,
            email: "test@gmail.com".to_string(),
        };
        crate::credentials::save_oauth_token(&store, "acc-google", &token_data)
            .expect("save token");

        let mut accounts = vec![make_account("acc-google", AccountProvider::Google)];
        check_accounts_reauth(&mut accounts, &store);

        assert!(
            !accounts[0].needs_reauth,
            "Google account with token should not need reauth"
        );
    }

    /// acc1 のメール m1 と、別アカウントのメール（other）に添付キャッシュを作る。
    fn cached_attachments(db: &DbState) -> tempfile::TempDir {
        crate::test_helpers::insert_test_mail(&db.0.lock().unwrap(), "m1", "S");
        let cache = tempfile::tempdir().unwrap();
        for mail_id in ["m1", "other"] {
            std::fs::create_dir_all(cache.path().join(mail_id)).unwrap();
            std::fs::write(cache.path().join(mail_id).join("a.pdf"), b"x").unwrap();
        }
        cache
    }

    #[test]
    fn test_deleting_an_account_removes_its_attachment_cache() {
        let db = DbState(Mutex::new(setup_db()));
        let cache = cached_attachments(&db);

        delete_account_and_local_data(&db, &SecureStore::in_memory(), cache.path(), "acc1")
            .unwrap();

        assert!(!cache.path().join("m1").exists());
        assert!(
            cache.path().join("other/a.pdf").exists(),
            "ほかのアカウントの添付は残す"
        );
    }

    #[test]
    fn test_attachment_cache_is_kept_when_the_account_cannot_be_deleted() {
        let db = DbState(Mutex::new(setup_db()));
        let cache = cached_attachments(&db);
        db.with_conn(|conn| {
            Ok(conn.execute_batch(
                "CREATE TRIGGER fail_delete BEFORE DELETE ON accounts
                 BEGIN SELECT RAISE(ABORT, 'boom'); END;",
            )?)
        })
        .unwrap();

        assert!(delete_account_and_local_data(
            &db,
            &SecureStore::in_memory(),
            cache.path(),
            "acc1"
        )
        .is_err());

        assert!(cache.path().join("m1/a.pdf").exists());
    }

    #[test]
    fn test_deleting_an_account_removes_only_its_own_secrets() {
        let db = DbState(Mutex::new(setup_db()));
        let store = SecureStore::in_memory();
        let token = crate::models::account::OAuthTokenData {
            access_token: "at".into(),
            refresh_token: "rt".into(),
            expires_at: 9999999999,
            email: "test@gmail.com".into(),
        };
        for id in ["acc1", "acc2"] {
            save_password(&store, id, "pw").unwrap();
        }
        save_oauth_token(&store, "acc1", &token).unwrap();

        let cache = tempfile::tempdir().unwrap();

        delete_account_and_local_data(&db, &store, cache.path(), "acc1").unwrap();

        assert_eq!(store.as_in_memory().unwrap().lock_for_test().len(), 1);
        assert_eq!(load_password(&store, "acc2").unwrap(), "pw");
        assert!(db
            .with_conn(|conn| accounts::get_account(conn, "acc1"))
            .is_err());
    }

    #[test]
    fn test_removing_an_account_is_sensitive_and_leaves_its_id_in_the_audit() {
        let db = DbState(Mutex::new(setup_db()));
        let store = SecureStore::in_memory();

        let (out, audit) = crate::test_helpers::dispatch_as(
            crate::usecase::Driver::Ui,
            &db,
            &store,
            "remove_account",
            serde_json::json!({ "account_id": "acc1" }),
        );

        out.unwrap();
        assert!(db
            .with_conn(|conn| accounts::get_account(conn, "acc1"))
            .is_err());
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0].risk, Risk::Sensitive);
        assert!(audit[0].input_summary.contains("acc1"));
    }
}
