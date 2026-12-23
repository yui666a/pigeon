use serde_json::json;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;

use crate::commands::blocking::run_blocking;
use crate::commands::bus;
use crate::db::{cloud_rules, directories, project_contexts, project_files};
use crate::error::AppError;
use crate::models::directory::{CloudRule, ProjectContext, ProjectDirectory, ProjectFile};
use crate::project_context::RescanOutcome;
use crate::state::{ApprovedDirectories, DbState};

/// 案件フォルダをネイティブダイアログで選ばせ、選ばれたパスを紐付けの許可リスト
/// （`ApprovedDirectories`）へ登録して返す。キャンセルなら None。
#[tauri::command]
pub async fn pick_project_directory(
    app: AppHandle,
    approved: State<'_, ApprovedDirectories>,
) -> Result<Option<String>, AppError> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut dialog = app.dialog().file().set_title("案件フォルダを選択");
    if let Some(window) = app.get_webview_window("main") {
        dialog = dialog.set_parent(&window);
    }
    dialog.pick_folder(move |folder| {
        let _ = tx.send(folder);
    });
    let Some(folder) = rx
        .await
        .map_err(|_| AppError::FileIo("フォルダ選択ダイアログが中断されました".into()))?
    else {
        return Ok(None);
    };
    let path = folder
        .into_path()
        .map_err(|e| AppError::FileIo(format!("選択パスの解決に失敗: {}", e)))?
        .to_string_lossy()
        .into_owned();
    approved.approve(path.clone())?;
    Ok(Some(path))
}

/// 案件フォルダを紐付ける。書き込みと送信を伴う command の本体は
/// usecase/cases/directory.rs にある。
#[tauri::command]
pub async fn link_project_directory(
    app: AppHandle,
    project_id: String,
    path: String,
) -> Result<ProjectDirectory, AppError> {
    let input = json!({ "project_id": project_id, "path": path });
    bus::dispatch(&app, "link_project_directory", input).await
}

#[tauri::command]
pub async fn unlink_project_directory(app: AppHandle, project_id: String) -> Result<(), AppError> {
    let input = json!({ "project_id": project_id });
    bus::dispatch(&app, "unlink_project_directory", input).await
}

#[tauri::command]
pub async fn get_project_directory(
    app: AppHandle,
    project_id: String,
) -> Result<Option<ProjectDirectory>, AppError> {
    run_blocking(app, move |app| {
        app.state::<DbState>()
            .with_conn(|conn| directories::get_directory_by_project(conn, &project_id))
    })
    .await
}

#[tauri::command]
pub async fn rescan_project_directory(
    app: AppHandle,
    project_id: String,
) -> Result<RescanOutcome, AppError> {
    let input = json!({ "project_id": project_id });
    bus::dispatch(&app, "rescan_project_directory", input).await
}

#[tauri::command]
pub async fn list_project_files(
    app: AppHandle,
    directory_id: String,
) -> Result<Vec<ProjectFile>, AppError> {
    run_blocking(app, move |app| {
        app.state::<DbState>()
            .with_conn(|conn| project_files::list_files(conn, &directory_id))
    })
    .await
}

#[tauri::command]
pub async fn set_cloud_rule(
    app: AppHandle,
    directory_id: String,
    scope: String,
    relative_path: String,
    allow: Option<bool>,
) -> Result<(), AppError> {
    let input = json!({
        "directory_id": directory_id,
        "scope": scope,
        "relative_path": relative_path,
        "allow": allow,
    });
    bus::dispatch(&app, "set_cloud_rule", input).await
}

#[tauri::command]
pub async fn get_cloud_rules(
    app: AppHandle,
    directory_id: String,
) -> Result<Vec<CloudRule>, AppError> {
    run_blocking(app, move |app| {
        app.state::<DbState>()
            .with_conn(|conn| cloud_rules::list_rules(conn, &directory_id))
    })
    .await
}

#[tauri::command]
pub async fn set_allow_cloud_context(
    app: AppHandle,
    project_id: String,
    allow: bool,
) -> Result<(), AppError> {
    let input = json!({ "project_id": project_id, "allow": allow });
    bus::dispatch(&app, "set_allow_cloud_context", input).await
}

#[tauri::command]
pub async fn get_project_context(
    app: AppHandle,
    project_id: String,
) -> Result<Option<ProjectContext>, AppError> {
    run_blocking(app, move |app| {
        app.state::<DbState>()
            .with_conn(|conn| project_contexts::get_context(conn, &project_id))
    })
    .await
}
