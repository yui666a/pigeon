//! OAuth コールバックを受けてからアカウントを保存するまで。

use std::future::Future;

use crate::credentials::{delete_account_secrets, save_oauth_token};
use crate::db::accounts;
use crate::error::AppError;
use crate::mail_sync::oauth::{self, OAuthConfig, OAuthStateStore, PendingOAuth, TokenResponse};
use crate::models::account::{AccountProvider, AuthType, CreateAccountRequest, OAuthTokenData};
use crate::secure_store::SecureStore;
use crate::state::DbState;

/// コールバックの URL を検証し、認可コードをトークンに換えて保存する。
/// 再認証なら既存アカウントのトークンを差し替える。保存したアカウントの ID を返す。
///
/// `redeem` は認可コードをトークンと検証済みのメールアドレスに換える処理
/// （本番は `redeem_with_google`）。Google と通信する部分だけを差し替えられるようにし、
/// 残りの判定と保存をテストできるようにしている。
pub async fn complete_oauth<F, Fut>(
    db_state: &DbState,
    secure_store: &SecureStore,
    oauth_store: &OAuthStateStore,
    url: &str,
    redeem: F,
) -> Result<String, AppError>
where
    F: FnOnce(PendingOAuth, String) -> Fut,
    Fut: Future<Output = Result<(TokenResponse, String), AppError>>,
{
    let (code, state_param) = oauth::parse_callback_url(url)?;

    let pending = oauth_store
        .take(&state_param)?
        .ok_or(AppError::InvalidOAuthState)?;

    // Check if the pending OAuth entry has expired
    if oauth::is_pending_expired(pending.created_at, oauth::current_timestamp()) {
        return Err(AppError::OAuthTimeout);
    }

    let account_id = pending.account_id.clone();
    let (token_response, email) = redeem(pending, code).await?;
    oauth::ensure_mail_scope(&token_response)?;

    // Build token data
    let token_data = oauth::build_token_data(&token_response, &email, None)?;

    // 再認証判定 → 重複メール判定 → アカウント挿入は、間に別コマンドの書き込みが
    // 割り込むと判定が古くなる（TOCTOU）ため、単一のロックスコープで行う
    db_state.with_conn(|conn| {
        persist_oauth_account(conn, secure_store, &account_id, &email, &token_data)
    })
}

/// 認可コードを Google のトークンに換え、ID トークンからメールアドレスを取り出す。
pub async fn redeem_with_google(
    pending: PendingOAuth,
    code: String,
) -> Result<(TokenResponse, String), AppError> {
    let config = OAuthConfig::google_with_redirect(pending.redirect_uri.clone())?;

    // Exchange authorization code for tokens
    let token_response = oauth::exchange_code(&config, &code, &pending.code_verifier).await?;

    // Extract email from ID token (JWKS で署名検証してから取り出す)
    let email = match &token_response.id_token {
        Some(id_token) => {
            let jwks = oauth::fetch_google_jwks().await?;
            oauth::verify_id_token_email(id_token, &config.client_id, &jwks)?
        }
        None => return Err(AppError::OAuth("No ID token in response".into())),
    };

    Ok((token_response, email))
}

/// OAuth 完了時の保存。既存アカウントなら再認証としてトークンだけを差し替え、
/// 無ければアカウントを作る。
fn persist_oauth_account(
    conn: &rusqlite::Connection,
    secure_store: &SecureStore,
    account_id: &str,
    email: &str,
    token_data: &OAuthTokenData,
) -> Result<String, AppError> {
    let existing = match accounts::get_account(conn, account_id) {
        Ok(account) => Some(account),
        Err(AppError::AccountNotFound(_)) => None,
        // 「新規」とみなすと、再認証のはずが重複エラーになる
        Err(e) => return Err(e),
    };
    if let Some(existing) = existing {
        // 別の Google アカウントを選ばれたまま保存すると、このアカウントの行に
        // 他人の受信箱が同期され、この行の uid で他人のメールを操作してしまう
        if !existing.email.eq_ignore_ascii_case(email) {
            return Err(AppError::OAuth(format!(
                "再認証で選ばれた Google アカウント ({}) が、このアカウント ({}) と一致しません",
                email, existing.email
            )));
        }
        save_oauth_token(secure_store, account_id, token_data)?;
        return Ok(account_id.to_string());
    }

    // Check for duplicate email
    if let Some(existing) = accounts::account_exists_by_email(conn, email)? {
        return Err(AppError::DuplicateAccount(format!(
            "Account with email {} already exists (id: {})",
            email, existing.id
        )));
    }

    // Save tokens to SecureStore
    save_oauth_token(secure_store, account_id, token_data)?;

    // Save account to DB
    let req = CreateAccountRequest {
        name: email.to_string(),
        email: email.to_string(),
        imap_host: oauth::GOOGLE_IMAP_HOST.into(),
        imap_port: oauth::GOOGLE_IMAP_PORT,
        smtp_host: oauth::GOOGLE_SMTP_HOST.into(),
        smtp_port: oauth::GOOGLE_SMTP_PORT,
        auth_type: AuthType::Oauth2,
        provider: AccountProvider::Google,
        password: None,
    };
    match accounts::insert_account_with_id(conn, account_id, &req) {
        Ok(account) => Ok(account.id),
        Err(e) => {
            // Compensating action: remove token from SecureStore if DB insert fails.
            let _ = delete_account_secrets(secure_store, account_id);
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::load_oauth_token;

    fn token_data(access: &str, refresh: &str) -> OAuthTokenData {
        OAuthTokenData {
            access_token: access.into(),
            refresh_token: refresh.into(),
            expires_at: 1_000,
            email: "user@example.com".into(),
        }
    }

    fn setup_db_with_google_account(email: &str) -> rusqlite::Connection {
        crate::db::vec_ext::register();
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::migrations::run_migrations(&conn).unwrap();
        let req = CreateAccountRequest {
            name: email.into(),
            email: email.into(),
            imap_host: oauth::GOOGLE_IMAP_HOST.into(),
            imap_port: oauth::GOOGLE_IMAP_PORT,
            smtp_host: oauth::GOOGLE_SMTP_HOST.into(),
            smtp_port: oauth::GOOGLE_SMTP_PORT,
            auth_type: AuthType::Oauth2,
            provider: AccountProvider::Google,
            password: None,
        };
        accounts::insert_account_with_id(&conn, "acc-a", &req).unwrap();
        conn
    }

    #[test]
    fn test_reauth_with_a_different_google_account_is_rejected() {
        // A の再認証で B を選んだら、B のトークンを A の行に入れてはならない
        let conn = setup_db_with_google_account("a@example.com");
        let store = SecureStore::in_memory();
        let mut token = token_data("at-b", "rt-b");
        token.email = "b@example.com".into();

        let result = persist_oauth_account(&conn, &store, "acc-a", "b@example.com", &token);

        assert!(result.is_err());
        assert!(
            load_oauth_token(&store, "acc-a").is_err(),
            "トークンは保存されない"
        );
    }

    #[test]
    fn test_rejected_reauth_keeps_the_existing_token() {
        let conn = setup_db_with_google_account("a@example.com");
        let store = SecureStore::in_memory();
        save_oauth_token(&store, "acc-a", &token_data("at-a", "rt-a")).unwrap();
        let mut token = token_data("at-b", "rt-b");
        token.email = "b@example.com".into();

        let result = persist_oauth_account(&conn, &store, "acc-a", "b@example.com", &token);

        assert!(matches!(result, Err(AppError::OAuth(_))));
        assert_eq!(
            load_oauth_token(&store, "acc-a").unwrap().refresh_token,
            "rt-a"
        );
    }

    #[test]
    fn test_reauth_with_the_same_account_ignores_email_case() {
        let conn = setup_db_with_google_account("A@Example.com");
        let store = SecureStore::in_memory();
        let token = token_data("at-a", "rt-a");

        let id = persist_oauth_account(&conn, &store, "acc-a", "a@example.com", &token).unwrap();

        assert_eq!(id, "acc-a");
        assert_eq!(
            load_oauth_token(&store, "acc-a").unwrap().refresh_token,
            "rt-a"
        );
    }

    // --- complete_oauth ---

    const CALLBACK: &str = "http://127.0.0.1:1234/oauth/callback?code=c&state=s1";

    fn states(created_at: u64) -> (DbState, SecureStore, OAuthStateStore) {
        let oauth_store = OAuthStateStore::new();
        oauth_store
            .store(
                "s1".into(),
                PendingOAuth {
                    account_id: "acc-new".into(),
                    code_verifier: "v".into(),
                    redirect_uri: "http://127.0.0.1:1234/oauth/callback".into(),
                    created_at,
                },
            )
            .unwrap();
        (
            DbState(std::sync::Mutex::new(crate::test_helpers::setup_db())),
            SecureStore::in_memory(),
            oauth_store,
        )
    }

    async fn redeem_ok(
        _pending: PendingOAuth,
        _code: String,
    ) -> Result<(TokenResponse, String), AppError> {
        let response = serde_json::from_value(serde_json::json!({
            "access_token": "at",
            "refresh_token": "rt",
            "expires_in": 3600,
            "token_type": "Bearer",
        }))
        .unwrap();
        Ok((response, "new@gmail.com".into()))
    }

    #[tokio::test]
    async fn test_completed_oauth_creates_the_account_with_its_token() {
        let (db, store, oauth_store) = states(oauth::current_timestamp());

        let id = complete_oauth(&db, &store, &oauth_store, CALLBACK, redeem_ok)
            .await
            .unwrap();

        assert_eq!(id, "acc-new");
        let account = db
            .with_conn(|conn| accounts::get_account(conn, "acc-new"))
            .unwrap();
        assert_eq!(account.email, "new@gmail.com");
        assert_eq!(
            load_oauth_token(&store, "acc-new").unwrap().refresh_token,
            "rt"
        );
    }

    #[tokio::test]
    async fn test_login_without_the_mail_permission_is_rejected_and_saves_nothing() {
        // 同意画面でメールのチェックを外しても、Google はトークンを発行する
        for (scope, accepted) in [
            (
                Some("openid https://www.googleapis.com/auth/userinfo.email"),
                false,
            ),
            (Some("openid https://mail.google.com/"), true),
            (None, true),
        ] {
            let (db, store, oauth_store) = states(oauth::current_timestamp());
            let result =
                complete_oauth(&db, &store, &oauth_store, CALLBACK, |pending, code| async {
                    let (mut response, email) = redeem_ok(pending, code).await?;
                    response.scope = scope.map(Into::into);
                    Ok((response, email))
                })
                .await;

            assert_eq!(result.is_ok(), accepted, "{scope:?}: {result:?}");
            let saved = store.as_in_memory().unwrap().lock_for_test().len();
            assert_eq!(saved > 0, accepted, "{scope:?}");
            if let Err(e) = result {
                assert!(e.to_string().contains("メール"), "{e}");
            }
        }
    }

    #[tokio::test]
    async fn test_callback_cannot_be_replayed() {
        let (db, store, oauth_store) = states(oauth::current_timestamp());
        complete_oauth(&db, &store, &oauth_store, CALLBACK, redeem_ok)
            .await
            .unwrap();

        let replayed = complete_oauth(&db, &store, &oauth_store, CALLBACK, redeem_ok).await;
        assert!(matches!(replayed, Err(AppError::InvalidOAuthState)));
    }

    #[tokio::test]
    async fn test_expired_authorization_is_rejected_before_redeeming_the_code() {
        let (db, store, oauth_store) = states(0);
        let result = complete_oauth(&db, &store, &oauth_store, CALLBACK, |_, _| async {
            panic!("期限切れの認可コードは交換しない")
        })
        .await;
        assert!(matches!(result, Err(AppError::OAuthTimeout)));
    }

    #[tokio::test]
    async fn test_failed_redemption_leaves_nothing_behind() {
        let (db, store, oauth_store) = states(oauth::current_timestamp());
        let result = complete_oauth(&db, &store, &oauth_store, CALLBACK, |_, _| async {
            Err(AppError::OAuth("invalid_grant".into()))
        })
        .await;

        assert!(matches!(result, Err(AppError::OAuth(_))));
        assert!(load_oauth_token(&store, "acc-new").is_err());
        assert!(db
            .with_conn(|conn| accounts::get_account(conn, "acc-new"))
            .is_err());
    }
}
