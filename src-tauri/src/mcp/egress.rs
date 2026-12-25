//! MCP クライアントへ返す値を ADR 0002 の境界に収める。クライアントは外部 LLM に
//! つながる前提で扱う。UI と CLI の出力は通らない。

use serde_json::{Map, Value};

use crate::error::AppError;
use crate::models::classifier::BODY_PREVIEW_CHARS;

/// 冒頭だけを返す本文のキー。切ったときは `body_text_truncated: true` を添える。
const BODY_KEY: &str = "body_text";
const BODY_TRUNCATED_KEY: &str = "body_text_truncated";

/// 返してよいキー。載せていないキーは値ごと落とす。
///
/// 落とすキーを並べる方式にしないのは、Mail にフィールドが増えたり新しい use case が
/// 別の型を返したりしたときに、書き足し忘れがそのまま外部への送信になるため。
/// 照合するのはキー名だけで、型は見ない。載せたキーと同じ名前で別の意味の値を返す
/// use case は防げないので、出力の扱いは use case ごとにテストで固定する。
const ALLOWED_KEYS: &[&str] = &[
    // メール
    "id",
    "account_id",
    "folder",
    "subject",
    "from_addr",
    "date",
    "has_attachments",
    "raw_size",
    "uid",
    "uid_confirmed",
    "flags",
    "is_read",
    "is_flagged",
    "fetched_at",
    "body_omitted",
    "assigned_by",
    "confidence",
    "assigned_project_id",
    // スレッドと検索結果
    "threads",
    "has_more",
    "thread_id",
    "last_date",
    "mail_count",
    "from_addrs",
    "mails",
    "mail",
    "projects",
    "project_id",
    "project_name",
    "display_path",
    "main_project_id",
    "related_project_ids",
    // 案件とアカウント
    "name",
    "description",
    "color",
    "is_archived",
    "parent_id",
    "created_at",
    "updated_at",
    "email",
    "imap_host",
    "imap_port",
    "smtp_host",
    "smtp_port",
    "auth_type",
    "provider",
    "needs_reauth",
    // 件数と処理結果
    "by_project",
    "unclassified",
    "succeeded",
    "status",
    "assigned",
    "skipped_threads",
    "remaining_threads",
    "candidates",
    "fetched",
    "exhausted",
];

/// AI 分類の結果だけが持つキー。これを持つオブジェクトは `CLASSIFICATION_KEYS` に絞る。
const CLASSIFICATION_MARKER: &str = "action";

/// AI 分類の結果のうち返してよいキー。新規案件の名前と説明は、人がまだ見ていない
/// LLM の出力で、外部へ出す許可の無い案件コンテキストを引用しうるため返さない。
/// 承認済みの案件と同じキー名（project_name / description）なので、別に扱う。
const CLASSIFICATION_KEYS: &[&str] = &["mail_id", CLASSIFICATION_MARKER];

/// 一括分類の新規案件の候補だけが持つキー。同じ理由で、対象のメール ID だけを返す。
const CANDIDATE_MARKER: &str = "candidate_id";

/// キーが案件 ID のマップ。中のキーは許可リストと照合せず、値が数値のものだけを返す。
const COUNTS_BY_ID_KEY: &str = "by_project";

/// 一括操作で失敗したものの `[ID, エラー文]` の一覧。エラー文は variant が失われた
/// 文字列で、`error_message` のように選り分けられないため、すべて固定文にする。
const FAILURES_KEY: &str = "failed";
const FAILURE_REASON: &str = "Operation failed";

/// use case の戻り値から、返してよいものだけを残す。
/// キーの付かない文字列は何の値か判定できないので返さない。
pub fn restrict(value: Value) -> Value {
    match value {
        Value::String(_) => Value::Null,
        Value::Array(items) => Value::Array(items.into_iter().map(restrict).collect()),
        other => restrict_allowed(other),
    }
}

/// 許可したキーの値を返す。中のオブジェクトのキーは改めて照合する。
fn restrict_allowed(value: Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.into_iter().map(restrict_allowed).collect()),
        Value::Object(map) => Value::Object(restrict_object(map)),
        other => other,
    }
}

fn restrict_object(map: Map<String, Value>) -> Map<String, Value> {
    if map.contains_key(CLASSIFICATION_MARKER) {
        return map
            .into_iter()
            .filter(|(key, _)| CLASSIFICATION_KEYS.contains(&key.as_str()))
            .collect();
    }
    if map.contains_key(CANDIDATE_MARKER) {
        return Map::from_iter([("mail_ids".to_string(), candidate_mail_ids(&map))]);
    }
    let mut out = Map::new();
    for (key, value) in map {
        if key == BODY_KEY {
            let (head, truncated) = body_head(value);
            out.insert(key, head);
            if truncated {
                out.insert(BODY_TRUNCATED_KEY.to_string(), Value::Bool(true));
            }
        } else if key == COUNTS_BY_ID_KEY {
            out.insert(key, counts_only(value));
        } else if key == FAILURES_KEY {
            out.insert(key, failed_ids(value));
        } else if ALLOWED_KEYS.contains(&key.as_str()) {
            out.insert(key, restrict_allowed(value));
        }
    }
    out
}

fn candidate_mail_ids(candidate: &Map<String, Value>) -> Value {
    candidate
        .get("mails")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|mail| mail.get("mail_id")?.as_str())
        .collect()
}

fn counts_only(value: Value) -> Value {
    let Value::Object(map) = value else {
        return Value::Null;
    };
    Value::Object(map.into_iter().filter(|(_, v)| v.is_number()).collect())
}

fn failed_ids(value: Value) -> Value {
    let Value::Array(items) = value else {
        return Value::Null;
    };
    items
        .iter()
        .filter_map(|item| item.get(0)?.as_str())
        .map(|id| serde_json::json!([id, FAILURE_REASON]))
        .collect()
}

fn body_head(value: Value) -> (Value, bool) {
    let Value::String(body) = value else {
        return (Value::Null, false);
    };
    match body.char_indices().nth(BODY_PREVIEW_CHARS) {
        Some((end, _)) => (Value::String(body[..end].to_string()), true),
        None => (Value::String(body), false),
    }
}

/// クライアントへ返すエラー文。
///
/// 外部から来た文字列を含みうるものは、種別だけの固定文にする。例えば IMAP の応答を
/// 解析できないとき、async-imap は受信したメールの本文や宛先をエラー文に埋め込む。
/// `_ =>` で受けないのは、variant を足したときに扱いを決めさせるため。
pub fn error_message(error: &AppError) -> String {
    let kind = match error {
        // Pigeon が書いた文と、ID・クライアント自身の入力だけからなる
        AppError::AccountNotFound(_)
        | AppError::MailNotFound(_)
        | AppError::DraftNotFound(_)
        | AppError::AttachmentNotFound(_)
        | AppError::ProjectNotFound(_)
        | AppError::NoteHistoryNotFound(_)
        | AppError::SavedSearchNotFound(_)
        | AppError::ReauthRequired(_)
        | AppError::InvalidOAuthState
        | AppError::OAuthTimeout
        | AppError::Validation(_) => return error.to_string(),
        AppError::ClassificationAborted {
            processed,
            skipped,
            reason: _,
        } => {
            return format!(
                "Classification aborted after repeated LLM failures \
                 (threads processed: {processed}, skipped: {skipped})"
            )
        }
        AppError::Database(_) => "Database error",
        AppError::Imap(_) => "IMAP error",
        AppError::MimeParse(_) => "MIME parse error",
        AppError::AttachmentCacheMissing(_) => "Attachment cache missing",
        AppError::FileIo(_) => "File IO error",
        AppError::OAuth(_) => "OAuth error",
        AppError::TokenRefreshFailed(_) => "Token refresh failed",
        AppError::DirectoryNotFound(_) => "Directory not found",
        AppError::DirectoryScan(_) => "Directory scan error",
        AppError::DuplicateAccount(_) => "Duplicate account",
        AppError::Stronghold(_) => "Stronghold error",
        AppError::HttpRequest(_) => "HTTP request error",
        AppError::Classifier(_) => "Classifier error",
        AppError::OllamaConnection(_) => "Ollama connection failed",
        AppError::InvalidLlmResponse(_) => "Invalid LLM response",
        AppError::LlmTransient(_) => "LLM temporarily unavailable",
        AppError::LlmTimeout(_) => "LLM timed out",
        AppError::MissingApiKey(_) => "API key not configured",
        AppError::UnsupportedProvider(_) => "Unsupported LLM provider",
        AppError::Smtp(_) => "SMTP error",
        AppError::SmtpOutcomeUnknown(_) => "Send outcome unknown",
        AppError::BackgroundTask(_) => "Background task failed",
        AppError::LockError(_) => "Internal lock error",
    };
    kind.to_string()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::models::classifier::{
        ClassifyAction, ClassifyBatchOutcome, ClassifyResponse, ClassifyResult,
    };
    use crate::models::mail::{SearchResult, Thread, ThreadPage, ThreadProjectRef, UnreadCounts};
    use crate::models::project::Project;
    use crate::test_helpers::{make_mail, setup_db};
    use crate::usecase::cases::register_all;
    use crate::usecase::{BulkResult, Registry, UseCase};

    #[test]
    fn test_body_is_cut_at_the_boundary_in_chars() {
        let exact = "あ".repeat(BODY_PREVIEW_CHARS);
        assert_eq!(
            restrict(json!({ "body_text": exact })),
            json!({ "body_text": exact }),
            "ちょうど上限なら切らず、印も付けない"
        );
        assert_eq!(
            restrict(json!({ "body_text": format!("{exact}い") })),
            json!({ "body_text": exact, "body_text_truncated": true })
        );
    }

    #[test]
    fn test_unknown_keys_are_dropped_at_any_depth() {
        let out = restrict(json!([{
            "mail": { "id": "m1", "body_html": "x", "to_addr": "x", "new_field": { "id": "x" } },
            "snippet": "x"
        }]));
        assert_eq!(out, json!([{ "mail": { "id": "m1" } }]));
    }

    #[test]
    fn test_string_without_key_is_not_returned() {
        assert_eq!(restrict(json!("raw source")), json!(null));
        assert_eq!(restrict(json!(["a@example.com"])), json!([null]));
    }

    #[test]
    fn test_body_of_unexpected_type_is_not_returned() {
        assert_eq!(
            restrict(json!({ "body_text": { "full": "secret" } })),
            json!({ "body_text": null })
        );
    }

    #[test]
    fn test_counts_by_project_pass_only_numbers() {
        assert_eq!(
            restrict(json!({ "by_project": { "p1": 2, "p2": "secret", "p3": { "id": "x" } } })),
            json!({ "by_project": { "p1": 2 } })
        );
    }

    /// use case の出力の実例と、MCP で返す形の組。出力の型は use case に結びついて
    /// いるので、型が変わるとコンパイルが通らない。
    fn case<U: UseCase>(
        use_case: U,
        output: U::Output,
        expected: impl Into<Option<Value>>,
    ) -> (&'static str, Value, Value) {
        let output = serde_json::to_value(output).expect("serialize");
        let expected = expected.into().unwrap_or_else(|| output.clone());
        (use_case.name(), output, expected)
    }

    /// MCP に公開するすべての use case の扱いを決める。公開する use case を足したら
    /// ここにも足す（UI 専用の use case は MCP から呼べないので載せない）。
    #[test]
    fn test_every_public_use_case_has_a_decided_output() {
        let related = crate::models::mail::MailProjects {
            main_project_id: Some("p1".into()),
            related_project_ids: vec!["p2".into()],
        };
        use crate::usecase::cases::{
            account::*, assign::*, classify::*, flag::*, mailbox::*, project::*, search::*,
            send::*, sync::*,
        };

        // 返さない値には SECRET を入れておく
        let mut mail = make_mail("m1", "<SECRET@x>", "件名", "2026-04-13T10:00:00");
        mail.in_reply_to = Some("SECRET".into());
        mail.references = Some("SECRET".into());
        mail.to_addr = "SECRET".into();
        mail.cc_addr = Some("SECRET".into());
        mail.body_html = Some("SECRET".into());
        mail.body_text = Some(format!("{}SECRET", "あ".repeat(BODY_PREVIEW_CHARS)));
        let mail_out = json!({
            "id": "m1", "account_id": "acc1", "folder": "INBOX", "subject": "件名",
            "from_addr": "sender@example.com", "date": "2026-04-13T10:00:00",
            "body_text": "あ".repeat(BODY_PREVIEW_CHARS), "body_text_truncated": true,
            "has_attachments": false, "raw_size": null, "uid": mail.uid, "uid_confirmed": true,
            "flags": null, "is_read": false, "is_flagged": false,
            "fetched_at": "2026-04-13T00:00:00", "body_omitted": false,
            "assigned_by": null, "confidence": null, "assigned_project_id": null,
        });
        let page = ThreadPage {
            threads: vec![Thread {
                thread_id: "t1".into(),
                subject: "件名".into(),
                last_date: "2026-04-13T10:00:00".into(),
                mail_count: 1,
                from_addrs: vec!["sender@example.com".into()],
                mails: vec![mail.clone()],
                projects: vec![ThreadProjectRef {
                    project_id: "p1".into(),
                    display_path: "ツアー > 音響".into(),
                }],
            }],
            has_more: true,
        };
        let page_out = json!({
            "threads": [{
                "thread_id": "t1", "subject": "件名", "last_date": "2026-04-13T10:00:00",
                "mail_count": 1, "from_addrs": ["sender@example.com"], "mails": [mail_out],
                "projects": [{ "project_id": "p1", "display_path": "ツアー > 音響" }],
            }],
            "has_more": true,
        });
        let hits = vec![SearchResult {
            mail,
            project_id: Some("p1".into()),
            project_name: Some("案件".into()),
            snippet: "SECRET".into(),
        }];
        let hits_out = json!([{ "mail": mail_out, "project_id": "p1", "project_name": "案件" }]);
        let bulk = BulkResult {
            succeeded: vec!["m1".into()],
            failed: vec![("m2".into(), "IMAP error: SECRET".into())],
        };
        let bulk_out = json!({ "succeeded": ["m1"], "failed": [["m2", FAILURE_REASON]] });
        let project = Project {
            id: "p1".into(),
            account_id: "acc1".into(),
            name: "案件".into(),
            description: Some("説明".into()),
            color: Some("#fff".into()),
            is_archived: false,
            parent_id: Some("p0".into()),
            created_at: "2026-04-13".into(),
            updated_at: "2026-04-13".into(),
        };
        let conn = setup_db();
        let accounts = crate::db::accounts::list_accounts(&conn).expect("accounts");
        let counts = UnreadCounts {
            by_project: [("p1".to_string(), 2)].into(),
            unclassified: 1,
        };
        let done = ClassifyBatchOutcome::Completed {
            assigned: 3,
            unclassified: 2,
            skipped_threads: 1,
            remaining_threads: 4,
            candidates: vec![],
        };

        let classified = ClassifyResponse {
            mail_id: "m1".into(),
            result: ClassifyResult {
                action: ClassifyAction::Assign {
                    project_id: "p1".into(),
                },
                confidence: 0.9,
                reason: "SECRET".into(),
            },
        };

        let cases = [
            case(GetAccountsUseCase, accounts, None),
            case(BulkMoveMailsUseCase, bulk.clone(), bulk_out.clone()),
            // 新規案件の候補の形は別のテストで固定する
            case(ClassifyBatchUseCase, done, None),
            case(
                ClassifyMailUseCase,
                classified,
                json!({ "mail_id": "m1", "action": "assign" }),
            ),
            case(
                GetUnclassifiedThreadsUseCase,
                page.clone(),
                page_out.clone(),
            ),
            case(SetFlaggedUseCase, (), None),
            case(MarkReadUseCase, (), None),
            case(MarkUnreadUseCase, (), None),
            case(GetThreadsUseCase, page.clone(), page_out.clone()),
            case(GetThreadsByProjectUseCase, page, page_out),
            case(GetUnreadCountsUseCase, counts, None),
            case(DeleteMailUseCase, (), None),
            case(ArchiveMailUseCase, (), None),
            case(UnarchiveMailUseCase, (), None),
            case(BulkDeleteMailsUseCase, bulk.clone(), bulk_out.clone()),
            case(BulkArchiveMailsUseCase, bulk, bulk_out),
            case(
                crate::usecase::cases::related_project::AddRelatedProjectUseCase,
                related.clone(),
                None,
            ),
            case(
                crate::usecase::cases::related_project::RemoveRelatedProjectUseCase,
                related,
                None,
            ),
            case(GetProjectsUseCase, vec![project.clone()], None),
            case(CreateProjectUseCase, project.clone(), None),
            case(UpdateProjectUseCase, project, None),
            case(SetProjectParentUseCase, (), None),
            case(ArchiveProjectUseCase, (), None),
            case(DeleteProjectUseCase, (), None),
            case(MergeProjectsUseCase, 3, None),
            case(SearchMailsUseCase, hits.clone(), hits_out.clone()),
            case(SemanticSearchUseCase, hits, hits_out),
            case(SendMailUseCase, (), None),
            case(SyncAccountUseCase, 3, None),
            case(
                BackfillAccountUseCase,
                BackfillOutcome {
                    fetched: 3,
                    exhausted: true,
                },
                None,
            ),
        ];

        let mut registry = Registry::new();
        register_all(&mut registry);
        let mut decided: Vec<_> = cases.iter().map(|(name, _, _)| *name).collect();
        decided.sort_unstable();
        let public: Vec<_> = registry.describe().iter().map(|info| info.name).collect();
        assert_eq!(decided, public, "扱いを決めていない use case がある");

        for (name, output, expected) in cases {
            let actual = restrict(output);
            assert_eq!(actual, expected, "{name}");
            assert!(!actual.to_string().contains("SECRET"), "{name}");
        }
    }

    #[test]
    fn test_unapproved_proposal_tells_only_which_mail_it_is_for() {
        let response = ClassifyResponse {
            mail_id: "m1".into(),
            result: ClassifyResult {
                action: ClassifyAction::Create {
                    project_name: "新案件".into(),
                    description: "資料によると…".into(),
                    parent_project_id: Some("p1".into()),
                },
                confidence: 0.8,
                reason: "資料によると…".into(),
            },
        };
        assert_eq!(
            restrict(serde_json::to_value(response).expect("serialize")),
            json!({ "mail_id": "m1", "action": "create" })
        );
    }

    #[test]
    fn test_candidate_tells_only_mail_ids() {
        let candidate = crate::classifier::candidates::ProjectCandidate {
            parent_project_id: Some("p1".into()),
            ..crate::test_helpers::project_candidate("c1", &["m1", "m2"])
        };
        let outcome = ClassifyBatchOutcome::Completed {
            assigned: 3,
            unclassified: 0,
            skipped_threads: 0,
            remaining_threads: 0,
            candidates: vec![candidate],
        };
        assert_eq!(
            restrict(serde_json::to_value(outcome).expect("serialize")),
            json!({
                "status": "completed", "assigned": 3, "unclassified": 0,
                "skipped_threads": 0, "remaining_threads": 0,
                "candidates": [{ "mail_ids": ["m1", "m2"] }],
            })
        );
    }

    #[test]
    fn test_approved_project_name_is_returned() {
        let hit = json!({ "project_id": "p1", "project_name": "承認済みの案件" });
        assert_eq!(restrict(hit.clone()), hit);
    }

    #[test]
    fn test_errors_keep_the_kind_but_not_text_from_outside() {
        // async-imap が解析エラーに受信バッファを埋め込んだときの形
        let raw = "Parsing during parsing of \"To: SECRET@example.com\\r\\n<p>SECRET</p>\"";
        for (error, kind) in [
            (AppError::Imap(raw.into()), "IMAP error"),
            (AppError::MimeParse(raw.into()), "MIME parse error"),
            (AppError::HttpRequest(raw.into()), "HTTP request error"),
            (AppError::OAuth(raw.into()), "OAuth error"),
            (AppError::Smtp(raw.into()), "SMTP error"),
            (
                AppError::SmtpOutcomeUnknown(raw.into()),
                "Send outcome unknown",
            ),
            (
                AppError::InvalidLlmResponse(raw.into()),
                "Invalid LLM response",
            ),
            (AppError::LlmTimeout(raw.into()), "LLM timed out"),
            (
                AppError::ClassificationAborted {
                    processed: 1,
                    skipped: 3,
                    reason: raw.into(),
                },
                "processed: 1, skipped: 3",
            ),
        ] {
            let message = error_message(&error);
            assert!(message.contains(kind), "{message}");
            assert!(!message.contains("SECRET"), "{message}");
        }
    }

    #[test]
    fn test_errors_the_client_can_act_on_keep_their_details() {
        for (error, detail) in [
            (AppError::MailNotFound("m1".into()), "m1"),
            (AppError::ReauthRequired("acc1".into()), "Reauth"),
            (AppError::Validation("approval required".into()), "approval"),
        ] {
            let message = error_message(&error);
            assert!(message.contains(detail), "{message}");
        }
    }
}
