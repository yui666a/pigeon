use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::time::Duration;

use crate::classifier::{build_http_client, LlmClassifier, TextGenerator};
use crate::error::AppError;

pub struct OllamaClassifier {
    endpoint: String,
    model: String,
    client: reqwest::Client,
}

impl OllamaClassifier {
    pub fn new(endpoint: impl Into<String>, model: impl Into<String>) -> Result<Self, AppError> {
        let endpoint = endpoint.into();
        let model = model.into();
        let client = if is_local_ollama(&endpoint, &model) {
            local_http_client(Duration::from_secs(30))?
        } else {
            build_http_client()?
        };
        Ok(Self {
            endpoint,
            model,
            client,
        })
    }

    /// /api/chat を呼び、応答テキストを返す（classify と TextGenerator の共通部）。
    async fn chat(&self, system_prompt: &str, user_prompt: &str) -> Result<String, AppError> {
        let request_body = OllamaChatRequest {
            model: self.model.clone(),
            messages: vec![
                OllamaMessage {
                    role: "system".to_string(),
                    content: system_prompt.to_string(),
                },
                OllamaMessage {
                    role: "user".to_string(),
                    content: user_prompt.to_string(),
                },
            ],
            stream: false,
        };

        let url = format!("{}/api/chat", self.endpoint);
        let response = self
            .client
            .post(&url)
            .json(&request_body)
            .send()
            .await
            .map_err(|e| AppError::OllamaConnection(e.to_string()))?;

        if !response.status().is_success() {
            return Err(AppError::OllamaConnection(format!(
                "Ollama returned status {}",
                response.status()
            )));
        }

        let chat_response: OllamaChatResponse = response
            .json()
            .await
            .map_err(|e| AppError::InvalidLlmResponse(e.to_string()))?;
        Ok(chat_response.message.content)
    }
}

/// ローカルと判定した Ollama 用のクライアント。システムや環境変数のプロキシを
/// 通すと loopback 宛てでもマシンの外へ出うるので、プロキシを使わない。
/// リモートの Ollama は社内プロキシ越しに使う場合があるので、こちらは使わない。
pub(crate) fn local_http_client(timeout: Duration) -> Result<reqwest::Client, AppError> {
    reqwest::Client::builder()
        .timeout(timeout)
        .no_proxy()
        .build()
        .map_err(|e| AppError::HttpRequest(e.to_string()))
}

/// Ollama の送信先がこのマシンの中か。endpoint は任意 URL、モデルは自由入力なので、
/// host が loopback 以外・Ollama のクラウドモデル（タグが `cloud` / `*-cloud`）・
/// 解析できない endpoint はローカルとみなさない（ADR 0002 フェイルクローズ）。
pub(crate) fn is_local_ollama(endpoint: &str, model: &str) -> bool {
    let cloud_model = model.trim().rsplit_once(':').is_some_and(|(_, tag)| {
        let tag = tag.to_ascii_lowercase();
        tag == "cloud" || tag.ends_with("-cloud")
    });
    let loopback_host = match url::Url::parse(endpoint.trim())
        .ok()
        .and_then(|u| u.host().map(|h| h.to_owned()))
    {
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    loopback_host && !cloud_model
}

#[async_trait]
impl crate::classifier::TextGenerator for OllamaClassifier {
    fn is_cloud(&self) -> bool {
        !is_local_ollama(&self.endpoint, &self.model)
    }

    async fn generate_text(
        &self,
        system_prompt: &str,
        user_prompt: &str,
    ) -> Result<String, AppError> {
        self.chat(system_prompt, user_prompt).await
    }
}

#[derive(Debug, Serialize)]
struct OllamaChatRequest {
    model: String,
    messages: Vec<OllamaMessage>,
    stream: bool,
}

#[derive(Debug, Serialize)]
struct OllamaMessage {
    role: String,
    content: String,
}

#[derive(Debug, Deserialize)]
struct OllamaChatResponse {
    message: OllamaChatResponseMessage,
}

#[derive(Debug, Deserialize)]
struct OllamaChatResponseMessage {
    content: String,
}

/// classify は trait のデフォルト実装（generate_text 経由）を使う。
#[async_trait]
impl LlmClassifier for OllamaClassifier {
    fn model_id(&self) -> String {
        format!("ollama:{}", self.model)
    }

    async fn health_check(&self) -> Result<(), AppError> {
        let url = format!("{}/api/tags", self.endpoint);
        let builder = reqwest::Client::builder().timeout(Duration::from_secs(5));
        let builder = if self.is_cloud() {
            builder
        } else {
            builder.no_proxy()
        };
        let response = builder
            .build()
            .map_err(|e| AppError::OllamaConnection(e.to_string()))?
            .get(&url)
            .send()
            .await
            .map_err(|e| AppError::OllamaConnection(e.to_string()))?;

        if response.status().is_success() {
            Ok(())
        } else {
            Err(AppError::OllamaConnection(format!(
                "Health check failed with status {}",
                response.status()
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_loopback_endpoint_with_local_model_is_local() {
        for ep in [
            "http://localhost:11434",
            "http://127.0.0.1:11434",
            "http://[::1]:11434/",
            "http://LOCALHOST:11434",
        ] {
            assert!(is_local_ollama(ep, "llama3.1:8b"), "{ep}");
        }
    }

    #[test]
    fn test_remote_endpoint_is_not_local() {
        for ep in [
            "http://192.168.1.10:11434",
            "https://ollama.example.com",
            "http://localhost.example.com:11434",
        ] {
            assert!(!is_local_ollama(ep, "llama3.1:8b"), "{ep}");
        }
    }

    #[test]
    fn test_unparseable_endpoint_is_not_local() {
        assert!(!is_local_ollama("localhost:11434", "llama3.1:8b"));
        assert!(!is_local_ollama("", "llama3.1:8b"));
    }

    #[test]
    fn test_ollama_cloud_model_is_not_local() {
        for model in [
            "gpt-oss:120b-cloud",
            "glm-4.6:cloud",
            "qwen3-coder:480b-CLOUD",
            "x:cloud ",
        ] {
            assert!(!is_local_ollama("http://localhost:11434", model), "{model}");
        }
        // タグ以外に cloud を含むだけのモデルはローカル
        assert!(is_local_ollama("http://localhost:11434", "cloudy-llm:7b"));
    }

    #[test]
    fn test_classifier_is_cloud_follows_endpoint_and_model() {
        let local = OllamaClassifier::new("http://localhost:11434", "llama3.1:8b").unwrap();
        assert!(!local.is_cloud());
        let remote = OllamaClassifier::new("http://10.0.0.5:11434", "llama3.1:8b").unwrap();
        assert!(remote.is_cloud());
        let cloud_model =
            OllamaClassifier::new("http://localhost:11434", "gpt-oss:120b-cloud").unwrap();
        assert!(cloud_model.is_cloud());
    }
}
