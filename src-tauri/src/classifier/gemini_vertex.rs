use async_trait::async_trait;
use gcp_auth::CustomServiceAccount;
use serde::{Deserialize, Serialize};

use crate::classifier::vertex_common;
use crate::classifier::{build_http_client, LlmClassifier, TextGenerator, HEALTH_CHECK_TIMEOUT};
use crate::error::AppError;

// 思考トークンもこの上限に含まれる。思考は thinking_config で絞るが、切ることは
// できないモデルがあるため、数十スレッド分の JSON が途中で切れないだけの余裕を取る
// （Claude の MAX_TOKENS と同じ値）。
const MAX_OUTPUT_TOKENS: u32 = 8192;
/// 長く考えさせるときの出力の上限。思考で台帳が切れないだけの余裕を取る。
/// CHAT_TIMEOUT に収まることは保証しない。時間切れは `overview::survey` が対象を減らして補う。
const DELIBERATE_MAX_OUTPUT_TOKENS: u32 = 32768;
/// Gemini 2.5 系の思考予算。0 は 2.5 Pro が、512 未満は 2.5 Flash-Lite が受け付けない。
const THINKING_BUDGET_2_5: u32 = 512;
const DELIBERATE_THINKING_BUDGET_2_5: u32 = 8192;
const PUBLISHER: &str = "google";
const METHOD: &str = "generateContent";

#[derive(Debug, Clone, Copy)]
enum Effort {
    Quick,
    Deliberate,
}

/// Gemini on Vertex AI（GCP Agent Platform）経由のクラシファイア。
/// 認証（SA JSON → Bearer トークン）は `ClaudeVertexClassifier` と共通だが、
/// エンドポイント（`publishers/google/.../:generateContent`）・リクエスト/レスポンス
/// の JSON 構造が Claude とは異なる。
pub struct GeminiVertexClassifier {
    service_account: CustomServiceAccount,
    project_id: String,
    location: String,
    model: String,
    client: reqwest::Client,
}

impl GeminiVertexClassifier {
    pub fn new(
        sa_json: &str,
        project_id: impl Into<String>,
        location: impl Into<String>,
        model: impl Into<String>,
    ) -> Result<Self, AppError> {
        let service_account = vertex_common::parse_service_account(sa_json, "gemini_vertex")?;
        let client = build_http_client()?;
        Ok(Self {
            service_account,
            project_id: project_id.into(),
            location: location.into(),
            model: model.into(),
            client,
        })
    }

    /// generateContent エンドポイント URL を組み立てる。
    fn endpoint_url(&self) -> String {
        vertex_common::endpoint_url(
            &self.location,
            &self.project_id,
            PUBLISHER,
            &self.model,
            METHOD,
        )
    }

    /// Gemini 用リクエストボディを組み立てる。
    /// system は `systemInstruction`、user は `contents` に入れる（Claude とは別構造）。
    fn build_request(
        model: &str,
        system_prompt: &str,
        user_prompt: &str,
        effort: Effort,
    ) -> GenerateContentRequest {
        GenerateContentRequest {
            system_instruction: Some(Content {
                role: None,
                parts: vec![Part {
                    text: Some(system_prompt.to_string()),
                }],
            }),
            contents: vec![Content {
                role: Some("user".to_string()),
                parts: vec![Part {
                    text: Some(user_prompt.to_string()),
                }],
            }],
            generation_config: GenerationConfig::new(model, effort),
        }
    }

    /// レスポンス JSON から最初の候補のテキストを取り出す。
    /// Gemini は parts に text の無いブロック（thoughtSignature のみ等）を含むことがあるため、
    /// text を持つ part を連結する。
    fn extract_text(resp: &GenerateContentResponse) -> Result<String, AppError> {
        let candidate = resp
            .candidates
            .first()
            .ok_or_else(|| AppError::InvalidLlmResponse("no candidates in response".to_string()))?;
        // 思考トークンで上限を使い切ると、本文が途中で切れたまま返る
        if candidate.finish_reason.as_deref() == Some("MAX_TOKENS") {
            return Err(AppError::InvalidLlmResponse(
                "output truncated by maxOutputTokens".to_string(),
            ));
        }
        let text: String = candidate
            .content
            .parts
            .iter()
            .filter_map(|p| p.text.as_deref())
            .collect::<Vec<_>>()
            .join("");
        if text.is_empty() {
            return Err(AppError::InvalidLlmResponse(
                "no text part in candidate".to_string(),
            ));
        }
        Ok(text)
    }

    async fn chat(
        &self,
        system_prompt: &str,
        user_prompt: &str,
        effort: Effort,
    ) -> Result<String, AppError> {
        let url = self.endpoint_url();
        let token = vertex_common::access_token(&self.service_account).await?;
        let body = Self::build_request(&self.model, system_prompt, user_prompt, effort);

        let response = self
            .client
            .post(&url)
            .header("content-type", "application/json")
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .map_err(crate::classifier::send_error)?;

        if !response.status().is_success() {
            return Err(crate::classifier::status_error(
                "Vertex AI (Gemini)",
                response.status(),
            ));
        }

        let parsed: GenerateContentResponse = response
            .json()
            .await
            .map_err(|e| AppError::InvalidLlmResponse(e.to_string()))?;
        Self::extract_text(&parsed)
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct GenerateContentRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    system_instruction: Option<Content>,
    contents: Vec<Content>,
    generation_config: GenerationConfig,
}

#[derive(Debug, Serialize, Deserialize)]
struct Content {
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<String>,
    // MAX_TOKENS 到達時など parts が欠落することがあるため default で受ける。
    #[serde(default)]
    parts: Vec<Part>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Part {
    #[serde(skip_serializing_if = "Option::is_none", default)]
    text: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct GenerationConfig {
    max_output_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking_config: Option<ThinkingConfig>,
}

impl GenerationConfig {
    fn new(model: &str, effort: Effort) -> Self {
        let thinking_config = thinking_config(model, effort);
        let max_output_tokens = match (effort, &thinking_config) {
            (Effort::Deliberate, Some(_)) => DELIBERATE_MAX_OUTPUT_TOKENS,
            // 思考を指定しないモデルでは上げない。そのモデルの出力の上限を確かめられないため
            _ => MAX_OUTPUT_TOKENS,
        };
        Self {
            max_output_tokens,
            thinking_config,
        }
    }
}

/// 思考量の指定。3 系以降は level、2.5 系は budget だけを受け付ける。
#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum ThinkingConfig {
    ThinkingLevel(&'static str),
    ThinkingBudget(u32),
}

/// モデル ID の世代から思考量の設定を決める。対応しない指定は 400 になるので、
/// 世代を読み取れないモデルと思考を持たない世代には付けない。
/// MINIMAL は Pro と 3.7 以降が受け付けないため使わない。
fn thinking_config(model: &str, effort: Effort) -> Option<ThinkingConfig> {
    let version = model.strip_prefix("gemini-")?.split('-').next()?;
    let major: u32 = version.split('.').next()?.parse().ok()?;
    match (major, version) {
        (3.., _) => Some(ThinkingConfig::ThinkingLevel(match effort {
            Effort::Quick => "LOW",
            Effort::Deliberate => "HIGH",
        })),
        (_, "2.5") => Some(ThinkingConfig::ThinkingBudget(match effort {
            Effort::Quick => THINKING_BUDGET_2_5,
            Effort::Deliberate => DELIBERATE_THINKING_BUDGET_2_5,
        })),
        _ => None,
    }
}

#[derive(Debug, Deserialize)]
struct GenerateContentResponse {
    #[serde(default)]
    candidates: Vec<Candidate>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Candidate {
    content: Content,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[async_trait]
impl TextGenerator for GeminiVertexClassifier {
    async fn generate_text(
        &self,
        system_prompt: &str,
        user_prompt: &str,
    ) -> Result<String, AppError> {
        self.chat(system_prompt, user_prompt, Effort::Quick).await
    }

    async fn generate_text_deliberately(
        &self,
        system_prompt: &str,
        user_prompt: &str,
    ) -> Result<String, AppError> {
        self.chat(system_prompt, user_prompt, Effort::Deliberate)
            .await
    }
}

/// classify は trait のデフォルト実装（generate_text 経由）を使う。
#[async_trait]
impl LlmClassifier for GeminiVertexClassifier {
    fn model_id(&self) -> String {
        format!("gemini_vertex:{}", self.model)
    }

    /// generateContent に最小のダミーメッセージを投げ、疎通・認証・権限・クォータを検証する。
    async fn health_check(&self) -> Result<(), AppError> {
        let url = self.endpoint_url();
        let token = vertex_common::access_token(&self.service_account).await?;
        let body = GenerateContentRequest {
            system_instruction: None,
            contents: vec![Content {
                role: Some("user".to_string()),
                parts: vec![Part {
                    text: Some("ping".to_string()),
                }],
            }],
            generation_config: GenerationConfig::new(&self.model, Effort::Quick),
        };
        let response = self
            .client
            .post(&url)
            .header("content-type", "application/json")
            .bearer_auth(&token)
            .json(&body)
            .timeout(HEALTH_CHECK_TIMEOUT)
            .send()
            .await
            .map_err(|e| AppError::HttpRequest(e.to_string()))?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(AppError::Classifier(format!(
                "Vertex AI (Gemini) health check failed with status {}",
                response.status()
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_endpoint_url_uses_google_generate_content() {
        let sa_json = crate::test_helpers::test_sa_json();
        let c = GeminiVertexClassifier::new(
            sa_json,
            "pigeon-mail-xxxxxx",
            "global",
            "gemini-3.5-flash",
        )
        .unwrap();
        assert_eq!(
            c.endpoint_url(),
            "https://aiplatform.googleapis.com/v1/projects/pigeon-mail-xxxxxx/locations/global/publishers/google/models/gemini-3.5-flash:generateContent"
        );
    }

    #[test]
    fn test_build_request_shape() {
        let req =
            GeminiVertexClassifier::build_request("gemini-3.5-flash", "sys", "usr", Effort::Quick);
        let json = serde_json::to_value(&req).unwrap();
        // system は systemInstruction、user は contents
        assert_eq!(json["systemInstruction"]["parts"][0]["text"], "sys");
        assert_eq!(json["contents"][0]["role"], "user");
        assert_eq!(json["contents"][0]["parts"][0]["text"], "usr");
        assert_eq!(json["generationConfig"]["maxOutputTokens"], 8192);
        // Claude 用フィールドが混入していないこと
        assert!(json.get("anthropic_version").is_none());
        assert!(json.get("messages").is_none());
    }

    #[test]
    fn test_request_limits_thinking_by_model_generation() {
        let config = |model| {
            let req = GeminiVertexClassifier::build_request(model, "sys", "usr", Effort::Quick);
            serde_json::to_value(&req).unwrap()["generationConfig"]["thinkingConfig"].clone()
        };
        for model in [
            "gemini-3-flash-preview",
            "gemini-3.1-pro-preview",
            "gemini-3.5-flash",
            "gemini-4-argon",
        ] {
            assert_eq!(
                config(model),
                serde_json::json!({"thinkingLevel": "LOW"}),
                "{model}"
            );
        }
        for model in ["gemini-2.5-pro", "gemini-2.5-flash-lite"] {
            assert_eq!(
                config(model),
                serde_json::json!({"thinkingBudget": 512}),
                "{model}"
            );
        }
        for model in ["gemini-2.0-flash", "gemini-flash-latest", "my-tuned-model"] {
            assert!(config(model).is_null(), "{model}");
        }
    }

    #[test]
    fn test_deliberate_request_raises_thinking_and_output_limit() {
        let config = |model| {
            let req =
                GeminiVertexClassifier::build_request(model, "sys", "usr", Effort::Deliberate);
            serde_json::to_value(&req).unwrap()["generationConfig"].clone()
        };
        for model in ["gemini-3.1-pro-preview", "gemini-3.5-flash"] {
            assert_eq!(
                config(model),
                serde_json::json!({
                    "maxOutputTokens": 32768,
                    "thinkingConfig": {"thinkingLevel": "HIGH"},
                }),
                "{model}"
            );
        }
        for model in ["gemini-2.5-pro", "gemini-2.5-flash-lite"] {
            assert_eq!(
                config(model),
                serde_json::json!({
                    "maxOutputTokens": 32768,
                    "thinkingConfig": {"thinkingBudget": 8192},
                }),
                "{model}"
            );
        }
        // 思考を指定しないモデルは、出力の上限も上げない
        for model in ["gemini-2.0-flash", "my-tuned-model"] {
            assert_eq!(
                config(model),
                serde_json::json!({"maxOutputTokens": 8192}),
                "{model}"
            );
        }
    }

    #[test]
    fn test_extract_text_joins_text_parts() {
        let json = r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"{\"action\":"},{"text":"\"unclassified\"}"}]}}]}"#;
        let resp: GenerateContentResponse = serde_json::from_str(json).unwrap();
        assert_eq!(
            GeminiVertexClassifier::extract_text(&resp).unwrap(),
            "{\"action\":\"unclassified\"}"
        );
    }

    #[test]
    fn test_extract_text_ignores_partless_thought() {
        // thoughtSignature のみで text の無い part は無視される
        let json = r#"{"candidates":[{"content":{"role":"model","parts":[{"thoughtSignature":"abc"},{"text":"ok"}]}}]}"#;
        let resp: GenerateContentResponse = serde_json::from_str(json).unwrap();
        assert_eq!(GeminiVertexClassifier::extract_text(&resp).unwrap(), "ok");
    }

    #[test]
    fn test_extract_text_no_candidates_errs() {
        let json = r#"{"candidates":[]}"#;
        let resp: GenerateContentResponse = serde_json::from_str(json).unwrap();
        assert!(GeminiVertexClassifier::extract_text(&resp).is_err());
    }

    #[test]
    fn test_extract_text_empty_parts_errs() {
        // MAX_TOKENS で本文が空（思考のみ消費）のケース
        let json = r#"{"candidates":[{"content":{"role":"model"}}]}"#;
        let resp: GenerateContentResponse = serde_json::from_str(json).unwrap();
        assert!(GeminiVertexClassifier::extract_text(&resp).is_err());
    }

    #[test]
    fn test_extract_text_truncated_by_max_tokens_errs() {
        // 思考トークンで上限を使い切ると、途中で切れた本文が返る
        let json = r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"{\"action\":"}]},"finishReason":"MAX_TOKENS"}]}"#;
        let resp: GenerateContentResponse = serde_json::from_str(json).unwrap();
        assert!(matches!(
            GeminiVertexClassifier::extract_text(&resp),
            Err(AppError::InvalidLlmResponse(_))
        ));
    }

    #[test]
    fn test_new_rejects_invalid_sa_json() {
        let result = GeminiVertexClassifier::new("not-json", "proj", "global", "gemini-3.5-flash");
        assert!(matches!(result, Err(AppError::MissingApiKey(_))));
    }
}
