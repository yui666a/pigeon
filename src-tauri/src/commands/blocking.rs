//! ブロッキング処理を command から切り離して実行する（ADR 0006 決定 2）。

use tauri::AppHandle;

use crate::error::AppError;

/// SecureStore（Stronghold）や重い DB 処理をブロッキング用スレッドで実行する。
/// 同期 command に置くと WebView が固まり、async command にそのまま置くと
/// tokio のワーカーを塞ぐ。managed State の参照は `'static` でなくスレッドへ渡せないため、
/// 代わりに AppHandle を渡してスレッド側で State を引く。
pub(crate) async fn run_blocking<T: Send + 'static>(
    app: AppHandle,
    f: impl FnOnce(&AppHandle) -> Result<T, AppError> + Send + 'static,
) -> Result<T, AppError> {
    tauri::async_runtime::spawn_blocking(move || f(&app))
        .await
        .map_err(|e| AppError::BackgroundTask(e.to_string()))?
}
