//! 案件割り当て系の Reversible use case（Phase 4-3）。

use serde::Deserialize;

use crate::classifier::service::PendingClassifications;
use crate::context::Ctx;
use crate::db::{assignment_review, projects};
use crate::error::AppError;
use crate::usecase::{BulkResult, Registry, Risk, UseCase};

#[derive(Deserialize, schemars::JsonSchema)]
pub struct BulkMoveMailsInput {
    pub mail_ids: Vec<String>,
    pub project_id: String,
}

/// 複数メールを一括で案件へ割り当てる（部分失敗を積み上げて返す）。
pub struct BulkMoveMailsUseCase;

#[async_trait::async_trait]
impl UseCase for BulkMoveMailsUseCase {
    type Input = BulkMoveMailsInput;
    type Output = BulkResult;

    fn name(&self) -> &'static str {
        "bulk_move_mails"
    }

    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Reversible)
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        let pending = ctx.pending();
        let (result, account_id) = ctx.with_conn(|conn| {
            let mut result = BulkResult::new();
            for mail_id in input.mail_ids {
                let outcome = move_mail_inner(conn, pending, &mail_id, &input.project_id);
                result.push(mail_id, outcome);
            }
            // 案件が無ければ移動はすべて失敗していて、追従させるものも無い
            let account_id = projects::get_project(conn, &input.project_id)
                .ok()
                .map(|p| p.account_id);
            Ok((result, account_id))
        })?;
        if let Some(account_id) = account_id.filter(|_| !result.succeeded.is_empty()) {
            super::follow_threads(ctx, &account_id);
        }
        Ok(result)
    }
}

/// メール1件を案件へ割り当てる本体。`bulk_move_mails` から1件ずつ再利用される。
/// 単件移動の入口は bulk に一本化しているため、この関数を直接呼ぶ command はない
/// （設計判断: docs/adr/0004-ai-native-dispatch-architecture.md D12）。
fn move_mail_inner(
    conn: &rusqlite::Connection,
    pending: &PendingClassifications,
    mail_id: &str,
    project_id: &str,
) -> Result<(), AppError> {
    assignment_review::move_mail_to_project(conn, mail_id, project_id)?;
    // 割り当てが確定したので、残っている提案があれば除去する
    pending.remove(mail_id)
}

pub fn register_assign_cases(registry: &mut Registry) {
    registry.register(BulkMoveMailsUseCase);
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::classifier::service::ClassifyBatches;
    use crate::db::{assignments, mails, projects};
    use crate::models::classifier::{ClassifyAction, ClassifyResult};
    use crate::models::project::CreateProjectRequest;
    use crate::models::project::Project;
    use crate::state::{DbState, SyncLocks};
    use crate::test_helpers::{insert_test_mail, make_mail, setup_db};

    fn build_states() -> (DbState, PendingClassifications, ClassifyBatches, SyncLocks) {
        (
            DbState(Mutex::new(setup_db())),
            PendingClassifications::new(),
            ClassifyBatches::new(),
            SyncLocks::new(),
        )
    }

    fn create_project(db: &DbState) -> String {
        db.with_conn(|conn| {
            let req = CreateProjectRequest {
                account_id: "acc1".into(),
                name: "Proj".into(),
                description: None,
                color: None,
                parent_id: None,
            };
            Ok(projects::insert_project(conn, &req)?.id)
        })
        .unwrap()
    }

    /// 単件移動は bulk に一本化しているため、1要素での呼び出しが従来の
    /// move_mail と同じ結果になることを担保する（ADR 0004 D12）。
    #[tokio::test]
    async fn test_bulk_move_single_mail_assigns_project() {
        let (db, pending, batches, locks) = build_states();
        db.with_conn(|conn| {
            insert_test_mail(conn, "m1", "Hello");
            Ok(())
        })
        .unwrap();
        let project_id = create_project(&db);
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks);

        let result = BulkMoveMailsUseCase
            .run(
                BulkMoveMailsInput {
                    mail_ids: vec!["m1".into()],
                    project_id: project_id.clone(),
                },
                &ctx,
            )
            .await
            .expect("move should succeed");

        assert_eq!(result.succeeded.len(), 1);
        assert!(result.failed.is_empty());
        let assigned = db
            .with_conn(|conn| assignments::get_mails_by_project(conn, &project_id))
            .unwrap();
        assert_eq!(assigned.len(), 1);
    }

    #[tokio::test]
    async fn test_bulk_move_makes_replies_follow_the_thread() {
        let (db, pending, batches, locks) = build_states();
        db.with_conn(|conn| {
            insert_test_mail(conn, "m1", "Hello");
            crate::test_helpers::insert_reply(conn, "m2", "m1");
            Ok(())
        })
        .unwrap();
        let project_id = create_project(&db);
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks);

        BulkMoveMailsUseCase
            .run(
                BulkMoveMailsInput {
                    mail_ids: vec!["m1".into()],
                    project_id: project_id.clone(),
                },
                &ctx,
            )
            .await
            .expect("move should succeed");

        let followed = db
            .with_conn(|conn| Ok(crate::test_helpers::assigned_project(conn, "m2")))
            .unwrap();
        assert_eq!(followed, Some(project_id));
    }

    #[tokio::test]
    async fn test_failed_thread_follow_does_not_fail_the_move() {
        let (db, pending, batches, locks) = build_states();
        db.with_conn(|conn| {
            insert_test_mail(conn, "m1", "Hello");
            crate::test_helpers::insert_reply(conn, "m2", "m1");
            conn.execute_batch(
                "CREATE TRIGGER fail_follow BEFORE INSERT ON mail_project_assignments
                 WHEN NEW.mail_id = 'm2'
                 BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
            )?;
            Ok(())
        })
        .unwrap();
        let project_id = create_project(&db);
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks);

        let result = BulkMoveMailsUseCase
            .run(
                BulkMoveMailsInput {
                    mail_ids: vec!["m1".into()],
                    project_id: project_id.clone(),
                },
                &ctx,
            )
            .await
            .expect("追従の失敗で移動を失敗にしない");

        assert_eq!(result.succeeded.len(), 1);
        let (moved, followed) = db
            .with_conn(|conn| {
                Ok((
                    crate::test_helpers::assigned_project(conn, "m1"),
                    crate::test_helpers::assigned_project(conn, "m2"),
                ))
            })
            .unwrap();
        assert_eq!(moved, Some(project_id));
        assert_eq!(followed, None);
    }

    #[tokio::test]
    async fn test_bulk_move_collects_partial_failures() {
        let (db, pending, batches, locks) = build_states();
        db.with_conn(|conn| {
            insert_test_mail(conn, "m1", "Hello");
            Ok(())
        })
        .unwrap();
        let project_id = create_project(&db);
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks);

        let result = BulkMoveMailsUseCase
            .run(
                BulkMoveMailsInput {
                    mail_ids: vec!["m1".into(), "ghost".into()],
                    project_id,
                },
                &ctx,
            )
            .await
            .expect("bulk move should not fail entirely");

        assert_eq!(result.succeeded, vec!["m1".to_string()]);
        assert_eq!(result.failed.len(), 1);
    }

    fn pending_create_result() -> ClassifyResult {
        ClassifyResult {
            action: ClassifyAction::Create {
                project_name: "Suggested".into(),
                description: "desc".into(),
                parent_project_id: None,
            },
            confidence: 0.8,
            reason: "test".into(),
        }
    }

    fn insert_project_for(conn: &rusqlite::Connection, name: &str) -> Project {
        let req = CreateProjectRequest {
            account_id: "acc1".into(),
            name: name.into(),
            description: None,
            color: None,
            parent_id: None,
        };
        projects::insert_project(conn, &req).unwrap()
    }

    #[test]
    fn test_move_mail_between_projects() {
        let conn = setup_db();
        insert_test_mail(&conn, "m1", "Moving Mail");

        let req1 = CreateProjectRequest {
            account_id: "acc1".into(),
            name: "Project A".into(),
            description: None,
            color: None,
            parent_id: None,
        };
        let req2 = CreateProjectRequest {
            account_id: "acc1".into(),
            name: "Project B".into(),
            description: None,
            color: None,
            parent_id: None,
        };
        let proj_a = projects::insert_project(&conn, &req1).unwrap();
        let proj_b = projects::insert_project(&conn, &req2).unwrap();

        assignments::assign_mail(&conn, "m1", &proj_a.id, "ai", Some(0.9)).unwrap();
        assignment_review::move_mail_to_project(&conn, "m1", &proj_b.id).unwrap();

        let mails_a = assignments::get_mails_by_project(&conn, &proj_a.id).unwrap();
        let mails_b = assignments::get_mails_by_project(&conn, &proj_b.id).unwrap();
        assert!(mails_a.is_empty());
        assert_eq!(mails_b.len(), 1);
        assert_eq!(mails_b[0].id, "m1");
    }

    #[test]
    fn test_move_mail_removes_pending_entry() {
        let conn = setup_db();
        let pending = PendingClassifications::new();
        insert_test_mail(&conn, "m1", "Subject");
        let proj = insert_project_for(&conn, "Proj");
        pending
            .insert("m1".into(), pending_create_result())
            .unwrap();

        move_mail_inner(&conn, &pending, "m1", &proj.id).unwrap();

        assert!(
            !pending.contains("m1").unwrap(),
            "手動割り当てで確定したら提案は残らない"
        );
    }

    #[test]
    fn test_move_mail_failure_keeps_pending_entry() {
        let conn = setup_db();
        let pending = PendingClassifications::new();
        // メールがDBに無いので move は失敗する
        pending
            .insert("ghost".into(), pending_create_result())
            .unwrap();

        let result = move_mail_inner(&conn, &pending, "ghost", "proj-x");

        assert!(result.is_err());
        assert!(
            pending.contains("ghost").unwrap(),
            "割り当てが確定していないときは提案を保持する"
        );
    }

    #[test]
    fn test_bulk_move_mails_partial_failure_continues() {
        let conn = setup_db();
        let m1 = make_mail("m1", "<msg1@ex.com>", "Hello", "2026-07-13T10:00:00");
        mails::insert_mail(&conn, &m1).unwrap();
        // m2 は存在しないメールIDのまま呼ぶ（DBに未挿入）

        let req = CreateProjectRequest {
            account_id: "acc1".into(),
            name: "Proj".into(),
            description: None,
            color: None,
            parent_id: None,
        };
        let proj = projects::insert_project(&conn, &req).unwrap();

        let mut result = BulkResult::new();
        for mail_id in ["m1", "m2"] {
            let outcome = assignment_review::move_mail_to_project(&conn, mail_id, &proj.id);
            result.push(mail_id.to_string(), outcome);
        }

        assert_eq!(result.succeeded, vec!["m1".to_string()]);
        assert_eq!(result.failed.len(), 1);
        assert_eq!(result.failed[0].0, "m2");

        let assigned = assignments::get_mails_by_project(&conn, &proj.id).unwrap();
        assert_eq!(assigned.len(), 1);
        assert_eq!(assigned[0].id, "m1");
    }

    #[test]
    fn test_bulk_move_mails_removes_pending_for_succeeded_only() {
        // 割り当てが確定した m1 の Create 提案は除去され、失敗した m2 の提案は残る
        use crate::classifier::service::PendingClassifications;
        use crate::models::classifier::{ClassifyAction, ClassifyResult};

        let conn = setup_db();
        let pending = PendingClassifications::new();
        let m1 = make_mail("m1", "<msg1@ex.com>", "Hello", "2026-07-13T10:00:00");
        mails::insert_mail(&conn, &m1).unwrap();
        // m2 はDBに存在しない → move は失敗する

        let req = CreateProjectRequest {
            account_id: "acc1".into(),
            name: "Proj".into(),
            description: None,
            color: None,
            parent_id: None,
        };
        let proj = projects::insert_project(&conn, &req).unwrap();

        let suggestion = ClassifyResult {
            action: ClassifyAction::Create {
                project_name: "Suggested".into(),
                description: "desc".into(),
                parent_project_id: None,
            },
            confidence: 0.8,
            reason: "test".into(),
        };
        pending.insert("m1".into(), suggestion.clone()).unwrap();
        pending.insert("m2".into(), suggestion).unwrap();

        // bulk_move_mails コマンド本体と同じループ
        let mut result = BulkResult::new();
        for mail_id in ["m1", "m2"] {
            let outcome = move_mail_inner(&conn, &pending, mail_id, &proj.id);
            result.push(mail_id.to_string(), outcome);
        }

        assert_eq!(result.succeeded, vec!["m1".to_string()]);
        assert!(!pending.contains("m1").unwrap(), "確定した提案は除去");
        assert!(pending.contains("m2").unwrap(), "失敗した提案は保持");
    }

    #[test]
    fn test_bulk_move_mails_all_succeed() {
        let conn = setup_db();
        let m1 = make_mail("m1", "<msg1@ex.com>", "Hello", "2026-07-13T10:00:00");
        let m2 = make_mail("m2", "<msg2@ex.com>", "World", "2026-07-13T11:00:00");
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

        let mut result = BulkResult::new();
        for mail_id in ["m1", "m2"] {
            let outcome = assignment_review::move_mail_to_project(&conn, mail_id, &proj.id);
            result.push(mail_id.to_string(), outcome);
        }

        assert_eq!(result.succeeded.len(), 2);
        assert!(result.failed.is_empty());
    }
}
