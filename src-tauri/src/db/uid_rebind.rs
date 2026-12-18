//! UIDVALIDITY が変わったフォルダの uid の付け直し（ADR 0005 決定 2）。
//!
//! Sent の `upsert_sent_mail` を流用しないのは、あちらが確定済みの行も message_id で
//! 突き合わせるため。受信メールでは同じ Message-ID の別の 1 通（ML と直送の二重受信など）が
//! 普通にあり、確定済みの行の uid を掛け替えると 2 通目が取り込まれない。

use crate::db::mails::insert_mail;
use crate::db::sent_sync::{confirm_uid, find_uid_occupant, relocate_provisional_uid};
use crate::error::AppError;
use crate::models::mail::Mail;
use rusqlite::{params, Connection, OptionalExtension};

/// サーバーから取得した `mail`（実 uid）を取り込む。uid 未確定の行に同じ message_id が
/// あればその行の uid を確定させ（行は残るので案件割り当ては維持される）、無ければ挿入する。
/// 新規に挿入したら true。
pub fn insert_or_rebind_mail(conn: &Connection, mail: &Mail) -> Result<bool, AppError> {
    crate::db::tx::with_tx(conn, |conn| {
        let occupant = find_uid_occupant(conn, &mail.account_id, &mail.folder, mail.uid)?;
        if let Some((_, occupant_message_id, true)) = &occupant {
            // 同じ message_id なら現在の UID 体系で取り込み済み。違えば行を壊さず残す
            if *occupant_message_id != mail.message_id {
                eprintln!(
                    "[warn] {} uid {} occupied by different message ({}); skipping import of {}",
                    mail.folder, mail.uid, occupant_message_id, mail.message_id
                );
            }
            return Ok(false);
        }
        let target = find_unconfirmed_by_message_id(conn, mail)?;
        if let Some((occupant_id, _, _)) = occupant {
            if target.as_ref() != Some(&occupant_id) {
                relocate_provisional_uid(conn, &occupant_id)?;
            }
        }
        match target {
            Some(id) => {
                confirm_uid(conn, &id, mail.uid)?;
                Ok(false)
            }
            None => insert_mail(conn, mail),
        }
    })
}

/// 同じ message_id の未確定行が複数あれば uid の小さい順に割り当てる。
/// 差分同期も uid の昇順で届くので、元の並びと対応する。
fn find_unconfirmed_by_message_id(
    conn: &Connection,
    mail: &Mail,
) -> Result<Option<String>, AppError> {
    Ok(conn
        .query_row(
            "SELECT id FROM mails
              WHERE account_id = ?1 AND folder = ?2 AND message_id = ?3 AND uid_confirmed = 0
              ORDER BY uid LIMIT 1",
            params![mail.account_id, mail.folder, mail.message_id],
            |row| row.get(0),
        )
        .optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::mails::{apply_uid_validity, get_mail_by_id};
    use crate::db::{assignments, projects};
    use crate::models::project::CreateProjectRequest;
    use crate::test_helpers::{get_mails_by_account, make_mail, setup_db};

    fn inbox_mail(id: &str, message_id: &str, uid: u32) -> Mail {
        let mut mail = make_mail(id, message_id, "S", "2026-07-12T10:00:00Z");
        mail.uid = uid;
        mail
    }

    /// UIDVALIDITY が変わり、保存済みの行の uid が未確定になった状態にする
    fn reset_uid_validity(conn: &Connection) {
        apply_uid_validity(conn, "acc1", "INBOX", 100).unwrap();
        assert!(apply_uid_validity(conn, "acc1", "INBOX", 200).unwrap());
    }

    #[test]
    fn test_rebind_after_uid_validity_change_keeps_project_assignment() {
        let conn = setup_db();
        insert_mail(&conn, &inbox_mail("m1", "<m1@e>", 900)).unwrap();
        let project = projects::insert_project(
            &conn,
            &CreateProjectRequest {
                account_id: "acc1".into(),
                name: "P".into(),
                description: None,
                color: None,
                parent_id: None,
            },
        )
        .unwrap();
        assignments::assign_mail(&conn, "m1", &project.id, "user", None).unwrap();
        reset_uid_validity(&conn);

        assert!(!insert_or_rebind_mail(&conn, &inbox_mail("new", "<m1@e>", 3)).unwrap());

        let rows = get_mails_by_account(&conn, "acc1", "INBOX").unwrap();
        assert_eq!(rows.len(), 1, "同じメールの行は増えない");
        let mail = get_mail_by_id(&conn, "m1").unwrap();
        assert_eq!((mail.uid, mail.uid_confirmed), (3, true));
        let assigned: String = conn
            .query_row(
                "SELECT project_id FROM mail_project_assignments WHERE mail_id = 'm1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(assigned, project.id);
    }

    #[test]
    fn test_second_copy_with_the_same_message_id_is_imported_as_its_own_row() {
        let conn = setup_db();
        insert_mail(&conn, &inbox_mail("m1", "<dup@e>", 5)).unwrap();

        assert!(insert_or_rebind_mail(&conn, &inbox_mail("m2", "<dup@e>", 6)).unwrap());

        assert_eq!(get_mail_by_id(&conn, "m1").unwrap().uid, 5);
        assert_eq!(get_mail_by_id(&conn, "m2").unwrap().uid, 6);
    }

    #[test]
    fn test_two_copies_with_the_same_message_id_are_rebound_one_to_one() {
        let conn = setup_db();
        insert_mail(&conn, &inbox_mail("m1", "<dup@e>", 50)).unwrap();
        insert_mail(&conn, &inbox_mail("m2", "<dup@e>", 60)).unwrap();
        reset_uid_validity(&conn);

        assert!(!insert_or_rebind_mail(&conn, &inbox_mail("n1", "<dup@e>", 1)).unwrap());
        assert!(!insert_or_rebind_mail(&conn, &inbox_mail("n2", "<dup@e>", 2)).unwrap());

        assert_eq!(get_mail_by_id(&conn, "m1").unwrap().uid, 1);
        assert_eq!(get_mail_by_id(&conn, "m2").unwrap().uid, 2);
    }

    #[test]
    fn test_new_uid_held_by_a_stale_row_is_freed_for_the_server_mail() {
        // 新しい体系の uid 5 は別のメール。古い uid 5 の行が塞いでいても取り込む
        let conn = setup_db();
        insert_mail(&conn, &inbox_mail("stale", "<stale@e>", 5)).unwrap();
        reset_uid_validity(&conn);

        assert!(insert_or_rebind_mail(&conn, &inbox_mail("new", "<new@e>", 5)).unwrap());

        assert_eq!(get_mail_by_id(&conn, "new").unwrap().uid, 5);
        let stale = get_mail_by_id(&conn, "stale").unwrap();
        assert!(!stale.uid_confirmed);
        assert_ne!(stale.uid, 5);
    }

    #[test]
    fn test_confirmed_row_of_another_mail_is_not_overwritten() {
        let conn = setup_db();
        insert_mail(&conn, &inbox_mail("m1", "<m1@e>", 5)).unwrap();

        assert!(!insert_or_rebind_mail(&conn, &inbox_mail("m2", "<m2@e>", 5)).unwrap());

        let kept = get_mail_by_id(&conn, "m1").unwrap();
        assert_eq!((kept.uid, kept.uid_confirmed), (5, true));
    }

    #[test]
    fn test_already_imported_uid_is_ignored() {
        let conn = setup_db();
        insert_mail(&conn, &inbox_mail("m1", "<m1@e>", 5)).unwrap();

        assert!(!insert_or_rebind_mail(&conn, &inbox_mail("again", "<m1@e>", 5)).unwrap());
        assert_eq!(
            get_mails_by_account(&conn, "acc1", "INBOX").unwrap().len(),
            1
        );
    }
}
