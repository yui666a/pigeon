use serde_json::json;
use tauri::AppHandle;

use crate::commands::bus;
use crate::error::AppError;
use crate::usecase::cases::remote_image::FetchedImage;

/// 外部画像をユーザーの明示操作（「画像を表示」）でのみ取得する。
/// 処理本体は usecase/cases/remote_image.rs。
#[tauri::command]
pub async fn fetch_external_images(
    app: AppHandle,
    urls: Vec<String>,
) -> Result<Vec<FetchedImage>, AppError> {
    bus::dispatch(&app, "fetch_external_images", json!({ "urls": urls })).await
}
