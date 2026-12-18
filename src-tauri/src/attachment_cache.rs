//! 添付ファイルのディスク上のキャッシュ（`{data_dir}/Pigeon/attachments/{mail_id}/`）。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::db::attachments;
use crate::error::AppError;
use crate::mail_sync::mime_parser;
use crate::models::attachment::{strip_invisible_chars, Attachment};

/// 添付キャッシュのルート: {data_dir}/Pigeon/attachments
pub(crate) fn attachments_cache_root() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Pigeon")
        .join("attachments")
}

/// 添付ファイル名をキャッシュ保存用に正規化する。
/// - パス区切り（`/`, `\`）と NUL は `_` に置換
/// - 制御文字・双方向制御文字などの見えない文字は除去（拡張子の偽装を防ぐ）
/// - 先頭のドットは除去（`..` などの相対パス表現・隠しファイル化を防ぐ）
/// - 空になった場合は `attachment-{n}`（n は 1 始まりの連番）
pub(crate) fn sanitize_filename(name: Option<&str>, index: usize) -> String {
    let cleaned: String = name
        .unwrap_or("")
        .chars()
        .map(|c| match c {
            '/' | '\\' | '\0' => '_',
            other => other,
        })
        .collect();
    let cleaned = strip_invisible_chars(&cleaned)
        .trim()
        .trim_start_matches('.')
        .to_string();
    if cleaned.is_empty() {
        format!("attachment-{}", index + 1)
    } else {
        cleaned
    }
}

/// attachments テーブルのレコードとキャッシュファイルが揃っていれば返す。
/// レコードが無い、または1つでもファイルが欠けていればキャッシュミス（None）。
pub(crate) fn load_cached_attachments(
    conn: &rusqlite::Connection,
    mail_id: &str,
) -> Result<Option<Vec<Attachment>>, AppError> {
    let records = attachments::get_by_mail_id(conn, mail_id)?;
    if records.is_empty() {
        return Ok(None);
    }
    let all_present = records.iter().all(|a| {
        a.file_path
            .as_deref()
            .is_some_and(|p| Path::new(p).is_file())
    });
    Ok(if all_present { Some(records) } else { None })
}

/// 元メールのバイト列から添付を抽出し、キャッシュ保存して attachments に全置換で記録する。
/// 失敗したら書いたファイルを残さない。取得中にメールが削除されると記録が外部キー違反で
/// 失敗し、残したファイルは以後どの削除からも辿れない。
pub(crate) fn cache_attachments(
    conn: &rusqlite::Connection,
    cache_root: &Path,
    mail_id: &str,
    raw: &[u8],
) -> Result<Vec<Attachment>, AppError> {
    write_and_record_attachments(conn, cache_root, mail_id, raw)
        .inspect_err(|_| remove_attachment_cache(cache_root, mail_id))
}

/// ファイルをすべて書き終えてから、記録を 1 トランザクションで置き換える。1 件ずつ
/// 記録すると、途中で失敗したときに一部が欠けた一覧が完全なキャッシュに見える。
fn write_and_record_attachments(
    conn: &rusqlite::Connection,
    cache_root: &Path,
    mail_id: &str,
    raw: &[u8],
) -> Result<Vec<Attachment>, AppError> {
    let extracted = mime_parser::extract_attachments(raw);

    let dir = cache_root.join(mail_id);
    std::fs::create_dir_all(&dir)
        .map_err(|e| AppError::FileIo(format!("Failed to create cache dir: {}", e)))?;

    let mut used_names: HashSet<String> = HashSet::new();
    let mut written = Vec::with_capacity(extracted.len());
    for (i, att) in extracted.iter().enumerate() {
        let mut filename = sanitize_filename(att.filename.as_deref(), i);
        // 同名添付の衝突は連番プレフィックスで回避する
        if !used_names.insert(filename.clone()) {
            filename = format!("{}-{}", i + 1, filename);
            used_names.insert(filename.clone());
        }

        let path = dir.join(&filename);
        std::fs::write(&path, &att.data)
            .map_err(|e| AppError::FileIo(format!("Failed to write cache file: {}", e)))?;
        written.push((att, filename, path));
    }

    crate::db::tx::with_tx(conn, |conn| {
        attachments::delete_by_mail_id(conn, mail_id)?;
        written
            .iter()
            .map(|(att, filename, path)| {
                attachments::insert_attachment(
                    conn,
                    mail_id,
                    filename,
                    &att.mime_type,
                    att.data.len() as i64,
                    &path.to_string_lossy(),
                    att.content_id.as_deref(),
                )
            })
            .collect()
    })
}

/// メール削除後に添付キャッシュディレクトリ `{cache_root}/{mail_id}` を
/// ベストエフォートで削除する。キャッシュ掃除の失敗でメール削除自体を
/// 失敗させないため、エラーは警告ログのみで握りつぶす。
pub(crate) fn remove_attachment_cache(cache_root: &Path, mail_id: &str) {
    // mail_id は UUID の想定。万一パス区切り・`..`・絶対パス等を含む値が
    // 来ても cache_root の外を消さないよう、単一の通常コンポーネントのみ許可する
    let mut components = Path::new(mail_id).components();
    let is_single_normal = matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none();
    if !is_single_normal {
        eprintln!(
            "[warn] Skipped attachment cache cleanup for unexpected mail_id: {:?}",
            mail_id
        );
        return;
    }
    match std::fs::remove_dir_all(cache_root.join(mail_id)) {
        Ok(()) => {}
        // キャッシュ未作成（一度も添付一覧を開いていない）は正常系
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => eprintln!(
            "[warn] Failed to remove attachment cache for {}: {}",
            mail_id, e
        ),
    }
}

/// 既定のキャッシュルート配下の添付キャッシュを削除する（削除系コマンド用）
pub(crate) fn remove_attachment_cache_for_mail(mail_id: &str) {
    remove_attachment_cache(&attachments_cache_root(), mail_id);
}

#[cfg(test)]
mod tests {
    use super::*;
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

    const EMAIL_WITH_INLINE_IMAGE: &[u8] = b"From: sender@example.com\r\n\
        To: recipient@example.com\r\n\
        Subject: Inline Image\r\n\
        Message-ID: <inline@example.com>\r\n\
        Date: Mon, 13 Jul 2026 10:00:00 +0900\r\n\
        MIME-Version: 1.0\r\n\
        Content-Type: multipart/related; boundary=\"BOUNDARY\"\r\n\
        \r\n\
        --BOUNDARY\r\n\
        Content-Type: text/html\r\n\
        \r\n\
        <html><body><img src=\"cid:logo123@example.com\"></body></html>\r\n\
        --BOUNDARY\r\n\
        Content-Type: image/png; name=\"logo.png\"\r\n\
        Content-Disposition: inline; filename=\"logo.png\"\r\n\
        Content-ID: <logo123@example.com>\r\n\
        Content-Transfer-Encoding: base64\r\n\
        \r\n\
        iVBORw0KGgo=\r\n\
        --BOUNDARY--\r\n";

    #[test]
    fn test_sanitize_filename_plain() {
        assert_eq!(sanitize_filename(Some("report.pdf"), 0), "report.pdf");
        assert_eq!(
            sanitize_filename(Some("日本語 資料.xlsx"), 0),
            "日本語 資料.xlsx"
        );
    }

    #[test]
    fn test_sanitize_filename_removes_path_separators() {
        assert_eq!(sanitize_filename(Some("a/b/c.txt"), 0), "a_b_c.txt");
        assert_eq!(sanitize_filename(Some("a\\b.txt"), 0), "a_b.txt");
        assert_eq!(sanitize_filename(Some("/etc/passwd"), 0), "_etc_passwd");
    }

    #[test]
    fn test_sanitize_filename_removes_invisible_chars() {
        // U+202E（右から左への上書き）で「invoiceexe.pdf」に見せかけた実行ファイル
        assert_eq!(
            sanitize_filename(Some("invoice\u{202E}fdp.exe"), 0),
            "invoicefdp.exe"
        );
        assert_eq!(sanitize_filename(Some("a\r\n\u{200B}b.txt"), 0), "ab.txt");
        // 見えない文字の後ろに隠した先頭のドットも除く
        assert_eq!(sanitize_filename(Some("\u{200B}.profile"), 0), "profile");
        assert_eq!(sanitize_filename(Some("\u{202E}"), 0), "attachment-1");
        assert_eq!(
            sanitize_filename(Some("請求書 (1).pdf"), 0),
            "請求書 (1).pdf"
        );
    }

    #[test]
    fn test_sanitize_filename_removes_dotdot() {
        assert_eq!(sanitize_filename(Some("../../evil.sh"), 0), "_.._evil.sh");
        assert_eq!(sanitize_filename(Some(".."), 0), "attachment-1");
        assert_eq!(sanitize_filename(Some(".hidden"), 0), "hidden");
    }

    #[test]
    fn test_sanitize_filename_empty_falls_back() {
        assert_eq!(sanitize_filename(None, 0), "attachment-1");
        assert_eq!(sanitize_filename(Some(""), 2), "attachment-3");
        assert_eq!(sanitize_filename(Some("   "), 1), "attachment-2");
    }

    #[test]
    fn test_sanitize_filename_replaces_nul() {
        assert_eq!(sanitize_filename(Some("a\0b.txt"), 0), "a_b.txt");
    }

    #[test]
    fn test_cache_attachments_writes_files_and_records() {
        let conn = setup_db();
        insert_test_mail(&conn, "m1", "With attachment");
        let tmp = tempfile::tempdir().unwrap();

        let result = cache_attachments(&conn, tmp.path(), "m1", MULTIPART_EMAIL).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].filename, "report.pdf");
        assert_eq!(result[0].mime_type, "application/pdf");
        assert_eq!(result[0].size, Some(9)); // "%PDF-1.4\n"

        let cached_path = tmp.path().join("m1").join("report.pdf");
        assert_eq!(std::fs::read(&cached_path).unwrap(), b"%PDF-1.4\n");
        assert_eq!(
            result[0].file_path.as_deref(),
            Some(cached_path.to_string_lossy().as_ref())
        );
        assert!(
            result[0].content_id.is_none(),
            "通常添付は content_id を持たない"
        );
    }

    #[test]
    fn test_cache_attachments_records_content_id_for_inline_image() {
        let conn = setup_db();
        insert_test_mail(&conn, "m1", "Inline image");
        let tmp = tempfile::tempdir().unwrap();

        let result = cache_attachments(&conn, tmp.path(), "m1", EMAIL_WITH_INLINE_IMAGE).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].filename, "logo.png");
        assert_eq!(result[0].content_id.as_deref(), Some("logo123@example.com"));
    }

    #[test]
    fn test_cache_attachments_replaces_previous_records() {
        let conn = setup_db();
        insert_test_mail(&conn, "m1", "With attachment");
        let tmp = tempfile::tempdir().unwrap();

        cache_attachments(&conn, tmp.path(), "m1", MULTIPART_EMAIL).unwrap();
        cache_attachments(&conn, tmp.path(), "m1", MULTIPART_EMAIL).unwrap();

        // 再取得してもレコードは全置換され重複しない
        let records = attachments::get_by_mail_id(&conn, "m1").unwrap();
        assert_eq!(records.len(), 1);
    }

    const TWO_ATTACHMENTS_EMAIL: &[u8] = b"From: a@example.com\r\n\
        To: b@example.com\r\n\
        Subject: s\r\n\
        MIME-Version: 1.0\r\n\
        Content-Type: multipart/mixed; boundary=\"B\"\r\n\
        \r\n\
        --B\r\n\
        Content-Type: application/pdf\r\n\
        Content-Disposition: attachment; filename=\"a.pdf\"\r\n\
        \r\n\
        one\r\n\
        --B\r\n\
        Content-Type: application/pdf\r\n\
        Content-Disposition: attachment; filename=\"b.pdf\"\r\n\
        \r\n\
        two\r\n\
        --B--\r\n";

    #[test]
    fn test_failed_write_leaves_no_partial_cache() {
        let conn = setup_db();
        insert_test_mail(&conn, "m1", "With attachments");
        let tmp = tempfile::tempdir().unwrap();
        // 2 つ目の添付と同じ名前のディレクトリで、書き込みだけを失敗させる
        std::fs::create_dir_all(tmp.path().join("m1/b.pdf")).unwrap();

        assert!(cache_attachments(&conn, tmp.path(), "m1", TWO_ATTACHMENTS_EMAIL).is_err());

        assert!(load_cached_attachments(&conn, "m1").unwrap().is_none());
        assert!(attachments::get_by_mail_id(&conn, "m1").unwrap().is_empty());
        assert!(!tmp.path().join("m1").exists());
        // 次の取得は最初からやり直せる
        let retried = cache_attachments(&conn, tmp.path(), "m1", TWO_ATTACHMENTS_EMAIL).unwrap();
        assert_eq!(retried.len(), 2);
    }

    #[test]
    fn test_failed_record_leaves_no_partial_cache() {
        let conn = setup_db();
        insert_test_mail(&conn, "m1", "With attachments");
        let tmp = tempfile::tempdir().unwrap();
        conn.execute_batch(
            "CREATE TRIGGER fail_second BEFORE INSERT ON attachments WHEN NEW.filename = 'b.pdf'
             BEGIN SELECT RAISE(ABORT, 'boom'); END;",
        )
        .unwrap();

        assert!(cache_attachments(&conn, tmp.path(), "m1", TWO_ATTACHMENTS_EMAIL).is_err());

        assert!(attachments::get_by_mail_id(&conn, "m1").unwrap().is_empty());
        assert!(!tmp.path().join("m1").exists());
    }

    #[test]
    fn test_mail_deleted_while_fetching_leaves_no_files() {
        let conn = setup_db();
        let tmp = tempfile::tempdir().unwrap();

        assert!(cache_attachments(&conn, tmp.path(), "deleted", MULTIPART_EMAIL).is_err());

        assert!(!tmp.path().join("deleted").exists());
    }

    #[test]
    fn test_load_cached_attachments_hit() {
        let conn = setup_db();
        insert_test_mail(&conn, "m1", "With attachment");
        let tmp = tempfile::tempdir().unwrap();
        cache_attachments(&conn, tmp.path(), "m1", MULTIPART_EMAIL).unwrap();

        let cached = load_cached_attachments(&conn, "m1").unwrap();
        assert!(cached.is_some(), "レコードとファイルが揃っていればヒット");
        assert_eq!(cached.unwrap().len(), 1);
    }

    #[test]
    fn test_load_cached_attachments_miss_when_no_records() {
        let conn = setup_db();
        insert_test_mail(&conn, "m1", "No cache yet");
        assert!(load_cached_attachments(&conn, "m1").unwrap().is_none());
    }

    #[test]
    fn test_load_cached_attachments_miss_when_file_deleted() {
        let conn = setup_db();
        insert_test_mail(&conn, "m1", "With attachment");
        let tmp = tempfile::tempdir().unwrap();
        let result = cache_attachments(&conn, tmp.path(), "m1", MULTIPART_EMAIL).unwrap();

        // キャッシュファイルが消えたらミス扱い（再取得のトリガー）
        std::fs::remove_file(result[0].file_path.as_deref().unwrap()).unwrap();
        assert!(load_cached_attachments(&conn, "m1").unwrap().is_none());
    }

    #[test]
    fn test_remove_attachment_cache_deletes_dir_recursively() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("m1");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.pdf"), b"x").unwrap();
        std::fs::write(dir.join("b.png"), b"y").unwrap();

        remove_attachment_cache(tmp.path(), "m1");
        assert!(!dir.exists());
        assert!(tmp.path().exists(), "キャッシュルート自体は残る");
    }

    #[test]
    fn test_remove_attachment_cache_ignores_missing_dir() {
        let tmp = tempfile::tempdir().unwrap();
        // キャッシュ未作成のメールでもパニック・エラーにならない
        remove_attachment_cache(tmp.path(), "never-cached");
        assert!(tmp.path().exists());
    }

    #[test]
    fn test_remove_attachment_cache_rejects_traversal() {
        let root = tempfile::tempdir().unwrap();
        let cache_root = root.path().join("attachments");
        std::fs::create_dir_all(&cache_root).unwrap();
        let victim = root.path().join("victim");
        std::fs::create_dir_all(&victim).unwrap();
        std::fs::write(victim.join("keep.txt"), b"x").unwrap();

        remove_attachment_cache(&cache_root, "../victim");
        assert!(
            victim.join("keep.txt").exists(),
            "cache_root の外は消さない"
        );
    }

    #[test]
    fn test_remove_attachment_cache_rejects_absolute_and_empty_mail_id() {
        let root = tempfile::tempdir().unwrap();
        let cache_root = root.path().join("attachments");
        std::fs::create_dir_all(&cache_root).unwrap();
        let victim = root.path().join("victim");
        std::fs::create_dir_all(&victim).unwrap();

        // 絶対パスは join でベースを置き換えてしまうため拒否する
        remove_attachment_cache(&cache_root, victim.to_str().unwrap());
        assert!(victim.exists());

        remove_attachment_cache(&cache_root, "");
        assert!(cache_root.exists());
    }

    #[test]
    fn test_cache_attachments_handles_duplicate_names() {
        let conn = setup_db();
        insert_test_mail(&conn, "m1", "Duplicate names");
        let tmp = tempfile::tempdir().unwrap();

        const DUP_EMAIL: &[u8] = b"From: s@e.com\r\n\
            To: r@e.com\r\n\
            Subject: Dup\r\n\
            Message-ID: <dup@e.com>\r\n\
            Date: Sun, 12 Jul 2026 10:00:00 +0900\r\n\
            MIME-Version: 1.0\r\n\
            Content-Type: multipart/mixed; boundary=\"B\"\r\n\
            \r\n\
            --B\r\n\
            Content-Type: text/plain\r\n\
            \r\n\
            Body.\r\n\
            --B\r\n\
            Content-Type: text/plain; name=\"a.txt\"\r\n\
            Content-Disposition: attachment; filename=\"a.txt\"\r\n\
            \r\n\
            one\r\n\
            --B\r\n\
            Content-Type: text/plain; name=\"a.txt\"\r\n\
            Content-Disposition: attachment; filename=\"a.txt\"\r\n\
            \r\n\
            two\r\n\
            --B--\r\n";

        let result = cache_attachments(&conn, tmp.path(), "m1", DUP_EMAIL).unwrap();
        assert_eq!(result.len(), 2);
        let names: Vec<&str> = result.iter().map(|a| a.filename.as_str()).collect();
        assert!(names.contains(&"a.txt"));
        assert!(
            names.contains(&"2-a.txt"),
            "同名は連番プレフィックスで回避: {:?}",
            names
        );
    }
}
