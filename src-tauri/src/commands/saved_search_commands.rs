//! 保存検索（スマートビュー）の command。書き換えの本体は usecase::cases::saved_search。

use serde_json::json;
use tauri::{AppHandle, Manager};

use crate::commands::blocking::run_blocking;
use crate::commands::bus;
use crate::db::saved_searches;
use crate::models::saved_search::SavedSearch;
use crate::state::DbState;

#[tauri::command]
pub async fn list_saved_searches(app: AppHandle) -> Result<Vec<SavedSearch>, String> {
    run_blocking(app, |app| {
        app.state::<DbState>()
            .with_conn(saved_searches::list_saved_searches)
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn create_saved_search(
    app: AppHandle,
    name: String,
    query: String,
    mode: String,
) -> Result<SavedSearch, String> {
    bus::dispatch(
        &app,
        "create_saved_search",
        json!({ "name": name, "query": query, "mode": mode }),
    )
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn rename_saved_search(app: AppHandle, id: i64, name: String) -> Result<(), String> {
    bus::dispatch(
        &app,
        "rename_saved_search",
        json!({ "id": id, "name": name }),
    )
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn delete_saved_search(app: AppHandle, id: i64) -> Result<(), String> {
    bus::dispatch(&app, "delete_saved_search", json!({ "id": id }))
        .await
        .map_err(|e| e.to_string())
}
