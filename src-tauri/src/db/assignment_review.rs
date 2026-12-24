//! 割り当てに対するユーザーの判断（承認・却下・移動）の書き込み。
//!
//! 割り当て・訂正ログ（`correction_log`）・スレッド追従の除外（`follow_exclusions`）を
//! 1 トランザクションで揃える。db 層に置くのは、案件のマージ（`projects::merge_projects`）が
//! 自分のトランザクションの中で同じ付け替えを行うため。

use rusqlite::{params, Connection, OptionalExtension};

use crate::db::assignments::{
    assign_mail, ensure_assignable, get_assignment_info, insert_correction,
};
use crate::error::AppError;

/// Approve (or correct) a classification.
/// If `project_id` differs from the current assignment, records the old project
/// in `corrected_from` and updates `project_id`. Sets `assigned_by` to 'user'.
/// Returns `MailNotFound` if no assignment row exists for `mail_id`.
pub fn approve_classification(
    conn: &Connection,
    mail_id: &str,
    project_id: &str,
) -> Result<(), AppError> {
    // assignment の更新と correction_log への記録を原子的に行う
    let tx = conn.unchecked_transaction()?;
    approve_classification_in_tx(&tx, mail_id, project_id)?;
    tx.commit()?;
    Ok(())
}

/// `approve_classification` の本体。呼び出し側でトランザクション境界を張ること
/// （`move_mail_to_project` が自トランザクション内から再利用する）。
fn approve_classification_in_tx(
    conn: &Connection,
    mail_id: &str,
    project_id: &str,
) -> Result<(), AppError> {
    // Fetch current assignment
    let current_project: String = conn
        .query_row(
            "SELECT project_id FROM mail_project_assignments WHERE mail_id = ?1",
            params![mail_id],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| AppError::MailNotFound(mail_id.to_string()))?;

    if current_project == project_id {
        // Same project — just mark as user-approved
        conn.execute(
            "UPDATE mail_project_assignments
             SET assigned_by = 'user'
             WHERE mail_id = ?1",
            params![mail_id],
        )?;
    } else {
        // Different project — record correction
        reassign_with_correction(conn, mail_id, &current_project, project_id)?;
    }
    Ok(())
}

/// 割り当てをユーザー操作として別案件へ付け替え、correction_log に記録する共通処理。
/// `corrected_from` に旧案件を残し、LLM のフィードバック用の訂正ログも書く。
/// 複数書き込みのため、呼び出し側でトランザクション境界を張ること
/// （approve_classification と projects::merge_projects が共用する）。
pub(crate) fn reassign_with_correction(
    conn: &Connection,
    mail_id: &str,
    from_project: &str,
    to_project: &str,
) -> Result<(), AppError> {
    ensure_assignable(conn, mail_id, to_project)?;
    // パスの解決は行の更新前に行う（from がこの後の処理で消える場合に備える）
    let from_path = crate::db::projects::project_path_string(conn, from_project)?;
    let to_path = crate::db::projects::project_path_string(conn, to_project)?;
    conn.execute(
        "UPDATE mail_project_assignments
         SET project_id = ?1, assigned_by = 'user', corrected_from = ?2
         WHERE mail_id = ?3",
        params![to_project, from_project, mail_id],
    )?;
    insert_correction(
        conn,
        mail_id,
        Some(from_project),
        Some(&from_path),
        to_project,
        &to_path,
    )?;
    Ok(())
}

/// Delete the assignment for a mail (reject classification).
/// Returns `MailNotFound` if no assignment row exists for `mail_id`.
///
/// 却下は「このメールをこの案件に入れない」というユーザーの明示的な意思表示のため、
/// スレッド追従の除外トゥームストーン（`follow_exclusions`）に記録する。これにより
/// `auto_follow_threads` がスレッド仲間の割り当てを根拠に黙って再割り当てするのを防ぐ。
/// ユーザーが後から手動で割り当て直す（`move_mail_to_project`）と除外は解除される。
pub fn reject_classification(conn: &Connection, mail_id: &str) -> Result<(), AppError> {
    // 割り当て解除と除外トゥームストーンの記録を原子的に行う
    let tx = conn.unchecked_transaction()?;
    // 却下できるのは AI の割り当てだけ。呼び出し側が割り当ての変更を知らずに却下しても、
    // その間に手で振り分けた割り当てを消さない
    let affected = tx.execute(
        "DELETE FROM mail_project_assignments WHERE mail_id = ?1 AND assigned_by = 'ai'",
        params![mail_id],
    )?;
    if affected == 0 {
        return Err(AppError::MailNotFound(mail_id.to_string()));
    }
    add_follow_exclusion(&tx, mail_id)?;
    tx.commit()?;
    Ok(())
}

/// スレッド追従の除外トゥームストーンにメールを記録する（冪等）。
pub(crate) fn add_follow_exclusion(conn: &Connection, mail_id: &str) -> Result<(), AppError> {
    conn.execute(
        "INSERT OR IGNORE INTO follow_exclusions (mail_id) VALUES (?1)",
        params![mail_id],
    )?;
    Ok(())
}

/// スレッド追従の除外トゥームストーンからメールを取り除く（冪等）。
/// ユーザーが手動で割り当て直したときに「意思を変えた」として除外を解く。
pub(crate) fn remove_follow_exclusion(conn: &Connection, mail_id: &str) -> Result<(), AppError> {
    conn.execute(
        "DELETE FROM follow_exclusions WHERE mail_id = ?1",
        params![mail_id],
    )?;
    Ok(())
}

/// Move a mail to a project. Handles both classified and unclassified mails.
/// If the mail was already assigned, updates the assignment and logs the correction.
/// If unclassified, creates a new assignment and logs the correction.
pub fn move_mail_to_project(
    conn: &Connection,
    mail_id: &str,
    project_id: &str,
) -> Result<(), AppError> {
    // assignment・correction_log・除外解除の複数書き込みを原子的に行う
    let tx = conn.unchecked_transaction()?;
    let current = get_assignment_info(&tx, mail_id)?;
    match current {
        Some((current_project_id, _, _)) => {
            // Already assigned — reuse approve logic which handles correction_log
            if current_project_id != project_id {
                approve_classification_in_tx(&tx, mail_id, project_id)?;
            }
        }
        None => {
            // Unclassified — create new assignment and log
            assign_mail(&tx, mail_id, project_id, "user", Some(1.0))?;
            let to_path = crate::db::projects::project_path_string(&tx, project_id)?;
            insert_correction(&tx, mail_id, None, None, project_id, &to_path)?;
        }
    }
    // ユーザーが明示的に案件へ割り当てた＝過去の却下の意思を撤回したとみなし、
    // スレッド追従の除外を解除する（以後はこのメールも追従対象に戻る）
    remove_follow_exclusion(&tx, mail_id)?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::assignments::{get_recent_corrections, get_unclassified_mail_ids};
    use crate::db::{mails, projects};
    use crate::models::mail::Mail;
    use crate::test_helpers::setup_db;

    fn create_project(conn: &Connection, id: &str, account_id: &str, name: &str) {
        projects::insert_project_with_id(conn, id, account_id, name, None, None, None).unwrap();
    }

    fn make_mail(id: &str, account_id: &str, subject: &str, date: &str) -> Mail {
        let message_id = format!("<{id}@example.com>");
        let mut mail = crate::test_helpers::make_mail(id, &message_id, subject, date);
        mail.account_id = account_id.into();
        mail
    }

    fn insert_mail(conn: &Connection, mail: &Mail) {
        mails::insert_mail(conn, mail).unwrap();
    }

    #[test]
    fn test_review_operations_do_not_move_mail_into_archived_project() {
        let conn = setup_db();
        create_project(&conn, "active", "acc1", "Active");
        create_project(&conn, "archived", "acc1", "Archived");
        insert_mail(&conn, &make_mail("m1", "acc1", "S", "2026-04-13T10:00:00"));
        insert_mail(&conn, &make_mail("m2", "acc1", "S", "2026-04-13T10:00:00"));
        assign_mail(&conn, "m1", "active", "ai", Some(0.5)).unwrap();
        projects::insert_project_with_id(
            &conn,
            "child",
            "acc1",
            "Child",
            None,
            None,
            Some("archived"),
        )
        .unwrap();
        conn.execute(
            "UPDATE projects SET is_archived = TRUE WHERE id = 'archived'",
            [],
        )
        .unwrap();

        // 割り当て済み（付け替え）・未分類（新規）・承認時の修正
        for result in [
            move_mail_to_project(&conn, "m1", "archived"),
            move_mail_to_project(&conn, "m2", "archived"),
            approve_classification(&conn, "m1", "archived"),
            // 祖先だけがアーカイブ済み
            move_mail_to_project(&conn, "m1", "child"),
        ] {
            assert!(matches!(result, Err(AppError::Validation(_))), "{result:?}");
        }

        let (project_id, assigned_by, _) = get_assignment_info(&conn, "m1").unwrap().unwrap();
        assert_eq!(
            (project_id.as_str(), assigned_by.as_str()),
            ("active", "ai")
        );
        assert!(get_assignment_info(&conn, "m2").unwrap().is_none());
        assert!(get_recent_corrections(&conn, "acc1", 20)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn test_approve_in_place_is_allowed_after_the_project_was_archived() {
        let conn = setup_db();
        create_project(&conn, "p", "acc1", "P");
        insert_mail(&conn, &make_mail("m1", "acc1", "S", "2026-04-13T10:00:00"));
        assign_mail(&conn, "m1", "p", "ai", Some(0.5)).unwrap();
        projects::archive_project(&conn, "p").unwrap();

        approve_classification(&conn, "m1", "p").unwrap();
    }

    #[test]
    fn test_approve_same_project() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");

        let m1 = make_mail("m1", "acc1", "Subject", "2026-04-13T10:00:00");
        insert_mail(&conn, &m1);
        assign_mail(&conn, "m1", "proj1", "ai", Some(0.88)).unwrap();

        // Approve with same project — just changes assigned_by to user
        approve_classification(&conn, "m1", "proj1").unwrap();

        let info = get_assignment_info(&conn, "m1").unwrap().unwrap();
        assert_eq!(info.0, "proj1");
        assert_eq!(info.1, "user");
    }

    #[test]
    fn test_approve_different_project() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");
        create_project(&conn, "proj2", "acc1", "Project Beta");

        let m1 = make_mail("m1", "acc1", "Subject", "2026-04-13T10:00:00");
        insert_mail(&conn, &m1);
        assign_mail(&conn, "m1", "proj1", "ai", Some(0.6)).unwrap();

        // Approve with different project — corrects the assignment
        approve_classification(&conn, "m1", "proj2").unwrap();

        let info = get_assignment_info(&conn, "m1").unwrap().unwrap();
        assert_eq!(info.0, "proj2");
        assert_eq!(info.1, "user");

        // Verify corrected_from is recorded
        let corrected_from: Option<String> = conn
            .query_row(
                "SELECT corrected_from FROM mail_project_assignments WHERE mail_id = 'm1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(corrected_from, Some("proj1".to_string()));
    }

    #[test]
    fn test_approve_nonexistent_returns_error() {
        let conn = setup_db();
        let result = approve_classification(&conn, "nonexistent", "proj1");
        assert!(result.is_err());
    }

    #[test]
    fn test_reject_classification() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");

        let m1 = make_mail("m1", "acc1", "Subject", "2026-04-13T10:00:00");
        insert_mail(&conn, &m1);
        assign_mail(&conn, "m1", "proj1", "ai", Some(0.5)).unwrap();

        reject_classification(&conn, "m1").unwrap();

        // Should now be unclassified
        let info = get_assignment_info(&conn, "m1").unwrap();
        assert!(info.is_none());

        let unclassified = get_unclassified_mail_ids(&conn, "acc1").unwrap();
        assert_eq!(unclassified, ["m1"]);
    }

    #[test]
    fn test_reject_does_not_remove_manual_assignment() {
        // AI の割り当てを手で直した後に却下しても、手動の割り当ては消さない
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");
        insert_mail(
            &conn,
            &make_mail("m1", "acc1", "Subject", "2026-04-13T10:00:00"),
        );
        assign_mail(&conn, "m1", "proj1", "user", Some(1.0)).unwrap();

        assert!(matches!(
            reject_classification(&conn, "m1"),
            Err(AppError::MailNotFound(_))
        ));
        assert!(get_assignment_info(&conn, "m1").unwrap().is_some());
    }

    #[test]
    fn test_reject_nonexistent_returns_error() {
        let conn = setup_db();
        let result = reject_classification(&conn, "nonexistent");
        assert!(result.is_err());
    }

    #[test]
    fn test_approve_classification_writes_correction_log() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");
        create_project(&conn, "proj2", "acc1", "Project Beta");

        let m1 = make_mail("m1", "acc1", "Subject", "2026-04-13T10:00:00");
        insert_mail(&conn, &m1);
        assign_mail(&conn, "m1", "proj1", "ai", Some(0.8)).unwrap();

        approve_classification(&conn, "m1", "proj2").unwrap();

        let corrections = get_recent_corrections(&conn, "acc1", 20).unwrap();
        assert_eq!(corrections.len(), 1);
        assert_eq!(corrections[0].from_path, Some("Project Alpha".to_string()));
        assert_eq!(corrections[0].to_path, "Project Beta");
    }

    #[test]
    fn test_approve_same_project_no_correction_log() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");

        let m1 = make_mail("m1", "acc1", "Subject", "2026-04-13T10:00:00");
        insert_mail(&conn, &m1);
        assign_mail(&conn, "m1", "proj1", "ai", Some(0.8)).unwrap();

        approve_classification(&conn, "m1", "proj1").unwrap();

        let corrections = get_recent_corrections(&conn, "acc1", 20).unwrap();
        assert!(corrections.is_empty());
    }

    #[test]
    fn test_move_mail_from_unclassified() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");

        let m1 = make_mail("m1", "acc1", "Subject", "2026-04-13T10:00:00");
        insert_mail(&conn, &m1);

        move_mail_to_project(&conn, "m1", "proj1").unwrap();

        let info = get_assignment_info(&conn, "m1").unwrap().unwrap();
        assert_eq!(info.0, "proj1");
        assert_eq!(info.1, "user");

        let corrections = get_recent_corrections(&conn, "acc1", 20).unwrap();
        assert_eq!(corrections.len(), 1);
        assert!(corrections[0].from_path.is_none());
    }

    #[test]
    fn test_move_mail_between_projects() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");
        create_project(&conn, "proj2", "acc1", "Project Beta");

        let m1 = make_mail("m1", "acc1", "Subject", "2026-04-13T10:00:00");
        insert_mail(&conn, &m1);
        assign_mail(&conn, "m1", "proj1", "ai", Some(0.9)).unwrap();

        move_mail_to_project(&conn, "m1", "proj2").unwrap();

        let info = get_assignment_info(&conn, "m1").unwrap().unwrap();
        assert_eq!(info.0, "proj2");

        let corrections = get_recent_corrections(&conn, "acc1", 20).unwrap();
        assert_eq!(corrections.len(), 1);
    }

    #[test]
    fn test_move_mail_to_same_project_noop() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");

        let m1 = make_mail("m1", "acc1", "Subject", "2026-04-13T10:00:00");
        insert_mail(&conn, &m1);
        assign_mail(&conn, "m1", "proj1", "ai", Some(0.9)).unwrap();

        move_mail_to_project(&conn, "m1", "proj1").unwrap();

        let corrections = get_recent_corrections(&conn, "acc1", 20).unwrap();
        assert!(corrections.is_empty());
    }

    /// 失敗注入: correction_log への INSERT を必ず失敗させるトリガーを張る
    fn inject_correction_log_failure(conn: &Connection) {
        conn.execute_batch(
            "CREATE TRIGGER fail_correction_log BEFORE INSERT ON correction_log
             BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
        )
        .unwrap();
    }

    #[test]
    fn test_approve_classification_rolls_back_assignment_on_correction_log_failure() {
        // assignment の UPDATE 成功後に correction_log の INSERT が失敗したら、
        // UPDATE ごとロールバックされること（訂正の記録なき割り当て変更を残さない）
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");
        create_project(&conn, "proj2", "acc1", "Project Beta");
        let m1 = make_mail("m1", "acc1", "Subject", "2026-04-13T10:00:00");
        insert_mail(&conn, &m1);
        assign_mail(&conn, "m1", "proj1", "ai", Some(0.6)).unwrap();

        inject_correction_log_failure(&conn);

        let result = approve_classification(&conn, "m1", "proj2");
        assert!(result.is_err(), "注入した失敗がエラーとして伝播する");

        let info = get_assignment_info(&conn, "m1").unwrap().unwrap();
        assert_eq!(info.0, "proj1", "assignment の更新がロールバックされる");
        assert_eq!(info.1, "ai", "assigned_by も元のまま");
        let corrected_from: Option<String> = conn
            .query_row(
                "SELECT corrected_from FROM mail_project_assignments WHERE mail_id = 'm1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(corrected_from.is_none(), "corrected_from も書き込まれない");
    }

    #[test]
    fn test_move_mail_to_project_rolls_back_new_assignment_on_correction_log_failure() {
        // 未分類メールへの新規割り当てでも、correction_log の失敗で
        // assignment の INSERT ごとロールバックされること
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");
        let m1 = make_mail("m1", "acc1", "Subject", "2026-04-13T10:00:00");
        insert_mail(&conn, &m1);

        inject_correction_log_failure(&conn);

        let result = move_mail_to_project(&conn, "m1", "proj1");
        assert!(result.is_err(), "注入した失敗がエラーとして伝播する");

        let info = get_assignment_info(&conn, "m1").unwrap();
        assert!(
            info.is_none(),
            "新規 assignment がロールバックされ未分類のまま"
        );
    }

    #[test]
    fn test_move_mail_between_projects_rolls_back_on_correction_log_failure() {
        // 割り当て済みメールの移動（approve_classification 経由）でも原子性が保たれること
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");
        create_project(&conn, "proj2", "acc1", "Project Beta");
        let m1 = make_mail("m1", "acc1", "Subject", "2026-04-13T10:00:00");
        insert_mail(&conn, &m1);
        assign_mail(&conn, "m1", "proj1", "ai", Some(0.9)).unwrap();

        inject_correction_log_failure(&conn);

        let result = move_mail_to_project(&conn, "m1", "proj2");
        assert!(result.is_err());

        let info = get_assignment_info(&conn, "m1").unwrap().unwrap();
        assert_eq!(info.0, "proj1", "移動がロールバックされる");
    }

    #[test]
    fn test_reject_classification_rolls_back_delete_on_exclusion_failure() {
        // 却下は DELETE（assignment）+ INSERT（follow_exclusions）の複数書き込み。
        // トゥームストーンの記録に失敗したら割り当て解除ごとロールバックされること
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");
        let m1 = make_mail("m1", "acc1", "Subject", "2026-04-13T10:00:00");
        insert_mail(&conn, &m1);
        assign_mail(&conn, "m1", "proj1", "ai", Some(0.5)).unwrap();

        conn.execute_batch(
            "CREATE TRIGGER fail_exclusion BEFORE INSERT ON follow_exclusions
             BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
        )
        .unwrap();

        let result = reject_classification(&conn, "m1");
        assert!(result.is_err(), "注入した失敗がエラーとして伝播する");

        let info = get_assignment_info(&conn, "m1").unwrap();
        assert!(info.is_some(), "assignment の削除がロールバックされる");
    }

    #[test]
    fn test_approve_reports_database_failure_as_such() {
        // 「存在しない」に丸めると、ロック競合などの一時的な障害で呼び出し側が
        // 削除済みと判断してしまう
        let conn = setup_db();
        conn.execute_batch("PRAGMA foreign_keys = OFF; DROP TABLE mail_project_assignments;")
            .unwrap();
        assert!(matches!(
            approve_classification(&conn, "m1", "p1"),
            Err(AppError::Database(_))
        ));
    }

    #[test]
    fn test_corrections_survive_project_deletion() {
        let conn = setup_db();
        let from = crate::db::projects::insert_project_with_id(
            &conn, "pf", "acc1", "照明", None, None, None,
        )
        .unwrap();
        let to = crate::db::projects::insert_project_with_id(
            &conn, "pt", "acc1", "音響", None, None, None,
        )
        .unwrap();
        let m = crate::test_helpers::make_mail("m1", "<m1@ex>", "仕込み図", "2026-07-18T10:00:00");
        crate::db::mails::insert_mail(&conn, &m).unwrap();
        assign_mail(&conn, "m1", &from.id, "ai", Some(0.9)).unwrap();

        reassign_with_correction(&conn, "m1", &from.id, &to.id).unwrap();
        // from も to も消しても few-shot は生き残る
        crate::db::projects::delete_project(&conn, &to.id).unwrap();
        crate::db::projects::delete_project(&conn, &from.id).unwrap();

        let corrections = get_recent_corrections(&conn, "acc1", 10).unwrap();
        assert_eq!(corrections.len(), 1);
        assert_eq!(corrections[0].from_path.as_deref(), Some("照明"));
        assert_eq!(corrections[0].to_path, "音響");
    }

    #[test]
    fn test_correction_snapshot_records_full_path() {
        let conn = setup_db();
        crate::db::projects::insert_project_with_id(
            &conn,
            "root",
            "acc1",
            "ツアー",
            None,
            None,
            None,
        )
        .unwrap();
        crate::db::projects::insert_project_with_id(
            &conn,
            "leaf",
            "acc1",
            "音響",
            None,
            None,
            Some("root"),
        )
        .unwrap();
        crate::db::projects::insert_project_with_id(
            &conn,
            "leaf2",
            "acc1",
            "照明",
            None,
            None,
            Some("root"),
        )
        .unwrap();
        let m = crate::test_helpers::make_mail("m1", "<m1@ex>", "S", "2026-07-18T10:00:00");
        crate::db::mails::insert_mail(&conn, &m).unwrap();
        assign_mail(&conn, "m1", "leaf", "ai", Some(0.9)).unwrap();

        reassign_with_correction(&conn, "m1", "leaf", "leaf2").unwrap();

        let c = &get_recent_corrections(&conn, "acc1", 1).unwrap()[0];
        assert_eq!(c.from_path.as_deref(), Some("ツアー > 音響"));
        assert_eq!(c.to_path, "ツアー > 照明");
    }
}
