pub mod anthropic_common;
pub mod batch;
pub mod candidates;
pub mod claude;
pub mod claude_vertex;
pub mod factory;
pub mod gemini_vertex;
pub mod ollama;
pub mod overview;
pub mod overview_prompt;
pub mod parse;
pub mod project_summaries;
pub mod prompt;
pub mod service;
pub mod thread_follow;
pub mod vertex_common;

use crate::error::AppError;
use crate::models::classifier::{
    ClassifyAction, ClassifyResult, CorrectionEntry, MailSummary, ProjectSummary,
};
use async_trait::async_trait;
use std::time::Duration;

/// 生成 API のタイムアウト。全スレッドのメモを一度に渡す呼び出しは長い応答になり、
/// Ollama ではモデルのコールドロードも加わるため、30 秒では足りない。
pub(crate) const CHAT_TIMEOUT: Duration = Duration::from_secs(120);

/// クラウドの接続確認のタイムアウト。CHAT_TIMEOUT に揃えると、応答しない
/// プロバイダを利用者に知らせるまで 2 分かかるため、別に短くする。
pub(crate) const HEALTH_CHECK_TIMEOUT: Duration = Duration::from_secs(30);

/// クラウドのプロバイダに共通の HTTP クライアントを生成する。
pub(crate) fn build_http_client() -> Result<reqwest::Client, AppError> {
    reqwest::Client::builder()
        .timeout(CHAT_TIMEOUT)
        .build()
        .map_err(|e| AppError::HttpRequest(e.to_string()))
}

/// 生成 API の失敗ステータスを AppError にする。429（レート制限）・5xx・529
/// （Anthropic の過負荷）は時間をおけば通りうるので一時的な失敗として区別する。
pub(crate) fn status_error(provider: &str, status: reqwest::StatusCode) -> AppError {
    let message = format!("{provider} returned status {status}");
    if status.as_u16() == 429 || status.as_u16() == 529 || status.is_server_error() {
        AppError::LlmTransient(message)
    } else {
        AppError::Classifier(message)
    }
}

/// 生成 API への送信の失敗を AppError にする。
pub(crate) fn send_error(e: reqwest::Error) -> AppError {
    if e.is_timeout() {
        AppError::LlmTimeout(e.to_string())
    } else {
        AppError::HttpRequest(e.to_string())
    }
}

/// パース失敗時のフォールバック結果を組み立てる。
/// 生応答のプレビューは char 境界で切り詰める（バイト境界だとマルチバイト応答でパニックする）。
fn fallback_unclassified(content: &str) -> ClassifyResult {
    let preview: String = content.chars().take(100).collect();
    ClassifyResult {
        action: ClassifyAction::Unclassified,
        confidence: 0.0,
        reason: format!("LLMの応答を解析できませんでした。生の応答: {preview}"),
    }
}

/// 汎用テキスト生成（ダイジェスト生成等）。全プロバイダが実装する。
#[async_trait]
pub trait TextGenerator: Send + Sync {
    async fn generate_text(
        &self,
        system_prompt: &str,
        user_prompt: &str,
    ) -> Result<String, AppError>;

    /// 全体を見比べるような、推論の要る生成。考える量を変えられるプロバイダだけが上書きする。
    async fn generate_text_deliberately(
        &self,
        system_prompt: &str,
        user_prompt: &str,
    ) -> Result<String, AppError> {
        self.generate_text(system_prompt, user_prompt).await
    }

    /// 送信先がこのマシンの外か。ADR 0002 の送信境界はこの値だけで判定する。
    /// 設定値（`llm_provider`）ではなく実際に送るインスタンスから導出するので、
    /// 処理中に設定が切り替わっても境界がずれない。既定はクラウド（フェイルクローズ）。
    fn is_cloud(&self) -> bool {
        true
    }
}

#[async_trait]
pub trait LlmClassifier: TextGenerator + Send + Sync {
    /// 判断の記録に残す "provider:model" 形式の識別子。モデルを変えると
    /// 確信度の性質も変わるため、キャリブレーション分析の軸として使う。
    /// 秘密情報（APIキー等）は含めない。
    fn model_id(&self) -> String;

    /// メールを分類する。プロンプト組み立て → LLM 呼び出し → パースの流れは
    /// 全プロバイダ共通なので、デフォルト実装として提供する。
    /// 応答をパースできない場合は Unclassified にフォールバックする。
    async fn classify(
        &self,
        mail: &MailSummary,
        projects: &[ProjectSummary],
        corrections: &[CorrectionEntry],
    ) -> Result<ClassifyResult, AppError> {
        let user_prompt = prompt::build_user_prompt(mail, projects, corrections);
        let content = self
            .generate_text(prompt::SYSTEM_PROMPT, &user_prompt)
            .await?;
        Ok(parse::parse_classify_result(&content)
            .unwrap_or_else(|_| fallback_unclassified(&content)))
    }

    /// 1 回の入力（システムプロンプトを含む）に使ってよい文字数。None は上限なし。
    fn input_char_budget(&self) -> Option<usize> {
        None
    }

    async fn health_check(&self) -> Result<(), AppError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// 固定応答を返すモック。呼び出し時のプロンプトも記録する。
    struct MockLlm {
        /// None ならエラーを返す。
        response: Option<String>,
        captured: Mutex<Option<(String, String)>>,
    }

    impl MockLlm {
        fn with_response(response: &str) -> Self {
            Self {
                response: Some(response.to_string()),
                captured: Mutex::new(None),
            }
        }

        fn failing() -> Self {
            Self {
                response: None,
                captured: Mutex::new(None),
            }
        }
    }

    #[async_trait]
    impl TextGenerator for MockLlm {
        async fn generate_text(
            &self,
            system_prompt: &str,
            user_prompt: &str,
        ) -> Result<String, AppError> {
            *self.captured.lock().unwrap() =
                Some((system_prompt.to_string(), user_prompt.to_string()));
            self.response
                .clone()
                .ok_or_else(|| AppError::Classifier("mock failure".to_string()))
        }
    }

    #[async_trait]
    impl LlmClassifier for MockLlm {
        fn model_id(&self) -> String {
            "stub:test".into()
        }

        async fn health_check(&self) -> Result<(), AppError> {
            Ok(())
        }
    }

    fn make_mail() -> MailSummary {
        MailSummary {
            subject: "見積もりの件".to_string(),
            from_addr: "sender@example.com".to_string(),
            date: "2026-07-13T10:00:00".to_string(),
            body_preview: "本文プレビュー".to_string(),
        }
    }

    #[tokio::test]
    async fn test_default_classify_parses_valid_response() {
        let llm = MockLlm::with_response(
            r#"{"action": "assign", "project_id": "proj-1", "confidence": 0.9, "reason": "r"}"#,
        );
        let result = llm.classify(&make_mail(), &[], &[]).await.unwrap();
        assert!(matches!(
            result.action,
            ClassifyAction::Assign { ref project_id } if project_id == "proj-1"
        ));
        assert!((result.confidence - 0.9).abs() < f64::EPSILON);
    }

    #[tokio::test]
    async fn test_default_classify_sends_system_and_user_prompt() {
        let llm = MockLlm::with_response(
            r#"{"action": "unclassified", "confidence": 0.1, "reason": "r"}"#,
        );
        llm.classify(&make_mail(), &[], &[]).await.unwrap();
        let captured = llm.captured.lock().unwrap();
        let (system, user) = captured.as_ref().unwrap();
        assert_eq!(system, prompt::SYSTEM_PROMPT);
        assert!(user.contains("見積もりの件"));
        assert!(user.contains("sender@example.com"));
    }

    #[tokio::test]
    async fn test_default_classify_falls_back_on_unparseable_response() {
        let llm = MockLlm::with_response("これはJSONではありません");
        let result = llm.classify(&make_mail(), &[], &[]).await.unwrap();
        assert!(matches!(result.action, ClassifyAction::Unclassified));
        assert!((result.confidence - 0.0).abs() < f64::EPSILON);
        assert!(result.reason.contains("解析できませんでした"));
        assert!(result.reason.contains("これはJSONではありません"));
    }

    #[tokio::test]
    async fn test_default_classify_multibyte_fallback_does_not_panic() {
        // 従来の &content[..100] はバイト境界スライスのため「あ」(3バイト) の
        // 連続でパニックしていた。char 境界で切り詰めることを確認する。
        let long_multibyte = "あ".repeat(200);
        let llm = MockLlm::with_response(&long_multibyte);
        let result = llm.classify(&make_mail(), &[], &[]).await.unwrap();
        assert!(matches!(result.action, ClassifyAction::Unclassified));
        assert!(result.reason.contains(&"あ".repeat(100)));
        assert!(!result.reason.contains(&"あ".repeat(101)));
    }

    #[tokio::test]
    async fn test_default_classify_propagates_llm_error() {
        let llm = MockLlm::failing();
        let result = llm.classify(&make_mail(), &[], &[]).await;
        assert!(matches!(result, Err(AppError::Classifier(_))));
    }

    #[test]
    fn test_fallback_unclassified_keeps_short_response_whole() {
        let result = fallback_unclassified("short");
        assert!(matches!(result.action, ClassifyAction::Unclassified));
        assert!(result.reason.contains("short"));
    }

    #[test]
    fn test_status_error_marks_rate_limit_and_overload_as_transient() {
        use reqwest::StatusCode;
        for code in [429, 500, 502, 503, 504, 529] {
            let status = StatusCode::from_u16(code).unwrap();
            assert!(
                matches!(status_error("X", status), AppError::LlmTransient(_)),
                "{code}"
            );
        }
        for code in [400, 401, 403, 404] {
            let status = StatusCode::from_u16(code).unwrap();
            assert!(
                matches!(status_error("X", status), AppError::Classifier(_)),
                "{code}"
            );
        }
    }

    #[tokio::test]
    async fn test_send_error_distinguishes_timeout() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let error = client
            .get(&url)
            .timeout(Duration::from_millis(50))
            .send()
            .await
            .unwrap_err();
        assert!(matches!(send_error(error), AppError::LlmTimeout(_)));

        drop(listener);
        let error = client.get(&url).send().await.unwrap_err();
        assert!(matches!(send_error(error), AppError::HttpRequest(_)));
    }

    #[test]
    fn test_build_http_client_succeeds() {
        assert!(build_http_client().is_ok());
    }
}
