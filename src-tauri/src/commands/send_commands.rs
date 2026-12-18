//! メール送信 command（添付の選択と、dispatch バスへの受け渡し）。
//! 送信の本体は usecase::cases::send。

use serde::Serialize;
use tauri::State;
use tauri_plugin_dialog::DialogExt;

use crate::error::AppError;
use crate::state::{ApprovedAttachments, DbState, SecureStoreState};
use crate::usecase::cases::send::SendMailRequest;

/// `pick_attachment_files` が返す選択結果（表示名とサイズ込み）。
#[derive(Debug, Clone, Serialize)]
pub struct PickedAttachment {
    pub path: String,
    pub name: String,
    pub size: u64,
}

/// 添付ファイルをネイティブダイアログで選択させ、選択されたパスを
/// 送信許可リスト（`ApprovedAttachments`）へ登録して返す。
///
/// フロントから生パスを受け取る旧方式（`stat_file` + JS ダイアログ）は、
/// レンダラ侵害時に任意ファイルを添付・送出できたため、選択と許可の両方を
/// Rust 側で完結させる。キャンセル時は空リストを返す
#[tauri::command]
pub async fn pick_attachment_files(
    app: tauri::AppHandle,
    approved: State<'_, ApprovedAttachments>,
) -> Result<Vec<PickedAttachment>, AppError> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().pick_files(move |files| {
        let _ = tx.send(files);
    });
    let files = rx
        .await
        .map_err(|_| AppError::FileIo("添付ファイル選択ダイアログが中断されました".into()))?;
    let Some(files) = files else {
        return Ok(Vec::new());
    };

    let mut picked = Vec::with_capacity(files.len());
    for file in files {
        let path = file
            .into_path()
            .map_err(|e| AppError::FileIo(format!("選択パスの解決に失敗: {}", e)))?;
        let size = std::fs::metadata(&path).map(|m| m.len()).map_err(|e| {
            AppError::FileIo(format!(
                "ファイル情報の取得に失敗 {}: {}",
                path.display(),
                e
            ))
        })?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("attachment")
            .to_string();
        picked.push(PickedAttachment {
            path: path.to_string_lossy().to_string(),
            name,
            size,
        });
    }
    approved.approve(picked.iter().map(|p| p.path.clone()))?;
    Ok(picked)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn send_mail(
    registry: State<'_, crate::usecase::Registry>,
    state: State<'_, DbState>,
    secure_store: State<'_, SecureStoreState>,
    approved: State<'_, ApprovedAttachments>,
    pending: State<'_, crate::classifier::service::PendingClassifications>,
    batches: State<'_, crate::classifier::service::ClassifyBatches>,
    sync_locks: State<'_, crate::state::SyncLocks>,
    req: SendMailRequest,
) -> Result<(), AppError> {
    let ctx = crate::context::Ctx::new(&state, &secure_store, &pending, &batches, &sync_locks)
        .with_approved_attachments(&approved);
    let input = serde_json::to_value(&req)
        .map_err(|e| AppError::Validation(format!("failed to serialize send request: {e}")))?;
    crate::usecase::dispatch(&registry, "send_mail", input, &ctx).await?;
    Ok(())
}
