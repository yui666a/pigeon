use tauri::State;

use crate::classifier::service::{ClassifyBatches, PendingClassifications};
use crate::context::Ctx;
use crate::error::AppError;
use crate::state::{DbState, SecureStoreState, SyncLocks};
use crate::usecase::{dispatch, Registry};

/// メールのスター/フラグ（\Flagged）を設定する。dispatch バス経由（ADR 0004 D1）。
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn set_flagged(
    registry: State<'_, Registry>,
    state: State<'_, DbState>,
    secure_store: State<'_, SecureStoreState>,
    pending: State<'_, PendingClassifications>,
    batches: State<'_, ClassifyBatches>,
    sync_locks: State<'_, SyncLocks>,
    account_id: String,
    mail_id: String,
    flagged: bool,
) -> Result<(), AppError> {
    let ctx = Ctx::new(&state, &secure_store, &pending, &batches, &sync_locks);
    dispatch(
        &registry,
        "set_flagged",
        serde_json::json!({ "account_id": account_id, "mail_id": mail_id, "flagged": flagged }),
        &ctx,
    )
    .await?;
    Ok(())
}

/// メールを未読に戻す。dispatch バス経由。
#[allow(clippy::too_many_arguments)] // Tauri の State 注入が引数の大半を占める
#[tauri::command]
pub async fn mark_unread(
    registry: State<'_, Registry>,
    state: State<'_, DbState>,
    secure_store: State<'_, SecureStoreState>,
    pending: State<'_, PendingClassifications>,
    batches: State<'_, ClassifyBatches>,
    sync_locks: State<'_, SyncLocks>,
    account_id: String,
    mail_id: String,
) -> Result<(), AppError> {
    let ctx = Ctx::new(&state, &secure_store, &pending, &batches, &sync_locks);
    dispatch(
        &registry,
        "mark_unread",
        serde_json::json!({ "account_id": account_id, "mail_id": mail_id }),
        &ctx,
    )
    .await?;
    Ok(())
}
