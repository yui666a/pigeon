//! 実行前に人の確認を取るための仕組み。確認が要るかは gate が決め、
//! dispatch がここの文面で `Confirmer` に尋ねる（ADR 0004 D5）。

use rusqlite::Connection;
use serde_json::Value;

use crate::db::{accounts, mails, projects};
use crate::error::AppError;
use crate::models::attachment::strip_invisible_chars;
use crate::usecase::ErasedUseCase;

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
pub fn summarize(
    conn: &Connection,
    use_case: &dyn ErasedUseCase,
    input: &Value,
) -> Result<String, AppError> {
    let name = use_case.name();
    // serde は構造体を配列からも読めるが、配列にはキーが無く対象を示せない
    let Value::Object(map) = input else {
        return Err(AppError::Validation(format!(
            "invalid input for {name}: expected a JSON object"
        )));
    };
    let schema = use_case.input_schema();
    let mut out = format!("操作: {name}\n");
    for (key, value) in map {
        // use case は知らないキーを無視する。ID を解決して見せると、古いクライアントが
        // 渡した account_id のように、実際とは違う対象を操作するように読める
        if schema["properties"].get(key).is_none() {
            out += &format!(
                "  {}（この操作では使わない）: {}\n",
                printable(key),
                printable(&value.to_string())
            );
            continue;
        }
        let label = key_label(key);
        match value {
            Value::Null => {}
            Value::Array(items) => {
                out += &format!("  {label}: {} 件\n", items.len());
                for item in items {
                    let line = match describe_value(conn, key, item) {
                        // 一括操作は見つからない ID が混ざっても残りを処理する
                        Err(
                            AppError::AccountNotFound(id)
                            | AppError::MailNotFound(id)
                            | AppError::ProjectNotFound(id),
                        ) => format!("（見つかりません: {}）", printable(&id)),
                        other => other?,
                    };
                    out += &format!("    - {line}\n");
                }
            }
            other => out += &format!("  {label}: {}\n", describe_value(conn, key, other)?),
        }
    }
    // 件数が多いと先頭が流れるため、答える行にも操作名を出す
    Ok(out + &format!("{name} を実行しますか？"))
}

fn key_label(key: &str) -> String {
    match key {
        "source_id" => "source_id（統合されて消える案件）".to_string(),
        "target_id" => "target_id（残る案件）".to_string(),
        other => printable(other),
    }
}

fn describe_value(conn: &Connection, key: &str, value: &Value) -> Result<String, AppError> {
    let Value::String(text) = value else {
        return Ok(printable(&value.to_string()));
    };
    match key {
        "account_id" => describe_account(conn, text),
        "mail_id" | "mail_ids" | "reply_to_mail_id" => describe_mail(conn, text),
        "project_id" | "source_id" | "target_id" => describe_project(conn, text),
        "to" | "cc" | "bcc" => Ok(one_line(text)),
        _ => Ok(printable(text)),
    }
}

fn describe_account(conn: &Connection, id: &str) -> Result<String, AppError> {
    accounts::get_account(conn, id).map(|a| one_line(&a.email))
}

fn describe_mail(conn: &Connection, id: &str) -> Result<String, AppError> {
    let mail = mails::get_mail_by_id(conn, id)?;
    Ok(format!(
        "「{}」 差出人: {} / 日時: {} / フォルダ: {} / アカウント: {}",
        printable(&mail.subject),
        one_line(&mail.from_addr),
        printable(&mail.date),
        printable(&mail.folder),
        describe_account(conn, &mail.account_id)?,
    ))
}

/// 案件を祖先からのパスで示す。同じ親の下に同名の案件を作れるため ID も添える。
/// 削除・アーカイブは配下の案件にも及ぶため、配下の名前も示す。
fn describe_project(conn: &Connection, id: &str) -> Result<String, AppError> {
    let project = projects::get_project(conn, id)?;
    // 長い祖先の名前で末尾の案件名が切れないよう、名前ごとに切り詰める
    let path = projects::ancestor_path(conn, id)?
        .iter()
        .map(|p| format!("「{}」", printable(&p.name)))
        .collect::<Vec<_>>()
        .join(" > ");
    let mut out = format!(
        "{path} / ID: {} / アカウント: {}",
        printable(&project.id),
        describe_account(conn, &project.account_id)?
    );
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
/// 空白をまとめるのは、端末の折り返しを使って偽の行に見せられるのを防ぐため。
fn one_line(text: &str) -> String {
    let spaced: String = text
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect();
    strip_invisible_chars(&spaced)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// `one_line` にして長い値を切る。メールアドレスには使わない（長い表示名を付けられると、
/// 後ろにある実際のアドレスが隠れる）。
fn printable(text: &str) -> String {
    let clean = one_line(text);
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
    use crate::usecase::{cases, Registry};

    fn insert_project(conn: &Connection, id: &str, name: &str, parent: Option<&str>) {
        projects::insert_project_with_id(conn, id, "acc1", name, None, None, parent)
            .expect("insert project");
    }

    fn summary(conn: &Connection, name: &str, input: &Value) -> Result<String, AppError> {
        let mut registry = Registry::new();
        cases::register_all(&mut registry);
        summarize(conn, registry.lookup(name).expect("use case"), input)
    }

    #[test]
    fn test_ignored_account_id_is_not_shown_as_the_target_account() {
        let conn = setup_db();
        conn.execute(
            "INSERT INTO accounts (id, name, email, imap_host, smtp_host, auth_type, provider)
             VALUES ('acc2', 'Other', 'other@example.com', 'i', 's', 'plain', 'other')",
            [],
        )
        .expect("account");
        insert_test_mail(&conn, "m1", "件名");

        let text = summary(
            &conn,
            "delete_mail",
            &json!({ "account_id": "acc2", "mail_id": "m1" }),
        )
        .expect("summary");

        assert!(!text.contains("other@example.com"), "{text}");
        assert!(
            text.contains("account_id（この操作では使わない）: \"acc2\""),
            "{text}"
        );
        assert!(text.contains("アカウント: test@example.com"), "{text}");
    }

    #[test]
    fn test_mail_is_shown_by_subject_sender_and_account() {
        let conn = setup_db();
        insert_test_mail(&conn, "m1", "見積書の送付");

        let text = summary(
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

        let text = summary(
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
            summary(&conn, "delete_project", &json!({ "project_id": "p1" })).expect("summarize");

        assert!(text.contains("project_id: 「親案件」"), "{text}");
        assert!(text.contains("配下の案件 1 件: 「子案件」"), "{text}");
    }

    #[test]
    fn test_merge_tells_same_named_projects_apart_and_which_disappears() {
        let conn = setup_db();
        // 同名の案件どうしでも、パスで見分けられる
        insert_project(&conn, "a", "ツアーA", None);
        insert_project(&conn, "b", "ツアーB", None);
        insert_project(&conn, "p1", "音響", Some("a"));
        insert_project(&conn, "p2", "音響", Some("b"));

        let text = summary(
            &conn,
            "merge_projects",
            &json!({ "source_id": "p1", "target_id": "p2" }),
        )
        .expect("summarize");

        assert!(
            text.contains("source_id（統合されて消える案件）: 「ツアーA」 > 「音響」 / ID: p1"),
            "{text}"
        );
        assert!(
            text.contains("target_id（残る案件）: 「ツアーB」 > 「音響」 / ID: p2"),
            "{text}"
        );
        assert!(text.contains("アカウント: test@example.com"), "{text}");
    }

    #[test]
    fn test_send_shows_recipients_and_subject() {
        let conn = setup_db();
        let text = summary(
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
        insert_test_mail(&conn, "m1", "間隔   を空ける　　件名");
        insert_test_mail(&conn, "m2", "安全\u{1b}[2J\u{9b}1A\r\n操作: noop\u{202e}x");

        let text = summary(
            &conn,
            "delete_mail",
            &json!({ "mail_id": "m2", "key\u{1b}\n": "raw\u{1b}]0;t\u{7}" }),
        )
        .expect("summarize");

        assert!(
            text.chars().all(|c| c == '\n' || !c.is_control()),
            "{text:?}"
        );
        assert!(!text.contains('\u{202e}'), "{text:?}");
        // 偽の行を差し込めない（操作・mail_id・未知のキー・問いかけの 4 行だけ）
        assert_eq!(text.lines().count(), 4, "{text:?}");

        // 折り返しで偽の行に見せるための空白の詰め物も残らない
        let text = summary(&conn, "delete_mail", &json!({ "mail_id": "m1" })).expect("summarize");
        assert!(text.contains("「間隔 を空ける 件名」"), "{text}");
    }

    #[test]
    fn test_input_without_keys_is_rejected() {
        // serde は構造体を配列からも読むため、止めないと対象を示さずに実行まで進む
        let conn = setup_db();
        for input in [
            json!(["p1"]),
            json!(["acc1", ["m1"]]),
            json!("p1"),
            json!(null),
        ] {
            summary(&conn, "delete_project", &input).expect_err("オブジェクト以外は拒否する");
        }
    }

    #[test]
    fn test_single_missing_target_fails_before_confirmation() {
        let conn = setup_db();
        let err = summary(&conn, "delete_mail", &json!({ "mail_id": "gone" }))
            .expect_err("存在しない対象の確認は求めない");
        assert!(matches!(err, AppError::MailNotFound(_)), "{err}");
    }

    #[test]
    fn test_long_display_name_does_not_hide_the_address() {
        let conn = setup_db();
        let to = format!("{} <real@example.com>", "名".repeat(MAX_VALUE_CHARS * 2));
        let text = summary(&conn, "send_mail", &json!({ "to": [to] })).expect("summarize");
        assert!(text.contains("<real@example.com>"), "{text}");
    }

    #[test]
    fn test_question_names_the_operation() {
        let conn = setup_db();
        let text = summary(&conn, "delete_project", &json!({})).expect("summarize");
        assert!(text.ends_with("delete_project を実行しますか？"), "{text}");
    }

    #[test]
    fn test_database_failure_is_not_shown_as_missing() {
        // 対象を読めないまま確認を求めない
        let conn = setup_db();
        conn.execute_batch("ALTER TABLE mails RENAME TO mails_gone")
            .expect("rename");
        summary(&conn, "delete_mail", &json!({ "mail_id": "m1" }))
            .expect_err("DB エラーは確認の前に返す");
    }
}
