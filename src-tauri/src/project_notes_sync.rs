use crate::db::{directories, project_contexts, project_notes};
use crate::error::AppError;
use crate::project_context::context_file::{
    backup_context_file, build_cached_context, read_context_file, split_at_marker,
    upsert_auto_section, write_context_file, MAX_CACHED_CONTEXT_CHARS, USER_SECTION_TEMPLATE_NOTE,
};
use crate::project_context::extractor::sha256_hex;
use rusqlite::Connection;
use std::path::Path;

/// user_md + ai_md を1本の PIGEON-CONTEXT.md 形式へ合成する。
/// 既存の upsert_auto_section の規約（マーカーより上がユーザー欄）に合わせる。
pub fn compose_markdown(user_md: &str, ai_md: Option<&str>, project_name: &str) -> String {
    let existing_user = if user_md.trim().is_empty() {
        None
    } else {
        Some(user_md)
    };
    upsert_auto_section(existing_user, project_name, ai_md.unwrap_or(""))
}

/// PIGEON-CONTEXT.md 形式を (user_md, ai_md) へ分解する。
/// マーカー無しのファイル（ユーザーの自作）は全体をユーザー欄として扱う。
/// ユーザー欄が書き出し時のひな形（見出し 1 行 + 説明行）のままなら空とみなす。
pub fn decompose_markdown(full_md: &str) -> (String, Option<String>) {
    let (user, ai) = split_at_marker(full_md);
    let is_template = user
        .trim()
        .strip_suffix(USER_SECTION_TEMPLATE_NOTE)
        .map(str::trim)
        .is_some_and(|head| head.starts_with("# ") && !head.contains('\n'));
    if is_template {
        (String::new(), ai)
    } else {
        (user, ai)
    }
}

/// 案件ノートをディレクトリの PIGEON-CONTEXT.md へ書き出す（DB→ファイルのミラー）。
/// ディレクトリ未連携の案件では何もしない。
pub fn sync_note_to_disk(conn: &Connection, project_id: &str) -> Result<(), AppError> {
    let dir = match directories::get_directory_by_project(conn, project_id)? {
        Some(d) => d,
        None => return Ok(()),
    };
    let note = match project_notes::get_note(conn, project_id)? {
        Some(n) => n,
        None => return Ok(()),
    };
    let project_name = crate::db::projects::get_project(conn, project_id)?.name;
    let composed = compose_markdown(&note.user_md, note.ai_md.as_deref(), &project_name);
    write_context_file(Path::new(&dir.path), &composed)?;
    // 書き出しに成功したときだけ記録する。失敗時に記録すると、古いファイルが
    // 外部編集に見えず、逆に成功扱いのハッシュで本当の外部編集を見落とす
    project_contexts::set_context_hash(conn, project_id, &sha256_hex(composed.as_bytes()))
}

/// 案件ノートから分類プロンプト注入用キャッシュ (project_contexts.cached_context) を再生成する。
pub fn refresh_cached_context(conn: &Connection, project_id: &str) -> Result<(), AppError> {
    let note = match project_notes::get_note(conn, project_id)? {
        Some(n) => n,
        None => return Ok(()),
    };
    let project_name = crate::db::projects::get_project(conn, project_id)?.name;
    let composed = compose_markdown(&note.user_md, note.ai_md.as_deref(), &project_name);
    let cached = build_cached_context(&composed, MAX_CACHED_CONTEXT_CHARS);
    project_contexts::update_cache_only(conn, project_id, &cached)
}

/// 連携直後にノートがあるとき、DB を正としてファイル側を揃え、同期を記録する。
/// 揃えないと記録が無いままになり、その間の外部編集は取り込まれずに次の書き出しで消える。
/// 内容が違う既存ファイルは取り込まないので、上書き前に .bak へ退避する。
/// 退避や書き出しに失敗したら何もしない（ファイルを消さない）。再スキャンは止めない。
fn adopt_db_note_on_disk(conn: &Connection, project_id: &str, dir: &Path, full_md: &str) {
    let result = (|| -> Result<(), AppError> {
        let Some(note) = project_notes::get_note(conn, project_id)? else {
            return Ok(());
        };
        let project_name = crate::db::projects::get_project(conn, project_id)?.name;
        let composed = compose_markdown(&note.user_md, note.ai_md.as_deref(), &project_name);
        if composed != full_md {
            backup_context_file(dir)?;
        }
        sync_note_to_disk(conn, project_id)
    })();
    if let Err(e) = result {
        eprintln!("[warn] PIGEON-CONTEXT.md を DB のノートに揃えられませんでした: {e}");
    }
}

/// 案件マージ後に統合先のキャッシュとディスクのミラーを DB の最新ノートへ揃える。
/// 揃えないと、次の再スキャンの `import_note_from_disk` が古いファイルで
/// 引き継いだノートを上書きして失わせる。ディスク書き込みの失敗は DB 正本を
/// 巻き戻さず警告に留める。
pub fn sync_after_merge(conn: &Connection, target_id: &str) {
    if let Err(e) = refresh_cached_context(conn, target_id) {
        eprintln!("[warn] マージ後のコンテキストキャッシュ更新に失敗: {e}");
    }
    let dir = match directories::get_directory_by_project(conn, target_id) {
        Ok(Some(d)) => d,
        Ok(None) => return,
        Err(e) => {
            eprintln!("[warn] マージ後のディレクトリ取得に失敗: {e}");
            return;
        }
    };
    // 付け替えられた統合元のファイルを上書きするため、内容が違えば .bak へ退避する
    // （adopt_db_note_on_disk が退避と書き出しをまとめて行う）
    match read_context_file(Path::new(&dir.path)) {
        Ok(Some(full_md)) => adopt_db_note_on_disk(conn, target_id, Path::new(&dir.path), &full_md),
        Ok(None) => {
            if let Err(e) = sync_note_to_disk(conn, target_id) {
                eprintln!("[warn] PIGEON-CONTEXT.md への書き出しに失敗: {e}");
            }
        }
        Err(e) => eprintln!("[warn] PIGEON-CONTEXT.md の読み込みに失敗: {e}"),
    }
}

/// ディレクトリ上の PIGEON-CONTEXT.md をDBへ取り込む（ファイル→DB、自己修復・初期移行用）。
/// 外部エディタでの編集を DB 正本へ反映する。取り込んだら true。
///
/// 取り込むのは、アプリが最後に書き出した・取り込んだ内容（`context_hash`）から
/// ファイルが変わったときと、同期の記録が無くノートも空のとき（初期移行）だけ。
/// 同期の記録が無くノートがあるときは DB を正とし、ファイルでは置き換えない
/// （user_md には履歴が無く、置き換えると戻せない）。
pub fn import_note_from_disk(conn: &Connection, project_id: &str) -> Result<bool, AppError> {
    let dir = match directories::get_directory_by_project(conn, project_id)? {
        Some(d) => d,
        None => return Ok(false),
    };
    let full_md = match read_context_file(Path::new(&dir.path))? {
        Some(md) => md,
        None => return Ok(false),
    };
    let file_hash = sha256_hex(full_md.as_bytes());
    let synced_hash = project_contexts::get_context(conn, project_id)?.and_then(|c| c.context_hash);
    let note = project_notes::get_note(conn, project_id)?;
    match synced_hash {
        Some(h) if h == file_hash => return Ok(false),
        Some(_) => {}
        None => {
            let has_note = note
                .as_ref()
                .is_some_and(|n| !n.user_md.trim().is_empty() || n.ai_md.is_some());
            if has_note {
                adopt_db_note_on_disk(conn, project_id, Path::new(&dir.path), &full_md);
                return Ok(false);
            }
        }
    }

    let (user_md, ai_md) = decompose_markdown(&full_md);
    let tx = conn.unchecked_transaction()?;
    project_notes::upsert_user_md(&tx, project_id, user_md.trim())?;
    if let Some(ai) = ai_md {
        let ai = ai.trim();
        // 書き出し側も trim して合成するので、比較も trim で揃える
        let current = note
            .as_ref()
            .and_then(|n| n.ai_md.as_deref())
            .map(str::trim);
        // AI 要約が変わっていなければ触らない（手修正の印を保つ）。外部で書き換えられて
        // いれば手修正とみなす。初期移行で取り込む要約は生成されたままとみなす
        if current != Some(ai) {
            project_notes::upsert_ai_md(&tx, project_id, ai, current.is_some())?;
        }
    }
    project_contexts::set_context_hash(&tx, project_id, &file_hash)?;
    tx.commit()?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::setup_db;

    fn create_project(conn: &Connection) {
        conn.execute(
            "INSERT INTO projects (id, account_id, name) VALUES ('p1', 'acc1', '春公演')",
            [],
        )
        .unwrap();
    }

    #[test]
    fn test_compose_then_decompose_roundtrip() {
        let composed =
            compose_markdown("# 手書き\n会場担当: 伊藤", Some("- 公演: 春公演"), "春公演");
        let (user, ai) = decompose_markdown(&composed);
        assert!(user.contains("# 手書き"));
        assert!(user.contains("会場担当: 伊藤"));
        assert_eq!(ai.as_deref().map(str::trim), Some("- 公演: 春公演"));
    }

    #[test]
    fn test_compose_without_ai_section() {
        let composed = compose_markdown("手書きのみ", None, "春公演");
        let (user, _ai) = decompose_markdown(&composed);
        assert!(user.contains("手書きのみ"));
    }

    #[test]
    fn test_decompose_file_without_marker_is_all_user() {
        // ユーザーが外部エディタで自作した（マーカー無し）ファイル
        let (user, ai) = decompose_markdown("# 自作メモ\n大事なこと\n");
        assert!(user.contains("# 自作メモ"));
        assert_eq!(ai, None, "マーカー無しは全部ユーザー欄");
    }

    #[test]
    fn test_sync_to_disk_writes_file_when_linked() {
        let mut conn = setup_db();
        create_project(&conn);
        let dir = tempfile::tempdir().unwrap();
        directories::link_directory(&mut conn, "p1", dir.path().to_str().unwrap()).unwrap();

        project_notes::upsert_user_md(&conn, "p1", "会場担当: 伊藤").unwrap();
        project_notes::upsert_ai_md(&conn, "p1", "- 公演: 春公演", false).unwrap();

        sync_note_to_disk(&conn, "p1").unwrap();

        let written = std::fs::read_to_string(dir.path().join("PIGEON-CONTEXT.md")).unwrap();
        assert!(written.contains("会場担当: 伊藤"));
        assert!(written.contains("- 公演: 春公演"));
    }

    #[test]
    fn test_sync_to_disk_noop_when_not_linked() {
        let conn = setup_db();
        create_project(&conn);
        project_notes::upsert_user_md(&conn, "p1", "ノート").unwrap();
        // ディレクトリ未連携でもエラーにならない（何もしない）
        sync_note_to_disk(&conn, "p1").unwrap();
    }

    #[test]
    fn test_refresh_cached_context_prioritizes_user_section() {
        let conn = setup_db();
        create_project(&conn);
        project_notes::upsert_user_md(&conn, "p1", "ユーザー欄の内容").unwrap();
        project_notes::upsert_ai_md(&conn, "p1", "AI欄の内容", false).unwrap();

        refresh_cached_context(&conn, "p1").unwrap();

        let ctx = project_contexts::get_context(&conn, "p1").unwrap().unwrap();
        let cached = ctx.cached_context.unwrap();
        assert!(cached.contains("ユーザー欄の内容"));
        assert!(cached.chars().count() <= MAX_CACHED_CONTEXT_CHARS);
    }

    #[test]
    fn test_import_from_disk_splits_into_two_columns() {
        let mut conn = setup_db();
        create_project(&conn);
        let dir = tempfile::tempdir().unwrap();
        directories::link_directory(&mut conn, "p1", dir.path().to_str().unwrap()).unwrap();

        let file_content = format!(
            "# 手書きタイトル\n担当: 伊藤\n\n{}\n- 公演: 春公演\n",
            crate::project_context::context_file::AUTO_MARKER
        );
        std::fs::write(dir.path().join("PIGEON-CONTEXT.md"), &file_content).unwrap();

        assert!(import_note_from_disk(&conn, "p1").unwrap());

        let note = project_notes::get_note(&conn, "p1").unwrap().unwrap();
        assert!(note.user_md.contains("担当: 伊藤"));
        assert_eq!(note.ai_md.as_deref(), Some("- 公演: 春公演"));
        assert!(!note.ai_edited);
    }

    #[test]
    fn test_merged_note_survives_rescan_import_after_sync_after_merge() {
        use crate::db::projects::{insert_project, merge_projects};
        use crate::models::project::CreateProjectRequest;
        let mut conn = setup_db();
        create_project(&conn); // 統合先 p1
        let source = insert_project(
            &conn,
            &CreateProjectRequest {
                account_id: "acc1".into(),
                name: "旧案件".into(),
                description: None,
                color: None,
                parent_id: None,
            },
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        directories::link_directory(&mut conn, "p1", dir.path().to_str().unwrap()).unwrap();
        project_notes::upsert_user_md(&conn, "p1", "統合先のメモ").unwrap();
        sync_note_to_disk(&conn, "p1").unwrap();
        project_notes::upsert_user_md(&conn, &source.id, "統合元のメモ").unwrap();

        merge_projects(&conn, &source.id, "p1").unwrap();
        sync_after_merge(&conn, "p1");
        // 再スキャンは先にディスクを取り込む
        import_note_from_disk(&conn, "p1").unwrap();

        let note = project_notes::get_note(&conn, "p1").unwrap().unwrap();
        assert!(note.user_md.contains("統合先のメモ"));
        assert!(note.user_md.contains("## 統合元: 旧案件"));
        assert!(note.user_md.contains("統合元のメモ"));
    }

    /// 案件 p1 をディレクトリへ連携し、そのパスを返す。
    fn link(conn: &mut Connection) -> tempfile::TempDir {
        create_project(conn);
        let dir = tempfile::tempdir().unwrap();
        directories::link_directory(conn, "p1", dir.path().to_str().unwrap()).unwrap();
        dir
    }

    fn context_file(dir: &tempfile::TempDir) -> String {
        std::fs::read_to_string(dir.path().join("PIGEON-CONTEXT.md")).unwrap()
    }

    #[test]
    fn test_import_ignores_file_unchanged_since_last_sync() {
        // 書き出しに失敗して DB の方が新しい状態で再スキャンしても、古いファイルで巻き戻さない
        let mut conn = setup_db();
        let _dir = link(&mut conn);
        project_notes::upsert_user_md(&conn, "p1", "古いメモ").unwrap();
        sync_note_to_disk(&conn, "p1").unwrap();
        project_notes::upsert_user_md(&conn, "p1", "新しいメモ").unwrap();

        assert!(!import_note_from_disk(&conn, "p1").unwrap());

        let note = project_notes::get_note(&conn, "p1").unwrap().unwrap();
        assert_eq!(note.user_md, "新しいメモ");
    }

    #[test]
    fn test_import_takes_external_edit() {
        let mut conn = setup_db();
        let dir = link(&mut conn);
        project_notes::upsert_user_md(&conn, "p1", "古いメモ").unwrap();
        sync_note_to_disk(&conn, "p1").unwrap();
        let edited = context_file(&dir).replace("古いメモ", "外部エディタで書いたメモ");
        std::fs::write(dir.path().join("PIGEON-CONTEXT.md"), edited).unwrap();

        assert!(import_note_from_disk(&conn, "p1").unwrap());

        let note = project_notes::get_note(&conn, "p1").unwrap().unwrap();
        assert_eq!(note.user_md, "外部エディタで書いたメモ");
        // 取り込んだ内容は同期済みになり、次の再スキャンでは取り込まない
        assert!(!import_note_from_disk(&conn, "p1").unwrap());
    }

    #[test]
    fn test_import_does_not_replace_existing_note_on_first_link() {
        // アプリで書いたノートがある案件に、既存の PIGEON-CONTEXT.md を持つディレクトリを後から連携する
        let mut conn = setup_db();
        create_project(&conn);
        project_notes::upsert_user_md(&conn, "p1", "アプリで書いたメモ").unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("PIGEON-CONTEXT.md"), "# 既存ファイル\n").unwrap();
        directories::link_directory(&mut conn, "p1", dir.path().to_str().unwrap()).unwrap();

        assert!(!import_note_from_disk(&conn, "p1").unwrap());

        let note = project_notes::get_note(&conn, "p1").unwrap().unwrap();
        assert_eq!(note.user_md, "アプリで書いたメモ");
        // ファイル側を DB に揃え、取り込まなかった既存ファイルは退避する
        let dir_path = dir.path().to_path_buf();
        assert!(std::fs::read_to_string(dir_path.join("PIGEON-CONTEXT.md"))
            .unwrap()
            .contains("アプリで書いたメモ"));
        assert_eq!(
            std::fs::read_to_string(dir_path.join("PIGEON-CONTEXT.md.bak")).unwrap(),
            "# 既存ファイル\n"
        );
        // 同期が記録されたので、その後の外部編集は取り込まれる
        let edited = std::fs::read_to_string(dir_path.join("PIGEON-CONTEXT.md"))
            .unwrap()
            .replace("アプリで書いたメモ", "外部で直したメモ");
        std::fs::write(dir_path.join("PIGEON-CONTEXT.md"), edited).unwrap();
        assert!(import_note_from_disk(&conn, "p1").unwrap());
        let note = project_notes::get_note(&conn, "p1").unwrap().unwrap();
        assert_eq!(note.user_md, "外部で直したメモ");
    }

    #[test]
    fn test_import_does_not_replace_note_when_relinked_to_another_directory() {
        // 同期の記録は連携ごと。別ディレクトリへ連携し直したら初回連携として扱う
        let mut conn = setup_db();
        let _first = link(&mut conn);
        project_notes::upsert_user_md(&conn, "p1", "アプリで書いたメモ").unwrap();
        sync_note_to_disk(&conn, "p1").unwrap();
        let second = tempfile::tempdir().unwrap();
        std::fs::write(second.path().join("PIGEON-CONTEXT.md"), "# 別のファイル\n").unwrap();
        directories::link_directory(&mut conn, "p1", second.path().to_str().unwrap()).unwrap();

        assert!(!import_note_from_disk(&conn, "p1").unwrap());

        let note = project_notes::get_note(&conn, "p1").unwrap().unwrap();
        assert_eq!(note.user_md, "アプリで書いたメモ");
    }

    #[test]
    fn test_import_keeps_ai_edited_false_when_stored_ai_md_has_trailing_newline() {
        // AI 生成の要約は末尾の改行ごと保存される。ユーザー欄だけの外部編集で手修正扱いにしない
        let mut conn = setup_db();
        let dir = link(&mut conn);
        project_notes::upsert_user_md(&conn, "p1", "メモ").unwrap();
        project_notes::upsert_ai_md(&conn, "p1", "- 生成された要約\n", false).unwrap();
        sync_note_to_disk(&conn, "p1").unwrap();
        let edited = context_file(&dir).replace("メモ", "外部で直したメモ");
        std::fs::write(dir.path().join("PIGEON-CONTEXT.md"), edited).unwrap();

        assert!(import_note_from_disk(&conn, "p1").unwrap());

        assert!(
            !project_notes::get_note(&conn, "p1")
                .unwrap()
                .unwrap()
                .ai_edited
        );
    }

    #[test]
    fn test_import_keeps_ai_edited_when_ai_section_unchanged() {
        let mut conn = setup_db();
        let dir = link(&mut conn);
        project_notes::upsert_user_md(&conn, "p1", "メモ").unwrap();
        project_notes::upsert_ai_md(&conn, "p1", "- 手で直した要約", true).unwrap();
        sync_note_to_disk(&conn, "p1").unwrap();
        let edited = context_file(&dir).replace("メモ", "外部で直したメモ");
        std::fs::write(dir.path().join("PIGEON-CONTEXT.md"), edited).unwrap();

        assert!(import_note_from_disk(&conn, "p1").unwrap());

        let note = project_notes::get_note(&conn, "p1").unwrap().unwrap();
        assert!(
            note.ai_edited,
            "AI 要約を変えていない取り込みで手修正の印を消さない"
        );
    }

    #[test]
    fn test_import_external_edit_of_ai_section_marks_edited() {
        let mut conn = setup_db();
        let dir = link(&mut conn);
        project_notes::upsert_ai_md(&conn, "p1", "- 生成された要約", false).unwrap();
        sync_note_to_disk(&conn, "p1").unwrap();
        let edited = context_file(&dir).replace("生成された要約", "外部で直した要約");
        std::fs::write(dir.path().join("PIGEON-CONTEXT.md"), edited).unwrap();

        assert!(import_note_from_disk(&conn, "p1").unwrap());

        let note = project_notes::get_note(&conn, "p1").unwrap().unwrap();
        assert_eq!(note.ai_md.as_deref(), Some("- 外部で直した要約"));
        assert!(note.ai_edited);
    }

    #[test]
    fn test_import_does_not_take_template_as_user_note() {
        // user_md が空だと書き出しにひな形が入る。取り込みでひな形をノートにしない
        let mut conn = setup_db();
        let dir = link(&mut conn);
        project_notes::upsert_ai_md(&conn, "p1", "- 生成された要約", false).unwrap();
        sync_note_to_disk(&conn, "p1").unwrap();
        let edited = context_file(&dir).replace("生成された要約", "外部で直した要約");
        std::fs::write(dir.path().join("PIGEON-CONTEXT.md"), edited).unwrap();

        assert!(import_note_from_disk(&conn, "p1").unwrap());

        let note = project_notes::get_note(&conn, "p1").unwrap().unwrap();
        assert_eq!(note.user_md, "");
    }

    #[test]
    fn test_decompose_drops_template_but_keeps_user_text() {
        let (user, _) = decompose_markdown(&compose_markdown("", Some("- 要約"), "春公演"));
        assert_eq!(user.trim(), "");
        let (user, _) = decompose_markdown(&compose_markdown(
            "# 春公演\n担当: 伊藤",
            Some("- 要約"),
            "春公演",
        ));
        assert!(user.contains("担当: 伊藤"));
    }

    #[test]
    fn test_merged_note_survives_rescan_even_when_write_after_merge_failed() {
        use crate::db::projects::{insert_project, merge_projects};
        use crate::models::project::CreateProjectRequest;
        let mut conn = setup_db();
        create_project(&conn); // 統合先 p1
        let source = insert_project(
            &conn,
            &CreateProjectRequest {
                account_id: "acc1".into(),
                name: "旧案件".into(),
                description: None,
                color: None,
                parent_id: None,
            },
        )
        .unwrap();
        // 統合先は過去に連携・同期して context_hash を持ち、その後に連携解除された状態
        let old_dir = tempfile::tempdir().unwrap();
        directories::link_directory(&mut conn, "p1", old_dir.path().to_str().unwrap()).unwrap();
        project_notes::upsert_user_md(&conn, "p1", "統合先のメモ").unwrap();
        sync_note_to_disk(&conn, "p1").unwrap();
        directories::unlink_directory(&conn, "p1").unwrap();
        // 統合元は古い内容のファイルを持つディレクトリを連携している
        let src_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            src_dir.path().join("PIGEON-CONTEXT.md"),
            "# 古い\n統合元の古い内容\n",
        )
        .unwrap();
        directories::link_directory(&mut conn, &source.id, src_dir.path().to_str().unwrap())
            .unwrap();
        project_notes::upsert_user_md(&conn, &source.id, "統合元のメモ").unwrap();

        merge_projects(&conn, &source.id, "p1").unwrap();
        // sync_after_merge の書き出しが失敗した場合を模して呼ばず、再スキャンの取り込みだけ走らせる
        import_note_from_disk(&conn, "p1").unwrap();

        let note = project_notes::get_note(&conn, "p1").unwrap().unwrap();
        assert!(note.user_md.contains("統合先のメモ"));
        assert!(note.user_md.contains("統合元のメモ"));
        assert!(!note.user_md.contains("統合元の古い内容"));
    }
}
