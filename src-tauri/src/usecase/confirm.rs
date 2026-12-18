//! 実行前に人の確認を取るための仕組み。確認が要るかは gate が決め、
//! dispatch がここの文面で `Confirmer` に尋ねる（ADR 0004 D5）。

use rusqlite::Connection;
use serde_json::Value;

use crate::db::{accounts, mails, projects};
use crate::error::AppError;
use crate::models::attachment::strip_invisible_chars;

/// 人に確認を求める手段。driver ごとに差し替える（CLI は制御端末）。
pub trait Confirmer: Send + Sync {
    /// 承認なら true。拒否も、答えを得られなかったことも実行しない側に倒す。
    fn confirm(&self, summary: &str) -> Result<bool, AppError>;
}

/// 手段が設定されていないときの既定。確認できないので常に拒否する。
pub struct DenyConfirmer;

impl Confirmer for DenyConfirmer {
    fn confirm(&self, _summary: &str) -> Result<bool, AppError> {
        Ok(false)
    }
}

/// 1 つの値を表示する最大文字数。超えたら全体の長さを添えて切る。
const MAX_VALUE_CHARS: usize = 200;

/// 確認の文を組み立てる。ID は人に読める対象（件名・案件名など）に解決する。
///
/// use case ごとに文面を書かせず入力のキー名から解決するのは、書き忘れた use case が
/// 対象を示さないまま確認を通るのを防ぐため。知らないキーも生の値で必ず表示する。
pub fn summarize(conn: &Connection, name: &str, input: &Value) -> Result<String, AppError> {
    let mut out = format!("操作: {name}\n");
    let Value::Object(map) = input else {
        return Ok(out + &format!("  入力: {}\n", printable(&input.to_string())));
    };
    for (key, value) in map {
        let key_label = printable(key);
        match value {
            Value::Null => {}
            Value::Array(items) => {
                out += &format!("  {key_label}: {} 件\n", items.len());
                for item in items {
                    out += &format!("    - {}\n", describe_value(conn, key, item)?);
                }
            }
            other => out += &format!("  {key_label}: {}\n", describe_value(conn, key, other)?),
        }
    }
    Ok(out)
}

fn describe_value(conn: &Connection, key: &str, value: &Value) -> Result<String, AppError> {
    let Value::String(text) = value else {
        return Ok(printable(&value.to_string()));
    };
    let described = match key {
        "account_id" => accounts::get_account(conn, text).map(|a| printable(&a.email)),
        "mail_id" | "mail_ids" | "reply_to_mail_id" => describe_mail(conn, text),
        "project_id" | "source_id" | "target_id" => describe_project(conn, text),
        _ => Ok(printable(text)),
    };
    match described {
        // 一括操作は見つからない ID が混ざっても残りを処理するため、ここでは止めない
        Err(
            AppError::AccountNotFound(_) | AppError::MailNotFound(_) | AppError::ProjectNotFound(_),
        ) => Ok(format!("（見つかりません: {}）", printable(text))),
        other => other,
    }
}

fn describe_mail(conn: &Connection, id: &str) -> Result<String, AppError> {
    let mail = mails::get_mail_by_id(conn, id)?;
    let account = accounts::get_account(conn, &mail.account_id)?;
    Ok(format!(
        "「{}」 差出人: {} / 日時: {} / フォルダ: {} / アカウント: {}",
        printable(&mail.subject),
        printable(&mail.from_addr),
        printable(&mail.date),
        printable(&mail.folder),
        printable(&account.email),
    ))
}

/// 案件の削除・アーカイブは配下の案件にも及ぶため、配下の名前も示す。
fn describe_project(conn: &Connection, id: &str) -> Result<String, AppError> {
    let project = projects::get_project(conn, id)?;
    let mut out = format!("案件「{}」", printable(&project.name));
    let descendants = projects::subtree_ids(conn, id)?
        .iter()
        .filter(|child| child.as_str() != id)
        .map(|child| {
            projects::get_project(conn, child).map(|p| format!("「{}」", printable(&p.name)))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if !descendants.is_empty() {
        out += &format!(
            "（配下の案件 {} 件: {}）",
            descendants.len(),
            descendants.join("")
        );
    }
    Ok(out)
}

/// 端末に出してよい 1 行の文字列にする。メールの件名などは送信者が決められるため、
/// エスケープシーケンスや改行で確認の文を書き換えられないようにする。
fn printable(text: &str) -> String {
    let one_line: String = text
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect();
    let clean = strip_invisible_chars(&one_line);
    let total = clean.chars().count();
    if total <= MAX_VALUE_CHARS {
        return clean;
    }
    let head: String = clean.chars().take(MAX_VALUE_CHARS).collect();
    format!("{head}…（全 {total} 文字）")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::test_helpers::{insert_test_mail, setup_db};

    fn insert_project(conn: &Connection, id: &str, name: &str, parent: Option<&str>) {
        projects::insert_project_with_id(conn, id, "acc1", name, None, None, parent)
            .expect("insert project");
    }

    #[test]
    fn test_mail_is_shown_by_subject_sender_and_account() {
        let conn = setup_db();
        insert_test_mail(&conn, "m1", "見積書の送付");

        let text = summarize(
            &conn,
            "delete_mail",
            &json!({ "account_id": "acc1", "mail_id": "m1" }),
        )
        .expect("summarize");

        assert!(text.contains("操作: delete_mail"), "{text}");
        assert!(text.contains("「見積書の送付」"), "{text}");
        assert!(text.contains("sender@example.com"), "{text}");
        assert!(text.contains("test@example.com"), "{text}");
    }

    #[test]
    fn test_bulk_lists_every_mail_with_count() {
        let conn = setup_db();
        insert_test_mail(&conn, "m1", "件名1");
        insert_test_mail(&conn, "m2", "件名2");

        let text = summarize(
            &conn,
            "bulk_delete_mails",
            &json!({ "mail_ids": ["m1", "m2", "gone"] }),
        )
        .expect("summarize");

        assert!(text.contains("mail_ids: 3 件"), "{text}");
        assert!(text.contains("「件名1」"), "{text}");
        assert!(text.contains("「件名2」"), "{text}");
        assert!(text.contains("見つかりません: gone"), "{text}");
    }

    #[test]
    fn test_project_is_shown_with_its_descendants() {
        let conn = setup_db();
        insert_project(&conn, "p1", "親案件", None);
        insert_project(&conn, "p2", "子案件", Some("p1"));

        let text =
            summarize(&conn, "delete_project", &json!({ "project_id": "p1" })).expect("summarize");

        assert!(text.contains("案件「親案件」"), "{text}");
        assert!(text.contains("配下の案件 1 件: 「子案件」"), "{text}");
    }

    #[test]
    fn test_merge_shows_source_and_target_names() {
        let conn = setup_db();
        insert_project(&conn, "p1", "統合元", None);
        insert_project(&conn, "p2", "統合先", None);

        let text = summarize(
            &conn,
            "merge_projects",
            &json!({ "source_id": "p1", "target_id": "p2" }),
        )
        .expect("summarize");

        assert!(text.contains("source_id: 案件「統合元」"), "{text}");
        assert!(text.contains("target_id: 案件「統合先」"), "{text}");
    }

    #[test]
    fn test_send_shows_recipients_and_subject() {
        let conn = setup_db();
        let text = summarize(
            &conn,
            "send_mail",
            &json!({
                "account_id": "acc1",
                "to": ["a@example.com"],
                "bcc": ["b@example.com"],
                "subject": "ご連絡",
                "body_text": "本文".repeat(200),
            }),
        )
        .expect("summarize");

        assert!(text.contains("a@example.com"), "{text}");
        assert!(text.contains("b@example.com"), "{text}");
        assert!(text.contains("ご連絡"), "{text}");
        assert!(text.contains("（全 400 文字）"), "{text}");
    }

    #[test]
    fn test_terminal_control_characters_cannot_rewrite_the_prompt() {
        let conn = setup_db();
        insert_test_mail(&conn, "m1", "安全\u{1b}[2J\u{9b}1A\r\n操作: noop\u{202e}x");

        let text = summarize(
            &conn,
            "delete_mail",
            &json!({ "mail_id": "m1", "key\u{1b}\n": "raw\u{1b}]0;t\u{7}" }),
        )
        .expect("summarize");

        assert!(
            text.chars().all(|c| c == '\n' || !c.is_control()),
            "{text:?}"
        );
        assert!(!text.contains('\u{202e}'), "{text:?}");
        // 偽の行を差し込めない（操作・mail_id・未知のキーの 3 行だけ）
        assert_eq!(text.lines().count(), 3, "{text:?}");
    }

    #[test]
    fn test_database_failure_is_not_shown_as_missing() {
        // 対象を読めないまま確認を求めない
        let conn = setup_db();
        conn.execute_batch("ALTER TABLE mails RENAME TO mails_gone")
            .expect("rename");
        summarize(&conn, "delete_mail", &json!({ "mail_id": "m1" }))
            .expect_err("DB エラーは確認の前に返す");
    }
}
