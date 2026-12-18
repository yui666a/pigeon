//! 案件ノートの command。書き換えの本体は usecase::cases::project_note。

use serde_json::json;
use tauri::{AppHandle, State};

use crate::commands::bus;
use crate::db::project_notes;
use crate::error::AppError;
use crate::models::project_note::{AiHistoryEntry, ProjectNote};
use crate::state::DbState;
use crate::usecase::cases::project_note::GenerateNoteOutcome;

#[tauri::command]
pub fn get_project_note(
    db: State<DbState>,
    project_id: String,
) -> Result<Option<ProjectNote>, AppError> {
    db.with_conn(|conn| project_notes::get_note(conn, &project_id))
}

/// async にしない。async にすると、直後に届いた読み込みや再生成が保存を追い越し、
/// 保存前の内容を画面に返しうる（同期の command は届いた順に終わる）。
#[tauri::command]
pub fn save_project_note_user(
    app: AppHandle,
    project_id: String,
    user_md: String,
) -> Result<(), AppError> {
    tauri::async_runtime::block_on(bus::dispatch(
        &app,
        "save_project_note_user",
        json!({ "project_id": project_id, "user_md": user_md }),
    ))
}

/// async にしない理由は `save_project_note_user` と同じ。
#[tauri::command]
pub fn save_project_note_ai(
    app: AppHandle,
    project_id: String,
    ai_md: String,
) -> Result<(), AppError> {
    tauri::async_runtime::block_on(bus::dispatch(
        &app,
        "save_project_note_ai",
        json!({ "project_id": project_id, "ai_md": ai_md }),
    ))
}

#[tauri::command]
pub async fn generate_project_note_ai(
    app: AppHandle,
    project_id: String,
) -> Result<GenerateNoteOutcome, AppError> {
    bus::dispatch(
        &app,
        "generate_project_note_ai",
        json!({ "project_id": project_id }),
    )
    .await
}

#[tauri::command]
pub fn list_project_note_ai_history(
    db: State<DbState>,
    project_id: String,
) -> Result<Vec<AiHistoryEntry>, AppError> {
    db.with_conn(|conn| project_notes::list_ai_history(conn, &project_id))
}

#[tauri::command]
pub async fn restore_project_note_ai(app: AppHandle, history_id: String) -> Result<(), AppError> {
    bus::dispatch(
        &app,
        "restore_project_note_ai",
        json!({ "history_id": history_id }),
    )
    .await
}

/// 保存の command を async にするとコンパイルが通らなくなる（理由は `save_project_note_user`）。
#[cfg(test)]
mod tests {
    use super::*;

    type SyncSave = fn(AppHandle, String, String) -> Result<(), AppError>;
    const _: [SyncSave; 2] = [save_project_note_user, save_project_note_ai];
}
