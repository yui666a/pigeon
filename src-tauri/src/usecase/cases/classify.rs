//! 未分類メールのバッチ分類の use case。分類器の構築と進捗送出を
//! ここに集約し、driver（GUI / CLI / MCP）に依存しない形にする。
//! 進捗は ProgressSink 経由で送るため、イベント名 "classify-progress" と
//! payload のキー（account_id / current / total / assigned_mail_id）は
//! frontend の `ClassifyProgressEvent` 型（src/types/classifier.ts）と
//! 一致させること。

use serde::Deserialize;

use crate::classifier::factory::build_classifier;
use crate::classifier::service;
use crate::context::Ctx;
use crate::db::{accounts, assignments, mails};
use crate::error::AppError;
use crate::models::classifier::{
    ClassifyAction, ClassifyBatchOutcome, ClassifyResponse, MailSummary, ProjectSuggestion,
};
use crate::models::mail::ThreadPage;
use crate::usecase::cases::mailbox::resolve_page_window;
use crate::usecase::{Registry, Risk, UseCase};

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ClassifyBatchInput {
    pub account_id: String,
}

pub struct ClassifyBatchUseCase;

/// classify-progress の payload を組み立てる。
///
/// キー名は frontend の `ClassifyProgressEvent`（src/types/classifier.ts）が
/// そのまま読むため、変更すると進捗表示と未分類一覧の即時反映が壊れる。
/// 純関数に切り出して wire contract をテストで固定している。
fn classify_progress_payload(
    account_id: &str,
    current: usize,
    total: usize,
    assigned_mail_id: Option<&str>,
) -> serde_json::Value {
    serde_json::json!({
        "account_id": account_id,
        "current": current,
        "total": total,
        "assigned_mail_id": assigned_mail_id,
    })
}

#[async_trait::async_trait]
impl UseCase for ClassifyBatchUseCase {
    type Input = ClassifyBatchInput;
    type Output = ClassifyBatchOutcome;

    fn name(&self) -> &'static str {
        "classify_batch"
    }

    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        // 案件割り当ての変更は取り消せる
        Ok(Risk::Reversible)
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        let classifier = build_classifier(ctx.db(), ctx.secure_store()?)?;
        let account_id = input.account_id;
        let outcome = service::classify_batch(
            ctx.db().writer(),
            classifier.as_ref(),
            ctx.pending(),
            ctx.batches(),
            &account_id,
            |current, total, assigned_mail_id| {
                // 進捗はベストエフォート（送出失敗で分類は止めない）
                ctx.progress().emit(
                    "classify-progress",
                    &classify_progress_payload(&account_id, current, total, assigned_mail_id),
                );
            },
        )
        .await;
        if let Some(except) = mails_kept_out_of_follow(&outcome) {
            super::follow_threads_except(ctx, &account_id, &except);
        }
        outcome
    }
}

/// 一括分類の後のスレッド追従で、追従させないメール。None なら追従しない。
///
/// 成功に限らないのは、中断や失敗の前に済んだ割り当ては確定しているため。新規案件の
/// 提案で止まったときも追従するのは、止まったまま再開されずに終わる（キャンセル・
/// 提案だけの却下）ことがあるため。ただし提案中のメールは外す。追従で割り当てると
/// 提案が消え、承認も却下もできなくなる（却下と新規案件の承認の後に追従する）。
fn mails_kept_out_of_follow(outcome: &Result<ClassifyBatchOutcome, AppError>) -> Option<Vec<&str>> {
    match outcome {
        Ok(ClassifyBatchOutcome::AlreadyRunning) => None,
        Ok(ClassifyBatchOutcome::Paused { proposal, .. }) => Some(vec![proposal.mail_id.as_str()]),
        _ => Some(Vec::new()),
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ClassifyMailInput {
    pub mail_id: String,
}

/// メール 1 通を分類し、結果を反映する。
///
/// 対象は一括分類と同じく「INBOX にあり未割り当て」のメールだけ。割り当て済み・
/// INBOX 外のメールは LLM を呼ばず、反映しない旨の未分類を返す。
pub struct ClassifyMailUseCase;

#[async_trait::async_trait]
impl UseCase for ClassifyMailUseCase {
    type Input = ClassifyMailInput;
    type Output = ClassifyResponse;

    fn name(&self) -> &'static str {
        "classify_mail"
    }

    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Reversible)
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        let classifier = build_classifier(ctx.db(), ctx.secure_store()?)?;
        classifier.health_check().await?;
        let account = ctx.with_conn(|conn| accounts::get_account_of_mail(conn, &input.mail_id))?;
        let response = service::classify_one(
            ctx.db().writer(),
            classifier.as_ref(),
            ctx.pending(),
            &input.mail_id,
        )
        .await?;
        if matches!(response.result.action, ClassifyAction::Assign { .. }) {
            super::follow_threads(ctx, &account.id);
        }
        Ok(response)
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct SuggestProjectInput {
    pub mail_ids: Vec<String>,
}

/// 選択されたメールから、新規案件の名前と説明を LLM に提案させる。作成と割り当ては
/// 利用者が提案を直してから、create_project と bulk_move_mails で行う。
pub struct SuggestProjectUseCase;

#[async_trait::async_trait]
impl UseCase for SuggestProjectUseCase {
    type Input = SuggestProjectInput;
    type Output = ProjectSuggestion;

    fn name(&self) -> &'static str {
        "suggest_project_from_mails"
    }

    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        // DB は変えないが、メールを LLM へ送るので監査に残す
        Ok(Risk::Reversible)
    }

    fn ui_only(&self) -> bool {
        true
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        let summaries = ctx.with_conn(|conn| {
            input
                .mail_ids
                .iter()
                .map(|id| Ok(MailSummary::from_mail(&mails::get_mail_by_id(conn, id)?)))
                .collect::<Result<Vec<_>, AppError>>()
        })?;
        let classifier = build_classifier(ctx.db(), ctx.secure_store()?)?;
        classifier.health_check().await?;
        service::suggest_project_name(classifier.as_ref(), &summaries).await
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct GetUnclassifiedThreadsInput {
    /// 対象アカウントの ID。
    pub account_id: String,
    /// 返すスレッドの最大件数。省略時は 200、上限は 500。
    ///
    /// 上限はメールではなくスレッドに掛かる。窓に入ったスレッドは
    /// メールが揃った状態で返るため、`limit: 1` でも 5 通のスレッドは
    /// 5 通すべて含んで返る。件数の見積もりには使えない。
    pub limit: Option<usize>,
    /// 読み飛ばすスレッド数。省略時は 0。
    ///
    /// 続きを取るには前回の `limit` + `offset` を渡し、`has_more` が
    /// false になるまで繰り返す。総件数は返さない。
    pub offset: Option<usize>,
}

/// 未分類メールをスレッド単位で1ページ分返す。
///
/// スレッド追従はここでは行わない。メールの取り込みと、割り当てか案件の構成の変更の後に済んでいる
/// （`usecase::cases::follow_threads`）。
pub struct GetUnclassifiedThreadsUseCase;

#[async_trait::async_trait]
impl UseCase for GetUnclassifiedThreadsUseCase {
    type Input = GetUnclassifiedThreadsInput;
    type Output = ThreadPage;

    fn name(&self) -> &'static str {
        "get_unclassified_threads"
    }

    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Read)
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        let (limit, offset) = resolve_page_window(input.limit, input.offset);
        ctx.with_conn(|conn| get_unclassified_thread_page(conn, &input.account_id, limit, offset))
    }
}

/// 未分類スレッド1ページ分の本体。軽量メタでの窓決め → 本文読み出し。
///
/// 切り出しはスレッド単位（ADR 0006 決定5）。メール単位で切ると同じスレッドの
/// 一部だけが窓に入り、mail_count や参加者一覧が実データと食い違う。
pub(crate) fn get_unclassified_thread_page(
    conn: &rusqlite::Connection,
    account_id: &str,
    limit: usize,
    offset: usize,
) -> Result<ThreadPage, AppError> {
    // 1段目: 本文を読まない軽量メタでスレッドを構成し、窓をスレッド境界で切る
    let metas = assignments::get_unclassified_thread_metas(conn, account_id)?;
    let groups = crate::db::mails::group_mail_ids_into_threads(&metas);
    let total = groups.len();
    let page_ids: Vec<String> = groups
        .into_iter()
        .skip(offset)
        .take(limit)
        .flatten()
        .collect();
    let has_more = total > offset.saturating_add(limit);

    // 2段目: 窓に入ったスレッドのメールだけを本文込みで読む
    let mails = assignments::get_unclassified_mails_by_ids(conn, &page_ids)?;
    Ok(ThreadPage {
        threads: crate::db::mails::build_threads(&mails),
        has_more,
    })
}

pub fn register_classify_cases(registry: &mut Registry) {
    registry.register(ClassifyBatchUseCase);
    registry.register(ClassifyMailUseCase);
    registry.register(SuggestProjectUseCase);
    registry.register(GetUnclassifiedThreadsUseCase);
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::classifier::service::{ClassifyBatches, PendingClassifications};
    use crate::state::{DbState, SyncLocks};
    use crate::test_helpers::setup_db;

    fn build_states() -> (DbState, PendingClassifications, ClassifyBatches, SyncLocks) {
        (
            DbState::new(setup_db()),
            PendingClassifications::new(),
            ClassifyBatches::new(),
            SyncLocks::new(),
        )
    }

    /// 一覧の取得は読み取りだけで、スレッド追従の割り当てを書き込まない
    #[tokio::test]
    async fn test_unclassified_threads_does_not_follow_threads() {
        let (db, pending, batches, sync_locks) = build_states();
        db.with_conn(|conn| {
            crate::test_helpers::insert_test_mail(conn, "m1", "件名");
            crate::test_helpers::insert_reply(conn, "m2", "m1");
            crate::db::projects::insert_project_with_id(
                conn, "p1", "acc1", "Proj", None, None, None,
            )?;
            assignments::assign_mail(conn, "m1", "p1", "user", Some(1.0))
        })
        .unwrap();
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &sync_locks);
        let mut registry = Registry::new();
        register_classify_cases(&mut registry);

        // dispatch は Read の use case を読み取り専用の接続で実行する。書き込めばエラーになる
        let page = crate::usecase::dispatch(
            &registry,
            "get_unclassified_threads",
            serde_json::json!({ "account_id": "acc1" }),
            &ctx,
        )
        .await
        .unwrap();

        let listed: Vec<&str> = page["threads"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|t| t["mails"].as_array().unwrap())
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert_eq!(listed, ["m2"]);
        let followed = db
            .with_conn(|conn| Ok(crate::test_helpers::assigned_project(conn, "m2")))
            .unwrap();
        assert_eq!(followed, None);
    }

    /// 未分類一覧もスレッド単位で切る（ADR 0006 決定5）。
    /// スレッドが分断されないこと・ページ間で重複しないこと。
    #[test]
    fn test_unclassified_page_pages_by_thread() {
        let conn = setup_db();

        // 独立3スレッド + 2通スレッド1件（計4スレッド、5通）
        for i in 0..3 {
            let m = crate::test_helpers::make_mail(
                &format!("s{i}"),
                &format!("<s{i}@ex.com>"),
                &format!("単独 {i}"),
                &format!("2026-07-12T0{i}:00:00"),
            );
            crate::db::mails::insert_mail(&conn, &m).unwrap();
        }
        let root =
            crate::test_helpers::make_mail("r1", "<r1@ex.com>", "会話", "2026-07-12T10:00:00");
        let mut reply =
            crate::test_helpers::make_mail("r2", "<r2@ex.com>", "Re: 会話", "2026-07-12T11:00:00");
        reply.in_reply_to = Some("<r1@ex.com>".into());
        crate::db::mails::insert_mail(&conn, &root).unwrap();
        crate::db::mails::insert_mail(&conn, &reply).unwrap();

        let first = get_unclassified_thread_page(&conn, "acc1", 1, 0).unwrap();
        assert_eq!(first.threads.len(), 1);
        assert!(first.has_more);
        assert_eq!(
            first.threads[0].mails.len(),
            2,
            "最新スレッドは2通揃って返る（メール単位LIMITなら1通に欠ける）"
        );

        let rest = get_unclassified_thread_page(&conn, "acc1", 10, 1).unwrap();
        assert_eq!(rest.threads.len(), 3, "残りの単独スレッド");
        assert!(!rest.has_more);

        // ページ間でメールが重複しない
        let mut ids: Vec<String> = first
            .threads
            .iter()
            .chain(rest.threads.iter())
            .flat_map(|t| t.mails.iter().map(|m| m.id.clone()))
            .collect();
        let total = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), total);
        assert_eq!(total, 5, "全メールを網羅する");
    }

    #[tokio::test]
    async fn test_unclassified_threads_risk_is_read() {
        let (db, pending, batches, sync_locks) = build_states();
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &sync_locks);
        let input = GetUnclassifiedThreadsInput {
            account_id: "acc1".into(),
            limit: None,
            offset: None,
        };
        assert_eq!(
            GetUnclassifiedThreadsUseCase.risk(&input, &ctx).unwrap(),
            Risk::Read
        );
    }

    #[test]
    fn test_classify_batch_follows_threads_except_the_proposal_it_paused_on() {
        let completed = Ok(ClassifyBatchOutcome::Completed {
            done: 1,
            total: 1,
            skipped: 0,
        });
        assert_eq!(mails_kept_out_of_follow(&completed), Some(vec![]));
        let aborted = Err(AppError::LlmTransient("混雑".into()));
        assert_eq!(mails_kept_out_of_follow(&aborted), Some(vec![]));
        let cancelled = Ok(ClassifyBatchOutcome::Cancelled { done: 1, total: 2 });
        assert_eq!(mails_kept_out_of_follow(&cancelled), Some(vec![]));
        // 別のバッチが進行中で、この呼び出しは何も割り当てていない
        let already_running = Ok(ClassifyBatchOutcome::AlreadyRunning);
        assert_eq!(mails_kept_out_of_follow(&already_running), None);
        // 止まったまま再開されずに終わることもあるので、止まった時点で追従する。
        // 提案中のメールを追従で割り当てると、提案の承認も却下も壊れるので外す
        let paused = Ok(ClassifyBatchOutcome::Paused {
            proposal: ClassifyResponse {
                mail_id: "m1".into(),
                result: crate::models::classifier::ClassifyResult {
                    action: ClassifyAction::Unclassified,
                    confidence: 0.0,
                    reason: String::new(),
                },
            },
            done: 1,
            total: 2,
        });
        assert_eq!(mails_kept_out_of_follow(&paused), Some(vec!["m1"]));
    }

    #[tokio::test]
    async fn test_classify_batch_risk_is_reversible() {
        let (db, pending, batches, sync_locks) = build_states();
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &sync_locks);
        let input = ClassifyBatchInput {
            account_id: "acct-1".into(),
        };
        assert_eq!(
            ClassifyBatchUseCase.risk(&input, &ctx).expect("risk"),
            Risk::Reversible
        );
    }

    #[tokio::test]
    async fn test_operations_that_send_mail_to_the_llm_are_audited() {
        let (db, pending, batches, sync_locks) = build_states();
        let sink = crate::usecase::InMemoryAuditSink::new();
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &sync_locks).with_audit_sink(&sink);
        let mut registry = Registry::new();
        register_classify_cases(&mut registry);

        // SecureStore が無いので LLM には届かないが、監査は実行の前に残る
        for (name, input) in [
            ("classify_mail", serde_json::json!({ "mail_id": "m1" })),
            (
                "suggest_project_from_mails",
                serde_json::json!({ "mail_ids": [] }),
            ),
        ] {
            crate::usecase::dispatch(&registry, name, input, &ctx)
                .await
                .expect_err("SecureStore が無い");
        }

        let audited: Vec<_> = sink.entries().into_iter().map(|e| e.use_case).collect();
        assert_eq!(audited, ["classify_mail", "suggest_project_from_mails"]);
    }

    #[tokio::test]
    async fn test_suggestion_fails_before_the_llm_when_a_mail_is_missing() {
        let (db, pending, batches, sync_locks) = build_states();
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &sync_locks);
        let input = SuggestProjectInput {
            mail_ids: vec!["gone".into()],
        };
        let err = SuggestProjectUseCase
            .run(input, &ctx)
            .await
            .expect_err("メールが無い");
        assert!(matches!(err, AppError::MailNotFound(_)), "{err}");
    }

    #[test]
    fn test_classify_response_survives_the_round_trip_through_the_bus() {
        // command は JSON から型に戻して返す。flatten とタグ付き enum の組なので、
        // 書き出しと読み込みが対称でないと UI に届かない
        use crate::models::classifier::{ClassifyAction, ClassifyResult};
        for action in [
            ClassifyAction::Assign {
                project_id: "p1".into(),
            },
            ClassifyAction::Create {
                project_name: "新規".into(),
                description: "説明".into(),
                parent_project_id: None,
            },
            ClassifyAction::Unclassified,
        ] {
            let response = ClassifyResponse {
                mail_id: "m1".into(),
                result: ClassifyResult {
                    action,
                    confidence: 0.55,
                    reason: "理由".into(),
                },
            };
            let sent = serde_json::to_value(&response).expect("serialize");
            let received: ClassifyResponse =
                serde_json::from_value(sent.clone()).expect("deserialize");
            assert_eq!(serde_json::to_value(received).expect("serialize"), sent);
        }
    }

    #[test]
    fn test_progress_payload_matches_frontend_contract() {
        // キー名は src/types/classifier.ts の ClassifyProgressEvent と一致させる。
        // 変更すると進捗表示と未分類一覧の即時反映が無言で壊れる
        let payload = classify_progress_payload("acct-1", 2, 5, Some("mail-42"));
        assert_eq!(
            payload,
            serde_json::json!({
                "account_id": "acct-1",
                "current": 2,
                "total": 5,
                "assigned_mail_id": "mail-42",
            })
        );
    }

    #[test]
    fn test_progress_payload_assigned_mail_id_is_null_when_absent() {
        // フロントは null を「確定割り当てなし」と読む（型は string | null）
        let payload = classify_progress_payload("acct-1", 1, 3, None);
        assert!(payload["assigned_mail_id"].is_null());
    }

    #[test]
    fn test_registered_in_registry() {
        let mut registry = Registry::new();
        register_classify_cases(&mut registry);
        assert!(registry.names().contains(&"classify_batch"));
    }
}
