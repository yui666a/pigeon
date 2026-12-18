use tauri::State;

use crate::classifier::service::{ClassifyBatches, PendingClassifications};
use crate::context::Ctx;
use crate::error::AppError;
use crate::state::{DbState, SecureStoreState, SyncLocks};
use crate::usecase::{dispatch, BulkResult, Registry};

/// 複数メールを一括削除する。dispatch バス経由（1件でもサーバー削除を伴えば
/// Sensitive）。処理本体は BulkDeleteMailsUseCase（usecase/cases/mailbox.rs）。
#[allow(clippy::too_many_arguments)] // Tauri の State 注入が引数の大半を占める
#[tauri::command]
pub async fn bulk_delete_mails(
    registry: State<'_, Registry>,
    state: State<'_, DbState>,
    secure_store: State<'_, SecureStoreState>,
    pending: State<'_, PendingClassifications>,
    batches: State<'_, ClassifyBatches>,
    sync_locks: State<'_, SyncLocks>,
    account_id: String,
    mail_ids: Vec<String>,
) -> Result<BulkResult, AppError> {
    let ctx = Ctx::new(&state, &secure_store, &pending, &batches, &sync_locks);
    let out = dispatch(
        &registry,
        "bulk_delete_mails",
        serde_json::json!({ "account_id": account_id, "mail_ids": mail_ids }),
        &ctx,
    )
    .await?;
    serde_json::from_value(out)
        .map_err(|e| AppError::Validation(format!("unexpected bulk output: {e}")))
}

/// 複数メールを一括アーカイブする。dispatch バス経由（1件でもサーバー反映を
/// 伴えば Sensitive）。処理本体は BulkArchiveMailsUseCase。
#[allow(clippy::too_many_arguments)] // Tauri の State 注入が引数の大半を占める
#[tauri::command]
pub async fn bulk_archive_mails(
    registry: State<'_, Registry>,
    state: State<'_, DbState>,
    secure_store: State<'_, SecureStoreState>,
    pending: State<'_, PendingClassifications>,
    batches: State<'_, ClassifyBatches>,
    sync_locks: State<'_, SyncLocks>,
    account_id: String,
    mail_ids: Vec<String>,
) -> Result<BulkResult, AppError> {
    let ctx = Ctx::new(&state, &secure_store, &pending, &batches, &sync_locks);
    let out = dispatch(
        &registry,
        "bulk_archive_mails",
        serde_json::json!({ "account_id": account_id, "mail_ids": mail_ids }),
        &ctx,
    )
    .await?;
    serde_json::from_value(out)
        .map_err(|e| AppError::Validation(format!("unexpected bulk output: {e}")))
}

/// 複数メールを一括で案件へ割り当てる。dispatch バス経由（Reversible + 監査）。
/// 処理本体は BulkMoveMailsUseCase（usecase/cases/assign.rs）。
#[allow(clippy::too_many_arguments)] // Tauri の State 注入が引数の大半を占める
#[tauri::command]
pub async fn bulk_move_mails(
    registry: State<'_, Registry>,
    state: State<'_, DbState>,
    secure_store: State<'_, SecureStoreState>,
    pending: State<'_, PendingClassifications>,
    batches: State<'_, ClassifyBatches>,
    sync_locks: State<'_, SyncLocks>,
    mail_ids: Vec<String>,
    project_id: String,
) -> Result<BulkResult, AppError> {
    let ctx = Ctx::new(&state, &secure_store, &pending, &batches, &sync_locks);
    let out = dispatch(
        &registry,
        "bulk_move_mails",
        serde_json::json!({ "mail_ids": mail_ids, "project_id": project_id }),
        &ctx,
    )
    .await?;
    serde_json::from_value(out)
        .map_err(|e| AppError::Validation(format!("unexpected bulk output: {e}")))
}
