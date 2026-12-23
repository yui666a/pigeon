//! AI の分類に対する人の判断（承認・却下・新規案件の承認）の use case。
//!
//! どれも UI 専用。「人が確かめた」という記録を LLM に付けさせないためで、
//! 新規案件の承認は提案がプロセス内のメモリにある点でも画面に依存する（ADR 0004 D13）。

use serde::Deserialize;

use crate::context::Ctx;
use crate::db::{accounts, assignment_review, assignments, mails, projects};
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
            // 割り当てが確定したので、残っている提案があれば除去する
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
        ctx.pending().remove(&input.mail_id)?;
        let rejected = ctx.with_conn(|conn| {
            let account = accounts::get_account_of_mail(conn, &input.mail_id)?;
            match assignment_review::reject_classification(conn, &input.mail_id) {
                // 新規案件の提案を却下したときは、消す割り当てがまだ無い。それでも追従するのは、
                // 提案中は追従から外していたため（一括分類が提案で止まったとき）
                Ok(()) | Err(AppError::MailNotFound(_)) => Ok(account),
                Err(e) => Err(e),
            }
        });
        match rejected {
            Ok(account) => {
                super::follow_threads(ctx, &account.id);
                Ok(())
            }
            // メール自体が無い
            Err(AppError::MailNotFound(_)) => Ok(()),
            Err(e) => Err(e),
        }
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ApproveNewProjectInput {
    pub mail_id: String,
    pub project_name: String,
    pub description: Option<String>,
    pub parent_project_id: Option<String>,
}

/// 新規案件の提案を承認し、案件の作成とメールの割り当てを 1 トランザクションで行う。
pub struct ApproveNewProjectUseCase;

#[async_trait::async_trait]
impl UseCase for ApproveNewProjectUseCase {
    type Input = ApproveNewProjectInput;
    type Output = Project;

    fn name(&self) -> &'static str {
        "approve_new_project"
    }

    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Reversible)
    }

    fn ui_only(&self) -> bool {
        true
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        let mail_id = input.mail_id.as_str();
        let project = ctx.with_conn_mut(|conn| {
            // 提案が残っていないのは、提案の後に手で振り分けられた（move_mail が提案を消す）か
            // 再分類で置き換わったとき。古い提案の承認で今の割り当てを上書きしない
            if !ctx.pending().contains(mail_id)? {
                return Err(AppError::Validation(
                    "この新規案件の提案はもうありません（メールは振り分け済みです）".into(),
                ));
            }
            let mail = mails::get_mail_by_id(conn, mail_id)?;
            let tx = conn.transaction()?;
            let project = projects::insert_project_with_id(
                &tx,
                &uuid::Uuid::new_v4().to_string(),
                &mail.account_id,
                &input.project_name,
                input.description.as_deref(),
                None,
                input.parent_project_id.as_deref(),
            )?;
            assignments::assign_mail(&tx, mail_id, &project.id, "user", Some(1.0))?;
            tx.commit()?;
            ctx.pending().remove(mail_id)?;
            Ok(project)
        })?;
        super::follow_threads(ctx, &project.account_id);
        Ok(project)
    }
}

pub fn register_classification_review_cases(registry: &mut Registry) {
    registry.register(ApproveClassificationUseCase);
    registry.register(RejectClassificationUseCase);
    registry.register(ApproveNewProjectUseCase);
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::{json, Value};

    use super::*;
    use crate::classifier::service::{ClassifyBatches, PendingClassifications};
    use crate::models::classifier::{ClassifyAction, ClassifyResult};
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
                db: DbState(Mutex::new(conn)),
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

        fn propose_new_project(&self) {
            let action = ClassifyAction::Create {
                project_name: "提案".into(),
                description: "説明".into(),
                parent_project_id: None,
            };
            self.pending
                .insert(
                    "m1".into(),
                    ClassifyResult {
                        action,
                        confidence: 0.8,
                        reason: "理由".into(),
                    },
                )
                .expect("propose");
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

        fn has_proposal(&self) -> bool {
            self.pending.contains("m1").expect("pending")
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
        f.propose_new_project();

        f.dispatch(
            "approve_classification",
            json!({ "mail_id": "m1", "project_id": "p1" }),
        )
        .await
        .expect("approve");

        assert_eq!(f.assignment(), Some(("p1".into(), "user".into())));
        assert!(!f.has_proposal(), "承認で確定したら提案は残らない");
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
    async fn test_failed_approval_keeps_the_proposal() {
        // 割り当ての無いメールは承認できない
        let f = Fixture::new();
        f.propose_new_project();

        let err = f
            .dispatch(
                "approve_classification",
                json!({ "mail_id": "m1", "project_id": "p1" }),
            )
            .await
            .expect_err("割り当てが無い");

        assert!(matches!(err, AppError::MailNotFound(_)), "{err}");
        assert!(f.has_proposal());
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
    async fn test_rejecting_a_proposal_lets_the_mail_follow_its_thread() {
        // 新規案件の提案中は追従から外していたメールを、却下の後は追従させる
        let f = Fixture::new();
        f.assign("p1", "user");
        f.add_reply("m2");

        f.dispatch("reject_classification", json!({ "mail_id": "m2" }))
            .await
            .expect("提案だけの却下も成功する");

        assert_eq!(f.project_of("m2").as_deref(), Some("p1"));
    }

    #[tokio::test]
    async fn test_rejecting_a_proposal_without_assignment_succeeds() {
        let f = Fixture::new();
        f.propose_new_project();

        f.dispatch("reject_classification", json!({ "mail_id": "m1" }))
            .await
            .expect("提案だけの却下も成功する");

        assert!(!f.has_proposal());
    }

    #[tokio::test]
    async fn test_approving_a_proposal_creates_the_project_and_files_the_mail() {
        let f = Fixture::new();
        f.propose_new_project();

        let project = f
            .dispatch(
                "approve_new_project",
                json!({
                    "mail_id": "m1", "project_name": "新規",
                    "description": "説明", "parent_project_id": "p1",
                }),
            )
            .await
            .expect("approve");

        assert_eq!(project["name"], "新規");
        assert_eq!(project["parent_id"], "p1");
        let project_id = project["id"].as_str().expect("id").to_string();
        assert_eq!(f.assignment(), Some((project_id, "user".into())));
        assert!(!f.has_proposal());
        assert_eq!(
            f.audited(),
            [("approve_new_project".to_string(), Risk::Reversible)]
        );
    }

    #[tokio::test]
    async fn test_approving_a_proposal_makes_replies_follow_the_thread() {
        let f = Fixture::new();
        f.propose_new_project();
        f.add_reply("m2");

        let project = f
            .dispatch(
                "approve_new_project",
                json!({ "mail_id": "m1", "project_name": "新規" }),
            )
            .await
            .expect("approve");

        assert_eq!(f.project_of("m2").as_deref(), project["id"].as_str());
    }

    #[tokio::test]
    async fn test_approving_a_stale_proposal_changes_nothing() {
        // 停止中に手で振り分けると提案は消える。古い提案の承認で手動の割り当てを上書きしない
        let f = Fixture::new();
        f.assign("p1", "user");

        let err = f
            .dispatch(
                "approve_new_project",
                json!({ "mail_id": "m1", "project_name": "新規" }),
            )
            .await
            .expect_err("提案が無い");

        assert!(matches!(err, AppError::Validation(_)), "{err}");
        assert_eq!(f.project_count(), 2);
        assert_eq!(f.assignment(), Some(("p1".into(), "user".into())));
    }

    #[tokio::test]
    async fn test_project_is_not_left_behind_when_the_mail_cannot_be_filed() {
        let f = Fixture::new();
        f.propose_new_project();
        f.db.with_conn(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER fail_assign BEFORE INSERT ON mail_project_assignments
                 BEGIN SELECT RAISE(ABORT, 'fail'); END",
            )?;
            Ok(())
        })
        .expect("trigger");

        f.dispatch(
            "approve_new_project",
            json!({ "mail_id": "m1", "project_name": "新規" }),
        )
        .await
        .expect_err("割り当てに失敗する");

        assert_eq!(f.project_count(), 2, "案件だけが残らない");
        assert!(f.has_proposal(), "もう一度承認できる");
    }
}
