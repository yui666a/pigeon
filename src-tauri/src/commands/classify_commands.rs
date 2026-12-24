use serde_json::json;
use tauri::{AppHandle, State};

use crate::classifier::service::{ClassifyBatches, PendingClassifications};
use crate::commands::bus;
use crate::context::Ctx;
use crate::error::AppError;
use crate::models::classifier::{ClassifyBatchOutcome, ClassifyResponse, ProjectSuggestion};
use crate::models::project::Project;
use crate::state::{DbState, SecureStoreState, SyncLocks};
use crate::usecase::{dispatch, Registry};

// ---------------------------------------------------------------------------
// Tauri commands
// ---------------------------------------------------------------------------

/// メール 1 通を分類する。処理本体は ClassifyMailUseCase（usecase/cases/classify.rs）。
#[tauri::command]
pub async fn classify_mail(app: AppHandle, mail_id: String) -> Result<ClassifyResponse, AppError> {
    bus::dispatch(&app, "classify_mail", json!({ "mail_id": mail_id })).await
}

/// 未分類メールのバッチ分類を開始/再開する。
///
/// 1 invoke で「次の停止点（create 提案）または完了/キャンセル」まで進む。
/// 本体は `usecase::cases::classify::ClassifyBatchUseCase` にあり、ここでは
/// Tauri の State を Ctx へ束ねて dispatch へ渡すだけ。
///
/// classify-progress イベントの payload（account_id / current / total /
/// assigned_mail_id）は use case 側で組み立てる。frontend の
/// `ClassifyProgressEvent` 型（src/types/classifier.ts）との対応はそちらを参照。
#[allow(clippy::too_many_arguments)] // Tauri の State 注入が引数の大半を占める
#[tauri::command]
pub async fn classify_batch(
    app: AppHandle,
    registry: State<'_, Registry>,
    db: State<'_, DbState>,
    pending: State<'_, PendingClassifications>,
    batches: State<'_, ClassifyBatches>,
    sync_locks: State<'_, SyncLocks>,
    secure_store: State<'_, SecureStoreState>,
    account_id: String,
) -> Result<ClassifyBatchOutcome, AppError> {
    let sink = crate::TauriProgressSink::new(app);
    let ctx = Ctx::new(&db, &secure_store, &pending, &batches, &sync_locks).with_progress(&sink);
    let out = dispatch(
        &registry,
        "classify_batch",
        serde_json::json!({ "account_id": account_id }),
        &ctx,
    )
    .await?;
    serde_json::from_value(out)
        .map_err(|e| AppError::Validation(format!("unexpected classify_batch output: {e}")))
}

/// 実行中/承認待ちのバッチ分類を中止する。
/// 実行中ならフラグを立てて（LLM の応答待ちの途中でも）中断させ、
/// 承認待ちで停止中ならバッチを即破棄する。
#[tauri::command]
pub fn cancel_classification(
    batches: State<ClassifyBatches>,
    account_id: String,
) -> Result<(), AppError> {
    batches.cancel(&account_id)
}

/// AI の分類を承認する。処理本体は usecase/cases/classification_review.rs（下の 3 つも同じ）。
#[tauri::command]
pub async fn approve_classification(
    app: AppHandle,
    mail_id: String,
    project_id: String,
) -> Result<(), AppError> {
    let input = json!({ "mail_id": mail_id, "project_id": project_id });
    bus::dispatch(&app, "approve_classification", input).await
}

/// 新規案件の候補を承認し、作成した案件を返す。
#[tauri::command]
pub async fn approve_project_candidate(
    app: AppHandle,
    candidate_id: String,
    name: String,
    description: Option<String>,
    parent_project_id: Option<String>,
    excluded_mail_ids: Vec<String>,
) -> Result<Project, AppError> {
    let input = json!({
        "candidate_id": candidate_id,
        "name": name,
        "description": description,
        "parent_project_id": parent_project_id,
        "excluded_mail_ids": excluded_mail_ids,
    });
    bus::dispatch(&app, "approve_project_candidate", input).await
}

/// 新規案件の候補を却下する。メールは未分類に残る。
#[tauri::command]
pub async fn reject_project_candidate(
    app: AppHandle,
    candidate_id: String,
) -> Result<(), AppError> {
    let input = json!({ "candidate_id": candidate_id });
    bus::dispatch(&app, "reject_project_candidate", input).await
}

/// AI の分類を却下する。
#[tauri::command]
pub async fn reject_classification(app: AppHandle, mail_id: String) -> Result<(), AppError> {
    bus::dispatch(&app, "reject_classification", json!({ "mail_id": mail_id })).await
}

/// 未分類メールをスレッド単位で1ページ分返す（未分類一覧のスレッド表示用）。
/// 分類の実体はメール単位のまま（スレッドのD&Dは全メールIDを渡す）。
///
/// 一覧は必ず上限を持ち、切り出しはスレッド単位で行う（ADR 0006 決定5）。
///
/// 本体は `usecase::cases::classify::GetUnclassifiedThreadsUseCase` にあり、
/// ここでは Tauri の State を Ctx へ束ねて dispatch へ渡すだけ。
/// スレッド追従は行わない読み取りだけの use case で、Risk は Read である
/// （追従はメールの取り込みと、割り当てか案件の構成の変更の後に行う）。
// dispatch 経由の command は State 6 個の注入で既に上限に達しており、
// ドメイン引数（account_id / limit / offset）を足すと超える
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn get_unclassified_threads(
    registry: State<'_, Registry>,
    db: State<'_, DbState>,
    secure_store: State<'_, SecureStoreState>,
    pending: State<'_, PendingClassifications>,
    batches: State<'_, ClassifyBatches>,
    sync_locks: State<'_, SyncLocks>,
    account_id: String,
    limit: Option<usize>,
    offset: Option<usize>,
) -> Result<crate::models::mail::ThreadPage, AppError> {
    let ctx = Ctx::new(&db, &secure_store, &pending, &batches, &sync_locks);
    let out = dispatch(
        &registry,
        "get_unclassified_threads",
        serde_json::json!({
            "account_id": account_id,
            "limit": limit,
            "offset": offset,
        }),
        &ctx,
    )
    .await?;
    serde_json::from_value(out).map_err(|e| {
        AppError::Validation(format!("unexpected get_unclassified_threads output: {e}"))
    })
}

/// 選択された複数メールから、新規案件の名前・説明を LLM に提案させる。
/// 処理本体は SuggestProjectUseCase（usecase/cases/classify.rs）。
#[tauri::command]
pub async fn suggest_project_from_mails(
    app: AppHandle,
    mail_ids: Vec<String>,
) -> Result<ProjectSuggestion, AppError> {
    let input = json!({ "mail_ids": mail_ids });
    bus::dispatch(&app, "suggest_project_from_mails", input).await
}

#[cfg(test)]
mod tests {
    use crate::db::{assignments, mails, projects};
    use crate::models::project::CreateProjectRequest;
    use crate::test_helpers::{insert_test_mail, setup_db};

    // --- get_mail_by_id (now in db::mails) ---

    #[test]
    fn test_get_mail_by_id_success() {
        let conn = setup_db();
        insert_test_mail(&conn, "m1", "Test Subject");
        let mail = mails::get_mail_by_id(&conn, "m1").unwrap();
        assert_eq!(mail.id, "m1");
        assert_eq!(mail.subject, "Test Subject");
    }

    #[test]
    fn test_get_mail_by_id_not_found() {
        let conn = setup_db();
        let result = mails::get_mail_by_id(&conn, "nonexistent");
        assert!(result.is_err());
    }

    // --- build_project_summaries ---

    #[test]
    fn test_build_project_summaries_empty() {
        let conn = setup_db();
        let summaries =
            crate::classifier::project_summaries::build_project_summaries(&conn, "acc1", false)
                .unwrap();
        assert!(summaries.is_empty());
    }

    #[test]
    fn test_build_project_summaries_with_projects() {
        let conn = setup_db();
        let req = CreateProjectRequest {
            account_id: "acc1".into(),
            name: "Project Alpha".into(),
            description: Some("First project".into()),
            color: None,
            parent_id: None,
        };
        projects::insert_project(&conn, &req).unwrap();
        let summaries =
            crate::classifier::project_summaries::build_project_summaries(&conn, "acc1", false)
                .unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].name, "Project Alpha");
    }

    // --- get_unclassified_mail_ids flow ---

    #[test]
    fn test_get_unclassified_mail_ids_returns_unassigned() {
        let conn = setup_db();
        insert_test_mail(&conn, "m1", "Unassigned Mail");
        insert_test_mail(&conn, "m2", "Also Unassigned");

        let unclassified = assignments::get_unclassified_mail_ids(&conn, "acc1").unwrap();
        assert_eq!(unclassified.len(), 2);
    }

    #[test]
    fn test_get_unclassified_mail_ids_excludes_sent_and_archive() {
        // 自分の送信済み・アーカイブ済みは分類対象にしない（INBOXのみ）
        let conn = setup_db();
        insert_test_mail(&conn, "m1", "Inbox Mail");
        let mut sent = crate::test_helpers::make_mail(
            "m2",
            "<sent@pigeon.local>",
            "Re: Inbox Mail",
            "2026-07-12T10:00:00",
        );
        sent.folder = "Sent".into();
        crate::db::mails::insert_mail(&conn, &sent).unwrap();
        let mut archived = crate::test_helpers::make_mail(
            "m3",
            "<archived@ex.com>",
            "Old Mail",
            "2026-07-11T10:00:00",
        );
        archived.folder = "Archive".into();
        crate::db::mails::insert_mail(&conn, &archived).unwrap();

        let unclassified = assignments::get_unclassified_mail_ids(&conn, "acc1").unwrap();
        assert_eq!(unclassified, ["m1"]);
    }

    #[test]
    fn test_get_unclassified_threads_auto_follows_before_listing() {
        // 既に割り当て済みの m1 に対する返信 m2 は、一覧取得時に自動追従され
        // 未分類一覧から消えること
        let conn = setup_db();
        let m1 =
            crate::test_helpers::make_mail("m1", "<m1@ex.com>", "Re: Test", "2026-07-12T10:00:00");
        let mut m2 =
            crate::test_helpers::make_mail("m2", "<m2@ex.com>", "Re: Test", "2026-07-12T11:00:00");
        m2.in_reply_to = Some("<m1@ex.com>".into());
        crate::db::mails::insert_mail(&conn, &m1).unwrap();
        crate::db::mails::insert_mail(&conn, &m2).unwrap();

        let req = CreateProjectRequest {
            account_id: "acc1".into(),
            name: "Proj".into(),
            description: None,
            color: None,
            parent_id: None,
        };
        let proj = projects::insert_project(&conn, &req).unwrap();
        assignments::assign_mail(&conn, "m1", &proj.id, "user", Some(1.0)).unwrap();

        let ids = assignments::get_unclassified_mail_ids(&conn, "acc1").unwrap();
        let mails = assignments::get_unclassified_mails_by_ids(&conn, &ids).unwrap();
        let threads_before = crate::db::mails::build_threads(&mails);
        assert_eq!(threads_before.len(), 1, "m2は追従前は未分類一覧に見える");

        // get_unclassified_threads相当の処理（auto_follow_threads → 再取得）を直接呼ぶ
        crate::classifier::thread_follow::auto_follow_threads(&conn, "acc1").unwrap();
        let mails_after = assignments::get_unclassified_mail_ids(&conn, "acc1").unwrap();
        assert!(mails_after.is_empty(), "追従によりm2も未分類一覧から消える");
    }

    #[test]
    fn test_get_unclassified_threads_groups_replies() {
        // 返信の連鎖（References）が1スレッドにまとまること
        let conn = setup_db();
        let m1 =
            crate::test_helpers::make_mail("m1", "<t1@ex.com>", "Re: Test", "2026-07-12T10:00:00");
        let mut m2 =
            crate::test_helpers::make_mail("m2", "<t3@ex.com>", "Re: Test", "2026-07-12T11:00:00");
        // 中間のメール（自分の返信 <t2> は Sent にあり未分類一覧には無い）を
        // 飛び越えて References で繋がるケース
        m2.references = Some("<t1@ex.com> <t2@pigeon.local>".into());
        crate::db::mails::insert_mail(&conn, &m1).unwrap();
        crate::db::mails::insert_mail(&conn, &m2).unwrap();
        insert_test_mail(&conn, "m3", "Unrelated");

        let ids = assignments::get_unclassified_mail_ids(&conn, "acc1").unwrap();
        let mails = assignments::get_unclassified_mails_by_ids(&conn, &ids).unwrap();
        let threads = crate::db::mails::build_threads(&mails);
        assert_eq!(threads.len(), 2);
        let re_test = threads.iter().find(|t| t.mail_count == 2).unwrap();
        assert_eq!(re_test.mails.len(), 2);
    }

    #[test]
    fn test_get_unclassified_mail_ids_excludes_assigned() {
        let conn = setup_db();
        insert_test_mail(&conn, "m1", "Assigned Mail");
        insert_test_mail(&conn, "m2", "Unassigned Mail");

        let req = CreateProjectRequest {
            account_id: "acc1".into(),
            name: "Proj".into(),
            description: None,
            color: None,
            parent_id: None,
        };
        let proj = projects::insert_project(&conn, &req).unwrap();
        assignments::assign_mail(&conn, "m1", &proj.id, "ai", Some(0.9)).unwrap();

        let unclassified = assignments::get_unclassified_mail_ids(&conn, "acc1").unwrap();
        assert_eq!(unclassified, ["m2"]);
    }
}
