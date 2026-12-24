//! AI の分類に対する人の判断（割り当ての承認・却下と、新規案件の候補の承認・却下）の use case。
//!
//! どれも UI 専用。「人が確かめた」という記録を LLM に付けさせないためで、
//! 新規案件の候補は、プロセス内のメモリにある点でも画面に依存する（ADR 0004 D13）。

use std::collections::HashSet;

use serde::Deserialize;

use crate::context::Ctx;
use crate::db::{accounts, assignment_review, assignments, projects};
use crate::error::AppError;
use crate::models::project::Project;
use crate::usecase::{Registry, Risk, UseCase};

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ApproveClassificationInput {
    pub mail_id: String,
    /// 今の割り当てと違う案件なら、承認ではなく訂正として記録する
    pub project_id: String,
}

pub struct ApproveClassificationUseCase;

#[async_trait::async_trait]
impl UseCase for ApproveClassificationUseCase {
    type Input = ApproveClassificationInput;
    type Output = ();

    fn name(&self) -> &'static str {
        "approve_classification"
    }

    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Reversible)
    }

    fn ui_only(&self) -> bool {
        true
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        let account = ctx.with_conn(|conn| {
            let account = accounts::get_account_of_mail(conn, &input.mail_id)?;
            assignment_review::approve_classification(conn, &input.mail_id, &input.project_id)?;
            // 割り当てが確定したので、新規案件の候補から外す
            ctx.pending().remove(&input.mail_id)?;
            Ok(account)
        })?;
        super::follow_threads(ctx, &account.id);
        Ok(())
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct RejectClassificationInput {
    pub mail_id: String,
}

pub struct RejectClassificationUseCase;

#[async_trait::async_trait]
impl UseCase for RejectClassificationUseCase {
    type Input = RejectClassificationInput;
    type Output = ();

    fn name(&self) -> &'static str {
        "reject_classification"
    }

    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Reversible)
    }

    fn ui_only(&self) -> bool {
        true
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        let rejected = ctx.with_conn(|conn| {
            let account = accounts::get_account_of_mail(conn, &input.mail_id)?;
            assignment_review::reject_classification(conn, &input.mail_id)?;
            Ok(account)
        });
        match rejected {
            Ok(account) => {
                super::follow_threads(ctx, &account.id);
                Ok(())
            }
            // AI の割り当てがもう無い。望んだ状態になっているので失敗にしない
            Err(AppError::MailNotFound(_)) => Ok(()),
            Err(e) => Err(e),
        }
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ApproveProjectCandidateInput {
    pub candidate_id: String,
    pub name: String,
    pub description: Option<String>,
    pub parent_project_id: Option<String>,
    /// 案件に入れず、未分類に残すメール
    pub excluded_mail_ids: Vec<String>,
}

/// 新規案件の候補を承認し、案件の作成とメールの割り当てを 1 トランザクションで行う。
pub struct ApproveProjectCandidateUseCase;

#[async_trait::async_trait]
impl UseCase for ApproveProjectCandidateUseCase {
    type Input = ApproveProjectCandidateInput;
    type Output = Project;

    fn name(&self) -> &'static str {
        "approve_project_candidate"
    }

    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Reversible)
    }

    fn ui_only(&self) -> bool {
        true
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        let name = input.name.trim();
        if name.is_empty() {
            return Err(AppError::Validation("案件名を入力してください".into()));
        }
        let excluded_ids: HashSet<String> = input.excluded_mail_ids.into_iter().collect();
        let project = ctx.with_conn_mut(|conn| {
            let Some((account_id, candidate)) = ctx.pending().get(&input.candidate_id)? else {
                return Err(AppError::Validation(
                    "この新規案件の候補はもうありません".into(),
                ));
            };
            let tx = conn.transaction()?;
            // 候補を出した後に移動・アーカイブ・削除されたメールには触れない
            let unclassified: HashSet<String> =
                assignments::get_unclassified_mail_ids(&tx, &account_id)?
                    .into_iter()
                    .collect();
            let (excluded, included): (Vec<&str>, Vec<&str>) = candidate
                .mails
                .iter()
                .map(|mail| mail.mail_id.as_str())
                .filter(|id| unclassified.contains(*id))
                .partition(|id| excluded_ids.contains(*id));
            if included.is_empty() {
                return Err(AppError::Validation(
                    "案件に入れるメールがありません".into(),
                ));
            }
            let project = projects::insert_project_with_id(
                &tx,
                &uuid::Uuid::new_v4().to_string(),
                &account_id,
                name,
                input.description.as_deref(),
                None,
                input.parent_project_id.as_deref(),
            )?;
            for mail_id in included {
                assignments::assign_mail(&tx, mail_id, &project.id, "user", Some(1.0))?;
                assignment_review::remove_follow_exclusion(&tx, mail_id)?;
            }
            for mail_id in &excluded {
                assignment_review::add_follow_exclusion(&tx, mail_id)?;
            }
            tx.commit()?;
            ctx.batches()
                .defer(&account_id, excluded.into_iter().map(str::to_string))?;
            ctx.pending().remove_candidate(&input.candidate_id)?;
            Ok(project)
        })?;
        super::follow_threads(ctx, &project.account_id);
        Ok(project)
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct RejectProjectCandidateInput {
    pub candidate_id: String,
}

/// 新規案件の候補を却下する。メールは未分類に残る。
pub struct RejectProjectCandidateUseCase;

#[async_trait::async_trait]
impl UseCase for RejectProjectCandidateUseCase {
    type Input = RejectProjectCandidateInput;
    type Output = ();

    fn name(&self) -> &'static str {
        "reject_project_candidate"
    }

    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Reversible)
    }

    fn ui_only(&self) -> bool {
        true
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        // もう無い候補の却下は、望んだ状態になっているので失敗にしない
        if let Some((account_id, candidate)) = ctx.pending().get(&input.candidate_id)? {
            ctx.pending().remove_candidate(&input.candidate_id)?;
            let mail_ids = candidate.mails.into_iter().map(|mail| mail.mail_id);
            ctx.batches().defer(&account_id, mail_ids)?;
            super::follow_threads(ctx, &account_id);
        }
        Ok(())
    }
}

pub fn register_classification_review_cases(registry: &mut Registry) {
    registry.register(ApproveClassificationUseCase);
    registry.register(RejectClassificationUseCase);
    registry.register(ApproveProjectCandidateUseCase);
    registry.register(RejectProjectCandidateUseCase);
}

#[cfg(test)]
mod tests {

    use serde_json::{json, Value};

    use super::*;
    use crate::classifier::service::{ClassifyBatches, PendingClassifications};
    use crate::state::{DbState, SyncLocks};
    use crate::test_helpers::{insert_test_mail, setup_db};
    use crate::usecase::{dispatch, InMemoryAuditSink};

    struct Fixture {
        db: DbState,
        pending: PendingClassifications,
        batches: ClassifyBatches,
        locks: SyncLocks,
        audit: InMemoryAuditSink,
    }

    impl Fixture {
        /// メール m1 と案件 p1・p2 がある DB。
        fn new() -> Self {
            let conn = setup_db();
            insert_test_mail(&conn, "m1", "件名");
            for id in ["p1", "p2"] {
                projects::insert_project_with_id(&conn, id, "acc1", id, None, None, None)
                    .expect("project");
            }
            Self {
                db: DbState::new(conn),
                pending: PendingClassifications::new(),
                batches: ClassifyBatches::new(),
                locks: SyncLocks::new(),
                audit: InMemoryAuditSink::new(),
            }
        }

        fn assign(&self, project_id: &str, assigned_by: &str) {
            self.db
                .with_conn(|conn| {
                    assignments::assign_mail(conn, "m1", project_id, assigned_by, Some(0.5))
                })
                .expect("assign");
        }

        /// 指定したメールを載せた候補 c1 を置く。
        fn propose(&self, mail_ids: &[&str]) {
            let candidate = crate::test_helpers::project_candidate("c1", mail_ids);
            self.pending
                .replace("acc1", vec![candidate])
                .expect("propose");
        }

        async fn approve_candidate(&self, excluded: &[&str]) -> Result<Value, AppError> {
            self.approve_candidate_under(None, excluded).await
        }

        async fn approve_candidate_under(
            &self,
            parent: Option<&str>,
            excluded: &[&str],
        ) -> Result<Value, AppError> {
            self.dispatch(
                "approve_project_candidate",
                json!({
                    "candidate_id": "c1", "name": "新規", "description": "直した説明",
                    "parent_project_id": parent, "excluded_mail_ids": excluded,
                }),
            )
            .await
        }

        fn execute(&self, sql: &str) {
            self.db
                .with_conn(|conn| Ok(conn.execute_batch(sql)?))
                .expect("execute");
        }

        fn add_mail(&self, id: &str) {
            self.db
                .with_conn(|conn| {
                    insert_test_mail(conn, id, id);
                    Ok(())
                })
                .expect("mail");
        }

        fn is_follow_excluded(&self, mail_id: &str) -> bool {
            self.db
                .with_conn(|conn| assignments::get_follow_exclusions(conn, "acc1"))
                .expect("exclusions")
                .contains(mail_id)
        }

        async fn dispatch(&self, name: &str, input: Value) -> Result<Value, AppError> {
            let mut registry = Registry::new();
            register_classification_review_cases(&mut registry);
            let ctx = Ctx::new_for_test(&self.db, &self.pending, &self.batches, &self.locks)
                .with_audit_sink(&self.audit);
            dispatch(&registry, name, input, &ctx).await
        }

        /// m1 の（案件 ID, 割り当てた主体）。
        fn assignment(&self) -> Option<(String, String)> {
            self.db
                .with_conn(|conn| assignments::get_assignment_info(conn, "m1"))
                .expect("assignment")
                .map(|(project_id, assigned_by, _)| (project_id, assigned_by))
        }

        /// m1 への返信 `id` を入れる。
        fn add_reply(&self, id: &str) {
            self.db
                .with_conn(|conn| {
                    crate::test_helpers::insert_reply(conn, id, "m1");
                    Ok(())
                })
                .expect("reply");
        }

        fn project_of(&self, mail_id: &str) -> Option<String> {
            self.db
                .with_conn(|conn| Ok(crate::test_helpers::assigned_project(conn, mail_id)))
                .expect("assignment")
        }

        fn has_candidate(&self) -> bool {
            self.pending.get("c1").expect("pending").is_some()
        }

        fn project_count(&self) -> usize {
            self.db
                .with_conn(|conn| projects::list_projects(conn, "acc1"))
                .expect("projects")
                .len()
        }

        fn audited(&self) -> Vec<(String, Risk)> {
            self.audit
                .entries()
                .into_iter()
                .map(|entry| (entry.use_case, entry.risk))
                .collect()
        }
    }

    #[tokio::test]
    async fn test_approval_marks_the_assignment_as_confirmed_and_is_audited() {
        let f = Fixture::new();
        f.assign("p1", "ai");
        f.propose(&["m1"]);

        f.dispatch(
            "approve_classification",
            json!({ "mail_id": "m1", "project_id": "p1" }),
        )
        .await
        .expect("approve");

        assert_eq!(f.assignment(), Some(("p1".into(), "user".into())));
        assert!(
            !f.has_candidate(),
            "割り当てが決まったメールは候補に残らない"
        );
        assert_eq!(
            f.audited(),
            [("approve_classification".to_string(), Risk::Reversible)]
        );
    }

    #[tokio::test]
    async fn test_approval_makes_replies_follow_the_thread() {
        // 要確認の割り当ては追従元にならない。承認で確定すると返信が追従する
        let f = Fixture::new();
        f.assign("p1", "ai");
        f.add_reply("m2");

        f.dispatch(
            "approve_classification",
            json!({ "mail_id": "m1", "project_id": "p1" }),
        )
        .await
        .expect("approve");

        assert_eq!(f.project_of("m2").as_deref(), Some("p1"));
    }

    #[tokio::test]
    async fn test_approval_with_another_project_is_recorded_as_a_correction() {
        let f = Fixture::new();
        f.assign("p1", "ai");

        f.dispatch(
            "approve_classification",
            json!({ "mail_id": "m1", "project_id": "p2" }),
        )
        .await
        .expect("approve");

        assert_eq!(f.assignment(), Some(("p2".into(), "user".into())));
        let corrections =
            f.db.with_conn(|conn| assignments::get_recent_corrections(conn, "acc1", 10))
                .expect("corrections");
        assert_eq!(corrections.len(), 1);
    }

    #[tokio::test]
    async fn test_failed_approval_keeps_the_mail_in_the_candidate() {
        // 割り当ての無いメールは承認できない
        let f = Fixture::new();
        f.propose(&["m1"]);

        let err = f
            .dispatch(
                "approve_classification",
                json!({ "mail_id": "m1", "project_id": "p1" }),
            )
            .await
            .expect_err("割り当てが無い");

        assert!(matches!(err, AppError::MailNotFound(_)), "{err}");
        assert!(f.has_candidate());
    }

    #[tokio::test]
    async fn test_rejection_removes_the_ai_assignment_and_is_audited() {
        let f = Fixture::new();
        f.assign("p1", "ai");

        f.dispatch("reject_classification", json!({ "mail_id": "m1" }))
            .await
            .expect("reject");

        assert_eq!(f.assignment(), None);
        assert_eq!(
            f.audited(),
            [("reject_classification".to_string(), Risk::Reversible)]
        );
    }

    #[tokio::test]
    async fn test_rejection_lets_the_rest_of_the_thread_follow() {
        // 別の案件への割り当てが消えると、スレッドの案件が 1 つに定まる
        let f = Fixture::new();
        f.assign("p1", "user");
        f.add_reply("m2");
        f.add_reply("m3");
        f.db.with_conn(|conn| assignments::assign_mail(conn, "m2", "p2", "ai", Some(0.9)))
            .expect("assign");

        f.dispatch("reject_classification", json!({ "mail_id": "m2" }))
            .await
            .expect("reject");

        assert_eq!(f.project_of("m3").as_deref(), Some("p1"));
        assert_eq!(f.project_of("m2"), None, "却下したメールは追従させない");
    }

    #[tokio::test]
    async fn test_rejection_without_an_ai_assignment_changes_nothing() {
        // 割り当てが変わったことを知らずに却下しても、手動の割り当ては消さない
        let f = Fixture::new();
        f.assign("p1", "user");

        for mail_id in ["m1", "gone"] {
            f.dispatch("reject_classification", json!({ "mail_id": mail_id }))
                .await
                .expect("reject");
        }

        assert_eq!(f.assignment(), Some(("p1".into(), "user".into())));
        assert!(!f.is_follow_excluded("m1"));
    }

    #[tokio::test]
    async fn test_approve_candidate_creates_project_and_assigns_mails() {
        let f = Fixture::new();
        f.add_mail("m2");
        f.db.with_conn(|conn| assignment_review::add_follow_exclusion(conn, "m2"))
            .expect("exclusion");
        f.propose(&["m1", "m2"]);

        let project = f
            .approve_candidate_under(Some("p1"), &["unknown"])
            .await
            .expect("approve");

        assert_eq!(project["name"], "新規");
        assert_eq!(project["description"], "直した説明");
        assert_eq!(project["parent_id"], "p1");
        let project_id = project["id"].as_str().expect("id").to_string();
        assert_eq!(f.project_of("m2"), Some(project_id.clone()));
        assert!(!f.is_follow_excluded("m2"), "以前の却下を取り消す");
        assert_eq!(f.assignment(), Some((project_id, "user".into())));
        assert!(!f.has_candidate());
        assert_eq!(
            f.audited(),
            [("approve_project_candidate".to_string(), Risk::Reversible)]
        );
    }

    #[tokio::test]
    async fn test_approve_candidate_keeps_excluded_mail_unclassified_after_follow() {
        let f = Fixture::new();
        f.add_reply("m2");
        f.add_reply("m3");
        f.propose(&["m1", "m2"]);

        let project = f.approve_candidate(&["m2"]).await.expect("approve");

        assert_eq!(f.project_of("m2"), None);
        assert_eq!(
            f.project_of("m3").as_deref(),
            project["id"].as_str(),
            "候補に無い返信は追従する"
        );
    }

    #[tokio::test]
    async fn test_approve_candidate_skips_mail_moved_meanwhile() {
        let f = Fixture::new();
        f.add_mail("m2");
        f.add_mail("m3");
        f.propose(&["m1", "m2", "m3"]);
        f.assign("p1", "user");
        f.db.with_conn(|conn| assignments::assign_mail(conn, "m3", "p2", "user", Some(1.0)))
            .expect("assign");

        let project = f.approve_candidate(&["m3"]).await.expect("approve");

        assert_eq!(f.assignment(), Some(("p1".into(), "user".into())));
        assert_eq!(f.project_of("m2").as_deref(), project["id"].as_str());
        assert_eq!(f.project_of("m3").as_deref(), Some("p2"));
        assert!(
            !f.is_follow_excluded("m3"),
            "移したメールは追従の対象に残す"
        );
    }

    #[tokio::test]
    async fn test_approve_candidate_skips_archived_or_deleted_mail() {
        let f = Fixture::new();
        f.add_mail("m2");
        f.propose(&["m1", "gone", "m2"]);
        f.execute("UPDATE mails SET folder = 'Archive' WHERE id = 'm1'");

        let project = f.approve_candidate(&[]).await.expect("approve");

        assert_eq!(f.assignment(), None);
        assert_eq!(f.project_of("m2").as_deref(), project["id"].as_str());
    }

    #[tokio::test]
    async fn test_approve_candidate_does_not_touch_mail_of_another_account() {
        let f = Fixture::new();
        f.add_mail("m2");
        f.propose(&["m1", "m2"]);
        f.execute(
            "INSERT INTO accounts (id, name, email, imap_host, smtp_host, auth_type, provider)
             VALUES ('acc2', 'Other', 'other@example.com', 'i', 's', 'plain', 'other');
             UPDATE mails SET account_id = 'acc2' WHERE id = 'm2'",
        );

        f.approve_candidate(&[]).await.expect("approve");

        assert_eq!(f.project_of("m2"), None);
    }

    #[tokio::test]
    async fn test_approve_candidate_without_remaining_mails_creates_nothing() {
        let f = Fixture::new();
        f.propose(&["m1"]);

        let err = f.approve_candidate(&["m1"]).await.expect_err("全部外した");

        assert!(matches!(err, AppError::Validation(_)), "{err}");
        assert_eq!(f.project_count(), 2);
        assert!(!f.is_follow_excluded("m1"));
        assert!(f.has_candidate());
    }

    #[tokio::test]
    async fn test_approve_candidate_rolls_back_project_on_failure() {
        let f = Fixture::new();
        f.add_mail("m2");
        f.propose(&["m1", "m2"]);
        f.execute(
            "CREATE TRIGGER fail_assign BEFORE INSERT ON mail_project_assignments
             WHEN NEW.mail_id = 'm2' BEGIN SELECT RAISE(ABORT, 'fail'); END",
        );

        f.approve_candidate(&[])
            .await
            .expect_err("割り当てに失敗する");

        assert_eq!(f.project_count(), 2, "案件だけが残らない");
        assert_eq!(f.assignment(), None);
        assert!(f.has_candidate(), "もう一度承認できる");
    }

    #[tokio::test]
    async fn test_approve_candidate_rejects_unusable_parent() {
        let f = Fixture::new();
        f.propose(&["m1"]);
        f.execute(
            "INSERT INTO accounts (id, name, email, imap_host, smtp_host, auth_type, provider)
             VALUES ('acc2', 'Other', 'other@example.com', 'i', 's', 'plain', 'other');
             INSERT INTO projects (id, account_id, name) VALUES ('foreign', 'acc2', 'x');
             UPDATE projects SET is_archived = TRUE WHERE id = 'p2'",
        );

        for parent in ["foreign", "p2"] {
            let err = f
                .approve_candidate_under(Some(parent), &[])
                .await
                .expect_err(parent);
            assert!(matches!(err, AppError::Validation(_)), "{err}");
        }

        assert_eq!(f.assignment(), None);
        assert!(f.has_candidate());
    }

    #[tokio::test]
    async fn test_approve_candidate_rejects_blank_name_and_stale_candidate() {
        let f = Fixture::new();
        f.propose(&["m1"]);

        for (candidate_id, name) in [("c1", " 　"), ("stale", "新規")] {
            let err = f
                .dispatch(
                    "approve_project_candidate",
                    json!({ "candidate_id": candidate_id, "name": name, "excluded_mail_ids": [] }),
                )
                .await
                .expect_err(candidate_id);
            assert!(matches!(err, AppError::Validation(_)), "{err}");
        }

        assert_eq!(f.project_count(), 2);
        assert_eq!(f.assignment(), None);
    }

    #[tokio::test]
    async fn test_reject_candidate_leaves_mails_unclassified() {
        let f = Fixture::new();
        f.assign("p1", "user");
        f.add_reply("m2");
        f.add_mail("m3");
        f.propose(&["m2", "m3"]);

        // 2 回目は、もう無い候補の却下
        for _ in 0..2 {
            f.dispatch("reject_project_candidate", json!({ "candidate_id": "c1" }))
                .await
                .expect("reject");
        }

        assert!(!f.has_candidate());
        assert_eq!(f.project_of("m3"), None);
        assert_eq!(
            f.project_of("m2").as_deref(),
            Some("p1"),
            "候補から外れたメールは、スレッドの案件に追従する"
        );
    }
}
