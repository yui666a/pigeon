use crate::db::mails::{self, row_to_mail, MAIL_BODY_JOIN, MAIL_COLUMNS_PREFIXED};
use crate::db::related_projects::{member_mail_ids_sql, numbered_placeholders};
use crate::error::AppError;
use crate::models::mail::Mail;
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{HashMap, HashSet};

/// メールを案件へ割り当ててよいかを確かめる。割り当てを書く前に必ず通す
/// （`assign_mail` と `assignment_review::reassign_with_correction`）。
///
/// アーカイブ済み案件は一覧に出ないので、入れたメールは案件からも未分類からも
/// 見えなくなる。アカウントの境界は DB のトリガー（trg_mpa_account_check）も守るが、
/// 英語の生のエラーになるため、ここで先に弾く。
pub(crate) fn ensure_assignable(
    conn: &Connection,
    mail_id: &str,
    project_id: &str,
) -> Result<(), AppError> {
    let mail_account = crate::db::accounts::get_account_of_mail(conn, mail_id)?.id;
    let project = match crate::db::projects::get_project(conn, project_id) {
        Err(AppError::ProjectNotFound(_)) => {
            return Err(AppError::Validation(
                "割り当て先の案件が見つかりません".into(),
            ))
        }
        other => other?,
    };
    if project.account_id != mail_account {
        return Err(AppError::Validation(
            "別のアカウントの案件には割り当てられません".into(),
        ));
    }
    if crate::db::projects::is_archived(conn, project_id)? {
        return Err(AppError::Validation(
            "アーカイブ済みの案件には割り当てられません".into(),
        ));
    }
    Ok(())
}

/// INSERT OR REPLACE a mail-to-project assignment.
pub fn assign_mail(
    conn: &Connection,
    mail_id: &str,
    project_id: &str,
    assigned_by: &str,
    confidence: Option<f64>,
) -> Result<(), AppError> {
    ensure_assignable(conn, mail_id, project_id)?;
    conn.execute(
        "INSERT OR REPLACE INTO mail_project_assignments
         (mail_id, project_id, assigned_by, confidence)
         VALUES (?1, ?2, ?3, ?4)",
        params![mail_id, project_id, assigned_by, confidence],
    )?;
    Ok(())
}

/// 一括分類の対象のままか（INBOX にあり、どの案件にも未割り当て）。
/// メールが存在しなければ false。条件は `get_unclassified_mail_ids` と揃える。
pub fn is_unclassified(conn: &Connection, mail_id: &str) -> Result<bool, AppError> {
    Ok(conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM mails m
             LEFT JOIN mail_project_assignments mpa ON m.id = mpa.mail_id
             WHERE m.id = ?1 AND mpa.mail_id IS NULL AND m.folder = 'INBOX')",
        params![mail_id],
        |row| row.get(0),
    )?)
}

/// 未分類メール（INBOX・未割り当て）の ID を返す（date DESC・本文を読まない）。
/// 分類対象は受信メールのみ。自分の送信済み（Sent）やアーカイブ済み（Archive）を
/// 未分類として扱わない。
pub fn get_unclassified_mail_ids(
    conn: &Connection,
    account_id: &str,
) -> Result<Vec<String>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT m.id FROM mails m
         LEFT JOIN mail_project_assignments mpa ON m.id = mpa.mail_id
         WHERE mpa.mail_id IS NULL AND m.account_id = ?1 AND m.folder = 'INBOX'
         ORDER BY m.date DESC",
    )?;
    let ids = stmt
        .query_map(params![account_id], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(ids)
}

/// 未分類メール（INBOX・未割り当て）の軽量メタを返す（date DESC・本文を読まない）。
/// スレッド単位ページングの1段目に使う（ADR 0006 決定5）。
pub fn get_unclassified_thread_metas(
    conn: &Connection,
    account_id: &str,
) -> Result<Vec<crate::threading::ThreadMailMeta>, AppError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {} FROM mails m
         LEFT JOIN mail_project_assignments mpa ON m.id = mpa.mail_id
         WHERE mpa.mail_id IS NULL AND m.account_id = ?1 AND m.folder = 'INBOX'
         ORDER BY m.date DESC",
        mails::THREAD_META_COLUMNS
    ))?;
    let metas = stmt
        .query_map(params![account_id], mails::row_to_thread_meta)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(metas)
}

/// 指定 ID のメールを本文込みで取得する（date DESC）。スレッド単位ページングの
/// 2段目——窓に入ったスレッドのメールだけを読む。`ids` が空ならクエリを撃たない。
pub fn get_unclassified_mails_by_ids(
    conn: &Connection,
    ids: &[String],
) -> Result<Vec<Mail>, AppError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = std::iter::repeat_n("?", ids.len())
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT {} FROM mails m {MAIL_BODY_JOIN}
         WHERE m.id IN ({placeholders}) ORDER BY m.date DESC",
        *MAIL_COLUMNS_PREFIXED
    );
    let mut stmt = conn.prepare(&sql)?;
    let mails = stmt
        .query_map(rusqlite::params_from_iter(ids.iter()), row_to_mail)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(mails)
}

/// 案件に属するメール（関連案件とするメールを含む）。
///
/// 本文込みの全件を返す。AI 要約は案件の全メールを入力にするため上限を持たない。
/// 一覧表示には `mails::get_thread_page_by_project` を使うこと（ADR 0006 決定5）。
pub fn get_mails_by_project(conn: &Connection, project_id: &str) -> Result<Vec<Mail>, AppError> {
    // 割り当て注釈（assigned_by / confidence）は MAIL_COLUMNS_PREFIXED の直後に並べ、
    // row_to_mail_with_assignment がオフセットで読む
    let mut stmt = conn.prepare(&format!(
        "SELECT {}, mpa.assigned_by, mpa.confidence, mpa.project_id FROM mails m
         {MAIL_BODY_JOIN}
         LEFT JOIN mail_project_assignments mpa ON mpa.mail_id = m.id
         WHERE m.id IN ({})
         ORDER BY m.date DESC",
        *MAIL_COLUMNS_PREFIXED,
        member_mail_ids_sql("?1")
    ))?;
    let mails = stmt
        .query_map(params![project_id], mails::row_to_mail_with_assignment)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(mails)
}

/// mail_id → 直接所属する project_id（主案件、関連案件の順）の対応表（集約表示の注釈用）。
/// `project_ids` に含まれる案件だけを対象にする。
pub fn get_assignment_map(
    conn: &Connection,
    project_ids: &[String],
) -> Result<HashMap<String, Vec<String>>, AppError> {
    if project_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let placeholders = numbered_placeholders(project_ids.len());
    let mut stmt = conn.prepare(&format!(
        "SELECT mail_id, project_id, 0 AS is_related FROM mail_project_assignments
         WHERE project_id IN ({placeholders})
         UNION ALL
         SELECT mail_id, project_id, 1 FROM mail_related_projects
         WHERE project_id IN ({placeholders})
         ORDER BY is_related"
    ))?;
    let rows = stmt.query_map(rusqlite::params_from_iter(project_ids.iter()), |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    for row in rows {
        let (mail_id, project_id) = row?;
        map.entry(mail_id).or_default().push(project_id);
    }
    Ok(map)
}

/// Get recent mail subjects for a project (used as LLM context for classification).
pub fn get_recent_subjects(
    conn: &Connection,
    project_id: &str,
    limit: u32,
) -> Result<Vec<String>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT m.subject
         FROM mails m
         JOIN mail_project_assignments mpa ON m.id = mpa.mail_id
         WHERE mpa.project_id = ?1
         ORDER BY m.date DESC
         LIMIT ?2",
    )?;
    let subjects = stmt
        .query_map(params![project_id, limit], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(subjects)
}

/// 案件に割り当て済みメールの送信者(from_addr)を頻度降順で返す。
/// 同数のときは from_addr 昇順で安定させる。分類プロンプトの手がかり用。
pub fn get_top_senders(
    conn: &Connection,
    project_id: &str,
    limit: u32,
) -> Result<Vec<String>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT m.from_addr
         FROM mails m
         JOIN mail_project_assignments mpa ON m.id = mpa.mail_id
         WHERE mpa.project_id = ?1
         GROUP BY m.from_addr
         ORDER BY COUNT(*) DESC, m.from_addr ASC
         LIMIT ?2",
    )?;
    let senders = stmt
        .query_map(params![project_id, limit], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(senders)
}

/// Get assignment info for a mail: (project_id, assigned_by, confidence).
pub fn get_assignment_info(
    conn: &Connection,
    mail_id: &str,
) -> Result<Option<(String, String, Option<f64>)>, AppError> {
    let info = conn
        .query_row(
            "SELECT project_id, assigned_by, confidence
             FROM mail_project_assignments
             WHERE mail_id = ?1",
            params![mail_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    Ok(info)
}

/// 訂正を correction_log に記録する。from_path/to_path は訂正時点のパス
/// スナップショット——案件が後で削除・改名されても few-shot の意味を保存する。
pub fn insert_correction(
    conn: &Connection,
    mail_id: &str,
    from_project: Option<&str>,
    from_path: Option<&str>,
    to_project: &str,
    to_path: &str,
) -> Result<(), AppError> {
    conn.execute(
        "INSERT INTO correction_log (mail_id, from_project, from_path, to_project, to_path)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![mail_id, from_project, from_path, to_project, to_path],
    )?;
    Ok(())
}

/// 1 つの行き先が訂正例の中で占めてよい件数。
const MAX_CORRECTIONS_PER_DESTINATION: u32 = 3;

/// Get recent corrections for an account (used as few-shot examples in LLM prompts).
/// Returns the last `limit` corrections with mail subjects and path snapshots.
/// 行き先（`to_path`）ごとに新しい順で `MAX_CORRECTIONS_PER_DESTINATION` 件までに絞る。
pub fn get_recent_corrections(
    conn: &Connection,
    account_id: &str,
    limit: u32,
) -> Result<Vec<crate::models::classifier::CorrectionEntry>, AppError> {
    // projects への JOIN はしない: 参照先が削除された訂正もスナップショットで返す
    // 未分類からの一括割り当てを記録から外す形にはしない: 手で割り当てた事例も
    // 分類の手がかりであり、絞るのは例として渡すときだけでよい
    let mut stmt = conn.prepare(
        "SELECT subject, from_path, to_path FROM (
             SELECT m.subject, cl.from_path, cl.to_path, cl.corrected_at, cl.id,
                    ROW_NUMBER() OVER (
                        PARTITION BY cl.to_path ORDER BY cl.corrected_at DESC, cl.id DESC
                    ) AS nth
             FROM correction_log cl
             JOIN mails m ON cl.mail_id = m.id
             WHERE m.account_id = ?1
         )
         WHERE nth <= ?3
         ORDER BY corrected_at DESC, id DESC
         LIMIT ?2",
    )?;
    let corrections = stmt
        .query_map(
            params![account_id, limit, MAX_CORRECTIONS_PER_DESTINATION],
            |row| {
                Ok(crate::models::classifier::CorrectionEntry {
                    mail_subject: row.get(0)?,
                    from_path: row.get(1)?,
                    to_path: row.get(2)?,
                })
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(corrections)
}

/// スレッド追従の判定に使う割り当ての要約。
pub(crate) struct Assignment {
    pub project_id: String,
    pub assigned_by: String,
    pub confidence: Option<f64>,
}

/// アカウント配下メールの割り当てを一括で読み出す（mail_id → 割り当て）。
/// `auto_follow_threads` がメール毎に `get_assignment_info` を発行する N+1 を
/// 避けるための先読み用。
pub(crate) fn get_assignment_map_by_account(
    conn: &Connection,
    account_id: &str,
) -> Result<HashMap<String, Assignment>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT mpa.mail_id, mpa.project_id, mpa.assigned_by, mpa.confidence
         FROM mail_project_assignments mpa
         JOIN mails m ON m.id = mpa.mail_id
         WHERE m.account_id = ?1",
    )?;
    let map = stmt
        .query_map(params![account_id], |row| {
            Ok((
                row.get(0)?,
                Assignment {
                    project_id: row.get(1)?,
                    assigned_by: row.get(2)?,
                    confidence: row.get(3)?,
                },
            ))
        })?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    Ok(map)
}

/// アカウントに属するメールのうち、スレッド追従から除外されているメールIDの集合を返す。
pub(crate) fn get_follow_exclusions(
    conn: &Connection,
    account_id: &str,
) -> Result<HashSet<String>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT fe.mail_id
         FROM follow_exclusions fe
         JOIN mails m ON m.id = fe.mail_id
         WHERE m.account_id = ?1",
    )?;
    let excluded = stmt
        .query_map(params![account_id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    Ok(excluded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::accounts;
    use crate::db::mails;
    use crate::db::projects;
    use crate::models::account::{AccountProvider, AuthType, CreateAccountRequest};
    use crate::models::mail::Mail;
    // 共有ヘルパの setup_db は FK 有効化・マイグレーション適用済みで、
    // テストアカウント acc1 を作成済みの接続を返す
    use crate::test_helpers::setup_db;
    use rusqlite::Connection;

    /// acc1 以外の追加アカウントを作成する（acc1 は setup_db が作成済み）。
    fn create_account(conn: &Connection, id: &str) {
        let req = CreateAccountRequest {
            name: "Test".into(),
            email: format!("{}@example.com", id),
            imap_host: "imap.example.com".into(),
            imap_port: 993,
            smtp_host: "smtp.example.com".into(),
            smtp_port: 587,
            auth_type: AuthType::Plain,
            provider: AccountProvider::Other,
            password: None,
        };
        accounts::insert_account_with_id(conn, id, &req).unwrap();
    }

    /// Creates a project with a specific ID.
    fn create_project(conn: &Connection, id: &str, account_id: &str, name: &str) {
        projects::insert_project_with_id(conn, id, account_id, name, None, None, None).unwrap();
    }

    fn make_mail(id: &str, account_id: &str, subject: &str, date: &str) -> Mail {
        Mail {
            id: id.into(),
            account_id: account_id.into(),
            folder: "INBOX".into(),
            message_id: format!("<{}@example.com>", id),
            in_reply_to: None,
            references: None,
            from_addr: "sender@example.com".into(),
            to_addr: "me@example.com".into(),
            cc_addr: None,
            subject: subject.into(),
            body_text: Some("body".into()),
            body_html: None,
            date: date.into(),
            has_attachments: false,
            raw_size: None,
            // (account_id, folder, uid) は UNIQUE (migrate_v6) のため id から導出
            uid: id.bytes().fold(0u32, |acc, b| {
                acc.wrapping_mul(31).wrapping_add(u32::from(b))
            }),
            flags: None,
            is_read: false,
            is_flagged: false,
            fetched_at: "2026-04-13T00:00:00".into(),
            uid_confirmed: true,
            assigned_by: None,
            confidence: None,
            assigned_project_id: None,
            body_omitted: false,
        }
    }

    fn insert_mail(conn: &Connection, mail: &Mail) {
        mails::insert_mail(conn, mail).unwrap();
    }

    /// 確信度が中程度の AI 分類に UI が ⚠ を出せるよう、割り当て注釈を
    /// メールに載せて返す（設計: phase2-ai-classification D. 確信度ゲート）
    #[test]
    fn test_get_mails_by_project_carries_assignment_annotation() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");
        insert_mail(&conn, &make_mail("m1", "acc1", "AI", "2026-04-13T10:00:00"));
        insert_mail(
            &conn,
            &make_mail("m2", "acc1", "User", "2026-04-13T09:00:00"),
        );
        assign_mail(&conn, "m1", "proj1", "ai", Some(0.55)).unwrap();
        assign_mail(&conn, "m2", "proj1", "user", None).unwrap();

        let result = get_mails_by_project(&conn, "proj1").unwrap();

        let m1 = result.iter().find(|m| m.id == "m1").unwrap();
        assert_eq!(m1.assigned_by.as_deref(), Some("ai"));
        assert!((m1.confidence.unwrap() - 0.55).abs() < f64::EPSILON);

        let m2 = result.iter().find(|m| m.id == "m2").unwrap();
        assert_eq!(m2.assigned_by.as_deref(), Some("user"));
        assert_eq!(m2.confidence, None);
    }

    /// archived（配下に child）と active、別アカウントの other を持つ DB。
    /// child は、アーカイブの後で付いた印の無い子（過去のマージで作られうる形）
    fn projects_with_archived() -> Connection {
        let conn = setup_db();
        create_account(&conn, "acc2");
        for (id, account_id) in [("archived", "acc1"), ("active", "acc1"), ("other", "acc2")] {
            create_project(&conn, id, account_id, id);
        }
        crate::db::projects::insert_project_with_id(
            &conn,
            "child",
            "acc1",
            "child",
            None,
            None,
            Some("archived"),
        )
        .unwrap();
        conn.execute(
            "UPDATE projects SET is_archived = TRUE WHERE id = 'archived'",
            [],
        )
        .unwrap();
        insert_mail(&conn, &make_mail("m1", "acc1", "S", "2026-04-13T10:00:00"));
        conn
    }

    #[test]
    fn test_assign_rejects_unassignable_projects() {
        let conn = projects_with_archived();
        for (project_id, reason) in [
            ("archived", "アーカイブ済み"),
            ("child", "アーカイブ済み"),
            ("other", "別のアカウント"),
            ("ghost", "見つかりません"),
        ] {
            let error = assign_mail(&conn, "m1", project_id, "user", None).unwrap_err();
            assert!(
                matches!(&error, AppError::Validation(message) if message.contains(reason)),
                "{project_id}: {error}"
            );
            assert!(get_assignment_info(&conn, "m1").unwrap().is_none());
        }
        assign_mail(&conn, "m1", "active", "user", None).unwrap();
    }

    #[test]
    fn test_assign_and_get_by_project() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");

        let m1 = make_mail("m1", "acc1", "Subject A", "2026-04-13T10:00:00");
        let m2 = make_mail("m2", "acc1", "Subject B", "2026-04-13T11:00:00");
        insert_mail(&conn, &m1);
        insert_mail(&conn, &m2);

        assign_mail(&conn, "m1", "proj1", "ai", Some(0.92)).unwrap();
        assign_mail(&conn, "m2", "proj1", "ai", Some(0.85)).unwrap();

        let result = get_mails_by_project(&conn, "proj1").unwrap();
        assert_eq!(result.len(), 2);
        // Ordered by date DESC
        assert_eq!(result[0].id, "m2");
        assert_eq!(result[1].id, "m1");

        // Verify assignment info
        let info = get_assignment_info(&conn, "m1").unwrap().unwrap();
        assert_eq!(info.0, "proj1");
        assert_eq!(info.1, "ai");
        assert!((info.2.unwrap() - 0.92).abs() < f64::EPSILON);
    }

    #[test]
    fn test_unclassified_mails() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");

        let m1 = make_mail("m1", "acc1", "Classified", "2026-04-13T10:00:00");
        let m2 = make_mail("m2", "acc1", "Unclassified", "2026-04-13T11:00:00");
        let m3 = make_mail("m3", "acc1", "Also Unclassified", "2026-04-13T12:00:00");
        insert_mail(&conn, &m1);
        insert_mail(&conn, &m2);
        insert_mail(&conn, &m3);

        assign_mail(&conn, "m1", "proj1", "ai", Some(0.9)).unwrap();

        let unclassified = get_unclassified_mail_ids(&conn, "acc1").unwrap();
        // Ordered by date DESC
        assert_eq!(unclassified, ["m3", "m2"]);

        // Different account should return empty
        create_account(&conn, "acc2");
        let unclassified_acc2 = get_unclassified_mail_ids(&conn, "acc2").unwrap();
        assert!(unclassified_acc2.is_empty());
    }

    // --- 未分類メールのスレッド単位ページング（ADR 0006 決定5） ---

    #[test]
    fn test_unclassified_thread_metas_limits_to_inbox_and_unassigned() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");

        insert_mail(
            &conn,
            &make_mail("m1", "acc1", "Assigned", "2026-04-13T10:00:00"),
        );
        insert_mail(
            &conn,
            &make_mail("m2", "acc1", "Free", "2026-04-13T11:00:00"),
        );
        let mut sent = make_mail("m3", "acc1", "Sent", "2026-04-13T12:00:00");
        sent.folder = "Sent".into();
        insert_mail(&conn, &sent);
        assign_mail(&conn, "m1", "proj1", "ai", Some(0.9)).unwrap();

        let metas = get_unclassified_thread_metas(&conn, "acc1").unwrap();
        assert_eq!(metas.len(), 1, "未割り当ての INBOX メールのみ");
        assert_eq!(metas[0].id, "m2");
    }

    #[test]
    fn test_unclassified_thread_metas_orders_by_date_desc() {
        let conn = setup_db();
        insert_mail(
            &conn,
            &make_mail("m1", "acc1", "Old", "2026-04-13T10:00:00"),
        );
        insert_mail(
            &conn,
            &make_mail("m2", "acc1", "New", "2026-04-13T12:00:00"),
        );

        let metas = get_unclassified_thread_metas(&conn, "acc1").unwrap();
        assert_eq!(metas[0].id, "m2", "新しい順");
        assert_eq!(metas[1].id, "m1");
    }

    #[test]
    fn test_get_unclassified_mails_by_ids_carries_bodies() {
        let conn = setup_db();
        insert_mail(&conn, &make_mail("m1", "acc1", "A", "2026-04-13T10:00:00"));
        insert_mail(&conn, &make_mail("m2", "acc1", "B", "2026-04-13T11:00:00"));

        let mails =
            get_unclassified_mails_by_ids(&conn, &["m1".to_string(), "m2".to_string()]).unwrap();
        assert_eq!(mails.len(), 2);
        assert!(
            mails.iter().all(|m| m.body_text.is_some()),
            "本文を読んで返す"
        );
        // 空 ID ならクエリを撃たず空
        assert!(get_unclassified_mails_by_ids(&conn, &[])
            .unwrap()
            .is_empty());
    }

    #[test]
    fn test_recent_subjects() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");

        let m1 = make_mail("m1", "acc1", "First", "2026-04-13T10:00:00");
        let m2 = make_mail("m2", "acc1", "Second", "2026-04-13T11:00:00");
        let m3 = make_mail("m3", "acc1", "Third", "2026-04-13T12:00:00");
        insert_mail(&conn, &m1);
        insert_mail(&conn, &m2);
        insert_mail(&conn, &m3);

        assign_mail(&conn, "m1", "proj1", "ai", None).unwrap();
        assign_mail(&conn, "m2", "proj1", "ai", None).unwrap();
        assign_mail(&conn, "m3", "proj1", "ai", None).unwrap();

        // Limit 2 — should get the 2 most recent by date
        let subjects = get_recent_subjects(&conn, "proj1", 2).unwrap();
        assert_eq!(subjects.len(), 2);
        assert_eq!(subjects[0], "Third");
        assert_eq!(subjects[1], "Second");

        // Limit 10 — should get all 3
        let all_subjects = get_recent_subjects(&conn, "proj1", 10).unwrap();
        assert_eq!(all_subjects.len(), 3);
    }

    // 指定送信者のメールを作って project に割り当てる（get_top_senders テスト用）。
    fn assign_mail_from(conn: &Connection, id: &str, project_id: &str, from: &str) {
        let mut mail = make_mail(id, "acc1", "subj", "2026-04-13T10:00:00");
        mail.from_addr = from.to_string();
        insert_mail(conn, &mail);
        assign_mail(conn, id, project_id, "ai", Some(0.9)).unwrap();
    }

    #[test]
    fn test_get_top_senders_orders_by_frequency() {
        let conn = setup_db();
        create_project(&conn, "p1", "acc1", "P1");
        assign_mail_from(&conn, "m1", "p1", "a@x.com");
        assign_mail_from(&conn, "m2", "p1", "a@x.com");
        assign_mail_from(&conn, "m3", "p1", "a@x.com");
        assign_mail_from(&conn, "m4", "p1", "b@x.com");
        assign_mail_from(&conn, "m5", "p1", "b@x.com");
        assign_mail_from(&conn, "m6", "p1", "c@x.com");

        let senders = get_top_senders(&conn, "p1", 5).unwrap();
        assert_eq!(senders, vec!["a@x.com", "b@x.com", "c@x.com"]);
    }

    #[test]
    fn test_get_top_senders_respects_limit() {
        let conn = setup_db();
        create_project(&conn, "p1", "acc1", "P1");
        assign_mail_from(&conn, "m1", "p1", "a@x.com");
        assign_mail_from(&conn, "m2", "p1", "b@x.com");
        assign_mail_from(&conn, "m3", "p1", "c@x.com");
        let senders = get_top_senders(&conn, "p1", 2).unwrap();
        assert_eq!(senders.len(), 2);
    }

    #[test]
    fn test_get_top_senders_ties_broken_by_addr_asc() {
        let conn = setup_db();
        create_project(&conn, "p1", "acc1", "P1");
        // 全員1通ずつ（同数）→ from_addr 昇順で安定
        assign_mail_from(&conn, "m1", "p1", "zoe@x.com");
        assign_mail_from(&conn, "m2", "p1", "amy@x.com");
        assign_mail_from(&conn, "m3", "p1", "mia@x.com");
        let senders = get_top_senders(&conn, "p1", 5).unwrap();
        assert_eq!(senders, vec!["amy@x.com", "mia@x.com", "zoe@x.com"]);
    }

    #[test]
    fn test_get_top_senders_empty_for_unassigned_project() {
        let conn = setup_db();
        let senders = get_top_senders(&conn, "no-such-project", 5).unwrap();
        assert!(senders.is_empty());
    }

    #[test]
    fn test_assign_mail_replaces_existing() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");
        create_project(&conn, "proj2", "acc1", "Project Beta");

        let m1 = make_mail("m1", "acc1", "Subject", "2026-04-13T10:00:00");
        insert_mail(&conn, &m1);

        assign_mail(&conn, "m1", "proj1", "ai", Some(0.8)).unwrap();
        // INSERT OR REPLACE should update the row
        assign_mail(&conn, "m1", "proj2", "user", Some(1.0)).unwrap();

        let info = get_assignment_info(&conn, "m1").unwrap().unwrap();
        assert_eq!(info.0, "proj2");
        assert_eq!(info.1, "user");
    }

    #[test]
    fn test_insert_and_get_corrections() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");
        create_project(&conn, "proj2", "acc1", "Project Beta");

        let m1 = make_mail("m1", "acc1", "Mail Subject", "2026-04-13T10:00:00");
        insert_mail(&conn, &m1);

        insert_correction(
            &conn,
            "m1",
            Some("proj1"),
            Some("Project Alpha"),
            "proj2",
            "Project Beta",
        )
        .unwrap();

        let corrections = get_recent_corrections(&conn, "acc1", 20).unwrap();
        assert_eq!(corrections.len(), 1);
        assert_eq!(corrections[0].mail_subject, "Mail Subject");
        assert_eq!(corrections[0].from_path, Some("Project Alpha".to_string()));
        assert_eq!(corrections[0].to_path, "Project Beta");
    }

    #[test]
    fn test_insert_correction_snapshots_path_columns() {
        // insert_correction は呼び出し元から渡されたパススナップショットを
        // そのまま correction_log.from_path/to_path (NOT NULL) に書き込む
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");
        create_project(&conn, "proj2", "acc1", "Project Beta");

        let m1 = make_mail("m1", "acc1", "Mail Subject", "2026-04-13T10:00:00");
        insert_mail(&conn, &m1);

        insert_correction(
            &conn,
            "m1",
            Some("proj1"),
            Some("Project Alpha"),
            "proj2",
            "Project Beta",
        )
        .unwrap();

        let (from_path, to_path): (Option<String>, String) = conn
            .query_row(
                "SELECT from_path, to_path FROM correction_log WHERE mail_id = 'm1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(from_path.as_deref(), Some("Project Alpha"));
        assert_eq!(to_path, "Project Beta");
    }

    #[test]
    fn test_correction_from_unclassified() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");

        let m1 = make_mail("m1", "acc1", "Subject", "2026-04-13T10:00:00");
        insert_mail(&conn, &m1);

        insert_correction(&conn, "m1", None, None, "proj1", "Project Alpha").unwrap();

        let corrections = get_recent_corrections(&conn, "acc1", 20).unwrap();
        assert_eq!(corrections.len(), 1);
        assert!(corrections[0].from_path.is_none());
        assert_eq!(corrections[0].to_path, "Project Alpha");
    }

    #[test]
    fn test_corrections_limited_and_ordered() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");
        create_project(&conn, "proj2", "acc1", "Project Beta");

        for i in 0..5 {
            let m = make_mail(
                &format!("m{}", i),
                "acc1",
                &format!("Subject {}", i),
                &format!("2026-04-13T1{}:00:00", i),
            );
            insert_mail(&conn, &m);
            insert_correction(
                &conn,
                &format!("m{}", i),
                Some("proj1"),
                Some("Project Alpha"),
                "proj2",
                "Project Beta",
            )
            .unwrap();
        }

        let corrections = get_recent_corrections(&conn, "acc1", 3).unwrap();
        assert_eq!(corrections.len(), 3);
        // Most recent first
        assert_eq!(corrections[0].mail_subject, "Subject 4");
    }

    /// 同じ案件へまとめて割り当てた直後でも、ほかの案件への訂正が例から押し出されない
    #[test]
    fn test_corrections_keep_other_destinations_after_a_bulk_move() {
        let conn = setup_db();
        create_project(&conn, "proj1", "acc1", "Project Alpha");
        create_project(&conn, "proj2", "acc1", "Project Beta");

        let old = make_mail("old", "acc1", "Old subject", "2026-04-13T09:00:00");
        insert_mail(&conn, &old);
        insert_correction(&conn, "old", None, None, "proj1", "Project Alpha").unwrap();
        for i in 0..5 {
            let id = format!("bulk{i}");
            insert_mail(
                &conn,
                &make_mail(&id, "acc1", &format!("Bulk {i}"), "2026-04-13T10:00:00"),
            );
            insert_correction(&conn, &id, None, None, "proj2", "Project Beta").unwrap();
        }

        let corrections = get_recent_corrections(&conn, "acc1", 4).unwrap();

        let to_beta = corrections
            .iter()
            .filter(|c| c.to_path == "Project Beta")
            .count();
        assert_eq!(to_beta, 3, "1 つの行き先が占めるのは 3 件まで");
        assert!(
            corrections.iter().any(|c| c.to_path == "Project Alpha"),
            "古い訂正も、行き先が違えば例に残る"
        );
    }

    // --- トランザクション境界（B-2: assignment 更新と correction_log の原子性） ---
}
