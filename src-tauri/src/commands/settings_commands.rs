//! LLM の設定の command。保存の本体は usecase::cases::llm_settings。

use serde_json::Value;
use tauri::{AppHandle, Manager, State};

use crate::classifier::factory::{
    build_classifier_from_params, load_llm_settings, ClassifierParams, CLAUDE_API_KEY,
    VERTEX_SA_JSON,
};
use crate::commands::blocking::run_blocking;
use crate::commands::bus;
use crate::error::AppError;
use crate::models::settings::LlmSettings;
use crate::secure_store::SecureStore;
use crate::state::{DbState, SecureStoreState};
use crate::usecase::cases::llm_settings::SetLlmSettingsInput;

/// 画面で入力された秘密を保存してから、残りの設定で `save` を呼ぶ。先に書くのは、
/// 失敗したときにキーの無いプロバイダへ切り替わった設定を残さないため。`save` が失敗したら
/// 秘密も元の値に戻す。空文字は「変更しない」。
fn save_secrets_then_settings(
    store: &SecureStore,
    claude_api_key: Option<String>,
    vertex_sa_json: Option<String>,
    settings: SetLlmSettingsInput,
    save: impl FnOnce(Value) -> Result<(), AppError>,
) -> Result<(), AppError> {
    let input = serde_json::to_value(settings)
        .map_err(|e| AppError::Validation(format!("failed to serialize settings: {e}")))?;
    let secrets: Vec<_> = [
        (CLAUDE_API_KEY, claude_api_key),
        (VERTEX_SA_JSON, vertex_sa_json),
    ]
    .into_iter()
    .filter_map(|(key, value)| Some((key, value.filter(|v| !v.trim().is_empty())?.into_bytes())))
    .collect();
    store.insert_then(&secrets, || save(input))
}

#[tauri::command]
pub async fn get_llm_settings(app: AppHandle) -> Result<LlmSettings, AppError> {
    run_blocking(app, |app| {
        let secure_store = app.state::<SecureStoreState>();
        load_llm_settings(&app.state::<DbState>(), secure_store.get()?)
    })
    .await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn set_llm_settings(
    app: AppHandle,
    provider: String,
    ollama_endpoint: String,
    ollama_model: String,
    claude_model: String,
    claude_api_key: Option<String>,
    vertex_project_id: String,
    vertex_location: String,
    vertex_model: String,
    vertex_sa_json: Option<String>,
    gemini_model: String,
    embedding_model: String,
) -> Result<(), AppError> {
    let settings = SetLlmSettingsInput {
        provider,
        ollama_endpoint,
        ollama_model,
        claude_model,
        vertex_project_id,
        vertex_location,
        vertex_model,
        gemini_model,
        embedding_model,
    };
    run_blocking(app, move |app| {
        save_secrets_then_settings(
            app.state::<SecureStoreState>().get()?,
            claude_api_key,
            vertex_sa_json,
            settings,
            |input| tauri::async_runtime::block_on(bus::dispatch(app, "set_llm_settings", input)),
        )
    })
    .await
}

/// 画面上の（まだ保存していない）設定で接続を検証する。
/// 保存済み設定ではなく、引数で渡された現在の入力値でファクトリを構築する。
/// `claude_api_key` が空/None のときは SecureStore の保存済みキーにフォールバックする
/// （登録済みキーの再テストを可能にするため）。
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn test_llm_connection(
    secure_store: State<'_, SecureStoreState>,
    provider: String,
    ollama_endpoint: String,
    ollama_model: String,
    claude_model: String,
    claude_api_key: Option<String>,
    vertex_project_id: String,
    vertex_location: String,
    vertex_model: String,
    vertex_sa_json: Option<String>,
    gemini_model: String,
) -> Result<(), AppError> {
    let classifier = build_classifier_from_params(
        &ClassifierParams {
            provider: &provider,
            ollama_endpoint: &ollama_endpoint,
            ollama_model: &ollama_model,
            // 接続テストは /api/tags だけを呼び、文脈長は使わない
            ollama_num_ctx: None,
            claude_model: &claude_model,
            claude_api_key: claude_api_key.as_deref(),
            vertex_project_id: &vertex_project_id,
            vertex_location: &vertex_location,
            vertex_model: &vertex_model,
            vertex_sa_json: vertex_sa_json.as_deref(),
            gemini_model: &gemini_model,
        },
        secure_store.get()?,
    )?;
    classifier.health_check().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::{dispatch_as, setup_db};
    use crate::usecase::{AuditEntry, Driver, Risk};

    fn setup() -> (DbState, SecureStore) {
        (
            DbState(std::sync::Mutex::new(setup_db())),
            SecureStore::in_memory(),
        )
    }

    /// 全項目が既定値と違う設定。
    fn claude_settings() -> SetLlmSettingsInput {
        SetLlmSettingsInput {
            provider: "claude".into(),
            ollama_endpoint: "http://x:11434".into(),
            ollama_model: "ollama-x".into(),
            claude_model: "claude-x".into(),
            vertex_project_id: "proj-x".into(),
            vertex_location: "region-x".into(),
            vertex_model: "vertex-x".into(),
            gemini_model: "gemini-x".into(),
            embedding_model: "embed-x".into(),
        }
    }

    /// command と同じ手順で保存する。バスを `driver` として呼ぶところだけが違う。
    fn save(
        driver: Driver,
        (db, store): &(DbState, SecureStore),
        claude_api_key: Option<&str>,
        vertex_sa_json: Option<&str>,
    ) -> (Result<(), AppError>, Vec<AuditEntry>) {
        let mut audit = Vec::new();
        let out = save_secrets_then_settings(
            store,
            claude_api_key.map(Into::into),
            vertex_sa_json.map(Into::into),
            claude_settings(),
            |input| {
                let (out, entries) = dispatch_as(driver, db, store, "set_llm_settings", input);
                audit = entries;
                out.map(|_| ())
            },
        );
        (out, audit)
    }

    fn secret(store: &SecureStore, key: &str) -> Option<String> {
        let value = store.get(key).unwrap()?;
        Some(String::from_utf8(value).unwrap())
    }

    #[test]
    fn test_defaults_when_unset() {
        let (db, store) = setup();
        let s = load_llm_settings(&db, &store).unwrap();
        assert_eq!(s.provider, "ollama");
        assert_eq!(s.claude_model, "claude-haiku-4-5");
        assert!(!s.claude_api_key_set);
        assert_eq!(s.embedding_model, "bge-m3");
    }

    #[test]
    fn test_defaults_include_vertex() {
        let (db, store) = setup();
        let s = load_llm_settings(&db, &store).unwrap();
        assert_eq!(s.vertex_location, "global");
        assert_eq!(s.vertex_model, "claude-haiku-5-5");
        assert_eq!(s.vertex_project_id, "");
        assert!(!s.vertex_sa_json_set);
        assert_eq!(s.gemini_model, "gemini-3.5-flash");
    }

    #[test]
    fn test_store_then_load_roundtrip() {
        let states = setup();
        let (out, audit) = save(
            Driver::Ui,
            &states,
            Some("SECRET-key"),
            Some("{\"k\":\"SECRET\"}"),
        );
        out.unwrap();

        let (db, store) = &states;
        assert_eq!(secret(store, CLAUDE_API_KEY).unwrap(), "SECRET-key");
        assert_eq!(secret(store, VERTEX_SA_JSON).unwrap(), r#"{"k":"SECRET"}"#);
        // 読み書きのキー名が食い違うと既定値が返るので、全項目を既定値と違う値で比べる
        assert_eq!(
            load_llm_settings(db, store).unwrap(),
            LlmSettings {
                provider: "claude".into(),
                ollama_endpoint: "http://x:11434".into(),
                ollama_model: "ollama-x".into(),
                claude_model: "claude-x".into(),
                claude_api_key_set: true,
                vertex_project_id: "proj-x".into(),
                vertex_location: "region-x".into(),
                vertex_model: "vertex-x".into(),
                vertex_sa_json_set: true,
                gemini_model: "gemini-x".into(),
                embedding_model: "embed-x".into(),
            }
        );

        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0].risk, Risk::Sensitive);
        let summary = &audit[0].input_summary;
        assert!(summary.contains("http://x:11434"), "{summary}");
        assert!(!summary.contains("SECRET"), "{summary}");
    }

    #[test]
    fn test_empty_secrets_preserve_the_existing_ones() {
        for empty in [None, Some(""), Some("  ")] {
            let states = setup();
            states.1.insert(CLAUDE_API_KEY, b"old-key").unwrap();
            states.1.insert(VERTEX_SA_JSON, b"old-sa").unwrap();

            save(Driver::Ui, &states, empty, empty).0.unwrap();

            assert_eq!(secret(&states.1, CLAUDE_API_KEY).unwrap(), "old-key");
            assert_eq!(secret(&states.1, VERTEX_SA_JSON).unwrap(), "old-sa");
        }
    }

    /// 保存に失敗しても、登録済みの API キーと設定は元のまま、未登録の SA JSON は
    /// 未登録のままであることを確かめる。
    fn assert_nothing_changes(driver: Driver, break_it: impl FnOnce(&DbState, &SecureStore)) {
        let states = setup();
        let (db, store) = &states;
        store.insert(CLAUDE_API_KEY, b"old-key").unwrap();
        let before = load_llm_settings(db, store).unwrap();
        break_it(db, store);

        let (out, _) = save(driver, &states, Some("new-key"), Some("new-sa"));

        assert!(out.is_err());
        assert_eq!(secret(store, CLAUDE_API_KEY).unwrap(), "old-key");
        assert_eq!(secret(store, VERTEX_SA_JSON), None);
        assert_eq!(load_llm_settings(db, store).unwrap(), before);
    }

    #[test]
    fn test_nothing_changes_when_the_settings_cannot_be_written() {
        // 途中の項目で失敗させ、先に書いたプロバイダも元に戻ることを見る
        assert_nothing_changes(Driver::Ui, |db, _| {
            db.with_conn(|conn| {
                Ok(conn.execute_batch(
                    "CREATE TRIGGER fail_model BEFORE INSERT ON settings
                     WHEN NEW.key = 'claude_model'
                     BEGIN SELECT RAISE(ABORT, 'boom'); END;",
                )?)
            })
            .unwrap();
        });
    }

    #[test]
    fn test_nothing_changes_when_the_bus_refuses() {
        assert_nothing_changes(Driver::Mcp, |_, _| {});
    }

    #[test]
    fn test_nothing_changes_when_the_second_secret_cannot_be_saved() {
        assert_nothing_changes(Driver::Ui, |_, store| {
            store
                .as_in_memory()
                .unwrap()
                .fail_next_insert_of(VERTEX_SA_JSON);
        });
    }
}
