//! 保存検索（スマートビュー）を書き換える use case。どれも UI 専用（ADR 0004 D13）。

use serde::Deserialize;

use crate::context::Ctx;
use crate::db::saved_searches;
use crate::error::AppError;
use crate::models::saved_search::{CreateSavedSearchRequest, SavedSearch};
use crate::usecase::{Registry, Risk, UseCase};

pub struct CreateSavedSearchUseCase;

#[async_trait::async_trait]
impl UseCase for CreateSavedSearchUseCase {
    type Input = CreateSavedSearchRequest;
    type Output = SavedSearch;
    fn name(&self) -> &'static str {
        "create_saved_search"
    }
    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Reversible)
    }
    fn ui_only(&self) -> bool {
        true
    }
    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        ctx.with_conn(|conn| saved_searches::insert_saved_search(conn, &input))
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct RenameSavedSearchInput {
    pub id: i64,
    pub name: String,
}

pub struct RenameSavedSearchUseCase;

#[async_trait::async_trait]
impl UseCase for RenameSavedSearchUseCase {
    type Input = RenameSavedSearchInput;
    type Output = ();
    fn name(&self) -> &'static str {
        "rename_saved_search"
    }
    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Reversible)
    }
    fn ui_only(&self) -> bool {
        true
    }
    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        ctx.with_conn(|conn| saved_searches::rename_saved_search(conn, input.id, &input.name))
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct DeleteSavedSearchInput {
    pub id: i64,
}

pub struct DeleteSavedSearchUseCase;

#[async_trait::async_trait]
impl UseCase for DeleteSavedSearchUseCase {
    type Input = DeleteSavedSearchInput;
    type Output = ();
    fn name(&self) -> &'static str {
        "delete_saved_search"
    }
    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Reversible)
    }
    fn ui_only(&self) -> bool {
        true
    }
    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        ctx.with_conn(|conn| saved_searches::delete_saved_search(conn, input.id))
    }
}

pub fn register_saved_search_cases(registry: &mut Registry) {
    registry.register(CreateSavedSearchUseCase);
    registry.register(RenameSavedSearchUseCase);
    registry.register(DeleteSavedSearchUseCase);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classifier::service::{ClassifyBatches, PendingClassifications};
    use crate::state::{DbState, SyncLocks};
    use crate::test_helpers::setup_db;
    use crate::usecase::{dispatch, AuditEntry, InMemoryAuditSink};
    use serde_json::json;
    use std::sync::Mutex;

    /// 画面からの実行と同じくバスを通し、監査の記録と結果を返す。
    async fn dispatch_from_ui(
        db: &DbState,
        name: &str,
        input: serde_json::Value,
    ) -> (Result<serde_json::Value, AppError>, Vec<AuditEntry>) {
        let mut registry = Registry::new();
        register_saved_search_cases(&mut registry);
        let (pending, batches, locks) = (
            PendingClassifications::new(),
            ClassifyBatches::new(),
            SyncLocks::new(),
        );
        let sink = InMemoryAuditSink::new();
        let ctx = Ctx::new_for_test(db, &pending, &batches, &locks).with_audit_sink(&sink);
        let out = dispatch(&registry, name, input, &ctx).await;
        (out, sink.entries())
    }

    #[tokio::test]
    async fn test_create_rename_and_delete_through_the_bus() {
        let db = DbState(Mutex::new(setup_db()));
        let names = || {
            db.with_conn(saved_searches::list_saved_searches)
                .unwrap()
                .into_iter()
                .map(|s| s.name)
                .collect::<Vec<_>>()
        };

        let input = json!({ "name": "照明", "query": "灯体", "mode": "semantic" });
        let (created, audit) = dispatch_from_ui(&db, "create_saved_search", input).await;
        let created: SavedSearch = serde_json::from_value(created.unwrap()).unwrap();
        assert_eq!(audit[0].risk, Risk::Reversible);
        assert_eq!(names(), ["照明"]);

        let input = json!({ "id": created.id, "name": "灯体の在庫" });
        let (out, audit) = dispatch_from_ui(&db, "rename_saved_search", input).await;
        out.unwrap();
        assert_eq!(audit[0].risk, Risk::Reversible);
        assert_eq!(names(), ["灯体の在庫"]);

        let input = json!({ "id": created.id });
        let (out, audit) = dispatch_from_ui(&db, "delete_saved_search", input.clone()).await;
        out.unwrap();
        assert_eq!(audit[0].risk, Risk::Reversible);
        assert!(names().is_empty());

        let (out, _) = dispatch_from_ui(&db, "delete_saved_search", input).await;
        assert_eq!(
            out.unwrap_err().to_string(),
            AppError::SavedSearchNotFound(created.id.to_string()).to_string()
        );
    }
}
