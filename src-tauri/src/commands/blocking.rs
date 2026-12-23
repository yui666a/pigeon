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

/// 同期の `#[tauri::command]` は UI スレッドで走る。DB やキーストアのロックを待つと
/// WebView ごと固まるため、それらを引数に取る command は `async fn` に限る。
/// 型検査では防げないので、ソースの文字列走査で検査する。
#[cfg(test)]
mod tests {
    #[test]
    fn sync_commands_do_not_take_db_or_secure_store() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/commands");
        let mut violations = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let src = std::fs::read_to_string(&path).unwrap();
            // テストモジュール以降はスキャンしない
            let src = src.split("#[cfg(test)]").next().unwrap();
            for chunk in src.split("#[tauri::command]").skip(1) {
                let sig = chunk.split('{').next().unwrap();
                if sig.contains("fn ")
                    && !sig.contains("async fn")
                    && (sig.contains("DbState") || sig.contains("SecureStoreState"))
                {
                    violations.push(format!("{}: {}", path.display(), sig.trim()));
                }
            }
        }
        assert!(violations.is_empty(), "sync commands: {violations:#?}");
    }
}
