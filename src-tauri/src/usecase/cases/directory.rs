//! 案件フォルダの連携と、その中身をクラウドへ送ってよいかの設定の use case。
//!
//! すべて UI 専用。クラウドへ送れる範囲は、何が送られるかを画面で見られる人だけが
//! 変える（ADR 0004 D13）。

use rusqlite::Connection;
use serde::Deserialize;

use crate::classifier::factory::build_classifier;
use crate::context::Ctx;
use crate::db::{cloud_rules, directories, project_contexts};
use crate::error::AppError;
use crate::models::directory::ProjectDirectory;
use crate::project_context::{self, RescanOutcome};
use crate::state::ApprovedDirectories;
use crate::usecase::{Registry, Risk, UseCase};

#[derive(Deserialize, schemars::JsonSchema)]
pub struct LinkProjectDirectoryInput {
    pub project_id: String,
    pub path: String,
}

pub struct LinkProjectDirectoryUseCase;

#[async_trait::async_trait]
impl UseCase for LinkProjectDirectoryUseCase {
    type Input = LinkProjectDirectoryInput;
    type Output = ProjectDirectory;

    fn name(&self) -> &'static str {
        "link_project_directory"
    }

    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        // 中身がスキャンされ、LLM へ送られうる
        Ok(Risk::Sensitive)
    }

    fn ui_only(&self) -> bool {
        true
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        ctx.with_conn_mut(|conn| {
            validate_and_link(
                conn,
                ctx.approved_directories(),
                &input.project_id,
                &input.path,
            )
        })
    }
}

/// `approved` に無いパスは紐付けない。紐付けたディレクトリの中身はスキャンされ、LLM へ
/// 送られうるため、レンダラが侵害されても利用者が選んでいない場所を対象にさせない。
fn validate_and_link(
    conn: &mut Connection,
    approved: &ApprovedDirectories,
    project_id: &str,
    path: &str,
) -> Result<ProjectDirectory, AppError> {
    if !approved.contains(path)? {
        return Err(AppError::Validation(format!(
            "許可されていないフォルダです（フォルダ選択ダイアログから選び直してください）: {}",
            path
        )));
    }
    if !std::path::Path::new(path).is_absolute() {
        return Err(AppError::DirectoryScan(format!(
            "absolute path required: {}",
            path
        )));
    }
    directories::link_directory(conn, project_id, path)
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ProjectDirectoryInput {
    pub project_id: String,
}

pub struct UnlinkProjectDirectoryUseCase;

#[async_trait::async_trait]
impl UseCase for UnlinkProjectDirectoryUseCase {
    type Input = ProjectDirectoryInput;
    type Output = ();

    fn name(&self) -> &'static str {
        "unlink_project_directory"
    }

    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Reversible)
    }

    fn ui_only(&self) -> bool {
        true
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        ctx.with_conn(|conn| directories::unlink_directory(conn, &input.project_id))
    }
}

pub struct RescanProjectDirectoryUseCase;

#[async_trait::async_trait]
impl UseCase for RescanProjectDirectoryUseCase {
    type Input = ProjectDirectoryInput;
    type Output = RescanOutcome;

    fn name(&self) -> &'static str {
        "rescan_project_directory"
    }

    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        // 送る範囲は設定済みの許可に従い、広がらない
        Ok(Risk::Reversible)
    }

    fn ui_only(&self) -> bool {
        true
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        let classifier = build_classifier(ctx.db(), ctx.secure_store()?)?;
        project_context::rescan_project(&ctx.db().0, classifier.as_ref(), &input.project_id).await
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct SetCloudRuleInput {
    pub directory_id: String,
    /// 'directory' または 'file'
    pub scope: String,
    pub relative_path: String,
    /// 省略するとルールを消し、上位のフォルダのルールに従わせる
    pub allow: Option<bool>,
}

pub struct SetCloudRuleUseCase;

#[async_trait::async_trait]
impl UseCase for SetCloudRuleUseCase {
    type Input = SetCloudRuleInput;
    type Output = ();

    fn name(&self) -> &'static str {
        "set_cloud_rule"
    }

    fn risk(&self, input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(match input.allow {
            Some(false) => Risk::Reversible,
            // 拒否のルールを消すと、上位のフォルダの許可が効いて範囲が広がりうる
            Some(true) | None => Risk::Sensitive,
        })
    }

    fn ui_only(&self) -> bool {
        true
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        ctx.with_conn(|conn| apply_cloud_rule(conn, &input))
    }
}

fn apply_cloud_rule(conn: &Connection, input: &SetCloudRuleInput) -> Result<(), AppError> {
    let (directory_id, scope, path) = (&input.directory_id, &input.scope, &input.relative_path);
    let tx = conn.unchecked_transaction()?;
    match input.allow {
        Some(allow) => cloud_rules::set_rule(&tx, directory_id, scope, path, allow)?,
        None => cloud_rules::delete_rule(&tx, directory_id, scope, path)?,
    }
    project_contexts::mark_cloud_digest_stale_for_directory(&tx, directory_id)?;
    tx.commit()?;
    Ok(())
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct SetAllowCloudContextInput {
    pub project_id: String,
    pub allow: bool,
}

pub struct SetAllowCloudContextUseCase;

#[async_trait::async_trait]
impl UseCase for SetAllowCloudContextUseCase {
    type Input = SetAllowCloudContextInput;
    type Output = ();

    fn name(&self) -> &'static str {
        "set_allow_cloud_context"
    }

    fn risk(&self, input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(if input.allow {
            Risk::Sensitive
        } else {
            Risk::Reversible
        })
    }

    fn ui_only(&self) -> bool {
        true
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        ctx.with_conn(|conn| {
            project_contexts::set_allow_cloud_context(conn, &input.project_id, input.allow)
        })
    }
}

pub fn register_directory_cases(registry: &mut Registry) {
    registry.register(LinkProjectDirectoryUseCase);
    registry.register(UnlinkProjectDirectoryUseCase);
    registry.register(RescanProjectDirectoryUseCase);
    registry.register(SetCloudRuleUseCase);
    registry.register(SetAllowCloudContextUseCase);
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::{json, Value};

    use super::*;
    use crate::classifier::service::{ClassifyBatches, PendingClassifications};
    use crate::db::project_contexts::{get_context, set_digest_policy, DIGEST_CLOUD};
    use crate::models::directory::CloudRule;
    use crate::state::{DbState, SyncLocks};
    use crate::test_helpers::setup_db;
    use crate::usecase::{dispatch, InMemoryAuditSink};

    struct Fixture {
        db: DbState,
        approved: ApprovedDirectories,
        pending: PendingClassifications,
        batches: ClassifyBatches,
        locks: SyncLocks,
        audit: InMemoryAuditSink,
    }

    impl Fixture {
        /// 案件 p1 がある DB。
        fn new() -> Self {
            let conn = setup_db();
            crate::db::projects::insert_project_with_id(
                &conn, "p1", "acc1", "案件", None, None, None,
            )
            .expect("project");
            Self {
                db: DbState(Mutex::new(conn)),
                approved: ApprovedDirectories::default(),
                pending: PendingClassifications::new(),
                batches: ClassifyBatches::new(),
                locks: SyncLocks::new(),
                audit: InMemoryAuditSink::new(),
            }
        }

        async fn dispatch(&self, name: &str, input: Value) -> Result<Value, AppError> {
            let mut registry = Registry::new();
            register_directory_cases(&mut registry);
            let ctx = Ctx::new_for_test(&self.db, &self.pending, &self.batches, &self.locks)
                .with_audit_sink(&self.audit)
                .with_approved_directories(&self.approved);
            dispatch(&registry, name, input, &ctx).await
        }

        /// ダイアログで選んだことにして紐付け、ディレクトリの ID を返す。
        async fn link(&self, path: &str) -> String {
            self.approved.approve(path.into()).expect("approve");
            let directory = self
                .dispatch(
                    "link_project_directory",
                    json!({ "project_id": "p1", "path": path }),
                )
                .await
                .expect("link");
            directory["id"].as_str().expect("id").to_string()
        }

        async fn set_rule(&self, directory_id: &str, allow: Option<bool>) {
            self.dispatch(
                "set_cloud_rule",
                json!({
                    "directory_id": directory_id, "scope": "file",
                    "relative_path": "a.txt", "allow": allow,
                }),
            )
            .await
            .expect("set_cloud_rule");
        }

        fn rules(&self, directory_id: &str) -> Vec<CloudRule> {
            self.db
                .with_conn(|conn| cloud_rules::list_rules(conn, directory_id))
                .expect("rules")
        }

        fn mark_digest_as_made_for_cloud(&self) {
            self.db
                .with_conn(|conn| set_digest_policy(conn, "p1", Some(DIGEST_CLOUD)))
                .expect("policy");
        }

        fn digest_policy(&self) -> Option<String> {
            self.db
                .with_conn(|conn| get_context(conn, "p1"))
                .expect("context")
                .and_then(|context| context.digest_policy)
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
    async fn test_widening_what_goes_to_the_cloud_is_audited_as_sensitive() {
        let f = Fixture::new();
        let directory_id = f.link("/tmp/x").await;
        for allow in [Some(true), Some(false), None] {
            f.set_rule(&directory_id, allow).await;
        }
        for allow in [true, false] {
            f.dispatch(
                "set_allow_cloud_context",
                json!({ "project_id": "p1", "allow": allow }),
            )
            .await
            .expect("set_allow_cloud_context");
        }
        f.dispatch("unlink_project_directory", json!({ "project_id": "p1" }))
            .await
            .expect("unlink");

        let expected = [
            ("link_project_directory", Risk::Sensitive),
            ("set_cloud_rule", Risk::Sensitive),
            ("set_cloud_rule", Risk::Reversible),
            ("set_cloud_rule", Risk::Sensitive),
            ("set_allow_cloud_context", Risk::Sensitive),
            ("set_allow_cloud_context", Risk::Reversible),
            ("unlink_project_directory", Risk::Reversible),
        ]
        .map(|(name, risk)| (name.to_string(), risk));
        assert_eq!(f.audited(), expected);
    }

    #[tokio::test]
    async fn test_allowing_cloud_context_is_saved() {
        let f = Fixture::new();
        for allow in [true, false] {
            f.dispatch(
                "set_allow_cloud_context",
                json!({ "project_id": "p1", "allow": allow }),
            )
            .await
            .expect("set_allow_cloud_context");
            let context =
                f.db.with_conn(|conn| get_context(conn, "p1"))
                    .expect("context")
                    .expect("row");
            assert_eq!(context.allow_cloud_context, allow);
        }
    }

    #[tokio::test]
    async fn test_rule_without_allow_is_deleted() {
        let f = Fixture::new();
        let directory_id = f.link("/tmp/x").await;

        f.set_rule(&directory_id, Some(true)).await;
        assert_eq!(f.rules(&directory_id).len(), 1);

        f.set_rule(&directory_id, None).await;
        assert!(f.rules(&directory_id).is_empty());
    }

    #[tokio::test]
    async fn test_changing_cloud_rule_makes_cloud_digest_stale() {
        // 許可を取り消したファイルの内容が、作り直すまでクラウドへ注入され続けないようにする
        let f = Fixture::new();
        let directory_id = f.link("/tmp/x").await;
        f.mark_digest_as_made_for_cloud();

        f.set_rule(&directory_id, Some(false)).await;

        assert_eq!(f.digest_policy().as_deref(), Some("stale"));
    }

    #[tokio::test]
    async fn test_relinking_or_unlinking_makes_digest_stale() {
        // 連携の付け替え・解除で許可ルールは消える（CASCADE）。前のダイジェストを
        // クラウドへ注入し続けない
        let f = Fixture::new();
        f.link("/tmp/x").await;

        f.mark_digest_as_made_for_cloud();
        f.link("/tmp/y").await;
        assert_eq!(f.digest_policy().as_deref(), Some("stale"));

        f.mark_digest_as_made_for_cloud();
        f.dispatch("unlink_project_directory", json!({ "project_id": "p1" }))
            .await
            .expect("unlink");
        assert_eq!(f.digest_policy().as_deref(), Some("stale"));
    }

    #[tokio::test]
    async fn test_link_rejects_a_directory_not_picked_in_the_dialog() {
        let f = Fixture::new();
        let err = f
            .dispatch(
                "link_project_directory",
                json!({ "project_id": "p1", "path": "/Users/someone/.ssh" }),
            )
            .await
            .expect_err("選んでいないフォルダ");
        assert!(matches!(err, AppError::Validation(_)), "{err}");
    }

    #[tokio::test]
    async fn test_nothing_can_be_linked_without_the_list_of_picked_directories() {
        // 許可リストを渡し忘れた Ctx では、すべて拒否する
        let f = Fixture::new();
        let ctx = Ctx::new_for_test(&f.db, &f.pending, &f.batches, &f.locks);
        let input = LinkProjectDirectoryInput {
            project_id: "p1".into(),
            path: "/tmp/x".into(),
        };
        LinkProjectDirectoryUseCase
            .run(input, &ctx)
            .await
            .expect_err("許可リストが無い");
    }

    #[tokio::test]
    async fn test_rescan_result_reaches_the_caller_and_is_audited() {
        let f = Fixture::new();
        let store = crate::secure_store::SecureStore::in_memory();
        let ctx = Ctx::new_for_test(&f.db, &f.pending, &f.batches, &f.locks)
            .with_audit_sink(&f.audit)
            .with_secure_store(&store);
        let mut registry = Registry::new();
        register_directory_cases(&mut registry);

        // 紐付けが無ければ LLM を呼ばずに返る
        let out = dispatch(
            &registry,
            "rescan_project_directory",
            json!({ "project_id": "p1" }),
            &ctx,
        )
        .await
        .expect("rescan");

        let outcome: RescanOutcome = serde_json::from_value(out).expect("deserialize");
        assert_eq!(outcome.status, "unlinked");
        assert_eq!(
            f.audited(),
            [("rescan_project_directory".to_string(), Risk::Reversible)]
        );
    }

    #[tokio::test]
    async fn test_link_validates_path_is_absolute() {
        let f = Fixture::new();
        f.approved.approve("relative/path".into()).expect("approve");
        let err = f
            .dispatch(
                "link_project_directory",
                json!({ "project_id": "p1", "path": "relative/path" }),
            )
            .await
            .expect_err("相対パス");
        assert!(matches!(err, AppError::DirectoryScan(_)), "{err}");
    }
}
