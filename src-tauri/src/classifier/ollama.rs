use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::time::Duration;

use crate::classifier::{LlmClassifier, TextGenerator, CHAT_TIMEOUT};
use crate::error::AppError;

/// 既定の文脈長（トークン）。Ollama の既定（VRAM 24GiB 未満では 4096）のままだと
/// 分類プロンプトが案件数件で黙って切り詰められる。8B モデルで KV キャッシュが
/// 4GB 程度に収まる値にしている。設定 `ollama_num_ctx` で変えられる。
/// 入力上限（AI 要約・ダイジェスト）は日本語 1 字 ≒ 1 トークンの見積もりで決めており、
/// トークナイザ次第で超えうる。超えたかは `prompt_may_be_truncated` で検知してログに残す。
pub const DEFAULT_NUM_CTX: u32 = 32768;
/// これより小さい `ollama_num_ctx` は手書きの誤りとみなし既定値を使う
/// （システムプロンプトだけで埋まる）。
pub const MIN_NUM_CTX: u32 = 2048;

/// 評価した入力トークン数が文脈長に達していれば、切り詰められた可能性がある。
/// Ollama は超えた入力を黙って切り詰め、評価数は文脈長付近に張り付く。
// 95% は目安。Ollama は切り詰めの有無を直接返さず、プロンプトキャッシュが効くと評価数が小さく出るので見逃しもある
pub(crate) fn prompt_may_be_truncated(prompt_eval_count: u32, num_ctx: u32) -> bool {
    u64::from(prompt_eval_count) * 100 >= u64::from(num_ctx) * 95
}

pub struct OllamaClassifier {
    endpoint: String,
    model: String,
    num_ctx: u32,
    client: reqwest::Client,
}

impl OllamaClassifier {
    pub fn new(endpoint: impl Into<String>, model: impl Into<String>) -> Result<Self, AppError> {
        let endpoint = endpoint.into();
        let model = model.into();
        let client = if is_local_ollama(&endpoint, &model) {
            local_http_client(CHAT_TIMEOUT)?
        } else {
            reqwest::Client::builder()
                .timeout(CHAT_TIMEOUT)
                .build()
                .map_err(|e| AppError::HttpRequest(e.to_string()))?
        };
        Ok(Self {
            endpoint,
            model,
            num_ctx: DEFAULT_NUM_CTX,
            client,
        })
    }

    pub fn with_num_ctx(mut self, num_ctx: u32) -> Self {
        self.num_ctx = if num_ctx < MIN_NUM_CTX {
            DEFAULT_NUM_CTX
        } else {
            num_ctx
        };
        self
    }

    fn chat_request(&self, system_prompt: &str, user_prompt: &str) -> OllamaChatRequest {
        OllamaChatRequest {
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
            options: OllamaOptions {
                num_ctx: self.num_ctx,
            },
        }
    }

    /// /api/chat を呼び、応答テキストを返す（classify と TextGenerator の共通部）。
    async fn chat(&self, system_prompt: &str, user_prompt: &str) -> Result<String, AppError> {
        let request_body = self.chat_request(system_prompt, user_prompt);

        let url = format!("{}/api/chat", self.endpoint);
        let response = self
            .client
            .post(&url)
            .json(&request_body)
            .send()
            .await
            .map_err(|e| {
                // 生成中のタイムアウトは一時的な失敗。接続できないのはサーバーが止まっている
                if e.is_timeout() {
                    AppError::LlmTransient(e.to_string())
                } else {
                    AppError::OllamaConnection(e.to_string())
                }
            })?;

        if !response.status().is_success() {
            // 5xx（モデルの読み込み中・混雑）は一時的な失敗として再試行する
            return Err(crate::classifier::status_error("Ollama", response.status()));
        }

        let chat_response: OllamaChatResponse = response
            .json()
            .await
            .map_err(|e| AppError::InvalidLlmResponse(e.to_string()))?;
        if let Some(n) = chat_response.prompt_eval_count {
            if prompt_may_be_truncated(n, self.num_ctx) {
                eprintln!(
                    "[warn] Ollama の入力が num_ctx ({}) に達しており、切り詰められた可能性があります（prompt_eval_count={}）。設定 ollama_num_ctx を増やしてください",
                    self.num_ctx, n
                );
            }
        }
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
    options: OllamaOptions,
}

#[derive(Debug, Serialize)]
struct OllamaOptions {
    num_ctx: u32,
}

#[derive(Debug, Serialize)]
struct OllamaMessage {
    role: String,
    content: String,
}

#[derive(Debug, Deserialize)]
struct OllamaChatResponse {
    message: OllamaChatResponseMessage,
    /// 評価した入力トークン数。切り詰めの検知に使う。
    #[serde(default)]
    prompt_eval_count: Option<u32>,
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

    // 文脈長をすべて入力に使わない。文脈長は応答と共有で、日本語はおよそ 1 文字 1 トークンのため
    fn input_char_budget(&self) -> Option<usize> {
        Some(self.num_ctx as usize / 2)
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
    fn test_chat_request_sets_num_ctx() {
        // 指定しないと Ollama の既定（VRAM によっては 4096）でプロンプトが黙って切り詰められる
        let c = OllamaClassifier::new("http://localhost:11434", "llama3.1:8b").unwrap();
        let req = serde_json::to_value(c.chat_request("s", "u")).unwrap();
        assert_eq!(req["options"]["num_ctx"], DEFAULT_NUM_CTX);

        let c = c.with_num_ctx(8192);
        let req = serde_json::to_value(c.chat_request("s", "u")).unwrap();
        assert_eq!(req["options"]["num_ctx"], 8192);

        // 小さすぎる値は手書きの誤りとして既定値に戻す
        let c = c.with_num_ctx(0);
        let req = serde_json::to_value(c.chat_request("s", "u")).unwrap();
        assert_eq!(req["options"]["num_ctx"], DEFAULT_NUM_CTX);
    }

    #[test]
    fn test_ollama_input_budget_follows_num_ctx() {
        let c = OllamaClassifier::new("http://localhost:11434", "llama3.1:8b").unwrap();
        assert_eq!(c.with_num_ctx(32768).input_char_budget(), Some(16384));
        let c = OllamaClassifier::new("http://localhost:11434", "llama3.1:8b").unwrap();
        assert_eq!(c.with_num_ctx(8192).input_char_budget(), Some(4096));
    }

    #[test]
    fn test_prompt_may_be_truncated_near_num_ctx() {
        assert!(prompt_may_be_truncated(32768, 32768));
        assert!(prompt_may_be_truncated(31200, 32768));
        assert!(!prompt_may_be_truncated(20000, 32768));
    }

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
