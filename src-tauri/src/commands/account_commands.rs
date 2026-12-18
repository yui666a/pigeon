use std::path::Path;

use tauri::{AppHandle, Manager, State};

use crate::classifier::service::{ClassifyBatches, PendingClassifications};
use crate::commands::attachment_commands::{attachments_cache_root, remove_attachment_cache};
use crate::commands::blocking::run_blocking;
use crate::context::Ctx;
use crate::credentials::{delete_account_secrets, save_password};
use crate::db::accounts;
use crate::error::AppError;
use crate::mail_sync::idle;
use crate::models::account::{Account, AuthType, CreateAccountRequest};
use crate::secure_store::SecureStore;
use crate::state::{DbState, SecureStoreState, SyncLocks};
use crate::usecase::{dispatch, Registry};

#[tauri::command]
pub async fn create_account(
    app: AppHandle,
    request: CreateAccountRequest,
) -> Result<Account, AppError> {
    let account = run_blocking(app.clone(), move |app| {
        insert_account_with_password(
            &app.state::<DbState>(),
            &app.state::<SecureStoreState>(),
            &request,
        )
    })
    .await?;

    // 追加したアカウントの IDLE 監視を開始する
    idle::start_watching(&app, &account.id);

    Ok(account)
}

/// アカウント一覧を返す。dispatch バス経由（ADR 0004 D1: 特権的な裏口を作らない）。
#[tauri::command]
pub async fn get_accounts(
    registry: State<'_, Registry>,
    db: State<'_, DbState>,
    secure_store: State<'_, SecureStoreState>,
    pending: State<'_, PendingClassifications>,
    batches: State<'_, ClassifyBatches>,
    sync_locks: State<'_, SyncLocks>,
) -> Result<Vec<Account>, AppError> {
    let ctx = Ctx::new(&db, &secure_store, &pending, &batches, &sync_locks);
    let out = dispatch(&registry, "get_accounts", serde_json::json!({}), &ctx).await?;
    serde_json::from_value(out)
        .map_err(|e| AppError::Validation(format!("unexpected get_accounts output: {e}")))
}

#[tauri::command]
pub async fn remove_account(app: AppHandle, id: String) -> Result<(), AppError> {
    // 削除するアカウントの IDLE 監視を停止する
    idle::stop_watching(&app, &id);
    let account_id = id.clone();
    let result = run_blocking(app.clone(), move |app| {
        delete_account_and_local_data(
            &app.state::<DbState>(),
            app.state::<SecureStoreState>().get()?,
            &attachments_cache_root(),
            &account_id,
        )
    })
    .await;
    if result.is_err() {
        // アカウントは残っているので監視を戻す（行が消えていれば監視側が自分で止まる）
        idle::start_watching(&app, &id);
    }
    result
}

/// パスワードを保存してからアカウントの行を作る。逆順だと、保存に失敗したときに
/// パスワードの無い行が残り、同じメールアドレスで作り直すと重複する。
fn insert_account_with_password(
    db: &DbState,
    secure_store: &SecureStoreState,
    request: &CreateAccountRequest,
) -> Result<Account, AppError> {
    let id = uuid::Uuid::new_v4().to_string();
    let password = match request.auth_type {
        AuthType::Plain => request.password.as_deref(),
        AuthType::Oauth2 => None,
    };
    if let Some(password) = password {
        save_password(secure_store.get()?, &id, password)?;
    }
    db.with_conn(|conn| accounts::insert_account_with_id(conn, &id, request))
        .inspect_err(|_| {
            if password.is_some() {
                // 行が無いので、残すと消す手段の無い秘密になる
                if let Err(e) = secure_store
                    .get()
                    .and_then(|store| delete_account_secrets(store, &id))
                {
                    eprintln!("[warn] create_account: failed to remove the saved password: {e}");
                }
            }
        })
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::{load_password, save_oauth_token};
    use crate::models::account::{AccountProvider, OAuthTokenData};
    use crate::test_helpers::setup_db;

    fn db() -> DbState {
        DbState(std::sync::Mutex::new(setup_db()))
    }

    fn plain_request() -> CreateAccountRequest {
        CreateAccountRequest {
            name: "Work".into(),
            email: "work@example.com".into(),
            imap_host: "imap.example.com".into(),
            imap_port: 993,
            smtp_host: "smtp.example.com".into(),
            smtp_port: 587,
            auth_type: AuthType::Plain,
            provider: AccountProvider::Other,
            password: Some("pw".into()),
        }
    }

    fn stored_keys(store: &SecureStore) -> usize {
        store.as_in_memory().unwrap().lock_for_test().len()
    }

    #[test]
    fn test_created_account_has_its_password() {
        let db = db();
        let state = SecureStoreState::ready(SecureStore::in_memory());

        let account = insert_account_with_password(&db, &state, &plain_request()).unwrap();

        assert_eq!(
            load_password(state.get().unwrap(), &account.id).unwrap(),
            "pw"
        );
        assert!(db
            .with_conn(|conn| accounts::get_account(conn, &account.id))
            .is_ok());
    }

    #[test]
    fn test_no_account_row_is_left_when_the_password_cannot_be_saved() {
        let db = db();
        let before = db.with_conn(accounts::list_accounts).unwrap().len();
        let state = SecureStoreState::lazy(|| Err(AppError::Stronghold("keychain denied".into())));

        assert!(insert_account_with_password(&db, &state, &plain_request()).is_err());

        assert_eq!(db.with_conn(accounts::list_accounts).unwrap().len(), before);
    }

    #[test]
    fn test_no_password_is_left_when_the_account_row_cannot_be_created() {
        let db = db();
        db.with_conn(|conn| {
            Ok(conn.execute_batch(
                "CREATE TRIGGER fail_insert BEFORE INSERT ON accounts
                 BEGIN SELECT RAISE(ABORT, 'boom'); END;",
            )?)
        })
        .unwrap();
        let state = SecureStoreState::ready(SecureStore::in_memory());

        assert!(insert_account_with_password(&db, &state, &plain_request()).is_err());

        assert_eq!(stored_keys(state.get().unwrap()), 0);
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
        let db = db();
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
        let db = db();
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
        let db = db();
        let store = SecureStore::in_memory();
        let token = OAuthTokenData {
            access_token: "at".into(),
            refresh_token: "rt".into(),
            expires_at: 9999999999,
            email: "test@gmail.com".into(),
        };
        save_password(&store, "acc1", "pw").unwrap();
        save_oauth_token(&store, "acc1", &token).unwrap();
        save_password(&store, "acc2", "other").unwrap();

        let cache = tempfile::tempdir().unwrap();

        delete_account_and_local_data(&db, &store, cache.path(), "acc1").unwrap();

        assert_eq!(stored_keys(&store), 1);
        assert_eq!(load_password(&store, "acc2").unwrap(), "other");
        assert!(db
            .with_conn(|conn| accounts::get_account(conn, "acc1"))
            .is_err());
    }
}
