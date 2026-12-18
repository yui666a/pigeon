//! GUI の起動直後にバックグラウンドで走らせるタスク。
//!
//! どれも失敗してもアプリは動き続けるが、黙って打ち切ると「新着を検知しない」
//! 「案件フォルダの変更が反映されない」の原因が分からなくなるため、必ず警告ログを残す。

use tauri::{AppHandle, Manager};

use crate::db::accounts;
use crate::error::AppError;
use crate::state::{DbState, SecureStoreState};
use crate::{embedding, mail_sync, project_context};

/// 起動時タスクをすべて開始する（ウィンドウの表示を待たせない）。
pub fn spawn_tasks(app: &AppHandle) {
    tauri::async_runtime::spawn(warm_secure_store(app.clone()));
    tauri::async_runtime::spawn(watch_all_inboxes(app.clone()));
    tauri::async_runtime::spawn(rescan_linked_directories(app.clone()));
    // Ollama 停止中でも起動は妨げない（エラーは pass 側がログに残す）
    embedding::worker::spawn_embedding_pass(app, |_done, _total| {});
}

/// SecureStore をバックグラウンドで温めておく（ADR 0006 決定 1）。
///
/// 遅延初期化は起動ブロックを解消するが、コスト自体は初回の秘密情報
/// アクセス時へ移動するだけである。ウィンドウ表示後にここで先回りして
/// 初期化しておくことで、最初の sync_account でも待たされにくくする。
///
/// 初期化は SecureStoreState 内で直列化されるため、warming 中に
/// ユーザー操作が来ても二重初期化にはならない（後続は同じ実体を共有する）。
/// 失敗してもアプリは動き続ける: 失敗は記憶されないので、次に秘密情報が
/// 必要になった時点で再試行され、そこで明示的なエラーとして表面化する。
///
/// ProcessLock: このタスクは GUI プロセス内で走り、`lib.rs` の run() の
/// `_process_lock` が生きている間しか実行されない（Builder::run() が
/// イベントループ終了まで戻らないため）。よって warming が
/// Stronghold を開く時点で必ず排他ロックを保持している。
async fn warm_secure_store(app: AppHandle) {
    // ブロッキングな scrypt を非同期ランタイムのワーカー上で走らせない
    let _ = tauri::async_runtime::spawn_blocking(move || {
        if let Err(e) = app.state::<SecureStoreState>().get() {
            eprintln!("[warn] secure store: 事前初期化に失敗しました（次回アクセス時に再試行します）: {e}");
        }
    })
    .await;
}

/// 全アカウントの IMAP IDLE 監視を開始する（スペック 2026-07-12-imap-idle-design.md）。
async fn watch_all_inboxes(app: AppHandle) {
    match app.state::<DbState>().with_conn(accounts::list_accounts) {
        Ok(accounts) => {
            for account in accounts {
                mail_sync::idle::start_watching(&app, &account.id);
            }
        }
        Err(e) => eprintln!("[warn] idle: failed to list accounts: {e}"),
    }
}

/// 案件に紐付いたディレクトリをすべて再スキャンする（スペック§4）。
async fn rescan_linked_directories(app: AppHandle) {
    let result: Result<(), AppError> = project_context::rescan_all_linked(
        &app.state::<DbState>(),
        &app.state::<SecureStoreState>(),
    )
    .await;
    if let Err(e) = result {
        eprintln!("[warn] startup scan: skipped: {e}");
    }
}
