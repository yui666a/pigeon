use tauri::{Manager, State};
use tauri_plugin_dialog::DialogExt;

use crate::classifier::factory::build_classifier;
use crate::db::{cloud_rules, directories, project_contexts, project_files};
use crate::error::AppError;
use crate::models::directory::{CloudRule, ProjectContext, ProjectDirectory, ProjectFile};
use crate::project_context::{self, RescanOutcome};
use crate::state::{ApprovedDirectories, DbState, SecureStoreState};
use rusqlite::Connection;

/// パスを検証して紐付ける（コマンド本体から分離してテスト可能に）。
/// `approved` に無いパスは紐付けない。紐付けたディレクトリの中身はスキャンされ、LLM へ
/// 送られうるため、レンダラが侵害されても利用者が選んでいない場所を対象にさせない。
pub(crate) fn validate_and_link(
    conn: &mut Connection,
    approved: &ApprovedDirectories,
    project_id: &str,
    path: &str,
) -> Result<ProjectDirectory, AppError> {
    if !approved.contains(path)? {
        return Err(AppError::Validation(format!(
            "許可されていないフォルダです（フォルダ選択ダイアログから選び直してください）: {}",
            path
        )));
    }
    if !std::path::Path::new(path).is_absolute() {
        return Err(AppError::DirectoryScan(format!(
            "absolute path required: {}",
            path
        )));
    }
    directories::link_directory(conn, project_id, path)
}

pub(crate) fn apply_cloud_rule(
    conn: &Connection,
    directory_id: &str,
    scope: &str,
    relative_path: &str,
    allow: Option<bool>,
) -> Result<(), AppError> {
    let tx = conn.unchecked_transaction()?;
    match allow {
        Some(allow) => cloud_rules::set_rule(&tx, directory_id, scope, relative_path, allow)?,
        None => cloud_rules::delete_rule(&tx, directory_id, scope, relative_path)?,
    }
    crate::db::project_contexts::mark_cloud_digest_stale_for_directory(&tx, directory_id)?;
    tx.commit()?;
    Ok(())
}

/// 案件フォルダをネイティブダイアログで選ばせ、選ばれたパスを紐付けの許可リスト
/// （`ApprovedDirectories`）へ登録して返す。キャンセルなら None。
#[tauri::command]
pub async fn pick_project_directory(
    app: tauri::AppHandle,
    approved: State<'_, ApprovedDirectories>,
) -> Result<Option<String>, AppError> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut dialog = app.dialog().file().set_title("案件フォルダを選択");
    if let Some(window) = app.get_webview_window("main") {
        dialog = dialog.set_parent(&window);
    }
    dialog.pick_folder(move |folder| {
        let _ = tx.send(folder);
    });
    let Some(folder) = rx
        .await
        .map_err(|_| AppError::FileIo("フォルダ選択ダイアログが中断されました".into()))?
    else {
        return Ok(None);
    };
    let path = folder
        .into_path()
        .map_err(|e| AppError::FileIo(format!("選択パスの解決に失敗: {}", e)))?
        .to_string_lossy()
        .into_owned();
    approved.approve(path.clone())?;
    Ok(Some(path))
}

#[tauri::command]
pub fn link_project_directory(
    db: State<DbState>,
    approved: State<ApprovedDirectories>,
    project_id: String,
    path: String,
) -> Result<ProjectDirectory, AppError> {
    db.with_conn_mut(|conn| validate_and_link(conn, &approved, &project_id, &path))
}

#[tauri::command]
pub fn unlink_project_directory(db: State<DbState>, project_id: String) -> Result<(), AppError> {
    db.with_conn(|conn| directories::unlink_directory(conn, &project_id))
}

#[tauri::command]
pub fn get_project_directory(
    db: State<DbState>,
    project_id: String,
) -> Result<Option<ProjectDirectory>, AppError> {
    db.with_conn(|conn| directories::get_directory_by_project(conn, &project_id))
}

#[tauri::command]
pub async fn rescan_project_directory(
    db: State<'_, DbState>,
    secure_store: State<'_, SecureStoreState>,
    project_id: String,
) -> Result<RescanOutcome, AppError> {
    let classifier = build_classifier(&db, secure_store.get()?)?;
    project_context::rescan_project(&db.0, classifier.as_ref(), &project_id).await
}

#[tauri::command]
pub fn list_project_files(
    db: State<DbState>,
    directory_id: String,
) -> Result<Vec<ProjectFile>, AppError> {
    db.with_conn(|conn| project_files::list_files(conn, &directory_id))
}

#[tauri::command]
pub fn set_cloud_rule(
    db: State<DbState>,
    directory_id: String,
    scope: String,
    relative_path: String,
    allow: Option<bool>,
) -> Result<(), AppError> {
    db.with_conn(|conn| apply_cloud_rule(conn, &directory_id, &scope, &relative_path, allow))
}

#[tauri::command]
pub fn get_cloud_rules(
    db: State<DbState>,
    directory_id: String,
) -> Result<Vec<CloudRule>, AppError> {
    db.with_conn(|conn| cloud_rules::list_rules(conn, &directory_id))
}

#[tauri::command]
pub fn set_allow_cloud_context(
    db: State<DbState>,
    project_id: String,
    allow: bool,
) -> Result<(), AppError> {
    db.with_conn(|conn| project_contexts::set_allow_cloud_context(conn, &project_id, allow))
}

#[tauri::command]
pub fn get_project_context(
    db: State<DbState>,
    project_id: String,
) -> Result<Option<ProjectContext>, AppError> {
    db.with_conn(|conn| project_contexts::get_context(conn, &project_id))
}

#[cfg(test)]
mod tests {
    use crate::db::{cloud_rules, directories};
    use crate::error::AppError;
    use crate::state::ApprovedDirectories;
    use crate::test_helpers::setup_db;

    #[test]
    fn test_set_cloud_rule_none_deletes() {
        let mut conn = setup_db();
        conn.execute(
            "INSERT INTO projects (id, account_id, name) VALUES ('p1', 'acc1', 'P')",
            [],
        )
        .unwrap();
        let dir = directories::link_directory(&mut conn, "p1", "/tmp/x").unwrap();

        super::apply_cloud_rule(&conn, &dir.id, "file", "a.txt", Some(true)).unwrap();
        assert_eq!(cloud_rules::list_rules(&conn, &dir.id).unwrap().len(), 1);

        super::apply_cloud_rule(&conn, &dir.id, "file", "a.txt", None).unwrap();
        assert!(cloud_rules::list_rules(&conn, &dir.id).unwrap().is_empty());
    }

    #[test]
    fn test_changing_cloud_rule_makes_cloud_digest_stale() {
        // 許可を取り消したファイルの内容が、作り直すまでクラウドへ注入され続けないようにする
        use crate::db::project_contexts::{get_context, set_digest_policy, DIGEST_CLOUD};
        let mut conn = setup_db();
        conn.execute(
            "INSERT INTO projects (id, account_id, name) VALUES ('p1', 'acc1', 'P')",
            [],
        )
        .unwrap();
        let dir = directories::link_directory(&mut conn, "p1", "/tmp/x").unwrap();
        set_digest_policy(&conn, "p1", Some(DIGEST_CLOUD)).unwrap();

        super::apply_cloud_rule(&conn, &dir.id, "file", "a.txt", Some(false)).unwrap();

        let ctx = get_context(&conn, "p1").unwrap().unwrap();
        assert_eq!(ctx.digest_policy.as_deref(), Some("stale"));
    }

    #[test]
    fn test_relinking_or_unlinking_makes_digest_stale() {
        // 連携の付け替え・解除で許可ルールは消える（CASCADE）。前のダイジェストを
        // クラウドへ注入し続けない
        use crate::db::project_contexts::{get_context, set_digest_policy, DIGEST_CLOUD};
        let mut conn = setup_db();
        conn.execute(
            "INSERT INTO projects (id, account_id, name) VALUES ('p1', 'acc1', 'P')",
            [],
        )
        .unwrap();
        directories::link_directory(&mut conn, "p1", "/tmp/x").unwrap();
        let policy =
            |conn: &rusqlite::Connection| get_context(conn, "p1").unwrap().unwrap().digest_policy;

        set_digest_policy(&conn, "p1", Some(DIGEST_CLOUD)).unwrap();
        directories::link_directory(&mut conn, "p1", "/tmp/y").unwrap();
        assert_eq!(policy(&conn).as_deref(), Some("stale"));

        set_digest_policy(&conn, "p1", Some(DIGEST_CLOUD)).unwrap();
        directories::unlink_directory(&conn, "p1").unwrap();
        assert_eq!(policy(&conn).as_deref(), Some("stale"));
    }

    #[test]
    fn test_link_rejects_a_directory_not_picked_in_the_dialog() {
        let mut conn = setup_db();
        let result = super::validate_and_link(
            &mut conn,
            &ApprovedDirectories::default(),
            "p1",
            "/Users/someone/.ssh",
        );
        assert!(matches!(result, Err(AppError::Validation(_))));
    }

    #[test]
    fn test_link_validates_path_is_absolute() {
        let mut conn = setup_db();
        conn.execute(
            "INSERT INTO projects (id, account_id, name) VALUES ('p1', 'acc1', 'P')",
            [],
        )
        .unwrap();
        let approved = ApprovedDirectories::default();
        approved.approve("relative/path".into()).unwrap();
        let result = super::validate_and_link(&mut conn, &approved, "p1", "relative/path");
        assert!(result.is_err(), "相対パスは拒否する");
    }
}
