//! 添付ファイルのオンデマンド取得・保存コマンド。
//! 設計: docs/archive/specs/2026-07-12-attachment-download-design.md

use std::path::Path;

use serde_json::json;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;

use crate::commands::bus;
use crate::db::attachments;
use crate::error::AppError;
use crate::models::attachment::Attachment;
use crate::state::DbState;

/// 保存先パスの防御的検証。保存先はバックエンドが開くダイアログで選ばれるため
/// 通常はすべて満たすが、書き込み直前の不変条件として明示的に検証する。
/// - 絶対パスであること（`..` / `.` セグメントを含まない）
/// - 親ディレクトリが実在すること
/// - 既存のディレクトリ・シンボリックリンクを上書きしないこと
pub(crate) fn validate_save_dest(dest: &Path) -> Result<(), AppError> {
    use std::path::Component;

    if !dest.is_absolute() {
        return Err(AppError::Validation(format!(
            "Save destination must be an absolute path: {}",
            dest.display()
        )));
    }
    if dest
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(AppError::Validation(format!(
            "Save destination must not contain '..' or '.' segments: {}",
            dest.display()
        )));
    }
    let parent = dest.parent().ok_or_else(|| {
        AppError::Validation(format!(
            "Save destination has no parent directory: {}",
            dest.display()
        ))
    })?;
    if !parent.is_dir() {
        return Err(AppError::Validation(format!(
            "Save destination directory does not exist: {}",
            parent.display()
        )));
    }
    // symlink_metadata はリンク自体を見る（存在しなければ Err → 新規作成なのでOK）
    if let Ok(meta) = std::fs::symlink_metadata(dest) {
        if meta.is_dir() {
            return Err(AppError::Validation(format!(
                "Save destination is a directory: {}",
                dest.display()
            )));
        }
        if meta.file_type().is_symlink() {
            return Err(AppError::Validation(format!(
                "Save destination is a symlink: {}",
                dest.display()
            )));
        }
    }
    Ok(())
}

/// キャッシュファイルを保存先へコピーする
pub(crate) fn copy_attachment_to(attachment: &Attachment, dest: &Path) -> Result<(), AppError> {
    let src = attachment
        .file_path
        .as_deref()
        .filter(|p| Path::new(p).is_file())
        .ok_or_else(|| AppError::AttachmentCacheMissing(attachment.filename.clone()))?;
    std::fs::copy(src, dest)
        .map_err(|e| AppError::FileIo(format!("Failed to save attachment: {}", e)))?;
    #[cfg(target_os = "macos")]
    mark_quarantined(dest);
    Ok(())
}

/// ダウンロードしたファイルの印（com.apple.quarantine）を付け、開くときに Gatekeeper の
/// 検査を通らせる。Info.plist の LSFileQuarantineEnabled を使わないのは、DB や案件
/// ディレクトリの PIGEON-CONTEXT.md など、アプリが書くすべてのファイルに付くため。
/// 拡張属性を持てないボリュームもあるので、失敗しても保存は成功とする。
#[cfg(target_os = "macos")]
fn mark_quarantined(path: &Path) {
    // 書式は「フラグ;時刻(16進の UNIX 秒);アプリ名;」。0081 はブラウザのダウンロードと同じ値
    let value = format!("0081;{:08x};Pigeon;", chrono::Utc::now().timestamp());
    if let Err(e) = xattr::set(path, "com.apple.quarantine", value.as_bytes()) {
        eprintln!("[warn] failed to quarantine the saved attachment: {e}");
    }
}

/// メールの添付一覧を返す。処理本体は ListAttachmentsUseCase（usecase/cases/attachment.rs）。
#[tauri::command]
pub async fn list_attachments(
    app: AppHandle,
    mail_id: String,
) -> Result<Vec<Attachment>, AppError> {
    bus::dispatch(&app, "list_attachments", json!({ "mail_id": mail_id })).await
}

/// キャッシュ済みの添付ファイルを保存する。保存先はバックエンドで開く
/// ネイティブの保存ダイアログでユーザーが選択したパスに限定し、
/// IPC 境界からは保存先パスを受け取らない（任意パス書き込みの防止）。
/// 戻り値: 保存したら true、ユーザーがキャンセルしたら false。
#[tauri::command]
pub async fn save_attachment(
    app: AppHandle,
    state: State<'_, DbState>,
    attachment_id: String,
) -> Result<bool, AppError> {
    let attachment = state.with_conn(|conn| attachments::get_by_id(conn, &attachment_id))?;

    let mut dialog = app.dialog().file().set_file_name(&attachment.filename);
    if let Some(window) = app.get_webview_window("main") {
        dialog = dialog.set_parent(&window);
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    dialog.save_file(move |picked| {
        // 受信側が先に破棄された場合のみ失敗するため、送信結果は無視してよい
        let _ = tx.send(picked);
    });
    let Some(picked) = rx
        .await
        .map_err(|e| AppError::FileIo(format!("Save dialog was closed unexpectedly: {}", e)))?
    else {
        return Ok(false); // ユーザーがキャンセル
    };
    let dest = picked
        .into_path()
        .map_err(|e| AppError::Validation(format!("Invalid save destination: {}", e)))?;
    validate_save_dest(&dest)?;
    copy_attachment_to(&attachment, &dest)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attachment_cache::cache_attachments;
    use crate::test_helpers::{insert_test_mail, setup_db};

    const MULTIPART_EMAIL: &[u8] = b"From: sender@example.com\r\n\
        To: recipient@example.com\r\n\
        Subject: With Attachments\r\n\
        Message-ID: <att@example.com>\r\n\
        Date: Sun, 12 Jul 2026 10:00:00 +0900\r\n\
        MIME-Version: 1.0\r\n\
        Content-Type: multipart/mixed; boundary=\"BOUNDARY\"\r\n\
        \r\n\
        --BOUNDARY\r\n\
        Content-Type: text/plain\r\n\
        \r\n\
        Please find attached.\r\n\
        --BOUNDARY\r\n\
        Content-Type: application/pdf; name=\"report.pdf\"\r\n\
        Content-Disposition: attachment; filename=\"report.pdf\"\r\n\
        Content-Transfer-Encoding: base64\r\n\
        \r\n\
        JVBERi0xLjQK\r\n\
        --BOUNDARY--\r\n";

    #[cfg(target_os = "macos")]
    #[test]
    fn test_saved_attachment_is_quarantined() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("cached.command");
        std::fs::write(&src, b"echo hi").unwrap();
        let attachment = Attachment {
            id: "a1".into(),
            mail_id: "m1".into(),
            filename: "cached.command".into(),
            mime_type: "application/octet-stream".into(),
            size: Some(7),
            file_path: Some(src.to_string_lossy().into_owned()),
            content_id: None,
        };
        let dest = dir.path().join("saved.command");

        copy_attachment_to(&attachment, &dest).unwrap();

        let value = xattr::get(&dest, "com.apple.quarantine").unwrap().unwrap();
        assert!(String::from_utf8(value).unwrap().contains(";Pigeon;"));
    }

    #[test]
    fn test_copy_attachment_to_dest() {
        let conn = setup_db();
        insert_test_mail(&conn, "m1", "With attachment");
        let tmp = tempfile::tempdir().unwrap();
        let result = cache_attachments(&conn, tmp.path(), "m1", MULTIPART_EMAIL).unwrap();

        let dest = tmp.path().join("saved.pdf");
        copy_attachment_to(&result[0], &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"%PDF-1.4\n");
    }

    #[test]
    fn test_copy_attachment_errors_when_cache_missing() {
        let att = Attachment {
            id: "a1".into(),
            mail_id: "m1".into(),
            filename: "gone.pdf".into(),
            mime_type: "application/pdf".into(),
            size: Some(1),
            file_path: Some("/nonexistent/gone.pdf".into()),
            content_id: None,
        };
        let err = copy_attachment_to(&att, Path::new("/tmp/out.pdf")).unwrap_err();
        assert!(matches!(err, AppError::AttachmentCacheMissing(_)));
    }

    // --- validate_save_dest (B-8: 保存先パスの防御的検証) ---

    #[test]
    fn test_validate_save_dest_accepts_new_file_in_existing_dir() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(validate_save_dest(&tmp.path().join("saved.pdf")).is_ok());
    }

    #[test]
    fn test_validate_save_dest_accepts_overwriting_regular_file() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("exists.pdf");
        std::fs::write(&dest, b"old").unwrap();
        assert!(
            validate_save_dest(&dest).is_ok(),
            "上書きはダイアログで確認済みのため許可"
        );
    }

    #[test]
    fn test_validate_save_dest_rejects_relative_path() {
        let err = validate_save_dest(Path::new("saved.pdf")).unwrap_err();
        assert!(matches!(err, AppError::Validation(_)));
    }

    #[test]
    fn test_validate_save_dest_rejects_parent_dir_component() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("..").join("evil.pdf");
        let err = validate_save_dest(&dest).unwrap_err();
        assert!(matches!(err, AppError::Validation(_)));
    }

    #[test]
    fn test_validate_save_dest_rejects_missing_parent_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("no-such-dir").join("saved.pdf");
        let err = validate_save_dest(&dest).unwrap_err();
        assert!(matches!(err, AppError::Validation(_)));
    }

    #[test]
    fn test_validate_save_dest_rejects_existing_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let err = validate_save_dest(tmp.path()).unwrap_err();
        assert!(matches!(err, AppError::Validation(_)));
    }

    #[cfg(unix)]
    #[test]
    fn test_validate_save_dest_rejects_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target.pdf");
        std::fs::write(&target, b"x").unwrap();
        let link = tmp.path().join("link.pdf");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let err = validate_save_dest(&link).unwrap_err();
        assert!(matches!(err, AppError::Validation(_)));
    }
}
