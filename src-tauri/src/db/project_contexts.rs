use crate::error::AppError;
use crate::models::directory::ProjectContext;
use rusqlite::{params, Connection, OptionalExtension};

/// ダイジェストをローカルの生成器で作った。未許可ファイルの内容を含みうる。
pub const DIGEST_LOCAL: &str = "local";
/// ダイジェストをクラウドの生成器で、許可ルールを適用して作った。
pub const DIGEST_CLOUD: &str = "cloud";
/// 生成時のポリシーが分からない、または許可ルールがその後変わった。
pub const DIGEST_STALE: &str = "stale";

/// クラウドの分類器へ cached_context を注入してよいか（許可フラグは別に見る）。
/// ディレクトリ由来のダイジェストを含まない（None）か、クラウドで作ったものだけ。
pub fn digest_is_cloud_safe(digest_policy: Option<&str>) -> bool {
    digest_policy.is_none_or(|p| p == DIGEST_CLOUD)
}

/// project_contexts テーブルの1行を ProjectContext へ変換する共通マッパー。
/// カラム順は `SELECT project_id, cached_context, context_hash, inventory_hash,
/// allow_cloud_context, generated_at, digest_policy` に一致させること。
fn row_to_project_context(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProjectContext> {
    Ok(ProjectContext {
        project_id: row.get(0)?,
        cached_context: row.get(1)?,
        context_hash: row.get(2)?,
        inventory_hash: row.get(3)?,
        allow_cloud_context: row.get(4)?,
        generated_at: row.get(5)?,
        digest_policy: row.get(6)?,
    })
}

pub fn get_context(
    conn: &Connection,
    project_id: &str,
) -> Result<Option<ProjectContext>, AppError> {
    conn.query_row(
        "SELECT project_id, cached_context, context_hash, inventory_hash,
                allow_cloud_context, generated_at, digest_policy
         FROM project_contexts WHERE project_id = ?1",
        params![project_id],
        row_to_project_context,
    )
    .optional()
    .map_err(AppError::Database)
}

pub fn upsert_generated(
    conn: &Connection,
    project_id: &str,
    cached_context: &str,
    inventory_hash: &str,
) -> Result<(), AppError> {
    conn.execute(
        "INSERT INTO project_contexts
            (project_id, cached_context, inventory_hash, generated_at)
         VALUES (?1, ?2, ?3, CURRENT_TIMESTAMP)
         ON CONFLICT(project_id) DO UPDATE SET
            cached_context = ?2, inventory_hash = ?3,
            generated_at = CURRENT_TIMESTAMP",
        params![project_id, cached_context, inventory_hash],
    )?;
    Ok(())
}

/// ノートの保存・取り込みのたびに分類用キャッシュだけを更新する。
pub fn update_cache_only(
    conn: &Connection,
    project_id: &str,
    cached_context: &str,
) -> Result<(), AppError> {
    conn.execute(
        "INSERT INTO project_contexts (project_id, cached_context)
         VALUES (?1, ?2)
         ON CONFLICT(project_id) DO UPDATE SET cached_context = ?2",
        params![project_id, cached_context],
    )?;
    Ok(())
}

/// `context_hash` は、アプリが最後に書き出した、または取り込んだ PIGEON-CONTEXT.md の
/// 内容のハッシュ。ファイルの外部編集を検知するために使う。
pub fn set_context_hash(
    conn: &Connection,
    project_id: &str,
    context_hash: &str,
) -> Result<(), AppError> {
    conn.execute(
        "INSERT INTO project_contexts (project_id, context_hash)
         VALUES (?1, ?2)
         ON CONFLICT(project_id) DO UPDATE SET context_hash = ?2",
        params![project_id, context_hash],
    )?;
    Ok(())
}

pub fn set_digest_policy(
    conn: &Connection,
    project_id: &str,
    digest_policy: Option<&str>,
) -> Result<(), AppError> {
    conn.execute(
        "INSERT INTO project_contexts (project_id, digest_policy)
         VALUES (?1, ?2)
         ON CONFLICT(project_id) DO UPDATE SET digest_policy = ?2",
        params![project_id, digest_policy],
    )?;
    Ok(())
}

/// 案件のダイジェストを stale にする（連携の付け替え・解除で許可ルールが消えたとき）。
/// クラウドで作ったものも、新しいディレクトリでは許可が無いので注入しない。
pub fn mark_digest_stale(conn: &Connection, project_id: &str) -> Result<(), AppError> {
    conn.execute(
        "UPDATE project_contexts SET digest_policy = ?2
         WHERE project_id = ?1 AND digest_policy IS NOT NULL",
        params![project_id, DIGEST_STALE],
    )?;
    Ok(())
}

/// 許可ルールが変わったディレクトリの案件で、クラウドで作ったダイジェストを stale にする。
/// 取り消した許可のファイル内容を、作り直すまでクラウドへ注入し続けないため。
pub fn mark_cloud_digest_stale_for_directory(
    conn: &Connection,
    directory_id: &str,
) -> Result<(), AppError> {
    conn.execute(
        "UPDATE project_contexts SET digest_policy = ?2
         WHERE digest_policy = ?3
           AND project_id = (SELECT project_id FROM project_directories WHERE id = ?1)",
        params![directory_id, DIGEST_STALE, DIGEST_CLOUD],
    )?;
    Ok(())
}

pub fn set_allow_cloud_context(
    conn: &Connection,
    project_id: &str,
    allow: bool,
) -> Result<(), AppError> {
    conn.execute(
        "INSERT INTO project_contexts (project_id, allow_cloud_context)
         VALUES (?1, ?2)
         ON CONFLICT(project_id) DO UPDATE SET allow_cloud_context = ?2",
        params![project_id, allow],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::setup_db;

    fn create_project(conn: &Connection) {
        conn.execute(
            "INSERT INTO projects (id, account_id, name) VALUES ('p1', 'acc1', 'Proj')",
            [],
        )
        .unwrap();
    }

    #[test]
    fn test_get_context_none_initially() {
        let conn = setup_db();
        create_project(&conn);
        assert!(get_context(&conn, "p1").unwrap().is_none());
    }

    #[test]
    fn test_upsert_generated_and_get() {
        let conn = setup_db();
        create_project(&conn);

        upsert_generated(&conn, "p1", "コンテキスト", "ihash1").unwrap();
        let ctx = get_context(&conn, "p1").unwrap().unwrap();
        assert_eq!(ctx.cached_context.as_deref(), Some("コンテキスト"));
        assert_eq!(ctx.inventory_hash.as_deref(), Some("ihash1"));
        assert!(!ctx.allow_cloud_context, "デフォルトは送信不許可");
        assert!(ctx.generated_at.is_some());

        // 2回目は上書き
        upsert_generated(&conn, "p1", "更新後", "ihash2").unwrap();
        let ctx = get_context(&conn, "p1").unwrap().unwrap();
        assert_eq!(ctx.cached_context.as_deref(), Some("更新後"));
    }

    #[test]
    fn test_set_allow_cloud_context_survives_upsert() {
        let conn = setup_db();
        create_project(&conn);
        upsert_generated(&conn, "p1", "c", "i").unwrap();
        set_allow_cloud_context(&conn, "p1", true).unwrap();
        // 再生成してもユーザーの許可設定は消えない
        upsert_generated(&conn, "p1", "c2", "i2").unwrap();
        assert!(
            get_context(&conn, "p1")
                .unwrap()
                .unwrap()
                .allow_cloud_context
        );
    }

    #[test]
    fn test_update_cache_only_keeps_inventory_hash() {
        let conn = setup_db();
        create_project(&conn);
        upsert_generated(&conn, "p1", "c", "ihash").unwrap();
        update_cache_only(&conn, "p1", "手編集後").unwrap();
        let ctx = get_context(&conn, "p1").unwrap().unwrap();
        assert_eq!(ctx.cached_context.as_deref(), Some("手編集後"));
        assert_eq!(
            ctx.inventory_hash.as_deref(),
            Some("ihash"),
            "inventory_hashは不変"
        );
    }
}
