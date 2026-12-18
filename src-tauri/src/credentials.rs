//! アカウントの秘密（OAuth トークン・パスワード）の保管形式。
//!
//! SecureStore のキーの付け方と耐久性の分け方（ADR 0003 / ADR 0006 決定 4）をここに閉じる。

use crate::error::AppError;
use crate::models::account::OAuthTokenData;
use crate::secure_store::SecureStore;

/// 再取得不能な部分（リフレッシュトークン・メールアドレス）。
/// `oauth_{id}` に置き、書き込み時に必ずコミットされる。
#[derive(serde::Serialize, serde::Deserialize)]
struct OAuthDurablePart {
    refresh_token: String,
    email: String,
}

/// 再取得可能な部分（アクセストークンと有効期限）。
/// `access_token_cache_{id}` に置き、コミットは遅延させてよい。
#[derive(serde::Serialize, serde::Deserialize)]
struct OAuthCachedPart {
    access_token: String,
    expires_at: i64,
}

fn access_token_cache_key(account_id: &str) -> String {
    format!(
        "{}{}",
        crate::secure_store::ACCESS_TOKEN_CACHE_PREFIX,
        account_id
    )
}

/// OAuth トークンを耐久性クラスごとに分けて保管する。
///
/// アクセストークンは 1 時間ごとに更新されるが、リフレッシュトークンから
/// いつでも再取得できる。同じキーにまとめていると更新のたびに
/// 「再取得不能な秘密の書き込み」となり、毎回スナップショット全体の
/// 再暗号化（scrypt）が走る。揮発する側を分離することで、
/// 定常運転でのコミットを無くす（ADR 0006 決定 4）。
pub fn save_oauth_token(
    secure_store: &SecureStore,
    account_id: &str,
    token_data: &OAuthTokenData,
) -> Result<(), AppError> {
    let durable = OAuthDurablePart {
        refresh_token: token_data.refresh_token.clone(),
        email: token_data.email.clone(),
    };
    let durable_value = serde_json::to_vec(&durable)
        .map_err(|e| AppError::Stronghold(format!("Failed to serialize token data: {}", e)))?;
    // 先に再取得不能な側を確定させる。順序を逆にすると、間で異常終了した場合に
    // アクセストークンだけが残り、リフレッシュトークンを失う
    secure_store.insert(&format!("oauth_{}", account_id), &durable_value)?;

    let cached = OAuthCachedPart {
        access_token: token_data.access_token.clone(),
        expires_at: token_data.expires_at,
    };
    let cached_value = serde_json::to_vec(&cached)
        .map_err(|e| AppError::Stronghold(format!("Failed to serialize token data: {}", e)))?;
    secure_store.insert(&access_token_cache_key(account_id), &cached_value)
}

/// 保管された OAuth トークンを組み立てて返す。
///
/// アクセストークン側は異常終了で失われうる。その場合は空の
/// アクセストークンと期限切れの `expires_at` を返し、呼び出し側の
/// `token_needs_refresh` によって次回同期で再取得させる（再認証は不要）。
pub fn load_oauth_token(
    secure_store: &SecureStore,
    account_id: &str,
) -> Result<OAuthTokenData, AppError> {
    let value = secure_store
        .get(&format!("oauth_{}", account_id))?
        .ok_or_else(|| {
            AppError::Stronghold(format!("No OAuth token found for account {}", account_id))
        })?;
    let durable: OAuthDurablePart = serde_json::from_slice(&value)
        .map_err(|e| AppError::Stronghold(format!("Failed to deserialize token data: {}", e)))?;

    // 遅延コミット分が失われていても、リフレッシュトークンがあれば回復できる。
    // 壊れていた場合も同様に「期限切れ」として扱い、再取得に倒す
    let cached = secure_store
        .get(&access_token_cache_key(account_id))?
        .and_then(|v| serde_json::from_slice::<OAuthCachedPart>(&v).ok());

    let (access_token, expires_at) = match cached {
        Some(c) => (c.access_token, c.expires_at),
        None => (String::new(), 0),
    };

    Ok(OAuthTokenData {
        access_token,
        refresh_token: durable.refresh_token,
        expires_at,
        email: durable.email,
    })
}

/// アカウントの秘密をすべて消す。分割保管している OAuth の両方のキーも含む。
/// 保存されているキーだけを消すのは、無いキーの削除でもスナップショットの
/// 再暗号化（数秒以上）が 1 回ずつ走るため。
pub(crate) fn delete_account_secrets(
    secure_store: &SecureStore,
    account_id: &str,
) -> Result<(), AppError> {
    // 遅延コミットのキャッシュを先に消し、後の削除のコミットに含める
    for key in [
        access_token_cache_key(account_id),
        format!("oauth_{}", account_id),
        format!("password_{}", account_id),
    ] {
        if secure_store.get(&key)?.is_some() {
            secure_store.delete(&key)?;
        }
    }
    Ok(())
}

pub fn save_password(
    secure_store: &SecureStore,
    account_id: &str,
    password: &str,
) -> Result<(), AppError> {
    let key = format!("password_{}", account_id);
    let value = serde_json::json!({ "password": password }).to_string();
    secure_store.insert(&key, value.as_bytes())
}

pub fn load_password(secure_store: &SecureStore, account_id: &str) -> Result<String, AppError> {
    let key = format!("password_{}", account_id);
    let value = secure_store.get(&key)?.ok_or_else(|| {
        AppError::Stronghold(format!("No password found for account {}", account_id))
    })?;

    #[derive(serde::Deserialize)]
    struct PasswordData {
        password: String,
    }
    let data: PasswordData = serde_json::from_slice(&value)
        .map_err(|e| AppError::Stronghold(format!("Failed to deserialize password: {}", e)))?;
    Ok(data.password)
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- OAuth トークンの保管分割（ADR 0006 決定 4） ---
    //
    // アクセストークンは 1 時間ごとに更新されるが、リフレッシュトークンから
    // いつでも再取得できる。両者を同じキーにまとめていると、更新のたびに
    // 再取得不能な秘密の書き込みとして扱われ、毎回 scrypt が走る。
    // 揮発する側を別キーへ分離し、遅延コミットの対象にする。

    fn token_data(access: &str, refresh: &str) -> OAuthTokenData {
        OAuthTokenData {
            access_token: access.into(),
            refresh_token: refresh.into(),
            expires_at: 1_000,
            email: "user@example.com".into(),
        }
    }

    #[test]
    fn test_save_and_load_oauth_token_roundtrip() {
        // 分割保管しても呼び出し側から見える値は変わらない
        let store = SecureStore::in_memory();
        save_oauth_token(&store, "acc1", &token_data("at", "rt")).unwrap();

        let loaded = load_oauth_token(&store, "acc1").unwrap();
        assert_eq!(loaded.access_token, "at");
        assert_eq!(loaded.refresh_token, "rt");
        assert_eq!(loaded.expires_at, 1_000);
        assert_eq!(loaded.email, "user@example.com");
    }

    #[test]
    fn test_access_token_is_stored_under_deferrable_key() {
        // アクセストークンは遅延コミット対象のキーに置かれる
        let store = SecureStore::in_memory();
        save_oauth_token(&store, "acc1", &token_data("at", "rt")).unwrap();

        let cache_key = format!("{}acc1", crate::secure_store::ACCESS_TOKEN_CACHE_PREFIX);
        assert_eq!(
            crate::secure_store::Durability::of_key(&cache_key),
            crate::secure_store::Durability::Deferrable
        );
        assert!(
            store.get(&cache_key).unwrap().is_some(),
            "アクセストークンは別キーに保管される"
        );
    }

    #[test]
    fn test_refresh_token_blob_does_not_contain_access_token() {
        // oauth_ 側（即コミット）には揮発する値を入れない。
        // ここに入れてしまうと更新のたびに scrypt が走り、分割の意味が無くなる
        let store = SecureStore::in_memory();
        save_oauth_token(&store, "acc1", &token_data("at-secret", "rt")).unwrap();

        let blob = store.get("oauth_acc1").unwrap().unwrap();
        let text = String::from_utf8(blob).unwrap();
        assert!(text.contains("rt"), "リフレッシュトークンは即コミット側");
        assert!(
            !text.contains("at-secret"),
            "アクセストークンは即コミット側に含めない"
        );
    }

    #[test]
    fn test_load_oauth_token_survives_lost_access_token_cache() {
        // 異常終了で遅延分（アクセストークン）が失われた状況の再現。
        // リフレッシュトークンが残っていれば再認証は不要で、
        // 期限切れ扱いにして次回同期で再取得させる
        let store = SecureStore::in_memory();
        save_oauth_token(&store, "acc1", &token_data("at", "rt")).unwrap();
        store
            .delete(&format!(
                "{}acc1",
                crate::secure_store::ACCESS_TOKEN_CACHE_PREFIX
            ))
            .unwrap();

        let loaded = load_oauth_token(&store, "acc1").unwrap();
        assert_eq!(loaded.refresh_token, "rt", "再認証は不要");
        assert!(
            crate::mail_sync::oauth::token_needs_refresh(&loaded),
            "アクセストークンが無い場合は要更新として扱い、次回同期で再取得する"
        );
    }

    #[test]
    fn test_load_oauth_token_reads_legacy_combined_blob() {
        // 分割前（〜2026-07）の既存ユーザーのスナップショット互換性。
        // 旧形式は access_token / expires_at も同じ JSON に入っている。
        // ここで読めないと既存ユーザーが再認証を強いられる
        let store = SecureStore::in_memory();
        let legacy = serde_json::to_vec(&token_data("old-at", "old-rt")).unwrap();
        store.insert("oauth_acc1", &legacy).unwrap();

        let loaded = load_oauth_token(&store, "acc1").unwrap();
        assert_eq!(
            loaded.refresh_token, "old-rt",
            "旧形式からリフレッシュトークンを読める（再認証不要）"
        );
        assert_eq!(loaded.email, "user@example.com");
        assert!(
            crate::mail_sync::oauth::token_needs_refresh(&loaded),
            "アクセストークンは新キーへ移るまで期限切れ扱いとし、次回同期で再取得する"
        );
    }

    #[test]
    fn test_load_oauth_token_errors_when_refresh_token_missing() {
        // リフレッシュトークンが無ければ回復不能（再認証が要る）
        let store = SecureStore::in_memory();
        assert!(load_oauth_token(&store, "acc1").is_err());
    }
}
