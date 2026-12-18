//! スレッド判定のドメインロジック（DB 非依存）。
//!
//! In-Reply-To / References によるグラフ結合（Union-Find）と件名フォールバックで
//! メール集合をスレッドへ分割する純粋なアルゴリズムを提供する。
//! 永続化（mails テーブルの読み書き）は `db::mails` が担い、本モジュールは
//! rusqlite に依存しない。設計:
//! docs/archive/specs/2026-07-13-thread-follow-classify-design.md
//! 「判定ロジックの重複実装はしない」。

use crate::models::mail::{Mail, Thread};
use std::collections::HashMap;

/// スレッド判定に必要な最小情報。
///
/// `Mail`（本文込みの完全な行）と `ThreadMailMeta`（本文を読まない軽量メタ）の
/// 両方がこれを実装し、判定コア `compute_thread_groups` を共有する。
/// これにより「軽量メタをプレースホルダ埋めの Mail に変換して渡す」ような
/// 変換を挟まずに、単一のアルゴリズムで両者を扱える。
pub trait ThreadSource {
    fn message_id(&self) -> &str;
    fn in_reply_to(&self) -> Option<&str>;
    fn references(&self) -> Option<&str>;
    fn subject(&self) -> &str;
    fn date(&self) -> &str;
    fn sender_header(&self) -> &str;
    fn to_header(&self) -> &str;
    fn cc_header(&self) -> Option<&str>;
}

impl ThreadSource for Mail {
    fn message_id(&self) -> &str {
        &self.message_id
    }
    fn in_reply_to(&self) -> Option<&str> {
        self.in_reply_to.as_deref()
    }
    fn references(&self) -> Option<&str> {
        self.references.as_deref()
    }
    fn subject(&self) -> &str {
        &self.subject
    }
    fn date(&self) -> &str {
        &self.date
    }
    fn sender_header(&self) -> &str {
        &self.from_addr
    }
    fn to_header(&self) -> &str {
        &self.to_addr
    }
    fn cc_header(&self) -> Option<&str> {
        self.cc_addr.as_deref()
    }
}

/// スレッド判定に必要な最小カラムのみの軽量メールデータ。
/// `auto_follow_threads` のように本文を使わない処理が、body_text/body_html を
/// 読み込まずに済ませるための構造体。
#[derive(Debug, Clone)]
pub struct ThreadMailMeta {
    pub id: String,
    pub message_id: String,
    pub in_reply_to: Option<String>,
    pub references: Option<String>,
    pub subject: String,
    pub date: String,
    pub from_addr: String,
    pub to_addr: String,
    pub cc_addr: Option<String>,
}

impl ThreadSource for ThreadMailMeta {
    fn message_id(&self) -> &str {
        &self.message_id
    }
    fn in_reply_to(&self) -> Option<&str> {
        self.in_reply_to.as_deref()
    }
    fn references(&self) -> Option<&str> {
        self.references.as_deref()
    }
    fn subject(&self) -> &str {
        &self.subject
    }
    fn date(&self) -> &str {
        &self.date
    }
    fn sender_header(&self) -> &str {
        &self.from_addr
    }
    fn to_header(&self) -> &str {
        &self.to_addr
    }
    fn cc_header(&self) -> Option<&str> {
        self.cc_addr.as_deref()
    }
}

/// Subject ヘッダの無いメールの保存時の件名（`mail_sync::mime_parser`）を正規化したもの。
const NO_SUBJECT: &str = "(no subject)";

fn has_fallback_subject(normalized: &str) -> bool {
    !normalized.is_empty() && normalized != NO_SUBJECT
}

/// 件名フォールバックとスレッド追従で「同じやり取りか」を見るための送受信者。
pub(crate) struct Correspondents {
    pub(crate) from: Option<String>,
    pub(crate) recipients: Vec<String>,
}

impl Correspondents {
    pub(crate) fn of<T: ThreadSource>(item: &T) -> Self {
        let mut recipients = addresses(item.to_header());
        recipients.extend(item.cc_header().map(addresses).unwrap_or_default());
        Self {
            from: sender_address(item.sender_header()),
            recipients,
        }
    }
}

/// 差出人のアドレスを小文字で取り出す。形の崩れたアドレスは None（差出人不明）にする。
///
/// 差出人は送信者が自由に書ける。`addresses` のようにカンマで分割したり、最後の `<...>`
/// だけを見たりすると、`"x, victim@a, y" <real@b>` や `<"<victim@a>"@b>` が、実際の
/// ドメインのまま victim@a を名乗れてしまう。そのため保存形式
/// （`mime_parser::format_mailbox`）のとおりに、引用した表示名を飛ばして読む。
fn sender_address(header: &str) -> Option<String> {
    let header = header.trim();
    let rest = match header.strip_prefix('"') {
        Some(quoted) => after_closing_quote(quoted)?,
        None => header,
    };
    let addr = match rest.split_once('<') {
        Some((_, bracketed)) => bracketed.strip_suffix('>')?,
        None => rest,
    };
    let (local, domain) = addr.split_once('@')?;
    let well_formed = !local.is_empty()
        && !domain.is_empty()
        && !addr.contains(|c: char| c.is_whitespace() || "<>\",".contains(c));
    well_formed.then(|| addr.to_ascii_lowercase())
}

/// 引用文字列の中身の先頭から読み、閉じる引用符の後ろを返す（`\\` はエスケープ）。
fn after_closing_quote(quoted: &str) -> Option<&str> {
    let mut escaped = false;
    for (i, c) in quoted.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '"' => return Some(&quoted[i + 1..]),
            _ => {}
        }
    }
    None
}

/// アドレスのヘッダ値（"Name <a@b>, c@d" など）からアドレスだけを小文字で取り出す。
/// 表示名にカンマがあると分割で崩れるが、@ を含まない断片は捨てるので誤って
/// 別のアドレスにはならない。
fn addresses(header: &str) -> Vec<String> {
    header
        .split(',')
        .filter_map(|part| {
            let part = part.trim();
            let addr = match (part.rfind('<'), part.rfind('>')) {
                (Some(l), Some(r)) if l < r => &part[l + 1..r],
                _ => part,
            };
            let addr = addr.trim();
            addr.contains('@').then(|| addr.to_ascii_lowercase())
        })
        .collect()
}

/// 判定コア: メール集合をスレッドへ分割し、添字のグループとして返す。
///
/// - In-Reply-To / References で参照し合うメールを Union-Find で結合する
/// - ヘッダを持たないメールは正規化件名の一致とやり取りの相手の重なりでフォールバック結合する
/// - 各グループ内の添字は date 昇順、グループ同士は最終メールの date 降順
fn compute_thread_groups<T: ThreadSource>(items: &[T]) -> Vec<Vec<usize>> {
    let mut by_message_id: HashMap<&str, usize> = HashMap::new();
    for (i, item) in items.iter().enumerate() {
        by_message_id.insert(item.message_id(), i);
    }

    let mut thread_root: Vec<usize> = (0..items.len()).collect();

    for (i, item) in items.iter().enumerate() {
        if let Some(reply_to) = item.in_reply_to() {
            if let Some(&parent_idx) = by_message_id.get(reply_to) {
                union(&mut thread_root, i, parent_idx);
            }
        }
        if let Some(refs) = item.references() {
            for ref_id in refs.split_whitespace() {
                if let Some(&ref_idx) = by_message_id.get(ref_id) {
                    union(&mut thread_root, i, ref_idx);
                }
            }
        }
    }

    // 件名フォールバック: ヘッダ（In-Reply-To/References）を持たないメールを、
    // 同じ正規化件名で、やり取りの相手が重なる先行メールのうち最初のものと結合する。
    // 照合先はヘッダの有無を問わない。件名が無い（空・"(no subject)"）メールは
    // 話題の手がかりにならないので対象外。
    // 「やり取りの相手が重なる」は、送信者が同じで宛先が 1 人以上重なるか、互いの送信者が
    // 相手の宛先に入っていること。「送受信者が 1 人でも重なる」にしないのは、受信メールの
    // 宛先には必ず自分が入り、別々の送信者からの同じ件名が全部つながってしまうため
    // （自分のアドレスはこのモジュールでは分からない）。
    // どちらも（件名, 送信者, 宛先の 1 人）→ 初出添字の索引で引けるので、同じ件名の
    // 先行メールを総当たりしない。
    let normalized: Vec<String> = items
        .iter()
        .map(|m| normalize_subject(m.subject()))
        .collect();
    let correspondents: Vec<Correspondents> = items.iter().map(Correspondents::of).collect();
    let mut first_by_key: HashMap<(&str, &str, &str), usize> = HashMap::new();
    for i in 0..items.len() {
        let subject = normalized[i].as_str();
        let Some(sender) = correspondents[i].from.as_deref() else {
            continue;
        };
        if !has_fallback_subject(subject) {
            continue;
        }
        let recipients = &correspondents[i].recipients;
        if items[i].in_reply_to().is_none() && items[i].references().is_none() {
            let matched = recipients
                .iter()
                .flat_map(|r| {
                    [
                        // 同じ送信者から、同じ人を含む宛先へ
                        first_by_key.get(&(subject, sender, r.as_str())),
                        // 宛先の 1 人が送信者で、こちらの送信者を宛先に含む（往復）
                        first_by_key.get(&(subject, r.as_str(), sender)),
                    ]
                })
                .flatten()
                .min()
                .copied();
            if let Some(j) = matched {
                union(&mut thread_root, i, j);
            }
        }
        for r in recipients {
            first_by_key
                .entry((subject, sender, r.as_str()))
                .or_insert(i);
        }
    }

    let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..items.len() {
        let root = find_root(&thread_root, i);
        groups.entry(root).or_default().push(i);
    }

    let mut result: Vec<Vec<usize>> = groups.into_values().collect();
    for indices in &mut result {
        indices.sort_by(|&a, &b| items[a].date().cmp(items[b].date()));
    }
    // グループ同士は最終メール（グループ末尾）の date 降順
    result.sort_by(|a, b| {
        let last_a = a.last().map(|&i| items[i].date()).unwrap_or_default();
        let last_b = b.last().map(|&i| items[i].date()).unwrap_or_default();
        last_b.cmp(last_a)
    });
    result
}

/// i の根と j の根を結合する（i 側の根を j 側の根へ付け替える）。
fn union(thread_root: &mut [usize], i: usize, j: usize) {
    let root_i = find_root(thread_root, i);
    let root_j = find_root(thread_root, j);
    if root_i != root_j {
        thread_root[root_i] = root_j;
    }
}

fn find_root(roots: &[usize], mut i: usize) -> usize {
    while roots[i] != i {
        i = roots[i];
    }
    i
}

/// メール集合をスレッドへ分割する。判定は `compute_thread_groups` に委譲し、
/// ここでは UI 表示用の `Thread`（件名・最終日時・参加者一覧）へ組み立てる。
///
/// 所有権を取り、メールをクローンせずにスレッドへ移動する。借用スライスしか
/// 持てない呼び出し側には `db::mails::build_threads`（互換ラッパー）がある。
pub fn build_threads(mails: Vec<Mail>) -> Vec<Thread> {
    let groups = compute_thread_groups(&mails);
    // 添字グループに従って Vec から所有権ごと取り出す（グループは互いに素なので
    // 各スロットはちょうど1回だけ take される）
    let mut slots: Vec<Option<Mail>> = mails.into_iter().map(Some).collect();
    groups
        .into_iter()
        .map(|indices| {
            let thread_mails: Vec<Mail> = indices.iter().filter_map(|&i| slots[i].take()).collect();
            let from_addrs: Vec<String> = thread_mails
                .iter()
                .map(|m| m.from_addr.clone())
                .collect::<std::collections::HashSet<_>>()
                .into_iter()
                .collect();
            let last_date = thread_mails
                .last()
                .map(|m| m.date.clone())
                .unwrap_or_default();
            let subject = thread_mails
                .first()
                .map(|m| m.subject.clone())
                .unwrap_or_default();
            let thread_id = thread_mails
                .first()
                .map(|m| m.message_id.clone())
                .unwrap_or_default();
            Thread {
                thread_id,
                subject,
                last_date,
                mail_count: thread_mails.len(),
                from_addrs,
                mails: thread_mails,
                projects: Vec::new(),
            }
        })
        .collect()
}

/// 軽量メタをスレッドに分割し、スレッドごとのメールID集合を返す。
/// 判定は `compute_thread_groups`（`build_threads` と同一のコア）に委譲する。
pub fn group_mail_ids_into_threads(metas: &[ThreadMailMeta]) -> Vec<Vec<String>> {
    compute_thread_groups(metas)
        .into_iter()
        .map(|indices| indices.into_iter().map(|i| metas[i].id.clone()).collect())
        .collect()
}

fn normalize_subject(subject: &str) -> String {
    let mut s = subject.trim();
    loop {
        let lower = s.to_lowercase();
        if lower.starts_with("re:") || lower.starts_with("fw:") {
            s = s[3..].trim_start();
        } else if lower.starts_with("fwd:") {
            s = s[4..].trim_start();
        } else {
            break;
        }
    }
    s.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::make_mail;

    #[test]
    fn test_sender_address_of_received_mail_is_never_a_decoy() {
        // From を偽装せず（実際のドメインは attacker.com のまま）別人に見せる書き方
        for from in [
            r#""x, victim@a.com, y" <evil@attacker.com>"#,
            r#""<victim@a.com>" <evil@attacker.com>"#,
            r#""<victim@a.com>"@attacker.com"#,
            r#"Name <"<victim@a.com>"@attacker.com>"#,
            r#"Name <"x <victim@a.com>"@attacker.com>"#,
            r#"<victim@a.com>@attacker.com"#,
            "evil@attacker.com (<victim@a.com>)",
            "=?utf-8?q?=3Cvictim=40a=2Ecom=3E?= <evil@attacker.com>",
        ] {
            let raw = format!("From: {from}\r\nTo: me@b.com\r\nSubject: s\r\n\r\nbody");
            let mail = crate::mail_sync::mime_parser::parse_mime(
                raw.as_bytes(),
                "acc1",
                "INBOX",
                1,
                false,
                false,
                None,
            )
            .unwrap();
            let sender = sender_address(&mail.from_addr);
            assert_ne!(
                sender.as_deref(),
                Some("victim@a.com"),
                "{from} → {}",
                mail.from_addr
            );
        }
    }

    #[test]
    fn test_sender_address_ignores_addresses_in_display_name() {
        for (header, expected) in [
            ("Real@B.com", Some("real@b.com")),
            ("Name <real@b.com>", Some("real@b.com")),
            (r#""Doe, \"J\" (x)" <real@b.com>"#, Some("real@b.com")),
            (r#""x, victim@a.com, y" <real@b.com>"#, Some("real@b.com")),
            (r#""<victim@a.com>" <real@b.com>"#, Some("real@b.com")),
            ("", None),
        ] {
            assert_eq!(sender_address(header).as_deref(), expected, "{header}");
        }
    }

    #[test]
    fn test_build_threads_by_in_reply_to() {
        let m1 = make_mail("m1", "<msg1@ex.com>", "Hello", "2026-04-13T10:00:00");
        let mut m2 = make_mail("m2", "<msg2@ex.com>", "Re: Hello", "2026-04-13T11:00:00");
        m2.in_reply_to = Some("<msg1@ex.com>".into());
        let threads = build_threads(vec![m1, m2]);
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].mail_count, 2);
    }

    #[test]
    fn test_build_threads_by_references() {
        let m1 = make_mail("m1", "<msg1@ex.com>", "Topic", "2026-04-13T10:00:00");
        let mut m2 = make_mail("m2", "<msg2@ex.com>", "Re: Topic", "2026-04-13T11:00:00");
        m2.references = Some("<msg1@ex.com>".into());
        let mut m3 = make_mail(
            "m3",
            "<msg3@ex.com>",
            "Re: Re: Topic",
            "2026-04-13T12:00:00",
        );
        m3.references = Some("<msg1@ex.com> <msg2@ex.com>".into());
        let threads = build_threads(vec![m1, m2, m3]);
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].mail_count, 3);
    }

    #[test]
    fn test_build_threads_subject_fallback() {
        let m1 = make_mail("m1", "<msg1@ex.com>", "見積もりの件", "2026-04-13T10:00:00");
        let m2 = make_mail(
            "m2",
            "<msg2@ex.com>",
            "Re: 見積もりの件",
            "2026-04-13T11:00:00",
        );
        let threads = build_threads(vec![m1, m2]);
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].mail_count, 2);
    }

    #[test]
    fn test_build_threads_separate() {
        let m1 = make_mail("m1", "<msg1@ex.com>", "Topic A", "2026-04-13T10:00:00");
        let m2 = make_mail("m2", "<msg2@ex.com>", "Topic B", "2026-04-13T11:00:00");
        let threads = build_threads(vec![m1, m2]);
        assert_eq!(threads.len(), 2);
    }

    #[test]
    fn test_normalize_subject() {
        assert_eq!(normalize_subject("Re: Hello"), "hello");
        assert_eq!(normalize_subject("Fwd: Re: Hello"), "hello");
        assert_eq!(normalize_subject("FW: Hello"), "hello");
        assert_eq!(normalize_subject("Hello"), "hello");
    }

    #[test]
    fn test_build_threads_empty() {
        let threads = build_threads(vec![]);
        assert!(threads.is_empty());
    }

    #[test]
    fn test_build_threads_single_mail() {
        let m1 = make_mail("m1", "<msg1@ex.com>", "Solo", "2026-04-13T10:00:00");
        let threads = build_threads(vec![m1]);
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].mail_count, 1);
        assert_eq!(threads[0].subject, "Solo");
    }

    #[test]
    fn test_build_threads_sorted_by_last_date_desc() {
        let m1 = make_mail("m1", "<msg1@ex.com>", "Old Topic", "2026-04-10T10:00:00");
        let m2 = make_mail("m2", "<msg2@ex.com>", "New Topic", "2026-04-13T10:00:00");
        let threads = build_threads(vec![m1, m2]);
        assert_eq!(threads.len(), 2);
        assert_eq!(threads[0].subject, "New Topic");
        assert_eq!(threads[1].subject, "Old Topic");
    }

    #[test]
    fn test_build_threads_fw_prefix_groups() {
        let m1 = make_mail("m1", "<msg1@ex.com>", "案件の件", "2026-04-13T10:00:00");
        let m2 = make_mail("m2", "<msg2@ex.com>", "Fw: 案件の件", "2026-04-13T11:00:00");
        let threads = build_threads(vec![m1, m2]);
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].mail_count, 2);
    }

    #[test]
    fn test_build_threads_fwd_prefix_groups() {
        let m1 = make_mail("m1", "<msg1@ex.com>", "Report", "2026-04-13T10:00:00");
        let m2 = make_mail("m2", "<msg2@ex.com>", "Fwd: Report", "2026-04-13T11:00:00");
        let threads = build_threads(vec![m1, m2]);
        assert_eq!(threads.len(), 1);
    }

    #[test]
    fn test_build_threads_deep_chain() {
        let m1 = make_mail("m1", "<msg1@ex.com>", "Topic", "2026-04-13T10:00:00");
        let mut m2 = make_mail("m2", "<msg2@ex.com>", "Re: Topic", "2026-04-13T11:00:00");
        m2.in_reply_to = Some("<msg1@ex.com>".into());
        let mut m3 = make_mail(
            "m3",
            "<msg3@ex.com>",
            "Re: Re: Topic",
            "2026-04-13T12:00:00",
        );
        m3.in_reply_to = Some("<msg2@ex.com>".into());
        let mut m4 = make_mail(
            "m4",
            "<msg4@ex.com>",
            "Re: Re: Re: Topic",
            "2026-04-13T13:00:00",
        );
        m4.in_reply_to = Some("<msg3@ex.com>".into());
        let threads = build_threads(vec![m1, m2, m3, m4]);
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].mail_count, 4);
    }

    #[test]
    fn test_build_threads_from_addrs_deduplication() {
        let mut m1 = make_mail("m1", "<msg1@ex.com>", "Topic", "2026-04-13T10:00:00");
        m1.from_addr = "alice@example.com".into();
        let mut m2 = make_mail("m2", "<msg2@ex.com>", "Re: Topic", "2026-04-13T11:00:00");
        m2.from_addr = "alice@example.com".into();
        m2.in_reply_to = Some("<msg1@ex.com>".into());
        let threads = build_threads(vec![m1, m2]);
        assert_eq!(threads[0].from_addrs.len(), 1);
    }

    #[test]
    fn test_build_threads_subject_grouping_skipped_when_has_references() {
        let m1 = make_mail("m1", "<msg1@ex.com>", "Same Subject", "2026-04-13T10:00:00");
        let mut m2 = make_mail("m2", "<msg2@ex.com>", "Same Subject", "2026-04-13T11:00:00");
        m2.references = Some("<nonexistent@ex.com>".into());
        let threads = build_threads(vec![m1, m2]);
        assert_eq!(threads.len(), 2);
    }

    #[test]
    fn test_build_threads_subject_fallback_joins_first_match() {
        // 件名フォールバックは「最初に同じ正規化件名が現れたメール」と結合する。
        // ヘッダなしの同名メールが3通あっても推移的に1スレッドへまとまる
        let m1 = make_mail("m1", "<msg1@ex.com>", "Topic", "2026-04-13T10:00:00");
        let m2 = make_mail("m2", "<msg2@ex.com>", "Re: Topic", "2026-04-13T11:00:00");
        let m3 = make_mail("m3", "<msg3@ex.com>", "Fwd: Topic", "2026-04-13T12:00:00");
        let threads = build_threads(vec![m1, m2, m3]);
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].mail_count, 3);
    }

    #[test]
    fn test_build_threads_headered_mail_seeds_subject_fallback() {
        // References を持つメールが先行する場合でも、後続のヘッダなしメールは
        // 件名フォールバックでそのメールと結合できる（フォールバックの照合先は
        // ヘッダの有無を問わない）
        let mut m1 = make_mail("m1", "<msg1@ex.com>", "Topic", "2026-04-13T10:00:00");
        m1.references = Some("<nonexistent@ex.com>".into());
        let m2 = make_mail("m2", "<msg2@ex.com>", "Re: Topic", "2026-04-13T11:00:00");
        let threads = build_threads(vec![m1, m2]);
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].mail_count, 2);
    }

    /// テスト補助: 送受信者を指定したヘッダなしメール
    fn mail_between(id: &str, subject: &str, from: &str, to: &str) -> Mail {
        let mut m = make_mail(
            id,
            &format!("<{id}@ex.com>"),
            subject,
            "2026-04-13T10:00:00",
        );
        m.from_addr = from.into();
        m.to_addr = to.into();
        m
    }

    #[test]
    fn test_subject_fallback_skips_missing_and_empty_subjects() {
        // Subject ヘッダの無いメールは "(no subject)" で保存される。件名が無いことは
        // 同じ話題の手がかりにならないので、同じ相手からでも結合しない
        for subject in ["(no subject)", "", "Re: "] {
            let m1 = mail_between("m1", subject, "a@ex.com", "me@ex.com");
            let m2 = mail_between("m2", subject, "a@ex.com", "me@ex.com");
            assert_eq!(build_threads(vec![m1, m2]).len(), 2, "{subject:?}");
        }
    }

    #[test]
    fn test_subject_fallback_requires_correspondents_to_overlap() {
        // 同じ汎用件名でも、別々の送信者から自分宛てに届いたメールは結合しない
        let m1 = mail_between("m1", "ご連絡", "a@ex.com", "me@ex.com");
        let m2 = mail_between("m2", "ご連絡", "b@ex.com", "me@ex.com");
        assert_eq!(build_threads(vec![m1, m2]).len(), 2);

        // 自分から別々の相手へ送った同じ件名も結合しない
        let m1 = mail_between("m1", "ご連絡", "me@ex.com", "a@ex.com");
        let m2 = mail_between("m2", "ご連絡", "me@ex.com", "b@ex.com");
        assert_eq!(build_threads(vec![m1, m2]).len(), 2);
    }

    #[test]
    fn test_subject_fallback_joins_same_sender_and_exchanges() {
        // 同じ送信者から同じ宛先へ（表示名や大文字小文字の違いは同じ人）
        let m1 = mail_between("m1", "見積もり", "Alice <A@ex.com>", "me@ex.com");
        let m2 = mail_between("m2", "Re: 見積もり", "a@ex.com", "Me <me@ex.com>");
        assert_eq!(build_threads(vec![m1, m2]).len(), 1);

        // やり取りの往復（互いの送信者が相手の宛先に入っている）
        let m1 = mail_between("m1", "見積もり", "a@ex.com", "me@ex.com");
        let m2 = mail_between("m2", "Re: 見積もり", "me@ex.com", "x@ex.com, a@ex.com");
        assert_eq!(build_threads(vec![m1, m2]).len(), 1);
    }

    #[test]
    fn test_normalize_subject_nested_prefixes() {
        assert_eq!(normalize_subject("Re: Fw: Re: Hello"), "hello");
        assert_eq!(normalize_subject("FW: FWD: RE: Hello"), "hello");
    }

    #[test]
    fn test_normalize_subject_case_insensitive() {
        assert_eq!(normalize_subject("RE: HELLO"), "hello");
        assert_eq!(normalize_subject("re: hello"), "hello");
    }

    #[test]
    fn test_normalize_subject_whitespace() {
        assert_eq!(normalize_subject("  Re:   Hello  "), "hello");
    }

    // --- スレッド判定用の軽量メタ（auto_follow_threads の本文ロード回避用） ---

    /// テスト補助: Mail からスレッド判定用の軽量メタを作る
    fn meta_of(m: &Mail) -> ThreadMailMeta {
        ThreadMailMeta {
            id: m.id.clone(),
            message_id: m.message_id.clone(),
            in_reply_to: m.in_reply_to.clone(),
            references: m.references.clone(),
            subject: m.subject.clone(),
            date: m.date.clone(),
            from_addr: m.from_addr.clone(),
            to_addr: m.to_addr.clone(),
            cc_addr: m.cc_addr.clone(),
        }
    }

    #[test]
    fn test_group_mail_ids_into_threads_links_replies_and_subject_fallback() {
        // In-Reply-To 結合・References 結合・件名フォールバックが
        // build_threads と同じ意味論で効くこと
        let m1 = make_mail("m1", "<msg1@ex.com>", "Topic A", "2026-04-13T10:00:00");
        let mut m2 = make_mail("m2", "<msg2@ex.com>", "Re: Topic A", "2026-04-13T11:00:00");
        m2.in_reply_to = Some("<msg1@ex.com>".into());
        let mut m3 = make_mail("m3", "<msg3@ex.com>", "Re: Topic A", "2026-04-13T12:00:00");
        m3.references = Some("<msg1@ex.com> <msg2@ex.com>".into());
        // ヘッダなし・正規化件名一致 → 件名フォールバックで m1 と同じスレッド
        let m4 = make_mail("m4", "<msg4@ex.com>", "Fwd: topic a", "2026-04-13T13:00:00");
        // 無関係なメールは独立したスレッド
        let m5 = make_mail("m5", "<msg5@ex.com>", "Unrelated", "2026-04-13T14:00:00");

        // date DESC（専用クエリと同じ順序）で渡す
        let metas: Vec<ThreadMailMeta> = [&m5, &m4, &m3, &m2, &m1]
            .iter()
            .map(|m| meta_of(m))
            .collect();
        let groups = group_mail_ids_into_threads(&metas);

        let sets: std::collections::HashSet<std::collections::BTreeSet<String>> = groups
            .into_iter()
            .map(|ids| ids.into_iter().collect())
            .collect();
        let expected: std::collections::HashSet<std::collections::BTreeSet<String>> = [
            ["m1", "m2", "m3", "m4"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            ["m5"].iter().map(|s| s.to_string()).collect(),
        ]
        .into_iter()
        .collect();
        assert_eq!(sets, expected);
    }

    #[test]
    fn test_group_mail_ids_into_threads_matches_build_threads() {
        // 回帰ガード: build_threads とスレッド分割が一致すること
        // （判定ロジックが将来分岐・重複実装されるのを検知する）
        let m1 = make_mail("m1", "<msg1@ex.com>", "Topic A", "2026-04-13T10:00:00");
        let mut m2 = make_mail("m2", "<msg2@ex.com>", "Re: Topic A", "2026-04-13T11:00:00");
        m2.in_reply_to = Some("<msg1@ex.com>".into());
        let mut m3 = make_mail("m3", "<msg3@ex.com>", "Re: Topic A", "2026-04-13T12:00:00");
        m3.references = Some("<nonexistent@ex.com> <msg2@ex.com>".into());
        let m4 = make_mail("m4", "<msg4@ex.com>", "Topic B", "2026-04-13T13:00:00");
        let m5 = make_mail("m5", "<msg5@ex.com>", "FW: topic b", "2026-04-13T14:00:00");
        let mails = vec![m5, m4, m3, m2, m1];

        let metas: Vec<ThreadMailMeta> = mails.iter().map(meta_of).collect();
        let actual: std::collections::HashSet<std::collections::BTreeSet<String>> =
            group_mail_ids_into_threads(&metas)
                .into_iter()
                .map(|ids| ids.into_iter().collect())
                .collect();
        let expected: std::collections::HashSet<std::collections::BTreeSet<String>> =
            build_threads(mails)
                .into_iter()
                .map(|t| t.mails.into_iter().map(|m| m.id).collect())
                .collect();
        assert_eq!(actual, expected);
        assert_eq!(actual.len(), 2);
    }
}
