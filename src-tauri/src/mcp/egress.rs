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
    "mail_id",
    "action",
    "parent_project_id",
];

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
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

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
    fn test_classification_reason_is_not_returned() {
        // ローカル LLM の理由は、外部へ出す許可の無い案件コンテキストを引用しうる
        let out = restrict(json!({
            "status": "paused",
            "proposal": { "mail_id": "m1", "action": "create", "project_name": "新案件",
                          "confidence": 0.8, "reason": "資料によると…" },
        }));
        assert_eq!(out["proposal"]["project_name"], "新案件");
        assert!(out["proposal"].get("reason").is_none());
    }

    #[test]
    fn test_raw_llm_response_is_not_returned_in_errors() {
        let message = error_message(&AppError::InvalidLlmResponse("secret".into()));
        assert!(!message.contains("secret"), "{message}");
        let message = error_message(&AppError::MailNotFound("m1".into()));
        assert!(message.contains("m1"), "{message}");
    }
}
