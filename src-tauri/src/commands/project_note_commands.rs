//! 案件ノートの command。書き換えの本体は usecase::cases::project_note。

use serde_json::json;
use tauri::{AppHandle, Manager};

use crate::commands::blocking::run_blocking;
use crate::commands::bus;
use crate::db::project_notes;
use crate::error::AppError;
use crate::models::project_note::{AiHistoryEntry, ProjectNote};
use crate::state::DbState;
use crate::usecase::cases::project_note::GenerateNoteOutcome;

#[tauri::command]
pub async fn get_project_note(
    app: AppHandle,
    project_id: String,
) -> Result<Option<ProjectNote>, AppError> {
    run_blocking(app, move |app| {
        app.state::<DbState>()
            .with_conn(|conn| project_notes::get_note(conn, &project_id))
    })
    .await
}

#[tauri::command]
pub async fn save_project_note_user(
    app: AppHandle,
    project_id: String,
    user_md: String,
) -> Result<(), AppError> {
    bus::dispatch(
        &app,
        "save_project_note_user",
        json!({ "project_id": project_id, "user_md": user_md }),
    )
    .await
}

#[tauri::command]
pub async fn save_project_note_ai(
    app: AppHandle,
    project_id: String,
    ai_md: String,
) -> Result<(), AppError> {
    bus::dispatch(
        &app,
        "save_project_note_ai",
        json!({ "project_id": project_id, "ai_md": ai_md }),
    )
    .await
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
pub async fn list_project_note_ai_history(
    app: AppHandle,
    project_id: String,
) -> Result<Vec<AiHistoryEntry>, AppError> {
    run_blocking(app, move |app| {
        app.state::<DbState>()
            .with_conn(|conn| project_notes::list_ai_history(conn, &project_id))
    })
    .await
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
