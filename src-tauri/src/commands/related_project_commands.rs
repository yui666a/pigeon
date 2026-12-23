//! 関連案件の command。書き換えの本体は usecase::cases::related_project。

use serde_json::json;
use tauri::{AppHandle, Manager};

use crate::commands::blocking::run_blocking;
use crate::commands::bus;
use crate::db::related_projects;
use crate::error::AppError;
use crate::models::mail::MailProjects;
use crate::state::DbState;

#[tauri::command]
pub async fn get_mail_projects(app: AppHandle, mail_id: String) -> Result<MailProjects, AppError> {
    run_blocking(app, move |app| {
        app.state::<DbState>()
            .with_conn(|conn| related_projects::get_mail_projects(conn, &mail_id))
    })
    .await
}

#[tauri::command]
pub async fn add_related_project(
    app: AppHandle,
    mail_id: String,
    project_id: String,
) -> Result<MailProjects, AppError> {
    let input = json!({ "mail_id": mail_id, "project_id": project_id });
    bus::dispatch(&app, "add_related_project", input).await
}

#[tauri::command]
pub async fn remove_related_project(
    app: AppHandle,
    mail_id: String,
    project_id: String,
) -> Result<MailProjects, AppError> {
    let input = json!({ "mail_id": mail_id, "project_id": project_id });
    bus::dispatch(&app, "remove_related_project", input).await
}
