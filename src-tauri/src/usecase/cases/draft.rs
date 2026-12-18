//! 下書きを書き換える use case。どれも UI 専用で、宛先・件名・本文は監査ログに残さない
//! （ADR 0004 D13）。
//! 設計: docs/archive/specs/2026-07-12-draft-save-design.md

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::context::Ctx;
use crate::db::drafts;
use crate::error::AppError;
use crate::models::draft::Draft;
use crate::usecase::{Registry, Risk, UseCase};

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SaveDraftRequest {
    /// 既存下書きの更新なら Some、新規作成なら None（IDはRust側で採番する）
    #[serde(default)]
    pub id: Option<String>,
    pub account_id: String,
    #[serde(default)]
    pub to_addr: String,
    #[serde(default)]
    pub cc_addr: String,
    #[serde(default)]
    pub bcc_addr: String,
    /// 画面からは `subject` で届く。バスへは別の名前で渡し、`subject` を残す送信の監査に
    /// 影響させずに、下書きの件名だけを監査ログから除く（`audit.rs` の `CONTENT_KEYS`）
    #[serde(default, rename = "draft_subject", alias = "subject")]
    pub subject: String,
    #[serde(default)]
    pub body_text: String,
    #[serde(default)]
    pub in_reply_to: Option<String>,
}

/// リクエストから Draft を構築する。id は既存下書きの更新ならそれを、
/// 無ければ新規採番する。created_at は呼び出し時点の値を積むが、
/// update_draft のSQLはこの列を更新しないため既存行の created_at は保たれる。
fn build_draft(req: &SaveDraftRequest) -> Draft {
    let now = chrono::Utc::now().to_rfc3339();
    let id = req
        .id
        .clone()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    Draft {
        id,
        account_id: req.account_id.clone(),
        to_addr: req.to_addr.clone(),
        cc_addr: req.cc_addr.clone(),
        bcc_addr: req.bcc_addr.clone(),
        subject: req.subject.clone(),
        body_text: req.body_text.clone(),
        in_reply_to: req.in_reply_to.clone(),
        created_at: now.clone(),
        updated_at: now,
    }
}

/// 下書きを保存する（upsert）。id が既存下書きのものならUPDATE、
/// 無ければ新規採番してINSERTする。
fn upsert_draft(conn: &Connection, req: &SaveDraftRequest) -> Result<Draft, AppError> {
    let already_exists = match &req.id {
        Some(id) => drafts::exists(conn, id)?,
        None => false,
    };

    let draft = build_draft(req);
    if already_exists {
        drafts::update_draft(conn, &draft)?;
    } else {
        drafts::insert_draft(conn, &draft)?;
    }
    Ok(draft)
}

pub struct SaveDraftUseCase;

#[async_trait::async_trait]
impl UseCase for SaveDraftUseCase {
    type Input = SaveDraftRequest;
    type Output = Draft;
    fn name(&self) -> &'static str {
        "save_draft"
    }
    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Reversible)
    }
    fn ui_only(&self) -> bool {
        true
    }
    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        ctx.with_conn(|conn| upsert_draft(conn, &input))
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct DeleteDraftInput {
    pub id: String,
}

pub struct DeleteDraftUseCase;

#[async_trait::async_trait]
impl UseCase for DeleteDraftUseCase {
    type Input = DeleteDraftInput;
    type Output = ();
    fn name(&self) -> &'static str {
        "delete_draft"
    }
    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Sensitive)
    }
    fn ui_only(&self) -> bool {
        true
    }
    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        ctx.with_conn(|conn| drafts::delete_draft(conn, &input.id))
    }
}

pub fn register_draft_cases(registry: &mut Registry) {
    registry.register(SaveDraftUseCase);
    registry.register(DeleteDraftUseCase);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classifier::service::{ClassifyBatches, PendingClassifications};
    use crate::state::{DbState, SyncLocks};
    use crate::usecase::{dispatch, AuditEntry, InMemoryAuditSink};
    use serde_json::json;
    use std::sync::Mutex;

    fn make_request() -> SaveDraftRequest {
        SaveDraftRequest {
            id: None,
            account_id: "acc1".into(),
            to_addr: "tanaka@example.com".into(),
            cc_addr: "".into(),
            bcc_addr: "".into(),
            subject: "件名".into(),
            body_text: "本文".into(),
            in_reply_to: None,
        }
    }

    #[test]
    fn test_build_draft_new_generates_id() {
        let req = make_request();
        let draft = build_draft(&req);
        assert!(!draft.id.is_empty());
        assert_eq!(draft.account_id, "acc1");
        assert_eq!(draft.created_at, draft.updated_at);
    }

    #[test]
    fn test_build_draft_uses_request_id_when_present() {
        let req = SaveDraftRequest {
            id: Some("existing-id".into()),
            ..make_request()
        };
        let draft = build_draft(&req);
        assert_eq!(draft.id, "existing-id");
    }

    #[test]
    fn test_upsert_draft_update_preserves_created_at_in_db() {
        // build_draft は毎回 created_at に現在時刻を積むが、update_draft のSQLは
        // created_at 列を更新しないため、DBに残る既存行の created_at は保たれる。
        // この契約はDB越しでしか検証できないため upsert_draft を通して確認する。
        let conn = crate::test_helpers::setup_db();
        let first = upsert_draft(&conn, &make_request()).unwrap();
        let original_created_at = first.created_at.clone();

        let update_req = SaveDraftRequest {
            id: Some(first.id.clone()),
            subject: "新".into(),
            ..make_request()
        };
        upsert_draft(&conn, &update_req).unwrap();

        let stored = drafts::get_drafts_by_account(&conn, "acc1")
            .unwrap()
            .into_iter()
            .find(|d| d.id == first.id)
            .unwrap();
        assert_eq!(stored.created_at, original_created_at);
        assert_eq!(stored.subject, "新");
    }

    #[test]
    fn test_upsert_draft_inserts_new_and_get_drafts_returns_it() {
        let conn = crate::test_helpers::setup_db();

        let req = make_request();
        let saved = upsert_draft(&conn, &req).unwrap();
        assert!(!saved.id.is_empty());

        let list = drafts::get_drafts_by_account(&conn, "acc1").unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].subject, "件名");
    }

    #[test]
    fn test_upsert_draft_upserts_existing_id() {
        let conn = crate::test_helpers::setup_db();

        let first = upsert_draft(&conn, &make_request()).unwrap();

        let update_req = SaveDraftRequest {
            id: Some(first.id.clone()),
            subject: "更新後".into(),
            ..make_request()
        };
        upsert_draft(&conn, &update_req).unwrap();

        let list = drafts::get_drafts_by_account(&conn, "acc1").unwrap();
        assert_eq!(list.len(), 1, "同じIDでの保存は行を増やさない");
        assert_eq!(list[0].subject, "更新後");
    }

    #[test]
    fn test_upsert_draft_unknown_id_inserts_instead_of_erroring() {
        // フロントが一度も保存していないIDを渡すことはない想定だが、
        // 未知のIDが来ても新規挿入として扱いエラーにしない（防御的）
        let conn = crate::test_helpers::setup_db();
        let req = SaveDraftRequest {
            id: Some("unknown-id".into()),
            ..make_request()
        };
        let saved = upsert_draft(&conn, &req).unwrap();
        assert_eq!(saved.id, "unknown-id");
        assert_eq!(
            drafts::get_drafts_by_account(&conn, "acc1").unwrap().len(),
            1
        );
    }

    #[test]
    fn test_delete_draft_removes_it() {
        let conn = crate::test_helpers::setup_db();

        let saved = upsert_draft(&conn, &make_request()).unwrap();
        drafts::delete_draft(&conn, &saved.id).unwrap();

        assert!(drafts::get_drafts_by_account(&conn, "acc1")
            .unwrap()
            .is_empty());
    }

    /// 画面からの実行と同じくバスを通し、監査の記録と結果を返す。
    async fn dispatch_from_ui(
        db: &DbState,
        name: &str,
        input: serde_json::Value,
    ) -> (Result<serde_json::Value, AppError>, Vec<AuditEntry>) {
        let mut registry = Registry::new();
        register_draft_cases(&mut registry);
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
    async fn test_drafts_leave_no_content_in_the_audit() {
        let db = DbState(Mutex::new(crate::test_helpers::setup_db()));
        // 画面が送る形（件名のキーは subject）から始める
        let req: SaveDraftRequest = serde_json::from_value(json!({
            "account_id": "acc1",
            "to_addr": "SECRET-to",
            "cc_addr": "SECRET-cc",
            "bcc_addr": "SECRET-bcc",
            "subject": "SECRET-subject",
            "body_text": "SECRET-body",
        }))
        .unwrap();

        let input = serde_json::to_value(&req).unwrap();
        let (saved, audit) = dispatch_from_ui(&db, "save_draft", input).await;

        let saved: Draft = serde_json::from_value(saved.unwrap()).unwrap();
        assert_eq!(saved.subject, "SECRET-subject");
        assert_eq!(saved.bcc_addr, "SECRET-bcc");
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0].risk, Risk::Reversible);
        let summary = &audit[0].input_summary;
        assert!(summary.contains("acc1"), "{summary}");
        assert!(!summary.contains("SECRET"), "{summary}");

        let (out, audit) = dispatch_from_ui(&db, "delete_draft", json!({ "id": saved.id })).await;
        out.unwrap();
        assert_eq!(audit[0].risk, Risk::Sensitive);
        assert!(audit[0].input_summary.contains(&saved.id));
        let left = db
            .with_conn(|conn| drafts::get_drafts_by_account(conn, "acc1"))
            .unwrap();
        assert!(left.is_empty());
    }
}
