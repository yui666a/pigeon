use mail_parser::{MessageParser, MimeHeaders};
use uuid::Uuid;

use crate::models::mail::{format_mail_date, Mail};

/// MIMEから抽出した添付ファイル（DB登録前の生データ）
#[derive(Debug, Clone)]
pub struct ExtractedAttachment {
    pub filename: Option<String>,
    pub mime_type: String,
    pub data: Vec<u8>,
    /// Content-ID ヘッダの値（`<` `>` を除去済み）。
    /// 本文中の `<img src="cid:...">` から参照される場合にセットされる
    pub content_id: Option<String>,
}

/// Content-ID ヘッダの値から `<` `>` を除去する
fn normalize_content_id(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .to_string()
}

/// 元メールのバイト列から添付ファイルを抽出する純関数。
/// mail-parser が添付と判定したパート（本文以外のパート）を返す。
///
/// ただし本文相当のパートは添付に含めない。カレンダー招待メールは
/// `multipart/alternative` 内に本文としての `text/calendar` パートを持ち、
/// これを `attachments()` が拾ってしまうため、名前なし添付（attachment-N）と
/// して二重表示される。`Content-Disposition: attachment` でなく filename も
/// 持たない `text/*` パートは本文の一部とみなして除外する。
pub fn extract_attachments(raw: &[u8]) -> Vec<ExtractedAttachment> {
    let Some(message) = MessageParser::default().parse(raw) else {
        return Vec::new();
    };
    message
        .attachments()
        .filter(|part| !is_inline_body_part(part))
        .map(|part| {
            let mime_type = part
                .content_type()
                .map(|ct| match ct.subtype() {
                    Some(sub) => format!("{}/{}", ct.ctype(), sub),
                    None => ct.ctype().to_string(),
                })
                .unwrap_or_else(|| "application/octet-stream".to_string());
            ExtractedAttachment {
                filename: part.attachment_name().map(|s| s.to_string()),
                mime_type,
                data: part.contents().to_vec(),
                content_id: part.content_id().map(normalize_content_id),
            }
        })
        .collect()
}

/// 本文相当のパートか判定する。`Content-Disposition: attachment` でなく
/// filename も持たない `text/*` パート（例: 招待メールの text/calendar 本文）は
/// 添付ではなく本文の一部とみなす。名前付き添付や非 text の添付は対象外。
fn is_inline_body_part(part: &mail_parser::MessagePart) -> bool {
    let is_explicit_attachment = part
        .content_disposition()
        .is_some_and(|d| d.is_attachment());
    if is_explicit_attachment || part.attachment_name().is_some() {
        return false;
    }
    part.content_type()
        .is_some_and(|ct| ct.ctype().eq_ignore_ascii_case("text"))
}

/// 同期・バックフィルで FETCH した 1 通を Mail にする。サイズ上限を超えてヘッダだけ
/// 取得したメールは、本文未取得の印（body_omitted）と、添付をオンデマンド取得
/// できるよう has_attachments を立て、raw_size に実サイズを残す。
pub fn parse_fetched(
    fetched: &crate::mail_sync::imap_client::FetchedMail,
    account_id: &str,
    folder: &str,
) -> Option<Mail> {
    let mut mail = parse_mime(
        &fetched.body,
        account_id,
        folder,
        fetched.uid,
        fetched.is_read,
        fetched.is_flagged,
        fetched.flags.clone(),
    )?;
    if let Some(size) = fetched.full_size {
        mail.body_omitted = true;
        mail.has_attachments = true;
        mail.raw_size = Some(i64::from(size));
    }
    Some(mail)
}

/// `Name <addr>` を組み立てる。表示名に RFC 5322 の specials（`,` `<` `"` など）が
/// あれば quoted-string にする。そのままだと返信時に宛先リストとして読むとき
/// 表示名のカンマで割れたり、表示名の `<...>` が宛先として解釈されたりする。
fn format_mailbox(name: Option<&str>, address: &str) -> String {
    let Some(name) = name.filter(|n| !n.is_empty()) else {
        return address.to_string();
    };
    let needs_quote = name.chars().any(|c| "()<>[]:;@\\,.\"".contains(c));
    if needs_quote {
        let escaped = name.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{}\" <{}>", escaped, address)
    } else {
        format!("{} <{}>", name, address)
    }
}

#[allow(clippy::too_many_arguments)]
pub fn parse_mime(
    raw: &[u8],
    account_id: &str,
    folder: &str,
    uid: u32,
    is_read: bool,
    is_flagged: bool,
    flags: Option<String>,
) -> Option<Mail> {
    let message = MessageParser::default().parse(raw)?;

    let message_id = message
        .message_id()
        .map(|s| format!("<{}>", s))
        .unwrap_or_else(|| format!("<generated-{}@pigeon>", Uuid::new_v4()));

    let in_reply_to = message.in_reply_to().as_text().map(|s| format!("<{}>", s));

    let references = {
        let refs = message.references();
        refs.as_text_list()
            .map(|list| {
                list.iter()
                    .map(|s| format!("<{}>", s))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .or_else(|| refs.as_text().map(|s| format!("<{}>", s)))
    };

    let from_addr = message
        .from()
        .and_then(|a| a.first())
        .map(|a| format_mailbox(a.name(), a.address().unwrap_or("")))
        .unwrap_or_default();

    // 返信・全員に返信の宛先に使うため、cc と同じくアドレスだけを全件保存する
    let to_addr = message
        .to()
        .map(|addrs| {
            addrs
                .iter()
                .filter_map(|a| a.address())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();

    let cc_addr = message.cc().and_then(|addrs| {
        let cc: Vec<String> = addrs
            .iter()
            .filter_map(|a| a.address().map(|s| s.to_string()))
            .collect();
        if cc.is_empty() {
            None
        } else {
            Some(cc.join(", "))
        }
    });

    let subject = message.subject().unwrap_or("(no subject)").to_string();
    let body_text = message.body_text(0).map(|s| s.to_string());
    let body_html = message.body_html(0).map(|s| s.to_string());

    let date = message
        .date()
        .and_then(|d| chrono::DateTime::from_timestamp(d.to_timestamp(), 0))
        .map(format_mail_date)
        .unwrap_or_else(|| format_mail_date(chrono::Utc::now()));

    // 抽出（extract_attachments）と同じ述語で数える。違うと抽出 0 件なのに true になり、
    // 添付キャッシュが永久にミスして開くたびに全文を取りに行く
    let has_attachments = message.attachments().any(|part| !is_inline_body_part(part));

    Some(Mail {
        id: Uuid::new_v4().to_string(),
        account_id: account_id.to_string(),
        folder: folder.to_string(),
        message_id,
        in_reply_to,
        references,
        from_addr,
        to_addr,
        cc_addr,
        subject,
        body_text,
        body_html,
        date,
        has_attachments,
        raw_size: Some(raw.len() as i64),
        uid,
        flags,
        is_read,
        is_flagged,
        fetched_at: chrono::Utc::now().to_rfc3339(),
        // サーバーから取得した uid はサーバー実 UID なので確定
        uid_confirmed: true,
        // 受信直後のパース結果。案件への割り当てはこの後の分類で決まる
        assigned_by: None,
        confidence: None,
        assigned_project_id: None,
        body_omitted: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIMPLE_EMAIL: &[u8] = b"From: sender@example.com\r\n\
        To: recipient@example.com\r\n\
        Subject: Test Email\r\n\
        Message-ID: <test123@example.com>\r\n\
        Date: Mon, 13 Apr 2026 10:00:00 +0900\r\n\
        \r\n\
        Hello, this is a test email.";

    const REPLY_EMAIL: &[u8] = b"From: recipient@example.com\r\n\
        To: sender@example.com\r\n\
        Subject: Re: Test Email\r\n\
        Message-ID: <reply456@example.com>\r\n\
        In-Reply-To: <test123@example.com>\r\n\
        References: <test123@example.com>\r\n\
        Date: Mon, 13 Apr 2026 11:00:00 +0900\r\n\
        \r\n\
        Thanks for the test.";

    #[test]
    fn test_parse_simple_email() {
        let mail = parse_mime(SIMPLE_EMAIL, "acc1", "INBOX", 1, false, false, None).unwrap();
        assert_eq!(mail.subject, "Test Email");
        assert_eq!(mail.from_addr, "sender@example.com");
        assert_eq!(mail.to_addr, "recipient@example.com");
        assert_eq!(mail.message_id, "<test123@example.com>");
        assert!(mail.in_reply_to.is_none());
        assert!(mail.body_text.unwrap().contains("Hello"));
    }

    #[test]
    fn test_parse_reply_email() {
        let mail = parse_mime(REPLY_EMAIL, "acc1", "INBOX", 2, false, false, None).unwrap();
        assert_eq!(mail.subject, "Re: Test Email");
        assert!(mail.in_reply_to.is_some());
        assert!(mail.references.is_some());
    }

    #[test]
    fn test_parse_invalid_does_not_panic() {
        let result = parse_mime(
            b"not a valid email at all",
            "acc1",
            "INBOX",
            1,
            false,
            false,
            None,
        );
        // mail-parser may partially parse, just ensure no panic
        let _ = result;
    }

    const EMAIL_WITH_CC: &[u8] = b"From: sender@example.com\r\n\
        To: recipient@example.com\r\n\
        Cc: cc1@example.com, cc2@example.com\r\n\
        Subject: CC Test\r\n\
        Message-ID: <cc-test@example.com>\r\n\
        Date: Mon, 13 Apr 2026 10:00:00 +0900\r\n\
        \r\n\
        Body with CC.";

    const EMAIL_NO_SUBJECT: &[u8] = b"From: sender@example.com\r\n\
        To: recipient@example.com\r\n\
        Message-ID: <nosub@example.com>\r\n\
        Date: Mon, 13 Apr 2026 10:00:00 +0900\r\n\
        \r\n\
        Body without subject.";

    const EMAIL_WITH_DISPLAY_NAME: &[u8] = b"From: Alice Smith <alice@example.com>\r\n\
        To: Bob Jones <bob@example.com>\r\n\
        Subject: Display Name Test\r\n\
        Message-ID: <display@example.com>\r\n\
        Date: Mon, 13 Apr 2026 10:00:00 +0900\r\n\
        \r\n\
        Hello Bob.";

    const EMAIL_WITH_REFERENCES_CHAIN: &[u8] = b"From: sender@example.com\r\n\
        To: recipient@example.com\r\n\
        Subject: Re: Re: Chain\r\n\
        Message-ID: <chain3@example.com>\r\n\
        In-Reply-To: <chain2@example.com>\r\n\
        References: <chain1@example.com> <chain2@example.com>\r\n\
        Date: Mon, 13 Apr 2026 12:00:00 +0900\r\n\
        \r\n\
        Third reply.";

    #[test]
    fn test_parse_email_with_cc() {
        let mail = parse_mime(EMAIL_WITH_CC, "acc1", "INBOX", 3, false, false, None).unwrap();
        assert!(mail.cc_addr.is_some());
        let cc = mail.cc_addr.unwrap();
        assert!(cc.contains("cc1@example.com"));
        assert!(cc.contains("cc2@example.com"));
    }

    #[test]
    fn test_parse_normalizes_date_to_utc() {
        // 元のオフセットのまま保存すると、JST と UTC が混在して文字列順が時系列順にならない
        let mail = parse_mime(SIMPLE_EMAIL, "acc1", "INBOX", 1, false, false, None).unwrap();
        assert_eq!(mail.date, "2026-04-13T01:00:00Z");
    }

    #[test]
    fn test_parse_without_date_header_uses_fetch_time_in_the_same_format() {
        let raw = b"From: a@example.com\r\nSubject: x\r\n\r\nbody";
        let mail = parse_mime(raw, "acc1", "INBOX", 1, false, false, None).unwrap();
        assert!(
            chrono::NaiveDateTime::parse_from_str(&mail.date, "%Y-%m-%dT%H:%M:%SZ").is_ok(),
            "date: {}",
            mail.date
        );
    }

    #[test]
    fn test_parse_keeps_every_to_recipient() {
        // 全員に返信は To 全員を宛先にする。2 人目以降を落とさない
        let raw = b"From: a@example.com\r\n\
            To: Bob <b@example.com>, c@example.com\r\n\
            Subject: x\r\n\
            \r\n\
            body";
        let mail = parse_mime(raw, "acc1", "INBOX", 1, false, false, None).unwrap();
        assert_eq!(mail.to_addr, "b@example.com, c@example.com");
    }

    #[test]
    fn test_parse_quotes_display_name_with_comma() {
        // 表示名のカンマで宛先リストが割れないよう quoted-string にする（RFC 5322）
        let raw = b"From: \"Doe, John\" <j@example.com>\r\n\
            To: a@example.com\r\n\
            Subject: x\r\n\
            \r\n\
            body";
        let mail = parse_mime(raw, "acc1", "INBOX", 1, false, false, None).unwrap();
        assert_eq!(mail.from_addr, "\"Doe, John\" <j@example.com>");
    }

    #[test]
    fn test_format_mailbox_quotes_only_when_needed() {
        assert_eq!(
            format_mailbox(Some("Alice Smith"), "a@x"),
            "Alice Smith <a@x>"
        );
        assert_eq!(format_mailbox(Some("山田 太郎"), "y@x"), "山田 太郎 <y@x>");
        assert_eq!(format_mailbox(None, "a@x"), "a@x");
        assert_eq!(
            format_mailbox(Some(r#"Evil "x" \ y"#), "e@x"),
            r#""Evil \"x\" \\ y" <e@x>"#
        );
        assert_eq!(
            format_mailbox(Some("x <attacker@evil>"), "v@x"),
            r#""x <attacker@evil>" <v@x>"#
        );
    }

    #[test]
    fn test_format_mail_date_is_utc_without_fraction() {
        let jst = chrono::FixedOffset::east_opt(9 * 3600).unwrap();
        let dt = chrono::DateTime::parse_from_rfc3339("2026-04-13T10:00:00.987+09:00")
            .unwrap()
            .with_timezone(&jst);
        assert_eq!(format_mail_date(dt), "2026-04-13T01:00:00Z");
    }

    #[test]
    fn test_parse_email_no_subject_defaults() {
        let mail = parse_mime(EMAIL_NO_SUBJECT, "acc1", "INBOX", 4, false, false, None).unwrap();
        assert_eq!(mail.subject, "(no subject)");
    }

    #[test]
    fn test_parse_email_with_display_name() {
        let mail = parse_mime(
            EMAIL_WITH_DISPLAY_NAME,
            "acc1",
            "INBOX",
            5,
            false,
            false,
            None,
        )
        .unwrap();
        assert!(mail.from_addr.contains("Alice Smith"));
        assert!(mail.from_addr.contains("alice@example.com"));
    }

    #[test]
    fn test_parse_email_with_references_chain() {
        let mail = parse_mime(
            EMAIL_WITH_REFERENCES_CHAIN,
            "acc1",
            "INBOX",
            6,
            false,
            false,
            None,
        )
        .unwrap();
        assert_eq!(mail.in_reply_to, Some("<chain2@example.com>".to_string()));
        let refs = mail.references.unwrap();
        assert!(refs.contains("<chain1@example.com>"));
        assert!(refs.contains("<chain2@example.com>"));
    }

    #[test]
    fn test_parse_email_sets_account_and_folder() {
        let mail = parse_mime(SIMPLE_EMAIL, "my-account", "Sent", 10, false, false, None).unwrap();
        assert_eq!(mail.account_id, "my-account");
        assert_eq!(mail.folder, "Sent");
        assert_eq!(mail.uid, 10);
    }

    #[test]
    fn test_parse_email_propagates_read_state_and_flags() {
        let mail = parse_mime(
            SIMPLE_EMAIL,
            "acc1",
            "INBOX",
            1,
            true,
            true,
            Some("\\Seen \\Flagged".into()),
        )
        .unwrap();
        assert!(mail.is_read);
        assert!(mail.is_flagged);
        assert_eq!(mail.flags, Some("\\Seen \\Flagged".to_string()));

        let unread = parse_mime(SIMPLE_EMAIL, "acc1", "INBOX", 2, false, false, None).unwrap();
        assert!(!unread.is_read);
        assert!(!unread.is_flagged);
        assert!(unread.flags.is_none());
    }

    #[test]
    fn test_parse_email_no_attachments() {
        let mail = parse_mime(SIMPLE_EMAIL, "acc1", "INBOX", 1, false, false, None).unwrap();
        assert!(!mail.has_attachments);
    }

    #[test]
    fn test_parse_email_raw_size() {
        let mail = parse_mime(SIMPLE_EMAIL, "acc1", "INBOX", 1, false, false, None).unwrap();
        assert_eq!(mail.raw_size, Some(SIMPLE_EMAIL.len() as i64));
    }

    #[test]
    fn test_parse_empty_bytes() {
        let result = parse_mime(b"", "acc1", "INBOX", 1, false, false, None);
        let _ = result;
    }

    const MULTIPART_EMAIL_WITH_ATTACHMENTS: &[u8] = b"From: sender@example.com\r\n\
        To: recipient@example.com\r\n\
        Subject: With Attachments\r\n\
        Message-ID: <att@example.com>\r\n\
        Date: Sun, 12 Jul 2026 10:00:00 +0900\r\n\
        MIME-Version: 1.0\r\n\
        Content-Type: multipart/mixed; boundary=\"BOUNDARY\"\r\n\
        \r\n\
        --BOUNDARY\r\n\
        Content-Type: text/plain\r\n\
        \r\n\
        Please find attached.\r\n\
        --BOUNDARY\r\n\
        Content-Type: application/pdf; name=\"report.pdf\"\r\n\
        Content-Disposition: attachment; filename=\"report.pdf\"\r\n\
        Content-Transfer-Encoding: base64\r\n\
        \r\n\
        JVBERi0xLjQK\r\n\
        --BOUNDARY\r\n\
        Content-Type: image/png; name=\"pic.png\"\r\n\
        Content-Disposition: attachment; filename=\"pic.png\"\r\n\
        Content-Transfer-Encoding: base64\r\n\
        \r\n\
        iVBORw0KGgo=\r\n\
        --BOUNDARY--\r\n";

    const ATTACHMENT_WITHOUT_FILENAME: &[u8] = b"From: sender@example.com\r\n\
        To: recipient@example.com\r\n\
        Subject: Nameless\r\n\
        Message-ID: <nameless@example.com>\r\n\
        Date: Sun, 12 Jul 2026 10:00:00 +0900\r\n\
        MIME-Version: 1.0\r\n\
        Content-Type: multipart/mixed; boundary=\"BOUNDARY\"\r\n\
        \r\n\
        --BOUNDARY\r\n\
        Content-Type: text/plain\r\n\
        \r\n\
        Body.\r\n\
        --BOUNDARY\r\n\
        Content-Type: application/octet-stream\r\n\
        Content-Disposition: attachment\r\n\
        Content-Transfer-Encoding: base64\r\n\
        \r\n\
        AAECAw==\r\n\
        --BOUNDARY--\r\n";

    #[test]
    fn test_extract_attachments_multipart() {
        let attachments = extract_attachments(MULTIPART_EMAIL_WITH_ATTACHMENTS);
        assert_eq!(attachments.len(), 2);

        assert_eq!(attachments[0].filename.as_deref(), Some("report.pdf"));
        assert_eq!(attachments[0].mime_type, "application/pdf");
        assert_eq!(attachments[0].data, b"%PDF-1.4\n");

        assert_eq!(attachments[1].filename.as_deref(), Some("pic.png"));
        assert_eq!(attachments[1].mime_type, "image/png");
        assert_eq!(attachments[1].data, b"\x89PNG\r\n\x1a\n");
    }

    #[test]
    fn test_extract_attachments_marks_has_attachments() {
        // 同期時の has_attachments フラグと抽出結果が整合すること
        let mail = parse_mime(
            MULTIPART_EMAIL_WITH_ATTACHMENTS,
            "acc1",
            "INBOX",
            1,
            false,
            false,
            None,
        )
        .unwrap();
        assert!(mail.has_attachments);
    }

    #[test]
    fn test_extract_attachments_none_for_plain_email() {
        assert!(extract_attachments(SIMPLE_EMAIL).is_empty());
    }

    #[test]
    fn test_extract_attachments_without_filename() {
        let attachments = extract_attachments(ATTACHMENT_WITHOUT_FILENAME);
        assert_eq!(attachments.len(), 1);
        assert!(attachments[0].filename.is_none());
        assert_eq!(attachments[0].mime_type, "application/octet-stream");
        assert_eq!(attachments[0].data, [0u8, 1, 2, 3]);
    }

    // カレンダー招待: text/calendar パート（本文相当・disposition 未指定）と
    // Content-Disposition: attachment 付きの invite.ics を併せ持つ典型構造。
    // 前者が filename なし添付として拾われ attachment-1 と二重表示される回帰を防ぐ
    const CALENDAR_INVITE_EMAIL: &[u8] = b"From: organizer@example.com\r\n\
        To: recipient@example.com\r\n\
        Subject: Invitation\r\n\
        Message-ID: <invite@example.com>\r\n\
        Date: Sun, 12 Jul 2026 10:00:00 +0900\r\n\
        MIME-Version: 1.0\r\n\
        Content-Type: multipart/mixed; boundary=\"MIXED\"\r\n\
        \r\n\
        --MIXED\r\n\
        Content-Type: multipart/alternative; boundary=\"ALT\"\r\n\
        \r\n\
        --ALT\r\n\
        Content-Type: text/plain; charset=UTF-8\r\n\
        \r\n\
        You are invited.\r\n\
        --ALT\r\n\
        Content-Type: text/calendar; charset=UTF-8; method=REQUEST\r\n\
        \r\n\
        BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n\
        --ALT--\r\n\
        --MIXED\r\n\
        Content-Type: application/ics; name=\"invite.ics\"\r\n\
        Content-Disposition: attachment; filename=\"invite.ics\"\r\n\
        \r\n\
        BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n\
        --MIXED--\r\n";

    #[test]
    fn test_extract_attachments_skips_inline_calendar_part() {
        // 本文相当の text/calendar パート（disposition 未指定）は添付にせず、
        // Content-Disposition: attachment の invite.ics だけを添付として返す
        let atts = extract_attachments(CALENDAR_INVITE_EMAIL);
        assert_eq!(atts.len(), 1);
        assert_eq!(atts[0].filename.as_deref(), Some("invite.ics"));
        assert_eq!(atts[0].mime_type, "application/ics");
    }

    #[test]
    fn test_inline_calendar_only_invite_has_no_attachments() {
        // has_attachments が抽出と違う述語だと、抽出 0 件なのに true になり、
        // 開くたびに IMAP で全文を取りに行く（キャッシュが永久にミスする）
        let raw = b"From: organizer@example.com\r\n\
            To: recipient@example.com\r\n\
            Subject: Invitation\r\n\
            MIME-Version: 1.0\r\n\
            Content-Type: multipart/alternative; boundary=\"ALT\"\r\n\
            \r\n\
            --ALT\r\n\
            Content-Type: text/plain; charset=UTF-8\r\n\
            \r\n\
            You are invited.\r\n\
            --ALT\r\n\
            Content-Type: text/calendar; charset=UTF-8; method=REQUEST\r\n\
            \r\n\
            BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n\
            --ALT--\r\n";
        assert!(extract_attachments(raw).is_empty());
        let mail = parse_mime(raw, "acc1", "INBOX", 1, false, false, None).unwrap();
        assert!(!mail.has_attachments);
    }

    #[test]
    fn test_parse_fetched_marks_header_only_mail_for_on_demand_fetch() {
        // 上限超でヘッダだけ取得したメールは、本文未取得の印を立て、
        // 添付のオンデマンド取得の経路を開ける
        let fetched = crate::mail_sync::imap_client::FetchedMail {
            uid: 7,
            is_read: false,
            is_flagged: false,
            flags: None,
            body: b"From: a@example.com\r\nSubject: big\r\nContent-Type: multipart/mixed; boundary=\"X\"\r\n\r\n".to_vec(),
            full_size: Some(30 * 1024 * 1024),
        };
        let mail = parse_fetched(&fetched, "acc1", "INBOX").unwrap();
        assert!(mail.body_omitted);
        assert!(mail.has_attachments);
        assert_eq!(mail.raw_size, Some(30 * 1024 * 1024));
        assert_eq!(mail.uid, 7);
    }

    #[test]
    fn test_parse_fetched_full_mail_is_not_marked_as_body_omitted() {
        // RFC822.SIZE が不明で全文を取った 25MB 超のメールも、本文はある
        let mut body = b"From: a@example.com\r\nSubject: x\r\n\r\n".to_vec();
        body.extend_from_slice(b"body");
        let fetched = crate::mail_sync::imap_client::FetchedMail {
            uid: 8,
            is_read: false,
            is_flagged: false,
            flags: None,
            body,
            full_size: None,
        };
        let mail = parse_fetched(&fetched, "acc1", "INBOX").unwrap();
        assert!(!mail.body_omitted);
        assert!(!mail.has_attachments);
    }

    #[test]
    fn test_extract_attachments_invalid_bytes() {
        assert!(extract_attachments(b"").is_empty());
        assert!(extract_attachments(b"garbage").is_empty());
    }

    const EMAIL_WITH_INLINE_IMAGE: &[u8] = b"From: sender@example.com\r\n\
        To: recipient@example.com\r\n\
        Subject: Inline Image\r\n\
        Message-ID: <inline@example.com>\r\n\
        Date: Mon, 13 Jul 2026 10:00:00 +0900\r\n\
        MIME-Version: 1.0\r\n\
        Content-Type: multipart/related; boundary=\"BOUNDARY\"\r\n\
        \r\n\
        --BOUNDARY\r\n\
        Content-Type: text/html\r\n\
        \r\n\
        <html><body><img src=\"cid:logo123@example.com\"></body></html>\r\n\
        --BOUNDARY\r\n\
        Content-Type: image/png; name=\"logo.png\"\r\n\
        Content-Disposition: inline; filename=\"logo.png\"\r\n\
        Content-ID: <logo123@example.com>\r\n\
        Content-Transfer-Encoding: base64\r\n\
        \r\n\
        iVBORw0KGgo=\r\n\
        --BOUNDARY--\r\n";

    #[test]
    fn test_extract_attachments_sets_content_id() {
        let attachments = extract_attachments(EMAIL_WITH_INLINE_IMAGE);
        assert_eq!(attachments.len(), 1);
        assert_eq!(attachments[0].filename.as_deref(), Some("logo.png"));
        assert_eq!(
            attachments[0].content_id.as_deref(),
            Some("logo123@example.com")
        );
    }

    #[test]
    fn test_extract_attachments_without_content_id_is_none() {
        let attachments = extract_attachments(MULTIPART_EMAIL_WITH_ATTACHMENTS);
        assert!(attachments.iter().all(|a| a.content_id.is_none()));
    }

    #[test]
    fn test_parse_mime_inline_only_image_counts_as_attachment() {
        // get_inline_images / MailBody は has_attachments==false のとき機能をスキップする。
        // Content-Disposition: inline のパートしか持たないメールで mail-parser の
        // attachment_count() が 0 のままだと、cid画像のみのメールで機能が丸ごと
        // 無効化される（レビュー指摘 I-1）。これを固定する
        let mail = parse_mime(
            EMAIL_WITH_INLINE_IMAGE,
            "acc1",
            "INBOX",
            1,
            false,
            false,
            None,
        )
        .unwrap();
        assert!(mail.has_attachments);
    }
}
