//! 関連案件の付け外し（docs/design/2026-12-19-related-projects-design.md）。

use serde::Deserialize;

use crate::context::Ctx;
use crate::db::related_projects;
use crate::error::AppError;
use crate::models::mail::MailProjects;
use crate::usecase::{Registry, Risk, UseCase};

#[derive(Deserialize, schemars::JsonSchema)]
pub struct RelatedProjectInput {
    pub mail_id: String,
    pub project_id: String,
}

/// 主案件を変えずに、関連案件へ加える。
pub struct AddRelatedProjectUseCase;

#[async_trait::async_trait]
impl UseCase for AddRelatedProjectUseCase {
    type Input = RelatedProjectInput;
    type Output = MailProjects;

    fn name(&self) -> &'static str {
        "add_related_project"
    }

    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Reversible)
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        ctx.with_conn(|conn| {
            related_projects::add_related_project(conn, &input.mail_id, &input.project_id)?;
            related_projects::get_mail_projects(conn, &input.mail_id)
        })
    }
}

/// 関連案件から外す。主案件には触らない。
pub struct RemoveRelatedProjectUseCase;

#[async_trait::async_trait]
impl UseCase for RemoveRelatedProjectUseCase {
    type Input = RelatedProjectInput;
    type Output = MailProjects;

    fn name(&self) -> &'static str {
        "remove_related_project"
    }

    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Reversible)
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        ctx.with_conn(|conn| {
            related_projects::remove_related_project(conn, &input.mail_id, &input.project_id)?;
            related_projects::get_mail_projects(conn, &input.mail_id)
        })
    }
}

pub fn register_related_project_cases(registry: &mut Registry) {
    registry.register(AddRelatedProjectUseCase);
    registry.register(RemoveRelatedProjectUseCase);
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::{json, Value};

    use crate::classifier::service::{ClassifyBatches, PendingClassifications};
    use crate::context::Ctx;
    use crate::db::{assignments, projects};
    use crate::state::{DbState, SyncLocks};
    use crate::test_helpers::{insert_test_mail, setup_db};
    use crate::usecase::{cases, dispatch, Registry};

    async fn call(db: &DbState, name: &str, project_id: &str) -> Value {
        let mut registry = Registry::new();
        cases::register_all(&mut registry);
        let (pending, batches, locks) = (
            PendingClassifications::new(),
            ClassifyBatches::new(),
            SyncLocks::new(),
        );
        let ctx = Ctx::new_for_test(db, &pending, &batches, &locks);
        let input = json!({ "mail_id": "m1", "project_id": project_id });
        dispatch(&registry, name, input, &ctx).await.unwrap()
    }

    #[tokio::test]
    async fn test_adding_and_removing_return_the_resulting_projects() {
        let conn = setup_db();
        insert_test_mail(&conn, "m1", "打ち合わせ");
        for id in ["a", "b"] {
            projects::insert_project_with_id(&conn, id, "acc1", id, None, None, None).unwrap();
        }
        assignments::assign_mail(&conn, "m1", "a", "user", None).unwrap();
        let db = DbState(Mutex::new(conn));

        assert_eq!(
            call(&db, "add_related_project", "b").await,
            json!({ "main_project_id": "a", "related_project_ids": ["b"] })
        );
        assert_eq!(
            call(&db, "remove_related_project", "b").await,
            json!({ "main_project_id": "a", "related_project_ids": [] })
        );
    }
}
