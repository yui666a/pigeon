//! アカウントの command。作成と削除の本体は usecase::cases::account。

use serde_json::{json, Value};
use tauri::{AppHandle, Manager, State};

use crate::classifier::service::{ClassifyBatches, PendingClassifications};
use crate::commands::blocking::run_blocking;
use crate::commands::bus;
use crate::context::Ctx;
use crate::credentials::password_entry;
use crate::error::AppError;
use crate::mail_sync::idle;
use crate::models::account::{Account, AuthType, CreateAccountRequest};
use crate::state::{DbState, SecureStoreState, SyncLocks};
use crate::usecase::cases::account::CreateAccountInput;
use crate::usecase::{dispatch, Registry};

#[tauri::command]
pub async fn create_account(
    app: AppHandle,
    request: CreateAccountRequest,
) -> Result<Account, AppError> {
    let account = run_blocking(app.clone(), move |app| {
        save_password_then_create(&app.state::<SecureStoreState>(), request, |input| {
            tauri::async_runtime::block_on(bus::dispatch(app, "create_account", input))
        })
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
    let input = json!({ "account_id": id });
    let result = run_blocking(app.clone(), move |app| {
        tauri::async_runtime::block_on(bus::dispatch(app, "remove_account", input))
    })
    .await;
    if result.is_err() {
        // アカウントは残っているので監視を戻す（行が消えていれば監視側が自分で止まる）
        idle::start_watching(&app, &id);
    }
    result
}

/// パスワードを保存してから、残りの入力で `create` を呼ぶ。逆順だと、保存に失敗した
/// ときにパスワードの無い行が残り、同じメールアドレスで作り直すと重複する。
/// `create` が失敗したらパスワードも消す。行が無いので、残すと消す手段が無い。
fn save_password_then_create(
    secure_store: &SecureStoreState,
    request: CreateAccountRequest,
    create: impl FnOnce(Value) -> Result<Account, AppError>,
) -> Result<Account, AppError> {
    let id = uuid::Uuid::new_v4().to_string();
    let password = request.password.filter(|p| !p.is_empty());
    let input = serde_json::to_value(CreateAccountInput {
        id: id.clone(),
        account_name: request.name,
        email: request.email,
        imap_host: request.imap_host,
        imap_port: request.imap_port,
        smtp_host: request.smtp_host,
        smtp_port: request.smtp_port,
        auth_type: request.auth_type.clone(),
        provider: request.provider,
    })
    .map_err(|e| AppError::Validation(format!("failed to serialize account: {e}")))?;
    match (request.auth_type, password) {
        (AuthType::Oauth2, _) => create(input),
        (AuthType::Plain, Some(password)) => {
            let (key, value) = password_entry(&id, &password);
            secure_store
                .get()?
                .insert_then(&[(key.as_str(), value)], || create(input))
        }
        // 画面では必須の項目。作ると、どこにも接続できないアカウントになる
        (AuthType::Plain, None) => Err(AppError::Validation("password is required".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::{load_password, save_password};
    use crate::db::accounts;
    use crate::models::account::AccountProvider;
    use crate::secure_store::SecureStore;
    use crate::test_helpers::{dispatch_as, setup_db};
    use crate::usecase::{AuditEntry, Driver, Risk};

    fn db() -> DbState {
        DbState(std::sync::Mutex::new(setup_db()))
    }

    /// acc1（setup_db のアカウント）のパスワードだけが入った SecureStore。
    fn store_with_acc1() -> SecureStoreState {
        let store = SecureStore::in_memory();
        save_password(&store, "acc1", "acc1-pw").unwrap();
        SecureStoreState::ready(store)
    }

    fn assert_only_acc1_is_stored(state: &SecureStoreState) {
        let store = state.get().unwrap();
        assert_eq!(store.as_in_memory().unwrap().lock_for_test().len(), 1);
        assert_eq!(load_password(store, "acc1").unwrap(), "acc1-pw");
    }

    fn account_count(db: &DbState) -> usize {
        db.with_conn(accounts::list_accounts).unwrap().len()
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
            password: Some("SECRET-pw".into()),
        }
    }

    /// command と同じ手順で作る。バスを `driver` として呼ぶところだけが違う。
    fn create(
        driver: Driver,
        db: &DbState,
        state: &SecureStoreState,
        request: CreateAccountRequest,
    ) -> (Result<Account, AppError>, Vec<AuditEntry>) {
        let mut audit = Vec::new();
        let account = save_password_then_create(state, request, |input| {
            let (out, entries) =
                dispatch_as(driver, db, state.get().unwrap(), "create_account", input);
            audit = entries;
            Ok(serde_json::from_value(out?).unwrap())
        });
        (account, audit)
    }

    #[test]
    fn test_created_account_has_its_password_and_leaves_no_personal_data_in_the_audit() {
        let db = db();
        let state = store_with_acc1();

        let (account, audit) = create(Driver::Ui, &db, &state, plain_request());

        let account = account.unwrap();
        assert_eq!(account.name, "Work");
        assert_eq!(account.email, "work@example.com");
        assert_eq!(
            load_password(state.get().unwrap(), &account.id).unwrap(),
            "SECRET-pw"
        );
        assert!(db
            .with_conn(|conn| accounts::get_account(conn, &account.id))
            .is_ok());

        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0].risk, Risk::Reversible);
        let summary = &audit[0].input_summary;
        assert!(summary.contains(&account.id), "{summary}");
        assert!(summary.contains("imap.example.com"), "{summary}");
        for hidden in ["SECRET", "work@", "Work"] {
            assert!(!summary.contains(hidden), "{hidden}: {summary}");
        }
    }

    #[test]
    fn test_no_account_row_is_left_when_the_password_cannot_be_saved() {
        let db = db();
        let before = account_count(&db);
        let state = SecureStoreState::lazy(|| Err(AppError::Stronghold("keychain denied".into())));

        let err = save_password_then_create(&state, plain_request(), |_| {
            panic!("パスワードを保存できないうちは行を作らない")
        })
        .unwrap_err();

        assert_eq!(err.to_string(), "Stronghold error: keychain denied");
        assert_eq!(account_count(&db), before);
    }

    #[test]
    fn test_no_password_is_left_when_the_account_row_cannot_be_created() {
        // 行の追加の失敗と、追加した行を読み直せない失敗（追加も取り消される）
        for trigger in [
            "CREATE TRIGGER fail_insert BEFORE INSERT ON accounts
             BEGIN SELECT RAISE(ABORT, 'boom'); END;",
            "CREATE TRIGGER break_row AFTER INSERT ON accounts
             BEGIN UPDATE accounts SET imap_port = 'x' WHERE id = NEW.id; END;",
        ] {
            let db = db();
            let before: i64 = count_rows(&db);
            db.with_conn(|conn| Ok(conn.execute_batch(trigger)?))
                .unwrap();
            let state = store_with_acc1();

            let (account, _) = create(Driver::Ui, &db, &state, plain_request());

            assert!(account.is_err());
            assert_eq!(count_rows(&db), before);
            assert_only_acc1_is_stored(&state);
        }
    }

    fn count_rows(db: &DbState) -> i64 {
        db.with_conn(|conn| {
            Ok(conn.query_row("SELECT COUNT(*) FROM accounts", [], |row| row.get(0))?)
        })
        .unwrap()
    }

    #[test]
    fn test_no_password_is_left_when_the_bus_refuses() {
        let db = db();
        let before = account_count(&db);
        let state = store_with_acc1();

        let (account, _) = create(Driver::Mcp, &db, &state, plain_request());

        assert!(account.is_err());
        assert_eq!(account_count(&db), before);
        assert_only_acc1_is_stored(&state);
    }

    #[test]
    fn test_password_of_an_oauth_account_is_not_saved() {
        let state = store_with_acc1();
        let request = CreateAccountRequest {
            auth_type: AuthType::Oauth2,
            ..plain_request()
        };
        create(Driver::Ui, &db(), &state, request).0.unwrap();
        assert_only_acc1_is_stored(&state);
    }

    #[test]
    fn test_password_account_without_a_password_is_not_created() {
        for password in [None, Some(String::new())] {
            let state = store_with_acc1();
            let request = CreateAccountRequest {
                password,
                ..plain_request()
            };
            let out = save_password_then_create(&state, request, |_| panic!("作らない"));
            assert!(out.is_err());
            assert_only_acc1_is_stored(&state);
        }
    }
}
