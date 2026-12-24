//! 関連案件: 主案件（`mail_project_assignments`）のほかに、メールが関係する案件
//! （docs/design/2026-12-19-related-projects-design.md）。

use rusqlite::{params, Connection};

use crate::db::assignments::{ensure_assignable, get_assignment_info};
use crate::error::AppError;
use crate::models::mail::MailProjects;

pub fn get_mail_projects(conn: &Connection, mail_id: &str) -> Result<MailProjects, AppError> {
    let main_project_id = get_assignment_info(conn, mail_id)?.map(|(id, _, _)| id);
    let mut stmt = conn.prepare(
        "SELECT project_id FROM mail_related_projects WHERE mail_id = ?1 ORDER BY rowid",
    )?;
    let related_project_ids = stmt
        .query_map(params![mail_id], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(MailProjects {
        main_project_id,
        related_project_ids,
    })
}

/// 関連案件に加える（冪等）。主案件の無いメールは拒否する。関連案件だけを付けても
/// 未分類に残り続けるため。
pub fn add_related_project(
    conn: &Connection,
    mail_id: &str,
    project_id: &str,
) -> Result<(), AppError> {
    ensure_assignable(conn, mail_id, project_id)?;
    match get_assignment_info(conn, mail_id)? {
        None => {
            return Err(AppError::Validation(
                "未分類のメールです。先に案件へ割り当ててください".into(),
            ))
        }
        Some((main, _, _)) if main == project_id => {
            return Err(AppError::Validation(
                "このメールの主案件です。関連案件には追加できません".into(),
            ))
        }
        Some(_) => {}
    }
    conn.execute(
        "INSERT OR IGNORE INTO mail_related_projects (mail_id, project_id) VALUES (?1, ?2)",
        params![mail_id, project_id],
    )?;
    Ok(())
}

/// 関連案件から外す（冪等）。
pub fn remove_related_project(
    conn: &Connection,
    mail_id: &str,
    project_id: &str,
) -> Result<(), AppError> {
    conn.execute(
        "DELETE FROM mail_related_projects WHERE mail_id = ?1 AND project_id = ?2",
        params![mail_id, project_id],
    )?;
    Ok(())
}

/// 統合元の関連付けを統合先へ写す。統合先が主案件のメールは除く。
/// 統合元の行は、呼び出し側が案件を削除したときに CASCADE で消える。
pub(crate) fn carry_over_related(
    conn: &Connection,
    source_id: &str,
    target_id: &str,
) -> Result<(), AppError> {
    conn.execute(
        "INSERT OR IGNORE INTO mail_related_projects (mail_id, project_id)
         SELECT mrp.mail_id, ?2 FROM mail_related_projects mrp
         WHERE mrp.project_id = ?1
           AND NOT EXISTS (SELECT 1 FROM mail_project_assignments mpa
                           WHERE mpa.mail_id = mrp.mail_id AND mpa.project_id = ?2)",
        params![source_id, target_id],
    )?;
    Ok(())
}

/// 案件に属するメール（主案件または関連案件）の ID を選ぶ SQL。一覧・検索・要約で
/// 範囲を揃えるために共用する。`projects` は `IN (...)` の中身（`?1, ?2` や SELECT）。
/// 2 回埋め込むので、プレースホルダは番号付きにすること。
pub(crate) fn member_mail_ids_sql(projects: &str) -> String {
    format!(
        "SELECT mail_id FROM mail_project_assignments WHERE project_id IN ({projects})
         UNION ALL
         SELECT mail_id FROM mail_related_projects WHERE project_id IN ({projects})"
    )
}

/// `?1, ?2, ..., ?n`
pub(crate) fn numbered_placeholders(n: usize) -> String {
    (1..=n)
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::assignment_review::{move_mail_to_project, reject_classification};
    use crate::db::assignments::{assign_mail, get_mails_by_project};
    use crate::db::{mails, projects, search};
    use crate::test_helpers::{listed_mail_ids, make_mail, setup_db};

    fn create_project(conn: &Connection, id: &str, parent: Option<&str>) {
        projects::insert_project_with_id(conn, id, "acc1", id, None, None, parent).unwrap();
    }

    /// 主案件 a のメール m1 と、ほかの案件 b・c
    fn setup() -> Connection {
        let conn = setup_db();
        for id in ["a", "b", "c"] {
            create_project(&conn, id, None);
        }
        let mut mail = make_mail("m1", "<m1@ex.com>", "打ち合わせ", "2026-12-19T10:00:00Z");
        mail.body_text = Some("スピーカーの予算".into());
        mails::insert_mail(&conn, &mail).unwrap();
        assign_mail(&conn, "m1", "a", "user", None).unwrap();
        conn
    }

    fn links(conn: &Connection) -> (Option<String>, Vec<String>) {
        let p = get_mail_projects(conn, "m1").unwrap();
        (p.main_project_id, p.related_project_ids)
    }

    fn main_and_related(main: &str, related: &[&str]) -> (Option<String>, Vec<String>) {
        (
            Some(main.to_string()),
            related.iter().map(|id| id.to_string()).collect(),
        )
    }

    #[test]
    fn test_related_projects_are_added_without_changing_the_main_one() {
        let conn = setup();
        add_related_project(&conn, "m1", "c").unwrap();
        add_related_project(&conn, "m1", "b").unwrap();
        add_related_project(&conn, "m1", "b").unwrap();
        assert_eq!(links(&conn), main_and_related("a", &["c", "b"]));
    }

    #[test]
    fn test_removing_a_related_project_keeps_the_others() {
        let conn = setup();
        add_related_project(&conn, "m1", "b").unwrap();
        add_related_project(&conn, "m1", "c").unwrap();
        remove_related_project(&conn, "m1", "b").unwrap();
        remove_related_project(&conn, "m1", "b").unwrap();
        assert_eq!(links(&conn), main_and_related("a", &["c"]));
    }

    #[test]
    fn test_projects_that_cannot_be_related_are_rejected() {
        let conn = setup();
        projects::archive_project(&conn, "c").unwrap();
        mails::insert_mail(
            &conn,
            &make_mail("unfiled", "<u@ex.com>", "S", "2026-12-19T10:00:00Z"),
        )
        .unwrap();
        for (mail_id, project_id, reason) in [
            ("m1", "a", "主案件"),
            ("m1", "c", "アーカイブ済み"),
            ("m1", "ghost", "見つかりません"),
            ("unfiled", "b", "先に"),
        ] {
            let error = add_related_project(&conn, mail_id, project_id)
                .expect_err(project_id)
                .to_string();
            assert!(error.contains(reason), "{project_id}: {error}");
        }
    }

    #[test]
    fn test_db_rejects_a_related_project_of_another_account() {
        let conn = setup();
        conn.execute(
            "INSERT INTO accounts (id, name, email, imap_host, smtp_host, auth_type, provider)
             VALUES ('acc2', 'T', 't2@e.com', 'i', 's', 'plain', 'other')",
            [],
        )
        .unwrap();
        projects::insert_project_with_id(&conn, "x", "acc2", "x", None, None, None).unwrap();
        let result = conn.execute(
            "INSERT INTO mail_related_projects (mail_id, project_id) VALUES ('m1', 'x')",
            [],
        );
        let error = result.unwrap_err().to_string();
        assert!(error.contains("same account"), "{error}");
    }

    #[test]
    fn test_moving_the_mail_to_a_related_project_makes_it_the_main_one() {
        let conn = setup();
        add_related_project(&conn, "m1", "b").unwrap();
        add_related_project(&conn, "m1", "c").unwrap();
        move_mail_to_project(&conn, "m1", "b").unwrap();
        assert_eq!(links(&conn), main_and_related("b", &["c"]));
    }

    /// 未分類に戻ったメールを、AI 分類・スレッド追従（assign_mail）が関連案件へ入れる
    #[test]
    fn test_related_projects_survive_losing_the_main_one_until_filed_there() {
        let conn = setup();
        add_related_project(&conn, "m1", "b").unwrap();
        add_related_project(&conn, "m1", "c").unwrap();
        conn.execute("UPDATE mail_project_assignments SET assigned_by = 'ai'", [])
            .unwrap();
        reject_classification(&conn, "m1").unwrap();
        assert_eq!(links(&conn), (None, vec!["b".into(), "c".into()]));
        assert_eq!(listed_mail_ids(&conn, "b"), ["m1"]);

        assign_mail(&conn, "m1", "b", "ai", Some(0.9)).unwrap();
        assert_eq!(links(&conn), main_and_related("b", &["c"]));
    }

    #[test]
    fn test_merge_carries_related_mails_over_to_the_target() {
        let conn = setup();
        add_related_project(&conn, "m1", "b").unwrap();
        projects::merge_projects(&conn, "b", "c").unwrap();
        assert_eq!(links(&conn), main_and_related("a", &["c"]));

        // 統合先が主案件なら、関連案件としては残らない
        projects::merge_projects(&conn, "c", "a").unwrap();
        assert_eq!(links(&conn), main_and_related("a", &[]));
    }

    #[test]
    fn test_merging_the_main_project_into_a_related_one_leaves_a_single_link() {
        let conn = setup();
        add_related_project(&conn, "m1", "b").unwrap();
        projects::merge_projects(&conn, "a", "b").unwrap();
        assert_eq!(links(&conn), main_and_related("b", &[]));
    }

    #[test]
    fn test_related_mail_is_listed_once_in_every_project_it_belongs_to() {
        let conn = setup();
        create_project(&conn, "a-child", Some("a"));
        add_related_project(&conn, "m1", "b").unwrap();
        add_related_project(&conn, "m1", "a-child").unwrap();
        for project_id in ["a", "a-child", "b"] {
            assert_eq!(listed_mail_ids(&conn, project_id), ["m1"], "{project_id}");
        }
        assert!(listed_mail_ids(&conn, "c").is_empty());
    }

    /// 主案件が別の場所にあっても、どの子案件のメールとして出ているかを示す
    #[test]
    fn test_aggregated_list_labels_the_related_child_project() {
        let conn = setup();
        create_project(&conn, "b-child", Some("b"));
        add_related_project(&conn, "m1", "b-child").unwrap();
        let page = mails::get_thread_page_by_project(&conn, "b", 10, 0, false).unwrap();
        let labels: Vec<&str> = page.threads[0]
            .projects
            .iter()
            .map(|p| p.display_path.as_str())
            .collect();
        assert_eq!(labels, ["b-child"]);
    }

    #[test]
    fn test_unread_related_mail_is_counted_in_both_projects() {
        let conn = setup();
        add_related_project(&conn, "m1", "b").unwrap();
        let counts = mails::get_unread_counts(&conn, "acc1").unwrap();
        assert_eq!(counts.by_project.get("a"), Some(&1));
        assert_eq!(counts.by_project.get("b"), Some(&1));
        assert_eq!(counts.by_project.get("c"), None);
        assert_eq!(counts.unclassified, 0);
    }

    #[test]
    fn test_search_within_a_related_project_finds_the_mail_under_its_main_project() {
        let conn = setup();
        add_related_project(&conn, "m1", "b").unwrap();
        let found = |project_id| {
            search::search_mails(&conn, "acc1", "スピーカー", Some(project_id), 10).unwrap()
        };
        let results = found("b");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].project_id.as_deref(), Some("a"));
        assert!(found("c").is_empty());
    }

    #[test]
    fn test_project_note_digest_reads_related_mails() {
        let conn = setup();
        add_related_project(&conn, "m1", "b").unwrap();
        let mails = get_mails_by_project(&conn, "b").unwrap();
        assert_eq!(mails.len(), 1);
        assert_eq!(mails[0].assigned_project_id.as_deref(), Some("a"));
    }
}
