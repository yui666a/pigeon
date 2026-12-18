//! UI の command から dispatch バスを呼ぶ入口。

use serde::de::DeserializeOwned;
use serde_json::Value;
use tauri::{AppHandle, Manager};

use crate::classifier::service::{ClassifyBatches, PendingClassifications};
use crate::context::Ctx;
use crate::error::AppError;
use crate::state::{ApprovedDirectories, DbState, SecureStoreState, SyncLocks};
use crate::usecase::{self, Registry};

/// UI の driver として use case を実行する。`Ctx` に要る State は `AppHandle` から引くので、
/// command は自分の引数だけを受け取ればよい。
pub(crate) async fn dispatch<T: DeserializeOwned>(
    app: &AppHandle,
    name: &str,
    input: Value,
) -> Result<T, AppError> {
    let (registry, db, secure_store) = (
        app.state::<Registry>(),
        app.state::<DbState>(),
        app.state::<SecureStoreState>(),
    );
    let (pending, batches, sync_locks) = (
        app.state::<PendingClassifications>(),
        app.state::<ClassifyBatches>(),
        app.state::<SyncLocks>(),
    );
    let progress = crate::TauriProgressSink::new(app.clone());
    let approved_directories = app.state::<ApprovedDirectories>();
    let ctx = Ctx::new(&db, &secure_store, &pending, &batches, &sync_locks)
        .with_approved_directories(&approved_directories)
        .with_progress(&progress);
    let out = usecase::dispatch(&registry, name, input, &ctx).await?;
    serde_json::from_value(out)
        .map_err(|e| AppError::Validation(format!("unexpected {name} output: {e}")))
}
