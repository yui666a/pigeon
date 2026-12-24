use tauri::{AppHandle, Emitter, Manager, State};

use crate::classifier::service::{ClassifyBatches, PendingClassifications};
use crate::commands::blocking::run_blocking;
use crate::commands::bus;
use crate::context::Ctx;
use crate::usecase::cases::sync::BackfillOutcome;
use crate::usecase::{dispatch, Registry};

use crate::db::mails;
use crate::error::AppError;
use crate::models::mail::{ThreadPage, UnreadCounts};
use crate::state::{DbState, SecureStoreState, SyncLocks};

/// embed-progress イベントの payload（同期後に走る埋め込みパスの進捗）
#[derive(Clone, serde::Serialize)]
struct EmbedProgressEvent {
    done: u64,
    total: u64,
}

/// 同期成功後に埋め込みキューの消化パスを1回 spawn する。
/// 多重起動は EmbeddingRunGuard で防ぐ（起動時パスと排他）。
/// Ollama 接続エラーは run_embedding_pass 内で Ok 打ち切りになるため、
/// ここではエラーを飲み込んで eprintln! するだけで良い（共通処理は
/// embedding::worker::spawn_embedding_pass に集約）。
fn spawn_embedding_pass(app: &AppHandle) {
    let app_handle = app.clone();
    crate::embedding::worker::spawn_embedding_pass(app, move |done, total| {
        let _ = app_handle.emit("embed-progress", EmbedProgressEvent { done, total });
    });
}

/// アカウントを同期する。dispatch バス経由（多重起動ガードと進捗送出は
/// use case 側）。埋め込みパスの起動だけは AppHandle 依存のためここに残す。
#[allow(clippy::too_many_arguments)] // Tauri の State 注入が引数の大半を占める
#[tauri::command]
pub async fn sync_account(
    app: AppHandle,
    registry: State<'_, Registry>,
    state: State<'_, DbState>,
    secure_store: State<'_, SecureStoreState>,
    pending: State<'_, PendingClassifications>,
    batches: State<'_, ClassifyBatches>,
    sync_locks: State<'_, SyncLocks>,
    account_id: String,
    notify_new_mail: Option<bool>,
) -> Result<u32, AppError> {
    let sink = crate::TauriProgressSink::new(app.clone());
    let ctx = Ctx::new(&state, &secure_store, &pending, &batches, &sync_locks).with_progress(&sink);
    let out = dispatch(
        &registry,
        "sync_account",
        serde_json::json!({
            "account_id": account_id,
            "notify_new_mail": notify_new_mail.unwrap_or(false),
        }),
        &ctx,
    )
    .await?;
    let count: u32 = serde_json::from_value(out)
        .map_err(|e| AppError::Validation(format!("unexpected sync_account output: {e}")))?;
    // 新規取り込みメールをチャンク化・埋め込みするパスを非同期で開始する
    // （検索索引の更新。同期そのものの成否・速度には影響させない）。
    // AppHandle 依存なので use case ではなく GUI プロセス側に残す。
    //
    // 0 件なら起動しない: use case は同期が進行中のとき Ok(0) を返すため、
    // 無条件に呼ぶと多重クリックのたびに空振りのパスが走る
    // （EmbeddingRunGuard が実行中なら弾くが、空いていれば起動してしまう）。
    if count > 0 {
        spawn_embedding_pass(&app);
    }
    Ok(count)
}

/// 手元で最も古いメール（INBOX）より前のメールを、最大 limit 件までサーバーから取得する。
/// 処理本体は BackfillAccountUseCase（usecase/cases/sync.rs）。
#[tauri::command]
pub async fn backfill_account(
    app: AppHandle,
    account_id: String,
    limit: u32,
) -> Result<BackfillOutcome, AppError> {
    let input = serde_json::json!({ "account_id": account_id, "limit": limit });
    bus::dispatch(&app, "backfill_account", input).await
}

/// メールを既読にする。DB は即時更新し、IMAP への \Seen 反映は
/// バックグラウンドでベストエフォート実行する（失敗してもエラーにしない。
/// サーバー側の状態は次回同期のフラグ再同期で収束する）。
#[tauri::command]
pub async fn mark_read(
    registry: State<'_, Registry>,
    state: State<'_, DbState>,
    secure_store: State<'_, SecureStoreState>,
    pending: State<'_, PendingClassifications>,
    batches: State<'_, ClassifyBatches>,
    sync_locks: State<'_, SyncLocks>,
    mail_id: String,
) -> Result<(), AppError> {
    let ctx = Ctx::new(&state, &secure_store, &pending, &batches, &sync_locks);
    dispatch(
        &registry,
        "mark_read",
        serde_json::json!({ "mail_id": mail_id }),
        &ctx,
    )
    .await?;
    Ok(())
}

/// メールを削除する（単体）。dispatch バス経由（プラン依存 Risk + 監査）。
#[tauri::command]
pub async fn delete_mail(
    registry: State<'_, Registry>,
    state: State<'_, DbState>,
    secure_store: State<'_, SecureStoreState>,
    pending: State<'_, PendingClassifications>,
    batches: State<'_, ClassifyBatches>,
    sync_locks: State<'_, SyncLocks>,
    mail_id: String,
) -> Result<(), AppError> {
    let ctx = Ctx::new(&state, &secure_store, &pending, &batches, &sync_locks);
    dispatch(
        &registry,
        "delete_mail",
        serde_json::json!({ "mail_id": mail_id }),
        &ctx,
    )
    .await?;
    Ok(())
}

/// メールをアーカイブする（単体）。dispatch バス経由（プラン依存 Risk + 監査）。
#[tauri::command]
pub async fn archive_mail(
    registry: State<'_, Registry>,
    state: State<'_, DbState>,
    secure_store: State<'_, SecureStoreState>,
    pending: State<'_, PendingClassifications>,
    batches: State<'_, ClassifyBatches>,
    sync_locks: State<'_, SyncLocks>,
    mail_id: String,
) -> Result<(), AppError> {
    let ctx = Ctx::new(&state, &secure_store, &pending, &batches, &sync_locks);
    dispatch(
        &registry,
        "archive_mail",
        serde_json::json!({ "mail_id": mail_id }),
        &ctx,
    )
    .await?;
    Ok(())
}

/// メールをアーカイブ解除する（folder を 'INBOX' に戻す）。
/// v1 ではローカル更新のみ: アーカイブ時に COPY 先の UID（COPYUID）を保存して
/// おらずサーバー上のメールを特定できないため、サーバー反映は行わない
/// （設計書「アーカイブ解除」参照。サーバー側はアーカイブ済みのまま残る）。
#[tauri::command]
pub async fn unarchive_mail(
    registry: State<'_, Registry>,
    state: State<'_, DbState>,
    secure_store: State<'_, SecureStoreState>,
    pending: State<'_, PendingClassifications>,
    batches: State<'_, ClassifyBatches>,
    sync_locks: State<'_, SyncLocks>,
    mail_id: String,
) -> Result<(), AppError> {
    let ctx = Ctx::new(&state, &secure_store, &pending, &batches, &sync_locks);
    dispatch(
        &registry,
        "unarchive_mail",
        serde_json::json!({ "mail_id": mail_id }),
        &ctx,
    )
    .await?;
    Ok(())
}

/// プロジェクト毎 + 未分類の未読件数を返す（INBOX のみ対象）。
#[tauri::command]
pub async fn get_unread_counts(
    registry: State<'_, Registry>,
    state: State<'_, DbState>,
    secure_store: State<'_, SecureStoreState>,
    pending: State<'_, PendingClassifications>,
    batches: State<'_, ClassifyBatches>,
    sync_locks: State<'_, SyncLocks>,
    account_id: String,
) -> Result<UnreadCounts, AppError> {
    let ctx = Ctx::new(&state, &secure_store, &pending, &batches, &sync_locks);
    let out = dispatch(
        &registry,
        "get_unread_counts",
        serde_json::json!({ "account_id": account_id }),
        &ctx,
    )
    .await?;
    serde_json::from_value(out)
        .map_err(|e| AppError::Validation(format!("unexpected get_unread_counts output: {e}")))
}

/// デスクトップ通知の件名プレビュー用に、直近の未読メール件名を返す
/// （2026-07-12-desktop-notification-design.md「v2: 通知の強化」）。
#[tauri::command]
pub async fn get_recent_unread_subjects(
    app: AppHandle,
    account_id: String,
    limit: u32,
) -> Result<Vec<String>, AppError> {
    run_blocking(app, move |app| {
        app.state::<DbState>()
            .with_conn(|conn| mails::get_recent_unread_subjects(conn, &account_id, limit))
    })
    .await
}

// dispatch 経由の command は State 6 個の注入で既に上限に達しており、
// ドメイン引数（account_id / folder / limit / offset）を足すと超える
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn get_threads(
    registry: State<'_, Registry>,
    state: State<'_, DbState>,
    secure_store: State<'_, SecureStoreState>,
    pending: State<'_, PendingClassifications>,
    batches: State<'_, ClassifyBatches>,
    sync_locks: State<'_, SyncLocks>,
    account_id: String,
    folder: String,
    limit: Option<usize>,
    offset: Option<usize>,
) -> Result<ThreadPage, AppError> {
    let ctx = Ctx::new(&state, &secure_store, &pending, &batches, &sync_locks);
    let out = dispatch(
        &registry,
        "get_threads",
        serde_json::json!({
            "account_id": account_id,
            "folder": folder,
            "limit": limit,
            "offset": offset,
        }),
        &ctx,
    )
    .await?;
    serde_json::from_value(out)
        .map_err(|e| AppError::Validation(format!("unexpected get_threads output: {e}")))
}

// dispatch 経由の command は State 6 個の注入で既に上限に達しており、
// ドメイン引数（project_id / limit / offset）を足すと超える
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn get_threads_by_project(
    registry: State<'_, Registry>,
    state: State<'_, DbState>,
    secure_store: State<'_, SecureStoreState>,
    pending: State<'_, PendingClassifications>,
    batches: State<'_, ClassifyBatches>,
    sync_locks: State<'_, SyncLocks>,
    project_id: String,
    limit: Option<usize>,
    offset: Option<usize>,
    unread_only: Option<bool>,
) -> Result<ThreadPage, AppError> {
    let ctx = Ctx::new(&state, &secure_store, &pending, &batches, &sync_locks);
    let out = dispatch(
        &registry,
        "get_threads_by_project",
        serde_json::json!({
            "project_id": project_id,
            "limit": limit,
            "offset": offset,
            "unread_only": unread_only,
        }),
        &ctx,
    )
    .await?;
    serde_json::from_value(out)
        .map_err(|e| AppError::Validation(format!("unexpected get_threads_by_project output: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{assignments, projects};
    use crate::models::project::CreateProjectRequest;
    use crate::test_helpers::{make_mail, setup_db};

    #[test]
    fn test_get_threads_groups_by_reply() {
        let conn = setup_db();
        let m1 = make_mail("m1", "<msg1@ex.com>", "Hello", "2026-04-13T10:00:00");
        let mut m2 = make_mail("m2", "<msg2@ex.com>", "Re: Hello", "2026-04-13T11:00:00");
        m2.in_reply_to = Some("<msg1@ex.com>".into());
        mails::insert_mail(&conn, &m1).unwrap();
        mails::insert_mail(&conn, &m2).unwrap();

        let threads = mails::get_thread_page_by_account(&conn, "acc1", "INBOX", 100, 0)
            .unwrap()
            .threads;
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].mail_count, 2);
    }

    #[test]
    fn test_get_threads_empty_account() {
        let conn = setup_db();
        let threads = mails::get_thread_page_by_account(&conn, "acc1", "INBOX", 100, 0)
            .unwrap()
            .threads;
        assert!(threads.is_empty());
    }

    #[test]
    fn test_get_threads_by_project_builds_threads() {
        let conn = setup_db();
        let m1 = make_mail("m1", "<msg1@ex.com>", "Deal", "2026-04-13T10:00:00");
        let mut m2 = make_mail("m2", "<msg2@ex.com>", "Re: Deal", "2026-04-13T11:00:00");
        m2.in_reply_to = Some("<msg1@ex.com>".into());
        mails::insert_mail(&conn, &m1).unwrap();
        mails::insert_mail(&conn, &m2).unwrap();

        let req = CreateProjectRequest {
            account_id: "acc1".into(),
            name: "Proj".into(),
            description: None,
            color: None,
            parent_id: None,
        };
        let proj = projects::insert_project(&conn, &req).unwrap();
        assignments::assign_mail(&conn, "m1", &proj.id, "ai", Some(0.9)).unwrap();
        assignments::assign_mail(&conn, "m2", &proj.id, "ai", Some(0.85)).unwrap();

        let threads = mails::get_thread_page_by_project(&conn, &proj.id, 100, 0, false)
            .unwrap()
            .threads;
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].mail_count, 2);
    }

    #[test]
    fn test_get_threads_by_project_empty() {
        let conn = setup_db();
        let req = CreateProjectRequest {
            account_id: "acc1".into(),
            name: "Empty".into(),
            description: None,
            color: None,
            parent_id: None,
        };
        let proj = projects::insert_project(&conn, &req).unwrap();
        let threads = mails::get_thread_page_by_project(&conn, &proj.id, 100, 0, false)
            .unwrap()
            .threads;
        assert!(threads.is_empty());
    }
}
