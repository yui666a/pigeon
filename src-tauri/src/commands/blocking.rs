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
/// WebView ごと固まるため、同期 command は許可リストにあるものに限る。
/// 引数の型だけを見る検査は、`AppHandle` 経由で State を引く本体を見逃す。
#[cfg(test)]
mod tests {
    /// DB・キーストア・block_on のいずれにも触れないことを確認済みの同期 command。
    const ALLOWED_SYNC: &[&str] = &["cancel_classification"];

    #[test]
    fn sync_commands_are_limited_to_the_allowlist() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/commands");
        let mut violations = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            // このファイル自身は検査用の文字列を含む
            if path.extension().is_none_or(|e| e != "rs") || path.ends_with("blocking.rs") {
                continue;
            }
            let src = std::fs::read_to_string(&path).unwrap();
            for chunk in src.split("#[tauri::command").skip(1) {
                let after_attr = chunk.split_once(']').map_or("", |(_, rest)| rest);
                let Some((_, decl)) = after_attr.split_once("fn ") else {
                    continue;
                };
                let head = after_attr.split("fn ").next().unwrap_or("");
                if head.contains("async") {
                    continue;
                }
                let name = decl.split('(').next().unwrap_or("").trim();
                if !ALLOWED_SYNC.contains(&name) {
                    violations.push(format!("{}: {name}", path.display()));
                }
            }
        }
        assert!(violations.is_empty(), "sync commands: {violations:#?}");
    }
}
