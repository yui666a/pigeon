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
    "failed",
    "status",
    "done",
    "total",
    "skipped",
    "proposal",
];

/// AI 分類の結果だけが持つキー。これを持つオブジェクトは `CLASSIFICATION_KEYS` に絞る。
const CLASSIFICATION_MARKER: &str = "action";

/// AI 分類の結果のうち返してよいキー。新規案件の名前と説明は、人がまだ見ていない
/// LLM の出力で、外部へ出す許可の無い案件コンテキストを引用しうるため返さない。
/// 承認済みの案件と同じキー名（project_name / description）なので、別に扱う。
const CLASSIFICATION_KEYS: &[&str] = &["mail_id", CLASSIFICATION_MARKER];

/// キーが案件 ID のマップ（値は件数）。中のキーは許可リストと照合しない。
const ID_KEYED_MAP: &str = "by_project";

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
    let mut out = Map::new();
    for (key, value) in map {
        if key == BODY_KEY {
            let (head, truncated) = body_head(value);
            out.insert(key, head);
            if truncated {
                out.insert(BODY_TRUNCATED_KEY.to_string(), Value::Bool(true));
            }
        } else if key == ID_KEYED_MAP {
            out.insert(key, value);
        } else if ALLOWED_KEYS.contains(&key.as_str()) {
            out.insert(key, restrict_allowed(value));
        }
    }
    out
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

/// エラー文のうち、メールの内容が混ざりうるものを差し替える。
pub fn error_message(error: &AppError) -> String {
    match error {
        // LLM の生の応答を含む。応答は本文や、外部へ出す許可の無い案件コンテキストを引用しうる
        AppError::InvalidLlmResponse(_) => "Invalid LLM response".to_string(),
        // reason は直前の失敗のエラー文で、上と同じ生の応答のことがある
        AppError::ClassificationAborted {
            processed,
            skipped,
            reason: _,
        } => format!(
            "Classification aborted after repeated LLM failures \
             (processed: {processed}, skipped: {skipped})"
        ),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::models::classifier::{
        ClassifyAction, ClassifyBatchOutcome, ClassifyResponse, ClassifyResult,
    };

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
    fn test_outputs_without_mail_content_are_unchanged() {
        for out in [
            json!(null),
            json!(3),
            json!({ "by_project": { "p1": 2 }, "unclassified": 1 }),
            json!({ "succeeded": ["m1"], "failed": [["m2", "Mail not found: m2"]] }),
            json!({ "status": "completed", "done": 1, "total": 2, "skipped": 0 }),
        ] {
            assert_eq!(restrict(out.clone()), out);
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
        let allowed = json!({ "mail_id": "m1", "action": "create" });

        let paused = ClassifyBatchOutcome::Paused {
            proposal: response.clone(),
            done: 1,
            total: 2,
        };
        assert_eq!(
            restrict(serde_json::to_value(paused).expect("serialize")),
            json!({ "status": "paused", "proposal": allowed, "done": 1, "total": 2 })
        );
        // use case が分類結果をそのまま返すようになっても同じ
        assert_eq!(
            restrict(serde_json::to_value(response).expect("serialize")),
            allowed
        );
    }

    #[test]
    fn test_approved_project_name_is_returned() {
        let hit = json!({ "project_id": "p1", "project_name": "承認済みの案件" });
        assert_eq!(restrict(hit.clone()), hit);
    }

    #[test]
    fn test_raw_llm_response_is_not_returned_in_errors() {
        let invalid = AppError::InvalidLlmResponse("secret".into());
        let aborted = AppError::ClassificationAborted {
            processed: 1,
            skipped: 3,
            reason: invalid.to_string(),
        };
        for error in [invalid, aborted] {
            let message = error_message(&error);
            assert!(!message.contains("secret"), "{message}");
        }
        let message = error_message(&AppError::MailNotFound("m1".into()));
        assert!(message.contains("m1"), "{message}");
    }
}
