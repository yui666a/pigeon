//! 下書きの command。書き換えの本体は usecase::cases::draft。

use serde_json::json;
use tauri::{AppHandle, State};

use crate::commands::bus;
use crate::db::drafts;
use crate::error::AppError;
use crate::models::draft::Draft;
use crate::state::DbState;
use crate::usecase::cases::draft::SaveDraftRequest;

#[tauri::command]
pub async fn save_draft(app: AppHandle, req: SaveDraftRequest) -> Result<Draft, AppError> {
    let input = serde_json::to_value(&req)
        .map_err(|e| AppError::Validation(format!("failed to serialize draft: {e}")))?;
    bus::dispatch(&app, "save_draft", input).await
}

#[tauri::command]
pub async fn get_drafts(
    state: State<'_, DbState>,
    account_id: String,
) -> Result<Vec<Draft>, AppError> {
    state.with_conn(|conn| drafts::get_drafts_by_account(conn, &account_id))
}

#[tauri::command]
pub async fn delete_draft(app: AppHandle, id: String) -> Result<(), AppError> {
    bus::dispatch(&app, "delete_draft", json!({ "id": id })).await
}
