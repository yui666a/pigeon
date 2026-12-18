use rusqlite::Connection;

use crate::classifier::claude::ClaudeClassifier;
use crate::classifier::claude_vertex::ClaudeVertexClassifier;
use crate::classifier::gemini_vertex::GeminiVertexClassifier;
use crate::classifier::ollama::OllamaClassifier;
use crate::classifier::LlmClassifier;
use crate::db::settings;
use crate::error::AppError;
use crate::models::settings::LlmSettings;
use crate::secure_store::SecureStore;
use crate::state::DbState;

pub(crate) const CLAUDE_API_KEY: &str = "claude_api_key";
pub(crate) const VERTEX_SA_JSON: &str = "vertex_sa_json";

/// Classifier を構築するための画面/設定由来のパラメータ束。
///
/// 引数の増加でシグネチャが破綻するのを避けるため構造体化している。
/// 秘密情報（`claude_api_key` / `vertex_sa_json`）が Some かつ非空ならそれを使い、
/// そうでなければ `SecureStore` の保存済み値にフォールバックする。
#[derive(Debug, Default)]
pub struct ClassifierParams<'a> {
    pub provider: &'a str,
    pub ollama_endpoint: &'a str,
    pub ollama_model: &'a str,
    /// None なら `ollama::DEFAULT_NUM_CTX`。
    pub ollama_num_ctx: Option<u32>,
    pub claude_model: &'a str,
    pub claude_api_key: Option<&'a str>,
    pub vertex_project_id: &'a str,
    pub vertex_location: &'a str,
    pub vertex_model: &'a str,
    pub vertex_sa_json: Option<&'a str>,
    /// Gemini on Vertex 用モデル。project_id/location/SA JSON は Claude Vertex と共通。
    pub gemini_model: &'a str,
}

/// 保存済み設定からプロバイダを判定し、対応する Classifier を構築する。
/// フォールバックはしない（設定と実挙動を一致させるため）。
///
/// `Connection` ではなく `DbState` を受けるのは、呼び出し側が DB ロックを保持したまま
/// SecureStore を読むのを型で防ぐため（ADR 0006 決定 3）。ほかの秘密の書き込み中は
/// SecureStore の読み出しが Stronghold の再暗号化（数十秒）を待つ。
pub fn build_classifier(
    db: &DbState,
    secure_store: &SecureStore,
) -> Result<Box<dyn LlmClassifier>, AppError> {
    let (saved, ollama_num_ctx) = db.with_conn(|conn| {
        let num_ctx = settings::get_u32_or(
            conn,
            "ollama_num_ctx",
            crate::classifier::ollama::DEFAULT_NUM_CTX,
        )?;
        Ok((read_saved_settings(conn)?, num_ctx))
    })?;
    // 保存済み設定からの構築では、秘密情報は常に SecureStore を参照する（None を渡す）。
    build_classifier_from_params(
        &ClassifierParams {
            provider: &saved.provider,
            ollama_endpoint: &saved.ollama_endpoint,
            ollama_model: &saved.ollama_model,
            ollama_num_ctx: Some(ollama_num_ctx),
            claude_model: &saved.claude_model,
            claude_api_key: None,
            vertex_project_id: &saved.vertex_project_id,
            vertex_location: &saved.vertex_location,
            vertex_model: &saved.vertex_model,
            vertex_sa_json: None,
            gemini_model: &saved.gemini_model,
        },
        secure_store,
    )
}

/// SecureStore に非空の値が保存されているかを返す。
fn secret_is_set(store: &SecureStore, key: &str) -> Result<bool, AppError> {
    Ok(store
        .get(key)?
        .and_then(|b| String::from_utf8(b).ok())
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false))
}

/// 保存済みの LLM 設定を既定値込みで読む。設定画面の表示と分類器の構築が
/// 同じ値を使うよう、既定値はここだけに書く。キー名は use case `set_llm_settings` の書き込みと
/// 対になり、往復のテストが全項目の一致を確かめる。
///
/// DB ロックの中で呼ぶので SecureStore は読まず、`*_set` は false のまま返す
/// （ADR 0006 決定 3）。登録の有無も要るなら `load_llm_settings` を使う。
fn read_saved_settings(conn: &Connection) -> Result<LlmSettings, AppError> {
    Ok(LlmSettings {
        provider: settings::get_or_default(conn, "llm_provider", "ollama")?,
        ollama_endpoint: settings::get_or_default(
            conn,
            "ollama_endpoint",
            "http://localhost:11434",
        )?,
        ollama_model: settings::get_or_default(conn, "ollama_model", "llama3.1:8b")?,
        claude_model: settings::get_or_default(conn, "claude_model", "claude-haiku-4-5")?,
        claude_api_key_set: false,
        vertex_project_id: settings::get_or_default(conn, "vertex_project_id", "")?,
        vertex_location: settings::get_or_default(conn, "vertex_location", "global")?,
        vertex_model: settings::get_or_default(conn, "vertex_model", "claude-haiku-5-5")?,
        vertex_sa_json_set: false,
        gemini_model: settings::get_or_default(conn, "gemini_model", "gemini-3.5-flash")?,
        embedding_model: settings::get_or_default(conn, "embedding_model", "bge-m3")?,
    })
}

/// 設定画面に出す LLM 設定。秘密情報は本体ではなく登録の有無だけを返す。
pub(crate) fn load_llm_settings(
    db: &DbState,
    store: &SecureStore,
) -> Result<LlmSettings, AppError> {
    // SecureStore の読み出しは DB ロックの外で済ませる（ADR 0006 決定 3）
    let claude_api_key_set = secret_is_set(store, CLAUDE_API_KEY)?;
    let vertex_sa_json_set = secret_is_set(store, VERTEX_SA_JSON)?;
    Ok(LlmSettings {
        claude_api_key_set,
        vertex_sa_json_set,
        ..db.with_conn(read_saved_settings)?
    })
}

/// 明示的に渡されたパラメータから Classifier を構築する（保存済み設定に依存しない）。
/// 接続テストのように「まだ保存していない画面上の設定」を検証する用途で使う。
///
/// 秘密情報（Claude APIキー / Vertex SA JSON）は次の優先順で解決する:
/// 1. パラメータが Some かつ非空ならそれを使う（新規入力の検証）
/// 2. なければ SecureStore の保存済み値を使う（登録済みの再テスト）
/// 3. どちらも無ければ `MissingApiKey`
///
/// フォールバック（別プロバイダへの切替）はしない。
pub fn build_classifier_from_params(
    params: &ClassifierParams,
    secure_store: &SecureStore,
) -> Result<Box<dyn LlmClassifier>, AppError> {
    match params.provider {
        "ollama" => Ok(Box::new(
            OllamaClassifier::new(params.ollama_endpoint, params.ollama_model)?.with_num_ctx(
                params
                    .ollama_num_ctx
                    .unwrap_or(crate::classifier::ollama::DEFAULT_NUM_CTX),
            ),
        )),
        "claude" => {
            let key = resolve_secret(params.claude_api_key, secure_store, CLAUDE_API_KEY)
                .ok_or_else(|| AppError::MissingApiKey("claude".to_string()))?;
            Ok(Box::new(ClaudeClassifier::new(key, params.claude_model)?))
        }
        "claude_vertex" => {
            let sa_json = resolve_secret(params.vertex_sa_json, secure_store, VERTEX_SA_JSON)
                .ok_or_else(|| AppError::MissingApiKey("claude_vertex".to_string()))?;
            if params.vertex_project_id.trim().is_empty() {
                return Err(AppError::MissingApiKey(
                    "claude_vertex (project id 未設定)".to_string(),
                ));
            }
            Ok(Box::new(ClaudeVertexClassifier::new(
                &sa_json,
                params.vertex_project_id,
                params.vertex_location,
                params.vertex_model,
            )?))
        }
        "gemini_vertex" => {
            let sa_json = resolve_secret(params.vertex_sa_json, secure_store, VERTEX_SA_JSON)
                .ok_or_else(|| AppError::MissingApiKey("gemini_vertex".to_string()))?;
            if params.vertex_project_id.trim().is_empty() {
                return Err(AppError::MissingApiKey(
                    "gemini_vertex (project id 未設定)".to_string(),
                ));
            }
            Ok(Box::new(GeminiVertexClassifier::new(
                &sa_json,
                params.vertex_project_id,
                params.vertex_location,
                params.gemini_model,
            )?))
        }
        other => Err(AppError::UnsupportedProvider(other.to_string())),
    }
}

/// 秘密情報を「明示引数（非空）→ SecureStore の保存済み値」の順で解決する。
fn resolve_secret(
    explicit: Option<&str>,
    secure_store: &SecureStore,
    store_key: &str,
) -> Option<String> {
    explicit
        .map(|s| s.to_string())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            secure_store
                .get(store_key)
                .ok()
                .flatten()
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .filter(|s| !s.trim().is_empty())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::migrations::run_migrations;

    fn setup() -> (DbState, SecureStore) {
        crate::db::vec_ext::register();
        let conn = Connection::open_in_memory().unwrap();
        run_migrations(&conn).unwrap();
        // InMemory SecureStore は実 Stronghold のスナップショット I/O（1 回 55 秒）を
        // 回避する。秘密の保存/取得のみを検証するテストでは実 Stronghold は不要。
        let store = SecureStore::in_memory();
        (DbState(std::sync::Mutex::new(conn)), store)
    }

    fn set(db: &DbState, key: &str, value: &str) {
        db.with_conn(|conn| settings::set(conn, key, value))
            .unwrap();
    }

    #[test]
    fn test_db_lock_is_free_while_waiting_for_the_secure_store() {
        let (db, store) = setup();
        set(&db, "llm_provider", "claude");
        store.insert(CLAUDE_API_KEY, b"sk-ant-xxx").unwrap();

        // 別の秘密の書き込み中を再現する（本番では再暗号化のあいだ数十秒ロックされる）
        let busy_store = store.as_in_memory().unwrap().lock_for_test();
        std::thread::scope(|scope| {
            let building = scope.spawn(|| build_classifier(&db, &store).map(|_| ()));
            std::thread::sleep(std::time::Duration::from_millis(50));
            let waiting = !building.is_finished();
            let db_is_free = db.0.try_lock().is_ok();
            // 先に放さないと、assert の失敗時に scope が待機中のスレッドの終了を待ち続ける
            drop(busy_store);
            building.join().unwrap().unwrap();
            assert!(waiting, "秘密の読み出しで待っている");
            assert!(db_is_free, "待っているあいだ DB ロックを保持しない");
        });
    }

    #[test]
    fn test_default_provider_is_ollama() {
        let (db, store) = setup();
        // llm_provider 未設定 → ollama として構築でき、エラーにならない
        assert!(build_classifier(&db, &store).is_ok());
    }

    #[test]
    fn test_saved_remote_ollama_endpoint_builds_cloud_classifier() {
        let (db, store) = setup();
        set(&db, "ollama_endpoint", "http://192.168.1.10:11434");
        assert!(build_classifier(&db, &store).unwrap().is_cloud());
    }

    #[test]
    fn test_claude_without_key_errs_missing_api_key() {
        let (db, store) = setup();
        set(&db, "llm_provider", "claude");
        let err = match build_classifier(&db, &store) {
            Err(e) => e,
            Ok(_) => panic!("expected MissingApiKey error"),
        };
        assert!(matches!(err, AppError::MissingApiKey(_)));
    }

    #[test]
    fn test_claude_with_key_builds() {
        let (db, store) = setup();
        set(&db, "llm_provider", "claude");
        store.insert("claude_api_key", b"sk-ant-xxx").unwrap();
        let classifier = build_classifier(&db, &store).unwrap();
        // ローカル判定を持たない生成器は既定でクラウド（ADR 0002 フェイルクローズ）
        assert!(classifier.is_cloud());
    }

    #[test]
    fn test_claude_with_empty_key_errs() {
        let (db, store) = setup();
        set(&db, "llm_provider", "claude");
        store.insert("claude_api_key", b"   ").unwrap();
        let err = match build_classifier(&db, &store) {
            Err(e) => e,
            Ok(_) => panic!("expected MissingApiKey error"),
        };
        assert!(matches!(err, AppError::MissingApiKey(_)));
    }

    #[test]
    fn test_openai_errs_unsupported() {
        let (db, store) = setup();
        set(&db, "llm_provider", "openai");
        let err = match build_classifier(&db, &store) {
            Err(e) => e,
            Ok(_) => panic!("expected UnsupportedProvider error"),
        };
        assert!(matches!(err, AppError::UnsupportedProvider(_)));
    }

    #[test]
    fn test_unset_vertex_model_builds_with_the_default_shown_in_settings() {
        let (db, store) = setup();
        set(&db, "llm_provider", "claude_vertex");
        set(&db, "vertex_project_id", "proj");
        store
            .insert(VERTEX_SA_JSON, test_sa_json().as_bytes())
            .unwrap();

        let shown = load_llm_settings(&db, &store).unwrap().vertex_model;

        assert_eq!(
            build_classifier(&db, &store).unwrap().model_id(),
            format!("vertex:{shown}")
        );
    }

    // --- build_classifier_from_params: 明示パラメータからの構築（接続テスト用） ---

    /// テスト用の使い捨て SA JSON（実在しないダミー鍵。オンライン検証はされない）。
    fn test_sa_json() -> &'static str {
        crate::test_helpers::test_sa_json()
    }

    /// provider と秘密情報だけ差し替えたパラメータを組む小さなヘルパ。
    fn params<'a>(
        provider: &'a str,
        claude_api_key: Option<&'a str>,
        vertex_project_id: &'a str,
        vertex_sa_json: Option<&'a str>,
    ) -> ClassifierParams<'a> {
        ClassifierParams {
            provider,
            ollama_endpoint: "http://localhost:11434",
            ollama_model: "llama3.1:8b",
            ollama_num_ctx: None,
            claude_model: "claude-haiku-4-5",
            claude_api_key,
            vertex_project_id,
            vertex_location: "global",
            vertex_model: "claude-haiku-4-5@20251001",
            vertex_sa_json,
            gemini_model: "gemini-3.5-flash",
        }
    }

    #[test]
    fn test_from_params_ollama_ignores_stored_settings() {
        let (_c, store) = setup();
        // DB に何も保存していなくても、明示パラメータだけで ollama を構築できる
        let result = build_classifier_from_params(&params("ollama", None, "", None), &store);
        assert!(result.is_ok());
    }

    #[test]
    fn test_from_params_claude_uses_explicit_key() {
        let (_c, store) = setup();
        // 保存済みキーが無くても、明示的に渡したキーで構築できる（未保存テストのケース）
        let result = build_classifier_from_params(
            &params("claude", Some("sk-ant-explicit"), "", None),
            &store,
        );
        assert!(result.is_ok());
    }

    #[test]
    fn test_from_params_claude_falls_back_to_stored_key() {
        let (_c, store) = setup();
        store.insert("claude_api_key", b"sk-ant-stored").unwrap();
        // 明示キーが None なら保存済みキーを使う（登録済みキーの再テスト）
        let result = build_classifier_from_params(&params("claude", None, "", None), &store);
        assert!(result.is_ok());
    }

    #[test]
    fn test_from_params_claude_empty_explicit_key_falls_back() {
        let (_c, store) = setup();
        store.insert("claude_api_key", b"sk-ant-stored").unwrap();
        // 空文字の明示キーは「未入力」扱いで保存済みキーにフォールバック
        let result = build_classifier_from_params(&params("claude", Some("   "), "", None), &store);
        assert!(result.is_ok());
    }

    #[test]
    fn test_from_params_claude_no_key_anywhere_errs() {
        let (_c, store) = setup();
        // 明示キーも保存済みキーも無ければ MissingApiKey
        let err = match build_classifier_from_params(&params("claude", None, "", None), &store) {
            Err(e) => e,
            Ok(_) => panic!("expected MissingApiKey error"),
        };
        assert!(matches!(err, AppError::MissingApiKey(_)));
    }

    #[test]
    fn test_from_params_openai_errs_unsupported() {
        let (_c, store) = setup();
        let err = match build_classifier_from_params(&params("openai", None, "", None), &store) {
            Err(e) => e,
            Ok(_) => panic!("expected UnsupportedProvider error"),
        };
        assert!(matches!(err, AppError::UnsupportedProvider(_)));
    }

    // --- claude_vertex ---

    #[test]
    fn test_from_params_vertex_with_explicit_sa_builds() {
        let (_c, store) = setup();
        // 明示 SA JSON + project_id があれば構築できる
        let result = build_classifier_from_params(
            &params("claude_vertex", None, "test-project", Some(test_sa_json())),
            &store,
        );
        assert!(
            result.is_ok(),
            "expected Ok, got err: {}",
            result.err().map(|e| e.to_string()).unwrap_or_default()
        );
    }

    #[test]
    fn test_from_params_vertex_falls_back_to_stored_sa() {
        let (_c, store) = setup();
        store
            .insert("vertex_sa_json", test_sa_json().as_bytes())
            .unwrap();
        // 明示 SA が None なら保存済み SA を使う
        let result = build_classifier_from_params(
            &params("claude_vertex", None, "test-project", None),
            &store,
        );
        assert!(
            result.is_ok(),
            "expected Ok, got err: {}",
            result.err().map(|e| e.to_string()).unwrap_or_default()
        );
    }

    #[test]
    fn test_from_params_vertex_no_sa_errs() {
        let (_c, store) = setup();
        // SA が明示にも保存済みにも無ければ MissingApiKey
        let err = match build_classifier_from_params(
            &params("claude_vertex", None, "test-project", None),
            &store,
        ) {
            Err(e) => e,
            Ok(_) => panic!("expected MissingApiKey error"),
        };
        assert!(matches!(err, AppError::MissingApiKey(_)));
    }

    #[test]
    fn test_from_params_vertex_missing_project_id_errs() {
        let (_c, store) = setup();
        // SA はあっても project_id が空なら MissingApiKey
        let err = match build_classifier_from_params(
            &params("claude_vertex", None, "", Some(test_sa_json())),
            &store,
        ) {
            Err(e) => e,
            Ok(_) => panic!("expected MissingApiKey error"),
        };
        assert!(matches!(err, AppError::MissingApiKey(_)));
    }

    #[test]
    fn test_build_classifier_vertex_from_stored_settings() {
        let (db, store) = setup();
        set(&db, "llm_provider", "claude_vertex");
        set(&db, "vertex_project_id", "test-project");
        store
            .insert("vertex_sa_json", test_sa_json().as_bytes())
            .unwrap();
        assert!(build_classifier(&db, &store).unwrap().is_cloud());
    }

    // --- gemini_vertex（SA/project/location は claude_vertex と共通、モデルのみ別）---

    #[test]
    fn test_from_params_gemini_with_explicit_sa_builds() {
        let (_c, store) = setup();
        let result = build_classifier_from_params(
            &params("gemini_vertex", None, "test-project", Some(test_sa_json())),
            &store,
        );
        assert!(
            result.is_ok(),
            "expected Ok, got err: {}",
            result.err().map(|e| e.to_string()).unwrap_or_default()
        );
    }

    #[test]
    fn test_from_params_gemini_no_sa_errs() {
        let (_c, store) = setup();
        let err = match build_classifier_from_params(
            &params("gemini_vertex", None, "test-project", None),
            &store,
        ) {
            Err(e) => e,
            Ok(_) => panic!("expected MissingApiKey error"),
        };
        assert!(matches!(err, AppError::MissingApiKey(_)));
    }

    #[test]
    fn test_from_params_gemini_missing_project_id_errs() {
        let (_c, store) = setup();
        let err = match build_classifier_from_params(
            &params("gemini_vertex", None, "", Some(test_sa_json())),
            &store,
        ) {
            Err(e) => e,
            Ok(_) => panic!("expected MissingApiKey error"),
        };
        assert!(matches!(err, AppError::MissingApiKey(_)));
    }

    #[test]
    fn test_build_classifier_gemini_from_stored_settings() {
        let (db, store) = setup();
        set(&db, "llm_provider", "gemini_vertex");
        set(&db, "vertex_project_id", "test-project");
        store
            .insert("vertex_sa_json", test_sa_json().as_bytes())
            .unwrap();
        assert!(build_classifier(&db, &store).unwrap().is_cloud());
    }
}
