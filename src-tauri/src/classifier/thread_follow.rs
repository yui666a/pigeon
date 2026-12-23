//! スレッド追従: 案件の決まったスレッドに届いた未分類メールを、LLM を使わずに同じ案件へ入れる。

use std::collections::{HashMap, HashSet};

use rusqlite::Connection;

use crate::classifier::service::{PendingClassifications, CONFIDENCE_AUTO_ASSIGN};
use crate::db::assignments::{
    assign_mail, get_assignment_map_by_account, get_follow_exclusions, Assignment,
};
use crate::db::{accounts, mails, projects};
use crate::error::AppError;
use crate::threading::{Correspondents, ThreadMailMeta};

/// スレッド追従の自動分類: 未分類メールのスレッド仲間が単一の案件に割り当て済みなら、
/// その案件へ自動的に追従割り当てする。スレッド仲間が複数の異なる案件に割り当てられている
/// 場合は曖昧なので追従しない。
///
/// 追従元にするのは、ユーザーが割り当てたものと、確信度が自動割り当ての閾値以上の
/// AI 割り当てだけ。要確認（⚠）の推測や、追従で入った割り当て（確信度なし）から
/// 広げると、確認を経ない推測がスレッド全体と将来の返信へ伝わる。
///
/// 追従させるのは、送信者がスレッドの既存の参加者であるメールだけ
/// （`mails_from_participants`）。それ以外は未分類に残す。案件がアーカイブ済みのときも
/// 追従させない。
///
/// 判定は `mails::build_threads` と同じロジック（In-Reply-To/References + 件名フォールバック）
/// をアカウント全フォルダのメールに対して適用する。設計:
/// docs/archive/specs/2026-07-13-thread-follow-classify-design.md
///
/// `assigned_by` は "ai"、`confidence` は None を使う（AIの意味的分類ではなく構造的な
/// 推論のため、確信度スコアを持たないことで区別する）。ユーザーの訂正判断を経由しない
/// 機械的な追従のため `correction_log` には記録しない（誤った学習信号になるのを避ける）。
///
/// 戻り値は追従割り当てしたメールIDの一覧。呼び出し側が保留中の分類提案
/// （`PendingClassifications`）の掃除などの後処理に使う。
///
/// 結果が変わるのはメールの取り込みと、割り当てか案件の構成の変更の後だけなので、その契機で
/// `follow_threads` から呼ぶ。一覧の取得では呼ばない（取得のたびに全メールを走査し、
/// 書き込みロックを取ることになる）。
pub fn auto_follow_threads(conn: &Connection, account_id: &str) -> Result<Vec<String>, AppError> {
    auto_follow_threads_except(conn, account_id, &[])
}

/// `auto_follow_threads` と同じ。ただし `except` のメールは追従させない。
fn auto_follow_threads_except(
    conn: &Connection,
    account_id: &str,
    except: &[&str],
) -> Result<Vec<String>, AppError> {
    // 読み出しは4クエリに固定する: 軽量メタ（本文カラムを読まない）・割り当てマップ・除外集合・
    // 自分のアドレス。
    // 以前は本文込み全メールのロード + メール毎の get_assignment_info 発行（N+1）だった
    let metas = mails::get_thread_metas_by_account(conn, account_id)?;
    let thread_mail_ids = mails::group_mail_ids_into_threads(&metas);
    let assigned = get_assignment_map_by_account(conn, account_id)?;
    // ユーザーが却下したメールは追従の対象外（トゥームストーン）
    let mut excluded = get_follow_exclusions(conn, account_id)?;
    excluded.extend(except.iter().map(|id| id.to_string()));
    let own_address = accounts::get_account(conn, account_id)?
        .email
        .to_ascii_lowercase();
    let metas_by_id: HashMap<&str, &ThreadMailMeta> =
        metas.iter().map(|m| (m.id.as_str(), m)).collect();

    // 追従の書き込みは1トランザクションに束ねる。本処理は契機のたびに再実行される
    // 冪等な処理のため部分成功でも次回リカバリはされるが、単一コミットにすることで
    // INSERT 毎の autocommit を避けられ、途中失敗時に「スレッドの一部だけ追従された」
    // 中途半端な状態を残さない
    let tx = conn.unchecked_transaction()?;
    let mut followed = Vec::new();
    for mail_ids in &thread_mail_ids {
        let assignments: Vec<&Assignment> =
            mail_ids.iter().filter_map(|id| assigned.get(id)).collect();
        let assigned_projects: HashSet<&String> =
            assignments.iter().map(|a| &a.project_id).collect();

        // ちょうど1件の案件に統一されているスレッドのみ追従する。
        // 0件（誰も割り当てられていない）や複数件（曖昧）は対象外。
        // 曖昧さの判定には要確認の割り当ても含める（追従元にならなくても別案件の候補）
        if assigned_projects.len() != 1 || !assignments.iter().copied().any(is_follow_source) {
            continue;
        }
        let target_project = match assigned_projects.into_iter().next() {
            Some(p) => p,
            None => continue,
        };

        // 却下済み（除外トゥームストーンあり）のメールは黙って再割り当てしない
        let thread: Vec<&ThreadMailMeta> = mail_ids
            .iter()
            .filter(|id| !excluded.contains(*id))
            .filter_map(|id| metas_by_id.get(id.as_str()).copied())
            .collect();
        // 割り当て済みのメールはスキップ（スレッドは互いに素なので先読みマップで判定できる）
        let mut to_follow = mails_from_participants(&thread, &assigned, &own_address);
        to_follow.retain(|mail_id| !assigned.contains_key(*mail_id));
        // 終わった案件へ入れると、返信が届いたことに気づけない
        if to_follow.is_empty() || projects::is_archived(&tx, target_project)? {
            continue;
        }
        for mail_id in to_follow {
            assign_mail(&tx, mail_id, target_project, "ai", None)?;
            followed.push(mail_id.to_string());
        }
    }
    tx.commit()?;
    Ok(followed)
}

/// スレッド追従を行い、追従で割り当てが確定したメールの提案を除く。
/// `except` のメールは追従させない。
pub fn follow_threads(
    conn: &Connection,
    pending: &PendingClassifications,
    account_id: &str,
    except: &[&str],
) -> Result<(), AppError> {
    auto_follow_threads_except(conn, account_id, except)?
        .iter()
        .try_for_each(|mail_id| pending.remove(mail_id))
}

/// スレッドのうち、既存の参加者が送ったメールの ID を返す。
///
/// In-Reply-To / References は送信者が自由に書けるので、スレッドにつながっただけでは
/// やり取りの相手とみなせない。参加者は、自分と、追従元のメールの送受信者から始め、
/// 参加者が送ったメールの宛先を加えて広げる（途中で CC に加わった人の返信も追従させる）。
/// スレッド内の全メールの送受信者を参加者としないのは、部外者の 1 通目が、同じ人の
/// 2 通目を参加者にしてしまうため。追従済みのメールも、送信者を確かめてから使う。
fn mails_from_participants<'a>(
    thread: &[&'a ThreadMailMeta],
    assigned: &HashMap<String, Assignment>,
    own_address: &str,
) -> Vec<&'a str> {
    let mut participants = HashSet::from([own_address.to_string()]);
    let mut rest = Vec::new();
    for meta in thread {
        let people = Correspondents::of(*meta);
        if assigned.get(&meta.id).is_some_and(is_follow_source) {
            participants.extend(people.from);
            participants.extend(people.recipients);
        } else {
            rest.push((meta.id.as_str(), people));
        }
    }

    // 日時は送信者が書けて順序の根拠にならないので、増えなくなるまで繰り返す
    let mut sent_by_participants = Vec::new();
    loop {
        let before = rest.len();
        rest.retain(|(id, people)| {
            let known = people
                .from
                .as_ref()
                .is_some_and(|from| participants.contains(from));
            if known {
                participants.extend(people.recipients.iter().cloned());
                sent_by_participants.push(*id);
            }
            !known
        });
        if rest.len() == before {
            return sent_by_participants;
        }
    }
}

/// 追従元にしてよい割り当てか（`auto_follow_threads` のドキュメント参照）。
fn is_follow_source(assignment: &Assignment) -> bool {
    assignment.assigned_by == "user"
        || assignment
            .confidence
            .is_some_and(|c| c >= CONFIDENCE_AUTO_ASSIGN)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::assignment_review::{move_mail_to_project, reject_classification};
    use crate::db::assignments::{get_assignment_info, get_recent_corrections};
    use crate::db::projects;
    use crate::models::mail::Mail;
    use crate::test_helpers::setup_db;
    use rusqlite::params;

    fn create_project(conn: &Connection, id: &str, account_id: &str, name: &str) {
        projects::insert_project_with_id(conn, id, account_id, name, None, None, None).unwrap();
    }

    fn make_mail(id: &str, account_id: &str, subject: &str, date: &str) -> Mail {
        let message_id = format!("<{id}@example.com>");
        let mut mail = crate::test_helpers::make_mail(id, &message_id, subject, date);
        mail.account_id = account_id.into();
        mail
    }

    fn insert_mail(conn: &Connection, mail: &Mail) {
        mails::insert_mail(conn, mail).unwrap();
    }

    #[test]
    fn test_auto_follow_assigns_reply_to_threadmates_project() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");

        let mut m1 = make_mail("m1", "acc1", "Re: Test", "2026-04-13T10:00:00");
        m1.message_id = "<m1@example.com>".into();
        let mut m2 = make_mail("m2", "acc1", "Re: Test", "2026-04-13T11:00:00");
        m2.in_reply_to = Some("<m1@example.com>".into());
        insert_mail(&conn, &m1);
        insert_mail(&conn, &m2);

        // m1 is already assigned; m2 (a reply) is unclassified
        assign_mail(&conn, "m1", "proj1", "user", Some(1.0)).unwrap();

        let followed = auto_follow_threads(&conn, "acc1").unwrap();
        assert_eq!(followed.len(), 1);

        let info = get_assignment_info(&conn, "m2").unwrap().unwrap();
        assert_eq!(info.0, "proj1");
    }

    /// m1 と、その返信 m2 を入れる。
    fn insert_reply_pair(conn: &Connection) {
        let mut m1 = make_mail("m1", "acc1", "Re: Test", "2026-04-13T10:00:00");
        m1.message_id = "<m1@example.com>".into();
        let mut m2 = make_mail("m2", "acc1", "Re: Test", "2026-04-13T11:00:00");
        m2.in_reply_to = Some("<m1@example.com>".into());
        insert_mail(conn, &m1);
        insert_mail(conn, &m2);
    }

    #[test]
    fn test_auto_follow_only_from_confirmed_or_confident_assignment() {
        // 要確認（0.4〜0.7）の AI の推測や、追従で入った割り当て（確信度なし）は
        // 追従元にしない。確認なしにスレッド全体と将来の返信へ広げない
        for (assigned_by, confidence, follows) in [
            ("ai", Some(0.55), false),
            ("ai", None, false),
            ("ai", Some(0.7), true),
            ("ai", Some(0.9), true),
            ("user", Some(1.0), true),
            ("user", None, true),
        ] {
            let conn = setup_db();
            create_project(&conn, "proj1", "acc1", "Project Alpha");
            insert_reply_pair(&conn);
            assign_mail(&conn, "m1", "proj1", assigned_by, confidence).unwrap();

            let followed = auto_follow_threads(&conn, "acc1").unwrap();

            assert_eq!(
                !followed.is_empty(),
                follows,
                "{assigned_by} {confidence:?}"
            );
        }
    }

    /// 確定済みの m1（client → 自分）のスレッドに、(id, from, to) のメールを返信として足す。
    fn confirmed_thread_with(replies: &[(&str, &str, &str)]) -> Connection {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");
        let mut m1 = make_mail("m1", "acc1", "Re: Test", "2026-04-13T10:00:00");
        m1.message_id = "<m1@example.com>".into();
        m1.from_addr = "Client <client@example.com>".into();
        insert_mail(&conn, &m1);
        assign_mail(&conn, "m1", "proj1", "user", Some(1.0)).unwrap();
        for (i, (id, from, to)) in replies.iter().enumerate() {
            let mut m = make_mail(
                id,
                "acc1",
                "Re: Test",
                &format!("2026-04-13T{}:00:00", 11 + i),
            );
            m.in_reply_to = Some("<m1@example.com>".into());
            m.from_addr = from.to_string();
            m.to_addr = to.to_string();
            insert_mail(&conn, &m);
        }
        conn
    }

    #[test]
    fn test_auto_follow_leaves_mail_from_outsider_unclassified() {
        // Message-ID を知る部外者が、返信を装って案件へ入り込めない。
        // 2 通送っても、宛先に参加者を並べても、表示名で参加者を名乗っても同じ
        let conn = confirmed_thread_with(&[
            (
                "x1",
                "evil@attacker.com",
                "client@example.com, evil@attacker.com",
            ),
            ("x2", "evil@attacker.com", "client@example.com"),
            (
                "x3",
                r#""x, client@example.com, y" <evil@attacker.com>"#,
                "client@example.com",
            ),
        ]);

        assert!(auto_follow_threads(&conn, "acc1").unwrap().is_empty());
    }

    #[test]
    fn test_auto_follow_does_not_trust_already_followed_mail_from_outsider() {
        // 判定を入れる前に追従で入った部外者のメールを、参加者の根拠にしない
        let conn = confirmed_thread_with(&[
            ("x1", "evil@attacker.com", "client@example.com"),
            ("x2", "evil@attacker.com", "client@example.com"),
        ]);
        assign_mail(&conn, "x1", "proj1", "ai", None).unwrap();

        assert!(auto_follow_threads(&conn, "acc1").unwrap().is_empty());
    }

    #[test]
    fn test_auto_follow_includes_person_added_by_participant() {
        // 参加者が宛先に加えた人の返信は追従する（日時の前後によらない）
        let conn = confirmed_thread_with(&[
            ("m2", "New <new@example.com>", "client@example.com"),
            ("m3", "CLIENT@example.com", "new@example.com"),
        ]);

        let mut followed = auto_follow_threads(&conn, "acc1").unwrap();
        followed.sort();
        assert_eq!(followed, ["m2", "m3"]);
    }

    #[test]
    fn test_auto_follow_keeps_following_person_added_by_followed_mail() {
        // 追従は契機のたびに走る。前回追従したメールで加わった人も参加者のまま
        let conn = confirmed_thread_with(&[
            ("m2", "client@example.com", "new@example.com"),
            ("m3", "new@example.com", "client@example.com"),
        ]);
        assign_mail(&conn, "m2", "proj1", "ai", None).unwrap();

        assert_eq!(auto_follow_threads(&conn, "acc1").unwrap(), ["m3"]);
    }

    #[test]
    fn test_auto_follow_ignores_people_added_by_rejected_mail() {
        // 却下したメールはこの案件のやり取りではないので、参加者を広げない
        let conn = confirmed_thread_with(&[
            ("m2", "client@example.com", "new@example.com"),
            ("m3", "new@example.com", "client@example.com"),
        ]);
        assign_mail(&conn, "m2", "proj1", "ai", None).unwrap();
        reject_classification(&conn, "m2").unwrap();

        assert!(auto_follow_threads(&conn, "acc1").unwrap().is_empty());
    }

    #[test]
    fn test_auto_follow_leaves_reply_to_archived_project_unclassified() {
        // アーカイブ済み案件に入れると、案件ツリーにも未分類にも出なくなる。
        // 祖先だけがアーカイブ済みの場合も同じ
        for archived in ["proj1", "parent"] {
            let conn = confirmed_thread_with(&[("m2", "client@example.com", "me@example.com")]);
            create_project(&conn, "parent", "acc1", "Parent");
            crate::db::projects::set_parent(&conn, "proj1", Some("parent")).unwrap();
            conn.execute(
                "UPDATE projects SET is_archived = TRUE WHERE id = ?1",
                [archived],
            )
            .unwrap();

            assert!(
                auto_follow_threads(&conn, "acc1").unwrap().is_empty(),
                "{archived}"
            );
            assert_eq!(
                crate::db::assignments::get_unclassified_mail_ids(&conn, "acc1").unwrap(),
                ["m2"]
            );
        }
    }

    #[test]
    fn test_auto_follow_includes_own_reply_to_mailing_list() {
        // メーリングリスト宛てのメールには自分のアドレスが載らない
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");
        insert_reply_pair(&conn);
        let own = accounts::get_account(&conn, "acc1").unwrap().email;
        conn.execute(
            "UPDATE mails SET from_addr = 'a@example.com', to_addr = 'list@example.com' WHERE id = 'm1'",
            [],
        )
        .unwrap();
        conn.execute("UPDATE mails SET from_addr = ?1 WHERE id = 'm2'", [own])
            .unwrap();
        assign_mail(&conn, "m1", "proj1", "user", Some(1.0)).unwrap();

        assert_eq!(auto_follow_threads(&conn, "acc1").unwrap(), ["m2"]);
    }

    #[test]
    fn test_auto_follow_skips_when_uncertain_assignment_points_elsewhere() {
        // 要確認の割り当ては追従元にならなくても、別案件の候補として曖昧さの判定に入る
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");
        create_project(&conn, "proj2", "acc1", "Project Beta");
        insert_reply_pair(&conn);
        let mut m3 = make_mail("m3", "acc1", "Re: Test", "2026-04-13T12:00:00");
        m3.in_reply_to = Some("<m1@example.com>".into());
        insert_mail(&conn, &m3);
        assign_mail(&conn, "m1", "proj1", "ai", Some(0.9)).unwrap();
        assign_mail(&conn, "m2", "proj2", "ai", Some(0.55)).unwrap();

        assert!(auto_follow_threads(&conn, "acc1").unwrap().is_empty());
    }

    #[test]
    fn test_auto_follow_continues_from_source_alongside_followed_mails() {
        // 追従元と追従済み（確信度なし）が同じ案件に混在するスレッドへ、新しい返信が追従する
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");
        insert_reply_pair(&conn);
        let mut m3 = make_mail("m3", "acc1", "Re: Test", "2026-04-13T12:00:00");
        m3.in_reply_to = Some("<m1@example.com>".into());
        insert_mail(&conn, &m3);
        assign_mail(&conn, "m1", "proj1", "user", Some(1.0)).unwrap();
        assign_mail(&conn, "m2", "proj1", "ai", None).unwrap();

        assert_eq!(
            auto_follow_threads(&conn, "acc1").unwrap(),
            vec!["m3".to_string()]
        );
    }

    #[test]
    fn test_auto_follow_skips_thread_split_across_multiple_projects() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");
        create_project(&conn, "proj2", "acc1", "Project Beta");

        let mut m1 = make_mail("m1", "acc1", "Re: Test", "2026-04-13T10:00:00");
        m1.message_id = "<m1@example.com>".into();
        let mut m2 = make_mail("m2", "acc1", "Re: Test", "2026-04-13T11:00:00");
        m2.in_reply_to = Some("<m1@example.com>".into());
        let mut m3 = make_mail("m3", "acc1", "Re: Test", "2026-04-13T12:00:00");
        m3.in_reply_to = Some("<m1@example.com>".into());
        insert_mail(&conn, &m1);
        insert_mail(&conn, &m2);
        insert_mail(&conn, &m3);

        // Threadmates disagree on the project — ambiguous, m3 should stay unclassified
        assign_mail(&conn, "m1", "proj1", "user", Some(1.0)).unwrap();
        assign_mail(&conn, "m2", "proj2", "user", Some(1.0)).unwrap();

        let followed = auto_follow_threads(&conn, "acc1").unwrap();
        assert!(followed.is_empty());

        let info = get_assignment_info(&conn, "m3").unwrap();
        assert!(info.is_none(), "曖昧なスレッドは未分類のまま");
    }

    #[test]
    fn test_auto_follow_noop_when_no_threadmate_assigned() {
        let conn = setup_db();

        let mut m1 = make_mail("m1", "acc1", "Re: Test", "2026-04-13T10:00:00");
        m1.message_id = "<m1@example.com>".into();
        let mut m2 = make_mail("m2", "acc1", "Re: Test", "2026-04-13T11:00:00");
        m2.in_reply_to = Some("<m1@example.com>".into());
        insert_mail(&conn, &m1);
        insert_mail(&conn, &m2);

        let followed = auto_follow_threads(&conn, "acc1").unwrap();
        assert!(followed.is_empty());
        assert!(get_assignment_info(&conn, "m1").unwrap().is_none());
        assert!(get_assignment_info(&conn, "m2").unwrap().is_none());
    }

    #[test]
    fn test_auto_follow_does_not_affect_unrelated_threads() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");

        let mut m1 = make_mail("m1", "acc1", "Re: Test", "2026-04-13T10:00:00");
        m1.message_id = "<m1@example.com>".into();
        let mut m2 = make_mail("m2", "acc1", "Re: Test", "2026-04-13T11:00:00");
        m2.in_reply_to = Some("<m1@example.com>".into());
        // Unrelated thread, unassigned throughout
        let m3 = make_mail("m3", "acc1", "Totally Unrelated", "2026-04-13T09:00:00");
        insert_mail(&conn, &m1);
        insert_mail(&conn, &m2);
        insert_mail(&conn, &m3);

        assign_mail(&conn, "m1", "proj1", "user", Some(1.0)).unwrap();

        let followed = auto_follow_threads(&conn, "acc1").unwrap();
        assert_eq!(followed.len(), 1);
        assert!(
            get_assignment_info(&conn, "m3").unwrap().is_none(),
            "無関係なスレッドは影響を受けない"
        );
    }

    #[test]
    fn test_auto_follow_does_not_write_correction_log() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");

        let mut m1 = make_mail("m1", "acc1", "Re: Test", "2026-04-13T10:00:00");
        m1.message_id = "<m1@example.com>".into();
        let mut m2 = make_mail("m2", "acc1", "Re: Test", "2026-04-13T11:00:00");
        m2.in_reply_to = Some("<m1@example.com>".into());
        insert_mail(&conn, &m1);
        insert_mail(&conn, &m2);
        assign_mail(&conn, "m1", "proj1", "user", Some(1.0)).unwrap();

        auto_follow_threads(&conn, "acc1").unwrap();

        let corrections = get_recent_corrections(&conn, "acc1", 20).unwrap();
        assert!(
            corrections.is_empty(),
            "スレッド追従はユーザー訂正ではないのでcorrection_logに書かない"
        );
    }

    #[test]
    fn test_auto_follow_uses_ai_assigned_by_with_no_confidence() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");

        let mut m1 = make_mail("m1", "acc1", "Re: Test", "2026-04-13T10:00:00");
        m1.message_id = "<m1@example.com>".into();
        let mut m2 = make_mail("m2", "acc1", "Re: Test", "2026-04-13T11:00:00");
        m2.in_reply_to = Some("<m1@example.com>".into());
        insert_mail(&conn, &m1);
        insert_mail(&conn, &m2);
        assign_mail(&conn, "m1", "proj1", "user", Some(1.0)).unwrap();

        auto_follow_threads(&conn, "acc1").unwrap();

        let info = get_assignment_info(&conn, "m2").unwrap().unwrap();
        assert_eq!(info.1, "ai");
        assert!(info.2.is_none(), "AI分類の確信度スコアと区別するためNone");
    }

    #[test]
    fn test_auto_follow_rolls_back_all_assignments_on_failure() {
        // 追従の書き込みは1トランザクション。途中で失敗したら、それまでに書き込んだ
        // 追従割り当てもロールバックされ「一部だけ追従された」状態を残さないこと
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");

        let mut m1 = make_mail("m1", "acc1", "Re: Test", "2026-04-13T10:00:00");
        m1.message_id = "<m1@example.com>".into();
        let mut m2 = make_mail("m2", "acc1", "Re: Test", "2026-04-13T11:00:00");
        m2.in_reply_to = Some("<m1@example.com>".into());
        let mut m3 = make_mail("m3", "acc1", "Re: Test", "2026-04-13T12:00:00");
        m3.in_reply_to = Some("<m1@example.com>".into());
        insert_mail(&conn, &m1);
        insert_mail(&conn, &m2);
        insert_mail(&conn, &m3);
        assign_mail(&conn, "m1", "proj1", "user", Some(1.0)).unwrap();

        // 失敗注入: スレッド内で最後に書き込まれる m3（date 最新）の INSERT だけ失敗させる。
        // これにより先行する m2 の INSERT は成功した後に失敗が起きる
        conn.execute_batch(
            "CREATE TRIGGER fail_follow_insert BEFORE INSERT ON mail_project_assignments
             WHEN NEW.mail_id = 'm3'
             BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
        )
        .unwrap();

        let result = auto_follow_threads(&conn, "acc1");
        assert!(result.is_err(), "注入した失敗がエラーとして伝播する");
        assert!(
            get_assignment_info(&conn, "m2").unwrap().is_none(),
            "先に書き込まれた m2 の追従もロールバックされる"
        );
        assert!(get_assignment_info(&conn, "m3").unwrap().is_none());
        assert!(
            get_assignment_info(&conn, "m1").unwrap().is_some(),
            "既存の割り当ては影響を受けない"
        );
    }

    /// m1 割り当て済みスレッドの返信 m2 を追従 → 却下 → 再び一覧を開いても
    /// 追従で黙って復活しないこと
    #[test]
    fn test_auto_follow_does_not_revive_rejected_mail() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");

        let mut m1 = make_mail("m1", "acc1", "Re: Test", "2026-04-13T10:00:00");
        m1.message_id = "<m1@example.com>".into();
        let mut m2 = make_mail("m2", "acc1", "Re: Test", "2026-04-13T11:00:00");
        m2.in_reply_to = Some("<m1@example.com>".into());
        insert_mail(&conn, &m1);
        insert_mail(&conn, &m2);
        assign_mail(&conn, "m1", "proj1", "user", Some(1.0)).unwrap();

        // 1回目の追従で m2 が proj1 に入る
        assert_eq!(auto_follow_threads(&conn, "acc1").unwrap().len(), 1);
        assert!(get_assignment_info(&conn, "m2").unwrap().is_some());

        // ユーザーが m2 を却下（割り当て解除 + 除外トゥームストーン）
        reject_classification(&conn, "m2").unwrap();
        assert!(get_assignment_info(&conn, "m2").unwrap().is_none());

        // 一覧を開き直しても（＝再度追従を走らせても）m2 は復活しない
        assert_eq!(
            auto_follow_threads(&conn, "acc1").unwrap().len(),
            0,
            "却下したメールはスレッド追従で再割り当てされない"
        );
        assert!(
            get_assignment_info(&conn, "m2").unwrap().is_none(),
            "却下の意思が自動処理で黙って取り消されてはならない"
        );
    }

    /// 却下後もユーザーが手動で（move_mail_to_project）同じ案件へ割り当て直すのは許される
    #[test]
    fn test_manual_assign_after_reject_is_allowed() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");

        let mut m1 = make_mail("m1", "acc1", "Re: Test", "2026-04-13T10:00:00");
        m1.message_id = "<m1@example.com>".into();
        let mut m2 = make_mail("m2", "acc1", "Re: Test", "2026-04-13T11:00:00");
        m2.in_reply_to = Some("<m1@example.com>".into());
        insert_mail(&conn, &m1);
        insert_mail(&conn, &m2);
        assign_mail(&conn, "m1", "proj1", "user", Some(1.0)).unwrap();
        auto_follow_threads(&conn, "acc1").unwrap();
        reject_classification(&conn, "m2").unwrap();

        // ユーザーが手動で割り当て直す（D&D 相当）
        move_mail_to_project(&conn, "m2", "proj1").unwrap();
        let info = get_assignment_info(&conn, "m2").unwrap().unwrap();
        assert_eq!(info.0, "proj1", "手動割り当ては却下後も可能");
    }

    /// 手動で割り当て直すと除外トゥームストーンが解除され、以後は追従が再び有効になること
    #[test]
    fn test_manual_assign_clears_exclusion_and_reenables_follow() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");

        let mut m1 = make_mail("m1", "acc1", "Re: Test", "2026-04-13T10:00:00");
        m1.message_id = "<m1@example.com>".into();
        let mut m2 = make_mail("m2", "acc1", "Re: Test", "2026-04-13T11:00:00");
        m2.in_reply_to = Some("<m1@example.com>".into());
        insert_mail(&conn, &m1);
        insert_mail(&conn, &m2);
        assign_mail(&conn, "m1", "proj1", "user", Some(1.0)).unwrap();

        auto_follow_threads(&conn, "acc1").unwrap();
        reject_classification(&conn, "m2").unwrap();
        assert!(is_follow_excluded(&conn, "m2"), "却下で除外が付く");

        // ユーザーが気を変えて m2 を手動割り当て → 除外解除
        move_mail_to_project(&conn, "m2", "proj1").unwrap();
        assert!(
            !is_follow_excluded(&conn, "m2"),
            "手動割り当てで除外トゥームストーンが解除される（以後は追従の対象に戻る）"
        );
    }

    /// 追従で割り当てが確定したメールの、新規案件の提案は不要になる
    #[test]
    fn test_follow_threads_drops_proposals_of_followed_mails() {
        use crate::models::classifier::{ClassifyAction, ClassifyResult};

        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");
        insert_reply_pair(&conn);
        assign_mail(&conn, "m1", "proj1", "user", Some(1.0)).unwrap();
        let pending = PendingClassifications::new();
        let proposal = ClassifyResult {
            action: ClassifyAction::Create {
                project_name: "Suggested".into(),
                description: "desc".into(),
                parent_project_id: None,
            },
            confidence: 0.8,
            reason: "test".into(),
        };
        pending.insert("m2".into(), proposal).unwrap();

        follow_threads(&conn, &pending, "acc1", &[]).unwrap();

        assert_eq!(
            get_assignment_info(&conn, "m2").unwrap().unwrap().0,
            "proj1"
        );
        assert!(!pending.contains("m2").unwrap());
    }

    #[test]
    fn test_follow_threads_leaves_the_excepted_mail_unclassified() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");
        insert_reply_pair(&conn);
        let mut m3 = make_mail("m3", "acc1", "Re: Test", "2026-04-13T12:00:00");
        m3.in_reply_to = Some("<m1@example.com>".into());
        insert_mail(&conn, &m3);
        assign_mail(&conn, "m1", "proj1", "user", Some(1.0)).unwrap();
        let pending = crate::classifier::service::PendingClassifications::new();

        follow_threads(&conn, &pending, "acc1", &["m2"]).unwrap();

        assert!(get_assignment_info(&conn, "m2").unwrap().is_none());
        assert_eq!(
            get_assignment_info(&conn, "m3").unwrap().unwrap().0,
            "proj1"
        );
    }

    /// テスト補助: メールが追従除外トゥームストーンに載っているか
    fn is_follow_excluded(conn: &Connection, mail_id: &str) -> bool {
        conn.query_row(
            "SELECT COUNT(*) > 0 FROM follow_exclusions WHERE mail_id = ?1",
            params![mail_id],
            |row| row.get(0),
        )
        .unwrap()
    }
}
