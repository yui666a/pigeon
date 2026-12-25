//! 分類ユースケース（サービス層）。
//!
//! 「メール取得 → サマリ構築 → 修正履歴取得 → LLM実行 → 確信度ゲート →
//! assign / create / unclassified の振り分け」というユースケース全体を
//! Tauri 非依存（State/AppHandle を受けない）で提供する。
//! commands 層は分類器の構築とこの関数の呼び出しに徹する。
//!
//! 確信度ポリシー（設計: docs/design/2026-04-13-phase2-ai-classification-design.md）
//! はこのモジュールに集約する。

use std::future::Future;

use rusqlite::Connection;

pub use crate::classifier::batch::ClassifyBatches;
pub use crate::classifier::candidates::PendingClassifications;
use crate::classifier::LlmClassifier;
use crate::db::{assignments, mails, projects};
use crate::error::AppError;
use crate::models::classifier::{
    ClassifyAction, ClassifyResponse, ClassifyResult, MailSummary, ProjectSuggestion,
};
use crate::state::DbState;

/// 自動割り当ての閾値。これ以上の確信度の assign はユーザー確認なしで割り当てる
/// （UI 側は src/utils/classifyConfidence.ts がこの値を鏡写しにしている）。
pub const CONFIDENCE_AUTO_ASSIGN: f64 = 0.7;

/// 要確認の閾値。これ未満の assign は永続化せず未分類のまま扱う。
pub const CONFIDENCE_UNCERTAIN: f64 = 0.4;

/// 分類履歴（訂正ログ）をプロンプトに載せる最大件数。
pub(crate) const CORRECTION_HISTORY_LIMIT: u32 = 20;

/// LLM の一時的な失敗（レート制限・混雑・タイムアウト）を再試行する間隔。
/// 回数はこの長さ。テストでは待たない。
#[cfg(not(test))]
const RETRY_DELAYS: [std::time::Duration; 2] = [
    std::time::Duration::from_secs(2),
    std::time::Duration::from_secs(8),
];
#[cfg(test)]
const RETRY_DELAYS: [std::time::Duration; 2] = [std::time::Duration::ZERO; 2];

pub(crate) async fn with_retry<T, F, Fut>(call: F) -> Result<T, AppError>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<T, AppError>>,
{
    with_retry_if(call, |e| {
        matches!(e, AppError::LlmTransient(_) | AppError::LlmTimeout(_))
    })
    .await
}

pub(crate) async fn with_retry_if<T, F, Fut>(
    call: F,
    retryable: impl Fn(&AppError) -> bool,
) -> Result<T, AppError>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<T, AppError>>,
{
    let mut delays = RETRY_DELAYS.iter();
    loop {
        match call().await {
            Err(e) if retryable(&e) => match delays.next() {
                Some(delay) => {
                    eprintln!("[warn] LLM の一時的な失敗のため再試行します: {e}");
                    tokio::time::sleep(*delay).await;
                }
                None => return Err(e),
            },
            other => return other,
        }
    }
}

/// メール1通を分類するユースケース一式。
///
/// ロックは「入力スナップショット取得」「結果の永続化」の2回だけ短く取り、
/// LLM 呼び出しはロック外で行う（`project_context::rescan_project` と同じ様式）。
/// ヘルスチェックは呼び出し元が先に 1 回だけ行う。
pub async fn classify_one(
    db: &DbState,
    classifier: &dyn LlmClassifier,
    pending: &PendingClassifications,
    mail_id: &str,
) -> Result<ClassifyResponse, AppError> {
    // --- 1. 入力スナップショット取得（ロック内） ---
    let snapshot = db.with_conn(|conn| {
        let mail = mails::get_mail_by_id(conn, mail_id)?;
        // 手で振り分け済み・INBOX 外のメールは LLM に送らない
        if !assignments::is_unclassified(conn, mail_id)? {
            return Ok(None);
        }
        // クラウドの分類器には allow_cloud_context 許可済み案件のみ
        // cached_context を注入する（スペック§5不変条件2）。判定は呼び出し元に
        // 任せず、LLM へ送る入力を組むこの場所で強制する
        let for_cloud = classifier.is_cloud();
        let project_summaries = crate::classifier::project_summaries::build_project_summaries(
            conn,
            &mail.account_id,
            for_cloud,
        )?;
        let corrections =
            assignments::get_recent_corrections(conn, &mail.account_id, CORRECTION_HISTORY_LIMIT)?;
        Ok(Some((
            MailSummary::from_mail(&mail),
            project_summaries,
            corrections,
        )))
    })?;
    let Some((mail_summary, project_summaries, corrections)) = snapshot else {
        return Ok(ClassifyResponse {
            mail_id: mail_id.to_string(),
            result: not_classifiable(0.0),
        });
    };

    // --- 2. LLM 実行（ロック外） ---
    let raw =
        with_retry(|| classifier.classify(&mail_summary, &project_summaries, &corrections)).await?;

    // --- 3. 確信度ゲート + 永続化（ロック内） ---
    let model_id = classifier.model_id();
    let result = db.with_conn(|conn| apply_result(conn, pending, mail_id, raw, Some(&model_id)))?;

    Ok(ClassifyResponse {
        mail_id: mail_id.to_string(),
        result,
    })
}

/// LLM が提案する新規案件名の最大文字数。
pub(crate) const PROPOSED_NAME_MAX_CHARS: usize = 100;
/// LLM が提案する新規案件説明の最大文字数。
pub(crate) const PROPOSED_DESCRIPTION_MAX_CHARS: usize = 300;

/// LLM 出力の案件名/説明から制御文字を除去し長さを制限する
/// （プロンプト再注入・端末/表示汚染対策）。
pub(crate) fn sanitize_proposed_text(value: &str, max_chars: usize) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_string()
}

/// create 提案の parent_project_id を検証する。存在しない・別アカウント・アーカイブ済みの場合は
/// None（=ルート作成）に落とす。create はユーザー承認制のためエラーにはしない。
pub(crate) fn validate_parent_project(
    conn: &Connection,
    account_id: &str,
    parent_project_id: Option<&str>,
) -> Option<String> {
    let pid = parent_project_id?;
    match projects::get_project(conn, pid) {
        Ok(p)
            if p.account_id == account_id
                && projects::is_archived(conn, pid).is_ok_and(|archived| !archived) =>
        {
            Some(p.id)
        }
        _ => None,
    }
}

/// 分類の対象外（振り分け済み・INBOX 外・削除済み）のメールへの応答。
fn not_classifiable(confidence: f64) -> ClassifyResult {
    unclassified_with_reason(
        "分類の対象外（振り分け済み・INBOX 外・削除済み）のため、AI の結果は反映しません"
            .to_string(),
        confidence,
    )
}

/// 未分類応答を組み立てる（却下した候補と理由を reason に残す）。
fn unclassified_with_reason(reason: String, confidence: f64) -> ClassifyResult {
    ClassifyResult {
        action: ClassifyAction::Unclassified,
        confidence,
        reason,
    }
}

/// AI の判断を1件記録する。
///
/// `persisted` は割り当てを実際に書いたか（訂正率の分母になる）。呼び出し側が
/// 書き込みの結果から渡す。帰属検証で未分類に戻した assign も、AI が選んだ
/// action と確信度は残るので分析には使える。
///
/// 記録の失敗は分類本体を巻き添えにしない。観測のためのログが、分類という
/// 主目的を壊してはならない。
fn log_judgement(
    conn: &Connection,
    mail_id: &str,
    result: &ClassifyResult,
    model: Option<&str>,
    persisted: bool,
) -> Result<(), AppError> {
    let account_id = match mails::get_mail_by_id(conn, mail_id) {
        Ok(mail) => mail.account_id,
        // メールが消えているなら記録先も無い。分類側でエラーになるので黙って諦める
        Err(_) => return Ok(()),
    };

    let (action, project_id, proposed_name) = match &result.action {
        ClassifyAction::Assign { project_id } => ("assign", Some(project_id.as_str()), None),
        ClassifyAction::Create { project_name, .. } => {
            ("create", None, Some(project_name.as_str()))
        }
        ClassifyAction::Unclassified => ("unclassified", None, None),
    };
    // LLM が存在しない・他アカウントの案件 ID を返すことがある。外部キーで記録ごと
    // 落ちないよう案件 ID は空にし、判断（action と確信度）だけ残す
    let project_id = project_id.filter(|id| {
        projects::get_project(conn, id).is_ok_and(|project| project.account_id == account_id)
    });

    // 案件パスは提案時点のスナップショット。案件が後で改名・削除されても
    // 「どこへ入れようとしたか」の意味を保つ
    let project_path = project_id
        .and_then(|id| crate::db::projects::project_path_string(conn, id).ok())
        .filter(|p| !p.is_empty());

    let entry = crate::db::classification_log::ClassificationLogEntry {
        mail_id,
        account_id: &account_id,
        action,
        project_id,
        project_path,
        proposed_name,
        confidence: result.confidence,
        persisted,
        model,
    };
    if let Err(e) = crate::db::classification_log::insert_log(conn, &entry) {
        eprintln!("分類ログの記録に失敗しました（分類自体は継続します）: {e}");
    }
    Ok(())
}

/// 分類結果を確定・提案・未分類に振り分ける（確信度ポリシーの本体）。
/// 呼び出し元へ返す（＝フロントに見せる）結果を返す。
///
/// - Assign（確信度 >= `CONFIDENCE_UNCERTAIN`）: project_id の帰属を検証の上で
///   割り当てを確定し、メールを新規案件の候補から外す。
///   存在しない/他アカウントの project_id は Unclassified に正規化する
/// - Assign（確信度 < `CONFIDENCE_UNCERTAIN`）: 永続化しない（設計書 §確信度による
///   初期状態: INSERT しない）。DB に存在しない割り当てを「assign」として
///   フロントに見せると承認時に割り当て不在で不整合になるため、応答も
///   Unclassified に正規化する（却下した候補は理由に残す）
/// - Create: 案件名/説明をサニタイズし、確信度によらず提案として返す。
///   保持はしない。サニタイズ後に名前が空なら不成立として
///   Unclassified に正規化する
/// - Unclassified: 何も永続化しない
pub fn apply_result(
    conn: &Connection,
    pending: &PendingClassifications,
    mail_id: &str,
    result: ClassifyResult,
    model: Option<&str>,
) -> Result<ClassifyResult, AppError> {
    // AI の判断は永続化の可否によらず記録する。確信度ゲートで破棄された
    // assign や、割り当て行を作らない create / unclassified もここでしか
    // 観測できない（設計: 2026-07-20-classification-observability-design.md）
    // LLM 待ちの間にユーザーが振り分け・移動したメールは AI の結果で上書きしない。
    // DB ロック内で確かめてから書くので、確認と書き込みの間に割り込まれない。
    // 反映しなかった判断は判断ログにも残さない（persisted の分析に、競合で
    // 捨てた判断を混ぜない）
    if !assignments::is_unclassified(conn, mail_id)? {
        return Ok(not_classifiable(result.confidence));
    }
    let gated_assign = matches!(result.action, ClassifyAction::Assign { .. })
        && result.confidence >= CONFIDENCE_UNCERTAIN;
    if !gated_assign {
        log_judgement(conn, mail_id, &result, model, false)?;
    }
    match result.action {
        ClassifyAction::Assign { ref project_id } if result.confidence >= CONFIDENCE_UNCERTAIN => {
            // LLM 出力は信頼できない（幻覚・プロンプトインジェクションで操作可能）うえ、
            // 応答を待つ間に案件がアーカイブされることもある。割り当てられない候補は
            // エラーにせず、未分類に残す
            match assignments::ensure_assignable(conn, mail_id, project_id) {
                Ok(()) => {}
                Err(AppError::Validation(why)) => {
                    log_judgement(conn, mail_id, &result, model, false)?;
                    return Ok(unclassified_with_reason(
                        format!(
                            "{why}（候補: {project_id}）。未分類のままにします。{}",
                            result.reason
                        ),
                        result.confidence,
                    ));
                }
                Err(e) => return Err(e),
            }
            let written =
                assignments::assign_mail(conn, mail_id, project_id, "ai", Some(result.confidence));
            log_judgement(conn, mail_id, &result, model, written.is_ok())?;
            written?;
            pending.remove(mail_id)?;
            Ok(result)
        }
        ClassifyAction::Assign { ref project_id } => Ok(unclassified_with_reason(
            format!(
                "確信度 {:.2} が閾値 {CONFIDENCE_UNCERTAIN} 未満のため未分類のままにします（候補: {project_id}）。{}",
                result.confidence, result.reason
            ),
            result.confidence,
        )),
        ClassifyAction::Create {
            ref project_name,
            ref description,
            ref parent_project_id,
        } => {
            let name = sanitize_proposed_text(project_name, PROPOSED_NAME_MAX_CHARS);
            if name.is_empty() {
                return Ok(unclassified_with_reason(
                    format!("提案された案件名が不正なため未分類のままにします。{}", result.reason),
                    result.confidence,
                ));
            }
            let mail = mails::get_mail_by_id(conn, mail_id)?;
            let parent_project_id = validate_parent_project(
                conn,
                &mail.account_id,
                parent_project_id.as_deref(),
            );
            Ok(ClassifyResult {
                action: ClassifyAction::Create {
                    project_name: name,
                    description: sanitize_proposed_text(
                        description,
                        PROPOSED_DESCRIPTION_MAX_CHARS,
                    ),
                    parent_project_id,
                },
                ..result
            })
        }
        ClassifyAction::Unclassified => Ok(result),
    }
}

/// 選択された複数メールから案件名・説明を1つ提案する。
/// LLM へ送るのは MailSummary（件名・送信者・本文冒頭1000字）のみ。
/// 提案パースに失敗しても空フォールバックで返し、Err にしない
/// （名前が空ならフロントでユーザーが手入力する）。
pub async fn suggest_project_name(
    classifier: &dyn LlmClassifier,
    mails: &[MailSummary],
) -> Result<ProjectSuggestion, AppError> {
    if mails.len() > crate::classifier::prompt::SUGGEST_MAX_MAILS {
        eprintln!(
            "[info] 案件名の提案: 選択 {} 通のうち先頭 {} 通だけを使います",
            mails.len(),
            crate::classifier::prompt::SUGGEST_MAX_MAILS
        );
    }
    let user_prompt = crate::classifier::prompt::build_suggest_project_prompt(mails);
    let raw = classifier
        .generate_text(
            crate::classifier::prompt::SUGGEST_PROJECT_SYSTEM_PROMPT,
            &user_prompt,
        )
        .await?;
    let parsed = crate::classifier::parse::parse_project_suggestion(&raw);
    Ok(ProjectSuggestion {
        name: sanitize_proposed_text(&parsed.name, PROPOSED_NAME_MAX_CHARS),
        description: sanitize_proposed_text(&parsed.description, PROPOSED_DESCRIPTION_MAX_CHARS),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classifier::TextGenerator;
    use crate::models::project::{CreateProjectRequest, Project};
    use crate::test_helpers::{insert_test_mail, setup_db};
    use async_trait::async_trait;
    use std::collections::HashSet;
    use std::sync::Mutex;

    /// 固定の分類結果を返すスタブ。応答は実際の JSON パース経路を通す。
    struct StubLlm {
        result: ClassifyResult,
    }

    impl StubLlm {
        fn returning(result: ClassifyResult) -> Self {
            Self { result }
        }
    }

    #[async_trait]
    impl TextGenerator for StubLlm {
        async fn generate_text(
            &self,
            _system_prompt: &str,
            _user_prompt: &str,
        ) -> Result<String, AppError> {
            serde_json::to_string(&self.result).map_err(|e| AppError::Classifier(e.to_string()))
        }
    }

    #[async_trait]
    impl LlmClassifier for StubLlm {
        fn model_id(&self) -> String {
            "stub:test".into()
        }

        async fn health_check(&self) -> Result<(), AppError> {
            Ok(())
        }
    }

    fn assign_result(project_id: &str, confidence: f64) -> ClassifyResult {
        ClassifyResult {
            action: ClassifyAction::Assign {
                project_id: project_id.into(),
            },
            confidence,
            reason: "スタブの理由".into(),
        }
    }

    /// classification_log の行を (action, confidence, persisted) で読む
    fn log_rows(conn: &Connection) -> Vec<(String, f64, i64)> {
        let mut stmt = conn
            .prepare("SELECT action, confidence, persisted FROM classification_log ORDER BY id")
            .unwrap();
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        rows
    }

    /// 確信度ゲートで破棄された assign こそ観測できないと困る。
    /// これが記録されないと「生の確信度分布」が永久に分からない
    /// （設計: 2026-07-20-classification-observability-design.md §1）
    #[test]
    fn test_apply_result_logs_discarded_low_confidence_assign() {
        let conn = setup_db();
        let pending = PendingClassifications::new();
        insert_test_mail(&conn, "m1", "Subject");
        let proj = insert_project(&conn, "Proj");

        apply_result(&conn, &pending, "m1", assign_result(&proj.id, 0.3), None).unwrap();

        let rows = log_rows(&conn);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, "assign", "AI が選んだ action を記録する");
        assert!((rows[0].1 - 0.3).abs() < f64::EPSILON, "生の確信度を残す");
        assert_eq!(rows[0].2, 0, "破棄されたので persisted=0");
    }

    #[test]
    fn test_apply_result_logs_persisted_assign() {
        let conn = setup_db();
        let pending = PendingClassifications::new();
        insert_test_mail(&conn, "m1", "Subject");
        let proj = insert_project(&conn, "Proj");

        apply_result(
            &conn,
            &pending,
            "m1",
            assign_result(&proj.id, 0.95),
            Some("gemini_vertex:gemini-3.5-flash"),
        )
        .unwrap();

        let rows = log_rows(&conn);
        assert_eq!(rows, vec![("assign".into(), 0.95, 1)]);

        let (pid, model): (Option<String>, Option<String>) = conn
            .query_row(
                "SELECT project_id, model FROM classification_log",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(pid.as_deref(), Some(proj.id.as_str()));
        assert_eq!(model.as_deref(), Some("gemini_vertex:gemini-3.5-flash"));
    }

    #[test]
    fn test_apply_result_logs_assign_to_missing_project_as_not_persisted() {
        // 帰属チェックで未分類に戻した assign は割り当てを書いていない。
        // persisted=1 にすると訂正率の分母に「訂正されなかった割り当て」として数えられる
        let conn = setup_db();
        let pending = PendingClassifications::new();
        insert_test_mail(&conn, "m1", "Subject");

        apply_result(&conn, &pending, "m1", assign_result("ghost", 0.95), None).unwrap();

        assert_eq!(log_rows(&conn), vec![("assign".into(), 0.95, 0)]);
    }

    #[test]
    fn test_apply_result_logs_judgement_even_when_assignment_write_fails() {
        let conn = setup_db();
        let pending = PendingClassifications::new();
        insert_test_mail(&conn, "m1", "Subject");
        let proj = insert_project(&conn, "Proj");
        conn.execute_batch(
            "CREATE TRIGGER fail_assign BEFORE INSERT ON mail_project_assignments
             BEGIN SELECT RAISE(ABORT, 'disk full'); END",
        )
        .unwrap();

        let res = apply_result(&conn, &pending, "m1", assign_result(&proj.id, 0.95), None);

        assert!(res.is_err());
        assert_eq!(log_rows(&conn), vec![("assign".into(), 0.95, 0)]);
    }

    /// create / unclassified は mail_project_assignments に行を作らないため、
    /// ログに残さないと確信度が完全に失われる
    #[test]
    fn test_apply_result_logs_create_and_unclassified() {
        let conn = setup_db();
        let pending = PendingClassifications::new();
        insert_test_mail(&conn, "m1", "Subject");

        apply_result(&conn, &pending, "m1", create_result(), None).unwrap();
        apply_result(&conn, &pending, "m1", unclassified_result(), None).unwrap();

        let rows = log_rows(&conn);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0, "create");
        assert_eq!(rows[0].2, 0, "提案は応答で返すだけで永続化ではない");
        assert_eq!(rows[1].0, "unclassified");
        assert_eq!(rows[1].2, 0);

        let name: Option<String> = conn
            .query_row(
                "SELECT proposed_name FROM classification_log WHERE action = 'create'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(name.as_deref(), Some("Suggested"));
    }

    fn create_result() -> ClassifyResult {
        ClassifyResult {
            action: ClassifyAction::Create {
                project_name: "Suggested".into(),
                description: "desc".into(),
                parent_project_id: None,
            },
            confidence: 0.8,
            reason: "新規案件の提案".into(),
        }
    }

    fn unclassified_result() -> ClassifyResult {
        ClassifyResult {
            action: ClassifyAction::Unclassified,
            confidence: 0.2,
            reason: "判断できない".into(),
        }
    }

    fn insert_project(conn: &Connection, name: &str) -> Project {
        let req = CreateProjectRequest {
            account_id: "acc1".into(),
            name: name.into(),
            description: None,
            color: None,
            parent_id: None,
        };
        projects::insert_project(conn, &req).unwrap()
    }

    fn assigned_mail_ids(db: &DbState, project_id: &str) -> Vec<String> {
        let conn = db.writer().lock().unwrap();
        assignments::get_mails_by_project(&conn, project_id)
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect()
    }

    // --- classify_one: 確信度別の振り分け ---

    #[tokio::test]
    async fn test_classify_one_high_confidence_assign_persists() {
        let db = DbState::new(setup_db());
        let pending = PendingClassifications::new();
        let proj = {
            let conn = db.writer().lock().unwrap();
            insert_test_mail(&conn, "m1", "見積もりの件");
            insert_project(&conn, "Proj")
        };
        let llm = StubLlm::returning(assign_result(&proj.id, 0.9));

        let res = classify_one(&db, &llm, &pending, "m1").await.unwrap();

        assert_eq!(res.mail_id, "m1");
        assert!(matches!(
            res.result.action,
            ClassifyAction::Assign { ref project_id } if project_id == &proj.id
        ));
        assert_eq!(assigned_mail_ids(&db, &proj.id), vec!["m1".to_string()]);
    }

    #[tokio::test]
    async fn test_classify_one_boundary_confidence_assigns() {
        // 確信度がちょうど閾値のときは割り当てる（>= 判定）
        let db = DbState::new(setup_db());
        let pending = PendingClassifications::new();
        let proj = {
            let conn = db.writer().lock().unwrap();
            insert_test_mail(&conn, "m1", "Subject");
            insert_project(&conn, "Proj")
        };
        let llm = StubLlm::returning(assign_result(&proj.id, CONFIDENCE_UNCERTAIN));

        let res = classify_one(&db, &llm, &pending, "m1").await.unwrap();

        assert!(matches!(res.result.action, ClassifyAction::Assign { .. }));
        assert_eq!(assigned_mail_ids(&db, &proj.id), vec!["m1".to_string()]);
    }

    #[tokio::test]
    async fn test_classify_one_low_confidence_assign_normalized_to_unclassified() {
        // 設計書（phase2 §確信度による初期状態）: 確信度 < 0.4 の assign は
        // 永続化しない。加えて、DB に存在しない割り当てをフロントに
        // 「assign」として見せない（承認時に割り当て不在で不整合になる）ため、
        // 応答も Unclassified に正規化する。
        let db = DbState::new(setup_db());
        let pending = PendingClassifications::new();
        let proj = {
            let conn = db.writer().lock().unwrap();
            insert_test_mail(&conn, "m1", "Subject");
            insert_project(&conn, "Proj")
        };
        let llm = StubLlm::returning(assign_result(&proj.id, 0.3));

        let res = classify_one(&db, &llm, &pending, "m1").await.unwrap();

        assert!(
            matches!(res.result.action, ClassifyAction::Unclassified),
            "低確信度の assign は unclassified としてフロントへ返す"
        );
        assert!(
            res.result.reason.contains(&proj.id),
            "却下した候補は理由に残す（デバッグ・透明性のため）"
        );
        assert!(
            assigned_mail_ids(&db, &proj.id).is_empty(),
            "低確信度の assign は永続化しない"
        );
    }

    #[tokio::test]
    async fn test_classify_one_create_is_returned_without_being_kept() {
        let db = DbState::new(setup_db());
        let pending = PendingClassifications::new();
        {
            let conn = db.writer().lock().unwrap();
            insert_test_mail(&conn, "m1", "Subject");
        }
        let llm = StubLlm::returning(create_result());

        let res = classify_one(&db, &llm, &pending, "m1").await.unwrap();

        assert!(matches!(res.result.action, ClassifyAction::Create { .. }));
        assert!(pending.mail_ids("acc1").unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_classify_one_unclassified_persists_nothing() {
        let db = DbState::new(setup_db());
        let pending = PendingClassifications::new();
        let proj = {
            let conn = db.writer().lock().unwrap();
            insert_test_mail(&conn, "m1", "Subject");
            insert_project(&conn, "Proj")
        };
        let llm = StubLlm::returning(unclassified_result());

        let res = classify_one(&db, &llm, &pending, "m1").await.unwrap();

        assert!(matches!(res.result.action, ClassifyAction::Unclassified));
        assert!(assigned_mail_ids(&db, &proj.id).is_empty());
    }

    // --- classify_one: クラウド送信境界（allow_cloud_context の適用） ---

    /// 受け取った user_prompt を記録するスタブ（送信境界のテスト用）。
    struct CapturingLlm {
        result: ClassifyResult,
        cloud: bool,
        prompts: Mutex<Vec<String>>,
    }

    impl CapturingLlm {
        fn returning(result: ClassifyResult, cloud: bool) -> Self {
            Self {
                result,
                cloud,
                prompts: Mutex::new(Vec::new()),
            }
        }

        fn captured_prompt(&self) -> String {
            self.prompts.lock().unwrap().join("\n")
        }
    }

    #[async_trait]
    impl TextGenerator for CapturingLlm {
        fn is_cloud(&self) -> bool {
            self.cloud
        }

        async fn generate_text(
            &self,
            _system_prompt: &str,
            user_prompt: &str,
        ) -> Result<String, AppError> {
            self.prompts.lock().unwrap().push(user_prompt.to_string());
            serde_json::to_string(&self.result).map_err(|e| AppError::Classifier(e.to_string()))
        }
    }

    #[async_trait]
    impl LlmClassifier for CapturingLlm {
        fn model_id(&self) -> String {
            "stub:test".into()
        }

        async fn health_check(&self) -> Result<(), AppError> {
            Ok(())
        }
    }

    const SECRET_CONTEXT: &str = "社外秘-案件ディレクトリ由来コンテキスト";

    /// メール1通・案件1件（cached_context 付き）と llm_provider 設定を仕込む。
    fn setup_context_boundary(db: &DbState, provider: &str, allow_cloud: bool) -> Project {
        let conn = db.writer().lock().unwrap();
        insert_test_mail(&conn, "m1", "Subject");
        let proj = insert_project(&conn, "Proj");
        crate::db::project_contexts::upsert_generated(&conn, &proj.id, SECRET_CONTEXT, "i")
            .unwrap();
        crate::db::project_contexts::set_allow_cloud_context(&conn, &proj.id, allow_cloud).unwrap();
        crate::db::settings::set(&conn, "llm_provider", provider).unwrap();
        proj
    }

    #[tokio::test]
    async fn test_classify_one_cloud_classifier_excludes_unallowed_context_from_prompt() {
        // クラウドの分類器には allow_cloud_context=false の案件の cached_context を
        // 含めない（スペック§5不変条件2）
        let db = DbState::new(setup_db());
        let pending = PendingClassifications::new();
        setup_context_boundary(&db, "claude", false);
        let llm = CapturingLlm::returning(unclassified_result(), true);

        classify_one(&db, &llm, &pending, "m1").await.unwrap();

        assert!(!llm.captured_prompt().contains(SECRET_CONTEXT));
    }

    #[tokio::test]
    async fn test_classify_one_boundary_follows_classifier_not_saved_setting() {
        // バッチ中に設定が cloud→ollama へ切り替わっても、実際に送る先の
        // 分類器がクラウドなら未許可コンテキストを含めない
        let db = DbState::new(setup_db());
        let pending = PendingClassifications::new();
        setup_context_boundary(&db, "ollama", false);
        let llm = CapturingLlm::returning(unclassified_result(), true);

        classify_one(&db, &llm, &pending, "m1").await.unwrap();

        assert!(!llm.captured_prompt().contains(SECRET_CONTEXT));
    }

    #[tokio::test]
    async fn test_classify_one_cloud_classifier_includes_allowed_context() {
        // allow_cloud_context=true の案件はクラウドでもコンテキストを注入する
        let db = DbState::new(setup_db());
        let pending = PendingClassifications::new();
        setup_context_boundary(&db, "claude", true);
        let llm = CapturingLlm::returning(unclassified_result(), true);

        classify_one(&db, &llm, &pending, "m1").await.unwrap();

        assert!(llm.captured_prompt().contains(SECRET_CONTEXT));
    }

    #[tokio::test]
    async fn test_classify_one_local_classifier_includes_all_context() {
        // ローカルの分類器は許可設定に関わらず全コンテキストを注入する
        let db = DbState::new(setup_db());
        let pending = PendingClassifications::new();
        setup_context_boundary(&db, "ollama", false);
        let llm = CapturingLlm::returning(unclassified_result(), false);

        classify_one(&db, &llm, &pending, "m1").await.unwrap();

        assert!(llm.captured_prompt().contains(SECRET_CONTEXT));
    }

    #[tokio::test]
    async fn test_classify_one_unknown_mail_returns_not_found() {
        let db = DbState::new(setup_db());
        let pending = PendingClassifications::new();
        let llm = StubLlm::returning(unclassified_result());

        let res = classify_one(&db, &llm, &pending, "ghost").await;

        assert!(matches!(res, Err(AppError::MailNotFound(_))));
    }

    // --- apply_result: project_id の帰属検証（LLM出力は信頼しない） ---

    #[test]
    fn test_apply_result_nonexistent_project_normalized_to_unclassified() {
        // LLM が幻覚で返した存在しない project_id は割り当てず Unclassified に正規化
        let conn = setup_db();
        let pending = PendingClassifications::new();
        insert_test_mail(&conn, "m1", "Subject");

        let res = apply_result(
            &conn,
            &pending,
            "m1",
            assign_result("ghost-project", 0.95),
            None,
        )
        .unwrap();

        assert!(matches!(res.action, ClassifyAction::Unclassified));
        assert!(
            res.reason.contains("ghost-project"),
            "却下した候補を理由に残す"
        );
    }

    #[test]
    fn test_apply_result_project_archived_meanwhile_normalized_to_unclassified() {
        // LLM を待つ間にアーカイブされた案件。エラーで一括分類を止めず、未分類に残す
        let conn = setup_db();
        let pending = PendingClassifications::new();
        insert_test_mail(&conn, "m1", "Subject");
        let proj = insert_project(&conn, "Proj");
        projects::archive_project(&conn, &proj.id).unwrap();

        let res = apply_result(&conn, &pending, "m1", assign_result(&proj.id, 0.95), None).unwrap();

        assert!(matches!(res.action, ClassifyAction::Unclassified));
        assert!(res.reason.contains("アーカイブ済み"), "{}", res.reason);
        assert_eq!(log_rows(&conn), vec![("assign".into(), 0.95, 0)]);
    }

    #[test]
    fn test_validate_parent_project_falls_back_to_root_when_archived() {
        let conn = setup_db();
        let proj = insert_project(&conn, "Proj");
        projects::archive_project(&conn, &proj.id).unwrap();

        assert_eq!(validate_parent_project(&conn, "acc1", Some(&proj.id)), None);
    }

    #[test]
    fn test_apply_result_cross_account_project_normalized_to_unclassified() {
        // 同一DB内の他アカウントの案件へは割り当てない（DBトリガーの不透明な
        // エラーではなく、アプリ層で Unclassified に正規化する）
        let conn = setup_db();
        let pending = PendingClassifications::new();
        insert_test_mail(&conn, "m1", "Subject");
        conn.execute(
            "INSERT INTO accounts (id, name, email, imap_host, smtp_host, auth_type, provider)
             VALUES ('acc2', 'Other', 'other@example.com', 'imap.example.com', 'smtp.example.com', 'plain', 'other')",
            [],
        )
        .unwrap();
        let req = CreateProjectRequest {
            account_id: "acc2".into(),
            name: "他人の案件".into(),
            description: None,
            color: None,
            parent_id: None,
        };
        let other = projects::insert_project(&conn, &req).unwrap();

        let res =
            apply_result(&conn, &pending, "m1", assign_result(&other.id, 0.95), None).unwrap();

        assert!(matches!(res.action, ClassifyAction::Unclassified));
        assert!(
            assignments::get_mails_by_project(&conn, &other.id)
                .unwrap()
                .is_empty(),
            "他アカウントの案件には割り当てない"
        );
        let logged: (Option<String>, Option<String>, i64) = conn
            .query_row(
                "SELECT project_id, project_path, persisted FROM classification_log",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            logged,
            (None, None, 0),
            "他アカウントの案件をログに残さない"
        );
    }

    // --- apply_result: 新規案件提案のサニタイズ ---

    #[test]
    fn test_apply_result_create_strips_control_chars_and_truncates() {
        let conn = setup_db();
        let pending = PendingClassifications::new();
        insert_test_mail(&conn, "m1", "Subject");
        let long_name = format!("注入\u{7}\u{1b}[2J{}", "あ".repeat(300));
        let result = ClassifyResult {
            action: ClassifyAction::Create {
                project_name: long_name,
                description: format!("desc\u{0}{}", "い".repeat(1000)),
                parent_project_id: None,
            },
            confidence: 0.8,
            reason: "r".into(),
        };

        let res = apply_result(&conn, &pending, "m1", result, None).unwrap();

        match res.action {
            ClassifyAction::Create {
                project_name,
                description,
                ..
            } => {
                assert!(
                    !project_name.chars().any(|c| c.is_control()),
                    "制御文字を除去"
                );
                assert!(project_name.chars().count() <= 100, "案件名は100文字まで");
                assert!(project_name.starts_with("注入"));
                assert!(!description.chars().any(|c| c.is_control()));
                assert!(description.chars().count() <= 300, "説明は300文字まで");
            }
            other => panic!("expected Create, got {other:?}"),
        }
    }

    #[test]
    fn test_apply_result_create_empty_name_normalized_to_unclassified() {
        // 制御文字だけの案件名は提案として成立しない
        let conn = setup_db();
        let pending = PendingClassifications::new();
        insert_test_mail(&conn, "m1", "Subject");
        let result = ClassifyResult {
            action: ClassifyAction::Create {
                project_name: "\u{7}\u{1b} ".into(),
                description: "d".into(),
                parent_project_id: None,
            },
            confidence: 0.8,
            reason: "r".into(),
        };

        let res = apply_result(&conn, &pending, "m1", result, None).unwrap();

        assert!(matches!(res.action, ClassifyAction::Unclassified));
    }

    // --- validate_parent_project / apply_result: create の parent_project_id 検証 ---

    #[test]
    fn test_validate_parent_project_falls_back_to_root_on_hallucination() {
        // 存在しない/別アカウントの parent_project_id は None に落とす
        let conn = setup_db();
        crate::db::projects::insert_project_with_id(
            &conn,
            "root",
            "acc1",
            "ツアー",
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            validate_parent_project(&conn, "acc1", Some("root")),
            Some("root".to_string()),
            "実在する同一アカウントの親は通す"
        );
        assert_eq!(
            validate_parent_project(&conn, "acc1", Some("ghost")),
            None,
            "存在しない親はルート作成に落とす"
        );
        assert_eq!(validate_parent_project(&conn, "acc1", None), None);
    }

    #[test]
    fn test_apply_result_create_keeps_valid_parent_project_id() {
        let conn = setup_db();
        let pending = PendingClassifications::new();
        insert_test_mail(&conn, "m1", "Subject");
        let parent = insert_project(&conn, "ツアー");
        let result = ClassifyResult {
            action: ClassifyAction::Create {
                project_name: "音響".into(),
                description: "d".into(),
                parent_project_id: Some(parent.id.clone()),
            },
            confidence: 0.8,
            reason: "r".into(),
        };

        let res = apply_result(&conn, &pending, "m1", result, None).unwrap();

        match res.action {
            ClassifyAction::Create {
                parent_project_id, ..
            } => assert_eq!(parent_project_id, Some(parent.id)),
            other => panic!("expected Create, got {other:?}"),
        }
    }

    #[test]
    fn test_apply_result_create_drops_hallucinated_parent_project_id() {
        // 存在しない parent_project_id はエラーにせず None（ルート作成）に落とす
        let conn = setup_db();
        let pending = PendingClassifications::new();
        insert_test_mail(&conn, "m1", "Subject");
        let result = ClassifyResult {
            action: ClassifyAction::Create {
                project_name: "音響".into(),
                description: "d".into(),
                parent_project_id: Some("ghost-project".into()),
            },
            confidence: 0.8,
            reason: "r".into(),
        };

        let res = apply_result(&conn, &pending, "m1", result, None).unwrap();

        match res.action {
            ClassifyAction::Create {
                parent_project_id, ..
            } => assert_eq!(
                parent_project_id, None,
                "存在しない親はルート作成として続行する（エラーにしない）"
            ),
            other => panic!("expected Create, got {other:?}"),
        }
    }

    // --- apply_result: 確信度ゲートの単体挙動 ---

    #[test]
    fn test_apply_result_assign_removes_mail_from_candidate() {
        let conn = setup_db();
        let pending = PendingClassifications::new();
        insert_test_mail(&conn, "m1", "Subject");
        let proj = insert_project(&conn, "Proj");
        let candidate = crate::test_helpers::project_candidate("c1", &["m1", "m2"]);
        pending.replace("acc1", vec![candidate]).unwrap();

        apply_result(
            &conn,
            &pending,
            "m1",
            assign_result(&proj.id, CONFIDENCE_UNCERTAIN),
            None,
        )
        .unwrap();

        assert_eq!(
            pending.mail_ids("acc1").unwrap(),
            HashSet::from(["m2".to_string()])
        );
        let assigned = assignments::get_mails_by_project(&conn, &proj.id).unwrap();
        assert_eq!(assigned.len(), 1);
    }

    /// 呼び出しごとに用意した応答（一時的な失敗を含む）を順に返すスタブ。
    struct FlakyLlm {
        responses: Mutex<Vec<Result<ClassifyResult, AppError>>>,
    }

    impl FlakyLlm {
        fn new(responses: Vec<Result<ClassifyResult, AppError>>) -> Self {
            Self {
                responses: Mutex::new(responses),
            }
        }
    }

    #[async_trait]
    impl TextGenerator for FlakyLlm {
        async fn generate_text(&self, _s: &str, _u: &str) -> Result<String, AppError> {
            let next = self.responses.lock().unwrap().remove(0)?;
            serde_json::to_string(&next).map_err(|e| AppError::Classifier(e.to_string()))
        }
    }

    #[async_trait]
    impl LlmClassifier for FlakyLlm {
        fn model_id(&self) -> String {
            "stub:test".into()
        }

        async fn health_check(&self) -> Result<(), AppError> {
            Ok(())
        }
    }

    fn transient() -> Result<ClassifyResult, AppError> {
        Err(AppError::LlmTransient("429".into()))
    }

    #[tokio::test]
    async fn test_classify_one_retries_transient_failure() {
        let db = DbState::new(setup_db());
        let pending = PendingClassifications::new();
        let proj = {
            let conn = db.writer().lock().unwrap();
            insert_test_mail(&conn, "m1", "Subject");
            insert_project(&conn, "Proj")
        };
        let llm = FlakyLlm::new(vec![transient(), Ok(assign_result(&proj.id, 0.9))]);

        classify_one(&db, &llm, &pending, "m1").await.unwrap();

        assert_eq!(assigned_mail_ids(&db, &proj.id), vec!["m1".to_string()]);
    }

    #[test]
    fn test_apply_result_does_not_overwrite_assignment_made_meanwhile() {
        // LLM 待ちの間にユーザーが手で振り分けたメールは AI の結果で上書きしない
        let conn = setup_db();
        let pending = PendingClassifications::new();
        insert_test_mail(&conn, "m1", "Subject");
        let ai_target = insert_project(&conn, "AI");
        let user_target = insert_project(&conn, "User");
        assignments::assign_mail(&conn, "m1", &user_target.id, "user", Some(1.0)).unwrap();

        let res = apply_result(
            &conn,
            &pending,
            "m1",
            assign_result(&ai_target.id, 0.9),
            None,
        )
        .unwrap();

        assert!(matches!(res.action, ClassifyAction::Unclassified));
        let (project_id, assigned_by, _) = assignments::get_assignment_info(&conn, "m1")
            .unwrap()
            .unwrap();
        assert_eq!(project_id, user_target.id);
        assert_eq!(assigned_by, "user");
    }

    #[test]
    fn test_apply_result_create_for_assigned_mail_is_not_proposed() {
        let conn = setup_db();
        let pending = PendingClassifications::new();
        insert_test_mail(&conn, "m1", "Subject");
        let user_target = insert_project(&conn, "User");
        assignments::assign_mail(&conn, "m1", &user_target.id, "user", Some(1.0)).unwrap();

        let res = apply_result(&conn, &pending, "m1", create_result(), None).unwrap();

        assert!(matches!(res.action, ClassifyAction::Unclassified));
    }

    // --- suggest_project_name: 提案生成 ---

    /// 固定テキストを返す `LlmClassifier` スタブ（提案テスト用）。
    struct TextStubLlm(String);

    #[async_trait]
    impl TextGenerator for TextStubLlm {
        async fn generate_text(
            &self,
            _system_prompt: &str,
            _user_prompt: &str,
        ) -> Result<String, AppError> {
            Ok(self.0.clone())
        }
    }

    #[async_trait]
    impl LlmClassifier for TextStubLlm {
        fn model_id(&self) -> String {
            "stub:test".into()
        }

        async fn health_check(&self) -> Result<(), AppError> {
            Ok(())
        }
    }

    fn one_mail() -> Vec<MailSummary> {
        vec![MailSummary {
            subject: "s".into(),
            from_addr: "f".into(),
            date: "d".into(),
            body_preview: "b".into(),
        }]
    }

    #[tokio::test]
    async fn test_suggest_project_name_parses_and_sanitizes() {
        let llm = TextStubLlm(r#"{"name": "在庫管理", "description": "説明"}"#.into());
        let s = super::suggest_project_name(&llm, &one_mail())
            .await
            .unwrap();
        assert_eq!(s.name, "在庫管理");
        assert_eq!(s.description, "説明");
    }

    #[tokio::test]
    async fn test_suggest_project_name_unparseable_returns_empty() {
        let llm = TextStubLlm("no json".into());
        let s = super::suggest_project_name(&llm, &one_mail())
            .await
            .unwrap();
        assert_eq!(s.name, "");
        assert_eq!(s.description, "");
    }
}
