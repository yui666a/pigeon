//! LLM の設定を保存する use case。送信先を変えるので Sensitive、UI 専用（ADR 0004 D13）。

use serde::{Deserialize, Serialize};

use crate::context::Ctx;
use crate::db::settings;
use crate::error::AppError;
use crate::usecase::{Registry, Risk, UseCase};

/// API キーとサービスアカウント JSON は含めない（ADR 0004 D13）。command が先に保存しておく。
#[derive(Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SetLlmSettingsInput {
    pub provider: String,
    pub ollama_endpoint: String,
    pub ollama_model: String,
    pub claude_model: String,
    pub vertex_project_id: String,
    pub vertex_location: String,
    pub vertex_model: String,
    pub gemini_model: String,
    pub embedding_model: String,
}

pub struct SetLlmSettingsUseCase;

#[async_trait::async_trait]
impl UseCase for SetLlmSettingsUseCase {
    type Input = SetLlmSettingsInput;
    type Output = ();
    fn name(&self) -> &'static str {
        "set_llm_settings"
    }
    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Sensitive)
    }
    fn ui_only(&self) -> bool {
        true
    }
    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        // 失敗を受けた command は秘密を元に戻す。途中まで書いた設定が残ると、
        // キーの無いプロバイダへ切り替わったままになる
        ctx.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            settings::set(&tx, "llm_provider", &input.provider)?;
            settings::set(&tx, "ollama_endpoint", &input.ollama_endpoint)?;
            settings::set(&tx, "ollama_model", &input.ollama_model)?;
            settings::set(&tx, "claude_model", &input.claude_model)?;
            settings::set(&tx, "vertex_project_id", &input.vertex_project_id)?;
            settings::set(&tx, "vertex_location", &input.vertex_location)?;
            settings::set(&tx, "vertex_model", &input.vertex_model)?;
            settings::set(&tx, "gemini_model", &input.gemini_model)?;
            settings::set(&tx, "embedding_model", &input.embedding_model)?;
            tx.commit()?;
            Ok(())
        })
    }
}

pub fn register_llm_settings_cases(registry: &mut Registry) {
    registry.register(SetLlmSettingsUseCase);
}
