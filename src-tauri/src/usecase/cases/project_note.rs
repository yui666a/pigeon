//! 案件ノートを書き換える use case。どれも UI 専用で、ノートの本文は監査ログに残さない
//! （ADR 0004 D13）。

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::context::Ctx;
use crate::db::project_notes;
use crate::error::AppError;
use crate::project_notes_sync;
use crate::usecase::{Registry, Risk, UseCase};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GenerateNoteOutcome {
    pub ai_md: String,
    /// 上限超過で AI 入力から除外したメール件数（0 なら全件使用）
    pub dropped_mails: usize,
}

/// 「ノート」タブ保存の実体。保存 → キャッシュ再生成 → ディスク同期。
/// ディスク書き込み失敗は DB 正本を巻き戻さず警告に留める（設計書 §7）。
fn save_user_note_inner(
    conn: &Connection,
    project_id: &str,
    user_md: &str,
) -> Result<(), AppError> {
    project_notes::upsert_user_md(conn, project_id, user_md)?;
    project_notes_sync::refresh_cached_context(conn, project_id)?;
    if let Err(e) = project_notes_sync::sync_note_to_disk(conn, project_id) {
        eprintln!("[warn] PIGEON-CONTEXT.md への書き出しに失敗: {}", e);
    }
    Ok(())
}

/// 「AI要約」タブの手編集保存の実体。ai_edited を立てる。
fn save_ai_note_inner(conn: &Connection, project_id: &str, ai_md: &str) -> Result<(), AppError> {
    project_notes::upsert_ai_md(conn, project_id, ai_md, true)?;
    project_notes_sync::refresh_cached_context(conn, project_id)?;
    if let Err(e) = project_notes_sync::sync_note_to_disk(conn, project_id) {
        eprintln!("[warn] PIGEON-CONTEXT.md への書き出しに失敗: {}", e);
    }
    Ok(())
}

/// メール由来の AI 要約で差し替える。要約にディレクトリ由来のダイジェストはもう
/// 含まれないので、生成ポリシーの記録を消す（ADR 0002。クラウドへの注入を妨げない）。
fn apply_generated_note_ai(
    conn: &mut Connection,
    project_id: &str,
    ai_md: &str,
) -> Result<(), AppError> {
    project_notes::replace_ai_md_with_history(conn, project_id, ai_md)?;
    crate::db::project_contexts::set_digest_policy(conn, project_id, None)?;
    project_notes_sync::refresh_cached_context(conn, project_id)?;
    if let Err(e) = project_notes_sync::sync_note_to_disk(conn, project_id) {
        eprintln!("[warn] PIGEON-CONTEXT.md への書き出しに失敗: {}", e);
    }
    Ok(())
}

/// 履歴の要約を戻す。その要約をどのポリシーで作ったかは記録していないので、
/// ローカルで作ったダイジェストの可能性を考えてクラウドへは注入しない（stale）。
fn restore_note_ai_inner(conn: &mut Connection, history_id: &str) -> Result<(), AppError> {
    let project_id = project_notes::restore_ai_from_history(conn, history_id)?;
    crate::db::project_contexts::set_digest_policy(
        conn,
        &project_id,
        Some(crate::db::project_contexts::DIGEST_STALE),
    )
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct SaveProjectNoteUserInput {
    pub project_id: String,
    pub user_md: String,
}

pub struct SaveProjectNoteUserUseCase;

#[async_trait::async_trait]
impl UseCase for SaveProjectNoteUserUseCase {
    type Input = SaveProjectNoteUserInput;
    type Output = ();
    fn name(&self) -> &'static str {
        "save_project_note_user"
    }
    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Reversible)
    }
    fn ui_only(&self) -> bool {
        true
    }
    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        ctx.with_conn(|conn| save_user_note_inner(conn, &input.project_id, &input.user_md))
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct SaveProjectNoteAiInput {
    pub project_id: String,
    pub ai_md: String,
}

pub struct SaveProjectNoteAiUseCase;

#[async_trait::async_trait]
impl UseCase for SaveProjectNoteAiUseCase {
    type Input = SaveProjectNoteAiInput;
    type Output = ();
    fn name(&self) -> &'static str {
        "save_project_note_ai"
    }
    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Reversible)
    }
    fn ui_only(&self) -> bool {
        true
    }
    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        ctx.with_conn(|conn| save_ai_note_inner(conn, &input.project_id, &input.ai_md))
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct GenerateProjectNoteAiInput {
    pub project_id: String,
}

/// 案件所属メールから AI 要約を生成し、既存要約を履歴へ退避して差し替える。
/// メール0件の場合は生成せずエラーを返す。
pub struct GenerateProjectNoteAiUseCase;

#[async_trait::async_trait]
impl UseCase for GenerateProjectNoteAiUseCase {
    type Input = GenerateProjectNoteAiInput;
    type Output = GenerateNoteOutcome;
    fn name(&self) -> &'static str {
        "generate_project_note_ai"
    }
    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Reversible)
    }
    fn ui_only(&self) -> bool {
        true
    }
    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        let project_id = input.project_id;

        // 1. 生成器の構築とスナップショット取得
        let classifier =
            crate::classifier::factory::build_classifier(ctx.db(), ctx.secure_store()?)?;
        let (project_name, mails) = ctx.with_conn(|conn| {
            let project = crate::db::projects::get_project(conn, &project_id)?;
            let mails = crate::db::assignments::get_mails_by_project(conn, &project_id)?;
            Ok((project.name, mails))
        })?;

        if mails.is_empty() {
            return Err(AppError::Validation(
                "この案件にはメールがないため要約を生成できません".into(),
            ));
        }

        // 2. 入力組み立て + LLM 呼び出し（ロック外）
        let (input, dropped) =
            crate::project_note_digest::build_mail_digest_input(&project_name, &mails);
        if dropped > 0 {
            eprintln!(
                "[info] 案件 {} のAI要約: メール {} 件中 {} 件を上限超過で除外",
                project_id,
                mails.len(),
                dropped
            );
        }
        let ai_md =
            crate::project_note_digest::generate_mail_digest(classifier.as_ref(), &input).await?;

        // 3. 書き込み（ロック内）。既存要約は履歴へ退避される
        ctx.with_conn_mut(|conn| apply_generated_note_ai(conn, &project_id, &ai_md))?;

        Ok(GenerateNoteOutcome {
            ai_md,
            dropped_mails: dropped,
        })
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct RestoreProjectNoteAiInput {
    pub history_id: String,
}

pub struct RestoreProjectNoteAiUseCase;

#[async_trait::async_trait]
impl UseCase for RestoreProjectNoteAiUseCase {
    type Input = RestoreProjectNoteAiInput;
    type Output = ();
    fn name(&self) -> &'static str {
        "restore_project_note_ai"
    }
    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Reversible)
    }
    fn ui_only(&self) -> bool {
        true
    }
    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        ctx.with_conn_mut(|conn| restore_note_ai_inner(conn, &input.history_id))
    }
}

pub fn register_project_note_cases(registry: &mut Registry) {
    registry.register(SaveProjectNoteUserUseCase);
    registry.register(SaveProjectNoteAiUseCase);
    registry.register(GenerateProjectNoteAiUseCase);
    registry.register(RestoreProjectNoteAiUseCase);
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

    fn create_project(conn: &Connection) {
        conn.execute(
            "INSERT INTO projects (id, account_id, name) VALUES ('p1', 'acc1', 'P')",
            [],
        )
        .unwrap();
    }

    #[test]
    fn test_save_user_note_refreshes_cached_context() {
        let conn = setup_db();
        create_project(&conn);

        save_user_note_inner(&conn, "p1", "会場は〇〇ホール").unwrap();

        let note = project_notes::get_note(&conn, "p1").unwrap().unwrap();
        assert_eq!(note.user_md, "会場は〇〇ホール");

        // 分類プロンプト用キャッシュも更新される
        let ctx = crate::db::project_contexts::get_context(&conn, "p1")
            .unwrap()
            .unwrap();
        assert!(ctx.cached_context.unwrap().contains("会場は〇〇ホール"));
    }

    #[test]
    fn test_save_ai_note_marks_edited() {
        let conn = setup_db();
        create_project(&conn);
        save_ai_note_inner(&conn, "p1", "手で直したAI要約").unwrap();
        let note = project_notes::get_note(&conn, "p1").unwrap().unwrap();
        assert!(note.ai_edited, "手編集保存は ai_edited を立てる");
    }

    #[test]
    fn test_mail_digest_clears_directory_digest_policy() {
        // メール由来の要約で置き換えたら、ディレクトリ由来のダイジェストはもう含まない
        use crate::db::project_contexts::{get_context, set_digest_policy, DIGEST_LOCAL};
        let mut conn = setup_db();
        create_project(&conn);
        set_digest_policy(&conn, "p1", Some(DIGEST_LOCAL)).unwrap();

        apply_generated_note_ai(&mut conn, "p1", "- メールの要約").unwrap();

        assert_eq!(
            get_context(&conn, "p1").unwrap().unwrap().digest_policy,
            None
        );
    }

    #[test]
    fn test_restore_marks_digest_policy_stale() {
        // 履歴の要約はどのポリシーで作ったか分からないので、クラウドへ注入しない
        use crate::db::project_contexts::{get_context, set_digest_policy, DIGEST_CLOUD};
        let mut conn = setup_db();
        create_project(&conn);
        project_notes::replace_ai_md_with_history(&mut conn, "p1", "- 古い要約").unwrap();
        project_notes::replace_ai_md_with_history(&mut conn, "p1", "- 新しい要約").unwrap();
        set_digest_policy(&conn, "p1", Some(DIGEST_CLOUD)).unwrap();
        let history_id = project_notes::list_ai_history(&conn, "p1").unwrap()[0]
            .id
            .clone();

        restore_note_ai_inner(&mut conn, &history_id).unwrap();

        assert_eq!(
            get_context(&conn, "p1")
                .unwrap()
                .unwrap()
                .digest_policy
                .as_deref(),
            Some("stale")
        );
    }

    /// 画面からの実行と同じくバスを通し、監査の記録と結果を返す。
    async fn dispatch_from_ui(
        db: &DbState,
        name: &str,
        input: serde_json::Value,
    ) -> (Result<serde_json::Value, AppError>, Vec<AuditEntry>) {
        let mut registry = Registry::new();
        register_project_note_cases(&mut registry);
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
    async fn test_saving_notes_leaves_only_their_length_in_the_audit() {
        let db = DbState(Mutex::new(setup_db()));
        db.with_conn(|conn| {
            create_project(conn);
            Ok(())
        })
        .unwrap();

        for (name, key) in [
            ("save_project_note_user", "user_md"),
            ("save_project_note_ai", "ai_md"),
        ] {
            let input = json!({ "project_id": "p1", key: "暗証番号は1234" });
            let (out, audit) = dispatch_from_ui(&db, name, input).await;
            out.unwrap();

            assert_eq!(audit.len(), 1);
            assert_eq!(audit[0].risk, Risk::Reversible);
            let summary = &audit[0].input_summary;
            assert!(summary.contains("p1"), "{summary}");
            assert!(summary.contains("（9 文字）"), "{summary}");
            assert!(!summary.contains("1234"), "{summary}");
        }

        let note = db
            .with_conn(|conn| project_notes::get_note(conn, "p1"))
            .unwrap()
            .unwrap();
        assert_eq!(note.user_md, "暗証番号は1234");
        assert_eq!(note.ai_md.as_deref(), Some("暗証番号は1234"));
    }

    #[tokio::test]
    async fn test_restore_error_reaches_the_caller_unchanged() {
        let db = DbState(Mutex::new(setup_db()));
        let (out, audit) = dispatch_from_ui(
            &db,
            "restore_project_note_ai",
            json!({ "history_id": "none" }),
        )
        .await;
        assert_eq!(
            out.unwrap_err().to_string(),
            AppError::NoteHistoryNotFound("none".into()).to_string()
        );
        assert_eq!(audit.len(), 1, "失敗した操作も試行として残る");
    }
}
