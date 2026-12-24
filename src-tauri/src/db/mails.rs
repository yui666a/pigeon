use crate::db::assignments;
use crate::db::related_projects::{member_mail_ids_sql, numbered_placeholders};
use crate::error::AppError;
use crate::models::mail::{Mail, ServerLocation, Thread, ThreadPage, UnreadCounts};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

// スレッド判定アルゴリズムは DB 非依存のドメインロジックとして
// `crate::threading` に分離した。既存呼び出し側（`db::mails::group_mail_ids_into_threads`
// 等）の互換のためここから再エクスポートする。
pub use crate::threading::{group_mail_ids_into_threads, ThreadMailMeta};

// Sent マージの業務ロジック（uid の仮採番・後追い確定・重複統合）は
// `db::sent_sync` に分離した。既存呼び出し側（`db::mails::upsert_sent_mail` 等）の
// 互換のためここから再エクスポートする。
pub use crate::db::sent_sync::{insert_sent_mail_with_next_uid, upsert_sent_mail};

/// 互換ラッパー: 実体は `crate::threading::build_threads`（所有権を取る版）。
/// 借用スライスしか持たない既存の commands 層呼び出しのためにクローンして委譲する。
/// 所有権を渡せる呼び出し側は `crate::threading::build_threads` を直接使うこと。
pub fn build_threads(mails: &[Mail]) -> Vec<Thread> {
    crate::threading::build_threads(mails.to_vec())
}

/// mails テーブルのカラム名の唯一の定義。
/// INSERT 句（`MAIL_COLUMNS`）・SELECT 句（`MAIL_COLUMNS_PREFIXED`）・
/// `MAIL_COLUMN_COUNT` はすべてここから導出する。カラム追加時は
/// この配列と `row_to_mail`（と INSERT の VALUES）だけを同期すればよい。
/// 本文は mail_bodies にあり、SELECT 句の末尾に `MAIL_BODY_JOIN` で足す。
pub const MAIL_COLUMN_NAMES: &[&str] = &[
    "id",
    "account_id",
    "folder",
    "message_id",
    "in_reply_to",
    "\"references\"",
    "from_addr",
    "to_addr",
    "cc_addr",
    "subject",
    "date",
    "has_attachments",
    "raw_size",
    "uid",
    "flags",
    "is_read",
    "is_flagged",
    "fetched_at",
    "uid_confirmed",
    "body_omitted",
];

/// mail_bodies の本文の列。`MAIL_COLUMNS_PREFIXED` の末尾に `b.` 付きで並ぶ。
const MAIL_BODY_COLUMN_NAMES: &[&str] = &["body_text", "body_html"];

/// Number of columns in MAIL_COLUMNS_PREFIXED（mails の列 + 本文の列）.
/// JOIN クエリで追加カラムを読む際のオフセットとして使う。
pub const MAIL_COLUMN_COUNT: usize = MAIL_COLUMN_NAMES.len() + MAIL_BODY_COLUMN_NAMES.len();

/// Column list for INSERT into the mails table (no table prefix, no body).
pub static MAIL_COLUMNS: LazyLock<String> = LazyLock::new(|| MAIL_COLUMN_NAMES.join(", "));

/// SELECT 句。`FROM mails m` に `MAIL_BODY_JOIN` を付けたクエリで使う。
/// Must match the field order expected by `row_to_mail`.
pub static MAIL_COLUMNS_PREFIXED: LazyLock<String> = LazyLock::new(|| {
    MAIL_COLUMN_NAMES
        .iter()
        .map(|c| format!("m.{}", c))
        .chain(MAIL_BODY_COLUMN_NAMES.iter().map(|c| format!("b.{}", c)))
        .collect::<Vec<_>>()
        .join(", ")
});

/// `MAIL_COLUMNS_PREFIXED` の本文 2 列を引く JOIN。
pub const MAIL_BODY_JOIN: &str = "LEFT JOIN mail_bodies b ON b.mail_id = m.id";

/// Map a rusqlite Row to a Mail struct. Column order must match `MAIL_COLUMNS_PREFIXED`.
pub fn row_to_mail(row: &rusqlite::Row<'_>) -> rusqlite::Result<Mail> {
    Ok(Mail {
        id: row.get(0)?,
        account_id: row.get(1)?,
        folder: row.get(2)?,
        message_id: row.get(3)?,
        in_reply_to: row.get(4)?,
        references: row.get(5)?,
        from_addr: row.get(6)?,
        to_addr: row.get(7)?,
        cc_addr: row.get(8)?,
        subject: row.get(9)?,
        date: row.get(10)?,
        has_attachments: row.get(11)?,
        raw_size: row.get(12)?,
        uid: row.get(13)?,
        flags: row.get(14)?,
        is_read: row.get(15)?,
        is_flagged: row.get(16)?,
        fetched_at: row.get(17)?,
        uid_confirmed: row.get(18)?,
        body_omitted: row.get(19)?,
        body_text: row.get(20)?,
        body_html: row.get(21)?,
        // 割り当て注釈は mails テーブルに無い。JOIN するクエリだけが
        // `row_to_mail_with_assignment` で埋める
        assigned_by: None,
        confidence: None,
        assigned_project_id: None,
    })
}

/// `mail_project_assignments` を JOIN したクエリ用。`MAIL_COLUMNS_PREFIXED` の直後に
/// `mpa.assigned_by, mpa.confidence, mpa.project_id` を並べた SELECT を前提にする。
/// LEFT JOIN で未割り当て行が混ざる場合はすべて `None` になる。
pub fn row_to_mail_with_assignment(row: &rusqlite::Row<'_>) -> rusqlite::Result<Mail> {
    Ok(Mail {
        assigned_by: row.get(MAIL_COLUMN_COUNT)?,
        confidence: row.get(MAIL_COLUMN_COUNT + 1)?,
        assigned_project_id: row.get(MAIL_COLUMN_COUNT + 2)?,
        ..row_to_mail(row)?
    })
}

/// Load a single mail by ID.
pub fn get_mail_by_id(conn: &Connection, mail_id: &str) -> Result<Mail, AppError> {
    conn.query_row(
        &format!(
            "SELECT {} FROM mails m {MAIL_BODY_JOIN} WHERE m.id = ?1",
            *MAIL_COLUMNS_PREFIXED
        ),
        params![mail_id],
        row_to_mail,
    )
    .optional()?
    .ok_or_else(|| AppError::MailNotFound(mail_id.to_string()))
}

/// メールを挿入する。同じ (account_id, folder, uid) の行が既にあれば
/// 何もせず false を返す（挿入したら true）。
/// OR REPLACE にすると UNIQUE 衝突時に既存行が削除され、案件割り当てが
/// CASCADE で消えるため、必ず IGNORE で既存行を守ること。
pub fn insert_mail(conn: &Connection, mail: &Mail) -> Result<bool, AppError> {
    // 挿入と FTS 索引の2文を原子化する（索引失敗時に検索不能な行を残さない）
    crate::db::tx::with_tx(conn, |conn| insert_mail_inner(conn, mail))
}

fn insert_mail_inner(conn: &Connection, mail: &Mail) -> Result<bool, AppError> {
    let affected = conn.execute(
        &format!(
            "INSERT OR IGNORE INTO mails ({})
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)",
            *MAIL_COLUMNS
        ),
        params![
            mail.id,
            mail.account_id,
            mail.folder,
            mail.message_id,
            mail.in_reply_to,
            mail.references,
            mail.from_addr,
            mail.to_addr,
            mail.cc_addr,
            mail.subject,
            mail.date,
            mail.has_attachments,
            mail.raw_size,
            mail.uid,
            mail.flags,
            mail.is_read,
            mail.is_flagged,
            mail.fetched_at,
            mail.uid_confirmed,
            mail.body_omitted,
        ],
    )?;
    let inserted = affected > 0;
    if inserted {
        insert_body_and_index(conn, mail)?;
    }
    Ok(inserted)
}

/// 挿入した mails の行に本文を付け、全文検索に索引する。呼び出し側で
/// mails の行と同じトランザクションに入れること。
pub(crate) fn insert_body_and_index(conn: &Connection, mail: &Mail) -> Result<(), AppError> {
    conn.execute(
        "INSERT INTO mail_bodies (mail_id, body_text, body_html) VALUES (?1, ?2, ?3)",
        params![mail.id, mail.body_text, mail.body_html],
    )?;
    crate::db::fts::index_mail(conn, mail)
}

/// 指定 ID のメールを本文込みで取得する（割り当て注釈つき・date DESC）。
/// スレッド単位ページングの「本文ハイドレート」段で、窓に入ったスレッドの
/// メールだけを読むために使う。`ids` が空なら空 Vec（クエリを撃たない）。
fn get_mails_by_ids(conn: &Connection, ids: &[String]) -> Result<Vec<Mail>, AppError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = std::iter::repeat_n("?", ids.len())
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT {}, mpa.assigned_by, mpa.confidence, mpa.project_id FROM mails m
         {MAIL_BODY_JOIN}
         LEFT JOIN mail_project_assignments mpa ON mpa.mail_id = m.id
         WHERE m.id IN ({placeholders})
         ORDER BY m.date DESC",
        *MAIL_COLUMNS_PREFIXED
    );
    let mut stmt = conn.prepare(&sql)?;
    let mails = stmt
        .query_map(
            rusqlite::params_from_iter(ids.iter()),
            row_to_mail_with_assignment,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(mails)
}

/// スレッドのグループ列（新しい順）から1ページ分を切り出し、そのページに
/// 属するメールだけを本文込みで読んでスレッドへ組み立てる共通処理。
///
/// 切り出しの単位が「スレッド」なのがこの関数の要点。メール単位で LIMIT すると
/// スレッドの一部だけが窓に入り、mail_count・参加者・本文が欠けたスレッドが
/// UI に出る（ADR 0006 決定5）。ページングは本文を読まないメタ側で行い、
/// 本文の読み出しは窓に入ったスレッドのメールに限定する。
fn page_threads_from_groups(
    conn: &Connection,
    groups: Vec<Vec<String>>,
    limit: usize,
    offset: usize,
) -> Result<ThreadPage, AppError> {
    let total = groups.len();
    let page_ids: Vec<String> = groups
        .into_iter()
        .skip(offset)
        .take(limit)
        .flatten()
        .collect();
    let has_more = total > offset.saturating_add(limit);

    let mails = get_mails_by_ids(conn, &page_ids)?;
    // ページ内のメールだけで再度スレッド判定する。窓は必ずスレッド境界で
    // 切ってあるため、ここでの判定結果は元のグループと一致する
    let threads = crate::threading::build_threads(mails);
    Ok(ThreadPage { threads, has_more })
}

pub fn get_max_uid(conn: &Connection, account_id: &str, folder: &str) -> Result<u32, AppError> {
    // 集計クエリは常に1行返す（行なしは COALESCE で 0）。エラーは同期 watermark を
    // 誤って 0 に丸めないようそのまま伝播する（B-10）
    let uid: u32 = conn.query_row(
        "SELECT COALESCE(MAX(uid), 0) FROM mails WHERE account_id = ?1 AND folder = ?2",
        params![account_id, folder],
        |row| row.get(0),
    )?;
    Ok(uid)
}

/// folder 内の最小 uid を返す（行が無ければ 0）。バックフィルの起点
/// （ここ未満の UID をサーバーへ遡って問い合わせる）に使う。
pub fn get_min_uid(conn: &Connection, account_id: &str, folder: &str) -> Result<u32, AppError> {
    let uid: u32 = conn.query_row(
        // 未確定の uid（UIDVALIDITY が変わる前の UID 体系）は起点にならない
        "SELECT COALESCE(MIN(uid), 0) FROM mails
         WHERE account_id = ?1 AND folder = ?2 AND uid_confirmed = 1",
        params![account_id, folder],
        |row| row.get(0),
    )?;
    Ok(uid)
}

/// uid_confirmed=1 の行のみで folder 内の max uid を返す（差分同期の watermark 用）。
/// Sent フォルダでは送信時ローカル保存分の uid は推定値（uid_confirmed=0）で、
/// サーバー実 uid より大きくなりがち。これを watermark に含めると実 uid が推定 max 以下の
/// サーバー行が fetch からスキップされ、message_id マージによる uid 後追い確定が成立しない。
/// 確定行のみで watermark を計算することでこの汚染を防ぐ
/// （設計書 2026-07-12-sent-sync-uidplus-design.md「C1」）。
pub fn get_max_confirmed_uid(
    conn: &Connection,
    account_id: &str,
    folder: &str,
) -> Result<u32, AppError> {
    let uid: u32 = conn.query_row(
        "SELECT COALESCE(MAX(uid), 0) FROM mails
         WHERE account_id = ?1 AND folder = ?2 AND uid_confirmed = 1",
        params![account_id, folder],
        |row| row.get(0),
    )?;
    Ok(uid)
}

/// サーバーから取得した uid → (\Seen, \Flagged) マップで既知メールの
/// is_read / is_flagged を一括更新する。状態が変わる行のみ UPDATE し、
/// 更新した行数を返す（フラグ再同期用）。
pub fn update_flag_state(
    conn: &Connection,
    account_id: &str,
    folder: &str,
    flags_by_uid: &HashMap<u32, (bool, bool)>,
) -> Result<usize, AppError> {
    let tx = conn.unchecked_transaction()?;
    let mut updated = 0usize;
    {
        let mut stmt = tx.prepare(
            "UPDATE mails SET is_read = ?1, is_flagged = ?2
             WHERE account_id = ?3 AND folder = ?4 AND uid = ?5 AND uid_confirmed = 1
               AND (is_read != ?1 OR is_flagged != ?2)",
        )?;
        for (uid, (is_seen, is_flagged)) in flags_by_uid {
            updated += stmt.execute(params![is_seen, is_flagged, account_id, folder, uid])?;
        }
    }
    tx.commit()?;
    Ok(updated)
}

/// 保存済みの UIDVALIDITY（RFC 3501 §2.3.1.1）。未記録なら None。
pub fn get_uid_validity(
    conn: &Connection,
    account_id: &str,
    folder: &str,
) -> Result<Option<u32>, AppError> {
    Ok(conn
        .query_row(
            "SELECT uid_validity FROM folder_uid_validity WHERE account_id = ?1 AND folder = ?2",
            params![account_id, folder],
            |row| row.get(0),
        )
        .optional()?)
}

/// SELECT で得た UIDVALIDITY を保存済みの値と照合して記録する。変わっていたら
/// そのフォルダの行の uid を未確定にし（サーバー操作を止め、同期で message_id から
/// 付け直させる）、true を返す。初回の記録では既存行の uid を正しいとみなす。
pub fn apply_uid_validity(
    conn: &Connection,
    account_id: &str,
    folder: &str,
    current: u32,
) -> Result<bool, AppError> {
    crate::db::tx::with_tx(conn, |conn| {
        let stored = get_uid_validity(conn, account_id, folder)?;
        let changed = stored.is_some_and(|v| v != current);
        if changed {
            conn.execute(
                "UPDATE mails SET uid_confirmed = 0 WHERE account_id = ?1 AND folder = ?2",
                params![account_id, folder],
            )?;
        }
        if stored != Some(current) {
            conn.execute(
                "INSERT INTO folder_uid_validity (account_id, folder, uid_validity)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT (account_id, folder) DO UPDATE SET uid_validity = excluded.uid_validity",
                params![account_id, folder, current],
            )?;
        }
        Ok(changed)
    })
}

/// メールのサーバー上の位置を返す。uid と UIDVALIDITY を 1 文で読むのは、別々に読むと
/// 間に入った同期で新旧の体系が混ざり、操作時の照合をすり抜けるため。
pub fn get_server_location(conn: &Connection, mail_id: &str) -> Result<ServerLocation, AppError> {
    conn.query_row(
        "SELECT m.folder, m.uid, m.uid_confirmed, v.uid_validity
           FROM mails m
           LEFT JOIN folder_uid_validity v
                  ON v.account_id = m.account_id AND v.folder = m.folder
          WHERE m.id = ?1",
        params![mail_id],
        |row| {
            Ok(ServerLocation {
                folder: row.get(0)?,
                uid: row.get(1)?,
                uid_confirmed: row.get(2)?,
                uid_validity: row.get(3)?,
            })
        },
    )
    .optional()?
    .ok_or_else(|| AppError::MailNotFound(mail_id.to_string()))
}

/// メールの行を削除する。mail_bodies / mail_project_assignments / mail_attachments /
/// correction_log は CASCADE で消え、FTS は db::fts::remove_mail で同期する。
/// 対象が存在しなければ MailNotFound。
pub fn delete_mail(conn: &Connection, mail_id: &str) -> Result<(), AppError> {
    // 行削除と FTS 索引削除の2文を原子化する
    crate::db::tx::with_tx(conn, |conn| {
        crate::db::chunks::remove_mail_vectors(conn, mail_id)?;
        let affected = conn.execute("DELETE FROM mails WHERE id = ?1", params![mail_id])?;
        if affected == 0 {
            return Err(AppError::MailNotFound(mail_id.to_string()));
        }
        crate::db::fts::remove_mail(conn, mail_id)?;
        Ok(())
    })
}

/// メールのフォルダを更新する（アーカイブ等）。行は残るため案件割り当て・
/// スレッド・検索は維持される。対象が存在しなければ MailNotFound。
/// uid は移動元フォルダの値で移動先では意味を持たない（COPYUID は読めない。ADR 0005）ため、
/// 空き番号の未確定 uid に振り直す。元の値を残すと、移動先の同じ uid の行と UNIQUE 衝突する。
pub fn update_folder(conn: &Connection, mail_id: &str, folder: &str) -> Result<(), AppError> {
    let affected = conn.execute(
        "UPDATE mails
            SET folder = ?1,
                uid = (SELECT COALESCE(MAX(m.uid), 0) + 1 FROM mails m
                        WHERE m.account_id = mails.account_id AND m.folder = ?1),
                uid_confirmed = 0
          WHERE id = ?2",
        params![folder, mail_id],
    )?;
    if affected == 0 {
        return Err(AppError::MailNotFound(mail_id.to_string()));
    }
    Ok(())
}

/// account_id + folder + message_id に一致するメールの id を返す（無ければ None）。
/// Sent 同期で、送信時ローカル行とサーバー同期行を突き合わせるのに使う。
pub fn get_mail_id_by_message_id(
    conn: &Connection,
    account_id: &str,
    folder: &str,
    message_id: &str,
) -> Result<Option<String>, AppError> {
    let id = conn
        .query_row(
            "SELECT id FROM mails WHERE account_id = ?1 AND folder = ?2 AND message_id = ?3",
            params![account_id, folder, message_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    Ok(id)
}

/// mails の bool 1カラムを更新し、サーバー反映に必要な (folder, uid) を返す共通処理
/// （mark_read / mark_unread / set_flagged の本体）。対象が存在しなければ MailNotFound。
/// `column` は SQL に直接埋め込むため、このモジュール内の固定リテラルのみ渡すこと。
fn set_mail_bool_column(
    conn: &Connection,
    mail_id: &str,
    column: &str,
    value: bool,
) -> Result<ServerLocation, AppError> {
    let location = get_server_location(conn, mail_id)?;
    conn.execute(
        &format!("UPDATE mails SET {} = ?1 WHERE id = ?2", column),
        params![value, mail_id],
    )?;
    Ok(location)
}

/// メールを既読にし、サーバー反映に必要な (folder, uid) を返す。
pub fn mark_read(conn: &Connection, mail_id: &str) -> Result<ServerLocation, AppError> {
    set_mail_bool_column(conn, mail_id, "is_read", true)
}

/// メールを未読に戻し、サーバー反映に必要な (folder, uid) を返す（mark_read の逆）。
pub fn mark_unread(conn: &Connection, mail_id: &str) -> Result<ServerLocation, AppError> {
    set_mail_bool_column(conn, mail_id, "is_read", false)
}

/// メールのスター/フラグを設定し、サーバー反映に必要な (folder, uid) を返す。
pub fn set_flagged(
    conn: &Connection,
    mail_id: &str,
    flagged: bool,
) -> Result<ServerLocation, AppError> {
    set_mail_bool_column(conn, mail_id, "is_flagged", flagged)
}

/// 直近の未読メール（INBOX）の件名を新しい順に最大 limit 件返す。
/// デスクトップ通知の件名プレビュー用（2026-07-12-desktop-notification-design.md
/// 「v2: 通知の強化」）。
pub fn get_recent_unread_subjects(
    conn: &Connection,
    account_id: &str,
    limit: u32,
) -> Result<Vec<String>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT subject FROM mails
         WHERE account_id = ?1 AND folder = 'INBOX' AND is_read = 0
         ORDER BY date DESC LIMIT ?2",
    )?;
    let subjects = stmt
        .query_map(params![account_id, limit], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(subjects)
}

/// プロジェクト毎 + 未分類の未読件数を集計する（INBOX のみ対象）。
pub fn get_unread_counts(conn: &Connection, account_id: &str) -> Result<UnreadCounts, AppError> {
    let mut stmt = conn.prepare(
        "SELECT member.project_id, COUNT(*) FROM mails m
         JOIN (SELECT mail_id, project_id FROM mail_project_assignments
               UNION ALL
               SELECT mail_id, project_id FROM mail_related_projects) member
           ON member.mail_id = m.id
         WHERE m.account_id = ?1 AND m.folder = 'INBOX' AND m.is_read = 0
         GROUP BY member.project_id",
    )?;
    let by_project: HashMap<String, u32> = stmt
        .query_map(params![account_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, u32>(1)?))
        })?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;

    let unclassified: u32 = conn.query_row(
        "SELECT COUNT(*) FROM mails m
         LEFT JOIN mail_project_assignments mpa ON mpa.mail_id = m.id
         WHERE mpa.mail_id IS NULL AND m.account_id = ?1
           AND m.folder = 'INBOX' AND m.is_read = 0",
        params![account_id],
        |row| row.get(0),
    )?;

    Ok(UnreadCounts {
        by_project,
        unclassified,
    })
}

/// 案件と同じアカウントの未読メールの ID。`get_unread_counts` と同じく INBOX だけを数え、
/// 未読のみの一覧と未読バッジの対象を揃える。
fn get_unread_inbox_mail_ids(
    conn: &Connection,
    project_id: &str,
) -> Result<HashSet<String>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT id FROM mails
         WHERE account_id = (SELECT account_id FROM projects WHERE id = ?1)
           AND folder = 'INBOX' AND is_read = 0",
    )?;
    let ids = stmt
        .query_map(params![project_id], |row| row.get(0))?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    Ok(ids)
}

/// サブツリー集約表示で、選択ノード以外の案件に直接所属するメールを含む
/// スレッドへ相対パス注釈を付ける。
fn annotate_subtree_projects(
    conn: &Connection,
    threads: &mut [Thread],
    ids: &[String],
    project_id: &str,
    assignment_map: &HashMap<String, Vec<String>>,
) -> Result<(), AppError> {
    // 選択ノードからの相対パス表（選択ノード自身は注釈対象外）
    let selected_path = crate::db::projects::project_path_string(conn, project_id)?;
    let prefix = format!("{selected_path} > ");
    let mut rel_paths: HashMap<String, String> = HashMap::new();
    for pid in ids.iter().filter(|pid| pid.as_str() != project_id) {
        let full = crate::db::projects::project_path_string(conn, pid)?;
        let rel = full.strip_prefix(&prefix).unwrap_or(&full).to_string();
        rel_paths.insert(pid.clone(), rel);
    }

    for thread in threads.iter_mut() {
        let mut seen = std::collections::HashSet::new();
        for mail in &thread.mails {
            for pid in assignment_map.get(&mail.id).into_iter().flatten() {
                if pid != project_id && seen.insert(pid.clone()) {
                    if let Some(rel) = rel_paths.get(pid) {
                        thread.projects.push(crate::models::mail::ThreadProjectRef {
                            project_id: pid.clone(),
                            display_path: rel.clone(),
                        });
                    }
                }
            }
        }
    }
    Ok(())
}

/// 軽量メタ用の SELECT 句（本文カラムを読まない）。
pub(crate) const THREAD_META_COLUMNS: &str =
    "m.id, m.message_id, m.in_reply_to, m.\"references\", m.subject, m.date, \
     m.from_addr, m.to_addr, m.cc_addr";

pub(crate) fn row_to_thread_meta(row: &rusqlite::Row<'_>) -> rusqlite::Result<ThreadMailMeta> {
    Ok(ThreadMailMeta {
        id: row.get(0)?,
        message_id: row.get(1)?,
        in_reply_to: row.get(2)?,
        references: row.get(3)?,
        subject: row.get(4)?,
        date: row.get(5)?,
        from_addr: row.get(6)?,
        to_addr: row.get(7)?,
        cc_addr: row.get(8)?,
    })
}

/// アカウント+フォルダのメールを軽量メタとして返す（date DESC・本文を読まない）。
/// スレッド単位ページングの1段目（どのスレッドが窓に入るかの決定）に使う。
fn get_thread_metas_by_folder(
    conn: &Connection,
    account_id: &str,
    folder: &str,
) -> Result<Vec<ThreadMailMeta>, AppError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {THREAD_META_COLUMNS} FROM mails m
         WHERE m.account_id = ?1 AND m.folder = ?2
         ORDER BY m.date DESC"
    ))?;
    let metas = stmt
        .query_map(params![account_id, folder], row_to_thread_meta)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(metas)
}

/// いずれかの案件に属するメール（関連案件を含む）の軽量メタを返す（date DESC・本文を読まない）。
fn get_thread_metas_by_projects(
    conn: &Connection,
    project_ids: &[String],
) -> Result<Vec<ThreadMailMeta>, AppError> {
    if project_ids.is_empty() {
        return Ok(Vec::new());
    }
    let members = member_mail_ids_sql(&numbered_placeholders(project_ids.len()));
    let sql = format!(
        "SELECT {THREAD_META_COLUMNS} FROM mails m
         WHERE m.id IN ({members})
         ORDER BY m.date DESC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let metas = stmt
        .query_map(
            rusqlite::params_from_iter(project_ids.iter()),
            row_to_thread_meta,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(metas)
}

/// アカウント+フォルダのスレッド一覧を1ページ分返す（新しいスレッド順）。
///
/// 本文（body_text/body_html）を読むのは窓に入ったスレッドのメールだけで、
/// スレッド判定に必要な軽量メタのみ全件走査する（ADR 0006 決定5）。
pub fn get_thread_page_by_account(
    conn: &Connection,
    account_id: &str,
    folder: &str,
    limit: usize,
    offset: usize,
) -> Result<ThreadPage, AppError> {
    let metas = get_thread_metas_by_folder(conn, account_id, folder)?;
    let groups = group_mail_ids_into_threads(&metas);
    page_threads_from_groups(conn, groups, limit, offset)
}

/// 案件のスレッド一覧を1ページ分返す（サブツリー集約・新しいスレッド順）。
/// サブツリー内の他案件に直接所属するスレッドには、選択ノードからの相対パスを
/// `Thread.projects` に注釈する（選択ノード直属は注釈なし）。
pub fn get_thread_page_by_project(
    conn: &Connection,
    project_id: &str,
    limit: usize,
    offset: usize,
    unread_only: bool,
) -> Result<ThreadPage, AppError> {
    let ids = crate::db::projects::visible_subtree_ids(conn, project_id)?;
    if ids.is_empty() {
        return Err(AppError::ProjectNotFound(project_id.to_string()));
    }

    let metas = get_thread_metas_by_projects(conn, &ids)?;
    let mut groups = group_mail_ids_into_threads(&metas);
    if unread_only {
        let unread = get_unread_inbox_mail_ids(conn, project_id)?;
        groups.retain(|mail_ids| mail_ids.iter().any(|id| unread.contains(id)));
    }
    let mut page = page_threads_from_groups(conn, groups, limit, offset)?;

    let assignment_map = assignments::get_assignment_map(conn, &ids)?;
    annotate_subtree_projects(conn, &mut page.threads, &ids, project_id, &assignment_map)?;
    Ok(page)
}

/// アカウントの全フォルダのメールをスレッド判定用の軽量メタとして返す（date DESC）。
/// スレッド判定には Sent/Archive 等、INBOX 以外のメールもリンクの手がかりとして
/// 必要なためフォルダ横断で取得する。本文カラム（body_text/body_html）は読まない。
pub fn get_thread_metas_by_account(
    conn: &Connection,
    account_id: &str,
) -> Result<Vec<ThreadMailMeta>, AppError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {THREAD_META_COLUMNS} FROM mails m WHERE m.account_id = ?1 ORDER BY m.date DESC"
    ))?;
    let metas = stmt
        .query_map(params![account_id], row_to_thread_meta)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(metas)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::{get_mails_by_account, make_mail, setup_db};

    #[test]
    fn test_insert_and_get_mails() {
        let conn = setup_db();
        let mail = make_mail("m1", "<msg1@example.com>", "Hello", "2026-04-13T10:00:00");
        insert_mail(&conn, &mail).unwrap();
        let mails = get_mails_by_account(&conn, "acc1", "INBOX").unwrap();
        assert_eq!(mails.len(), 1);
        assert_eq!(mails[0].subject, "Hello");
    }

    /// INBOX 一覧でも ⚠ を出せるよう割り当て注釈を載せる。未分類メールが
    /// LEFT JOIN から漏れないこと・行が重複しないこともあわせて見る
    #[test]
    fn test_get_mails_by_account_carries_assignment_annotation() {
        let conn = setup_db();
        let project_id = crate::db::projects::insert_project(
            &conn,
            &crate::models::project::CreateProjectRequest {
                account_id: "acc1".into(),
                name: "Project Alpha".into(),
                description: None,
                color: None,
                parent_id: None,
            },
        )
        .unwrap()
        .id;

        insert_mail(
            &conn,
            &make_mail("m1", "<a@example.com>", "Assigned", "2026-04-13T10:00:00"),
        )
        .unwrap();
        insert_mail(
            &conn,
            &make_mail("m2", "<b@example.com>", "Unassigned", "2026-04-13T09:00:00"),
        )
        .unwrap();
        crate::db::assignments::assign_mail(&conn, "m1", &project_id, "ai", Some(0.55)).unwrap();

        let mails = get_mails_by_account(&conn, "acc1", "INBOX").unwrap();

        assert_eq!(mails.len(), 2, "未分類メールも1行だけ返る");
        let m1 = mails.iter().find(|m| m.id == "m1").unwrap();
        assert_eq!(m1.assigned_by.as_deref(), Some("ai"));
        assert!((m1.confidence.unwrap() - 0.55).abs() < f64::EPSILON);

        let m2 = mails.iter().find(|m| m.id == "m2").unwrap();
        assert_eq!(m2.assigned_by, None, "未割り当ては注釈なし");
        assert_eq!(m2.confidence, None);
    }

    #[test]
    fn test_insert_mail_ignores_duplicate_uid_and_keeps_existing_row() {
        let conn = setup_db();
        let original = make_mail(
            "m1",
            "<msg1@example.com>",
            "Original",
            "2026-04-13T10:00:00",
        );
        assert!(insert_mail(&conn, &original).unwrap(), "初回は挿入される");

        // 同期の多重実行を模擬: 同じ (account, folder, uid) を別idで再挿入
        let mut duplicate = make_mail(
            "m2",
            "<msg1@example.com>",
            "Duplicate",
            "2026-04-13T10:00:00",
        );
        duplicate.uid = original.uid;
        assert!(
            !insert_mail(&conn, &duplicate).unwrap(),
            "重複は挿入されない"
        );

        let mails = get_mails_by_account(&conn, "acc1", "INBOX").unwrap();
        assert_eq!(mails.len(), 1);
        assert_eq!(mails[0].id, "m1", "既存行が残る（REPLACEで消さない）");
        assert_eq!(mails[0].subject, "Original");
    }

    #[test]
    fn test_insert_mail_persists_is_read() {
        let conn = setup_db();
        let mut read_mail = make_mail("m1", "<msg1@example.com>", "Read", "2026-07-12T10:00:00");
        read_mail.is_read = true;
        let unread_mail = make_mail("m2", "<msg2@example.com>", "Unread", "2026-07-12T11:00:00");
        insert_mail(&conn, &read_mail).unwrap();
        insert_mail(&conn, &unread_mail).unwrap();

        let mails = get_mails_by_account(&conn, "acc1", "INBOX").unwrap();
        let read = mails.iter().find(|m| m.id == "m1").unwrap();
        let unread = mails.iter().find(|m| m.id == "m2").unwrap();
        assert!(read.is_read);
        assert!(!unread.is_read);
    }

    #[test]
    fn test_insert_mail_persists_body_omitted() {
        let conn = setup_db();
        let mut header_only = make_mail("m1", "<msg1@example.com>", "Big", "2026-07-12T10:00:00");
        header_only.body_omitted = true;
        insert_mail(&conn, &header_only).unwrap();
        insert_mail(
            &conn,
            &make_mail("m2", "<m2@example.com>", "S", "2026-07-12T11:00:00"),
        )
        .unwrap();

        assert!(get_mail_by_id(&conn, "m1").unwrap().body_omitted);
        assert!(!get_mail_by_id(&conn, "m2").unwrap().body_omitted);
    }

    #[test]
    fn test_insert_mail_persists_is_flagged() {
        let conn = setup_db();
        let mut flagged_mail =
            make_mail("m1", "<msg1@example.com>", "Flagged", "2026-07-12T10:00:00");
        flagged_mail.is_flagged = true;
        let plain_mail = make_mail("m2", "<msg2@example.com>", "Plain", "2026-07-12T11:00:00");
        insert_mail(&conn, &flagged_mail).unwrap();
        insert_mail(&conn, &plain_mail).unwrap();

        let mails = get_mails_by_account(&conn, "acc1", "INBOX").unwrap();
        let flagged = mails.iter().find(|m| m.id == "m1").unwrap();
        let plain = mails.iter().find(|m| m.id == "m2").unwrap();
        assert!(flagged.is_flagged);
        assert!(!plain.is_flagged);
    }

    #[test]
    fn test_update_flag_state_syncs_server_state() {
        let conn = setup_db();
        let mut m1 = make_mail("m1", "<msg1@example.com>", "A", "2026-07-12T10:00:00");
        m1.uid = 101;
        let mut m2 = make_mail("m2", "<msg2@example.com>", "B", "2026-07-12T11:00:00");
        m2.uid = 102;
        m2.is_read = true;
        insert_mail(&conn, &m1).unwrap();
        insert_mail(&conn, &m2).unwrap();

        // サーバー側: uid=101 は既読+フラグ、uid=102 は未読+フラグなし（他クライアントでの変更を模擬）
        let state: HashMap<u32, (bool, bool)> = [(101, (true, true)), (102, (false, false))]
            .into_iter()
            .collect();
        let updated = update_flag_state(&conn, "acc1", "INBOX", &state).unwrap();
        assert_eq!(updated, 2);

        let mails = get_mails_by_account(&conn, "acc1", "INBOX").unwrap();
        let m1_after = mails.iter().find(|m| m.id == "m1").unwrap();
        let m2_after = mails.iter().find(|m| m.id == "m2").unwrap();
        assert!(m1_after.is_read);
        assert!(m1_after.is_flagged);
        assert!(!m2_after.is_read);
        assert!(!m2_after.is_flagged);
    }

    #[test]
    fn test_update_flag_state_ignores_rows_with_unconfirmed_uid() {
        // UIDVALIDITY が変わった後の古い uid は、サーバーの別メールのフラグを指す
        let conn = setup_db();
        let mut stale = make_mail("m1", "<m1@example.com>", "A", "2026-07-12T10:00:00");
        stale.uid = 5;
        stale.uid_confirmed = false;
        insert_mail(&conn, &stale).unwrap();

        let flags = HashMap::from([(5u32, (true, true))]);
        assert_eq!(
            update_flag_state(&conn, "acc1", "INBOX", &flags).unwrap(),
            0
        );
        assert!(!get_mail_by_id(&conn, "m1").unwrap().is_read);
    }

    // --- UIDVALIDITY（RFC 3501 §2.3.1.1） ---

    #[test]
    fn test_first_uid_validity_is_recorded_without_reset() {
        let conn = setup_db();
        insert_mail(
            &conn,
            &make_mail("m1", "<m1@e>", "A", "2026-07-12T10:00:00"),
        )
        .unwrap();

        assert!(!apply_uid_validity(&conn, "acc1", "INBOX", 100).unwrap());
        assert_eq!(get_uid_validity(&conn, "acc1", "INBOX").unwrap(), Some(100));
        assert!(get_mail_by_id(&conn, "m1").unwrap().uid_confirmed);
    }

    #[test]
    fn test_unchanged_uid_validity_keeps_uids() {
        let conn = setup_db();
        insert_mail(
            &conn,
            &make_mail("m1", "<m1@e>", "A", "2026-07-12T10:00:00"),
        )
        .unwrap();
        apply_uid_validity(&conn, "acc1", "INBOX", 100).unwrap();

        assert!(!apply_uid_validity(&conn, "acc1", "INBOX", 100).unwrap());
        assert!(get_mail_by_id(&conn, "m1").unwrap().uid_confirmed);
    }

    #[test]
    fn test_changed_uid_validity_marks_the_folder_uids_unconfirmed() {
        let conn = setup_db();
        insert_mail(
            &conn,
            &make_mail("m1", "<m1@e>", "A", "2026-07-12T10:00:00"),
        )
        .unwrap();
        let mut other_folder = make_mail("m2", "<m2@e>", "B", "2026-07-12T10:00:00");
        other_folder.folder = "Sent".into();
        insert_mail(&conn, &other_folder).unwrap();
        apply_uid_validity(&conn, "acc1", "INBOX", 100).unwrap();

        assert!(apply_uid_validity(&conn, "acc1", "INBOX", 200).unwrap());
        assert_eq!(get_uid_validity(&conn, "acc1", "INBOX").unwrap(), Some(200));
        assert!(!get_mail_by_id(&conn, "m1").unwrap().uid_confirmed);
        assert!(
            get_mail_by_id(&conn, "m2").unwrap().uid_confirmed,
            "別フォルダは触らない"
        );
    }

    #[test]
    fn test_update_flag_state_skips_unchanged_and_unknown_uids() {
        let conn = setup_db();
        let mut m1 = make_mail("m1", "<msg1@example.com>", "A", "2026-07-12T10:00:00");
        m1.uid = 101;
        m1.is_read = true;
        insert_mail(&conn, &m1).unwrap();

        // uid=101 は既に既読・未フラグで変更なし。uid=999 は DB に存在しない
        let state: HashMap<u32, (bool, bool)> = [(101, (true, false)), (999, (true, true))]
            .into_iter()
            .collect();
        let updated = update_flag_state(&conn, "acc1", "INBOX", &state).unwrap();
        assert_eq!(updated, 0, "変更のない行・未知の uid は更新されない");
    }

    #[test]
    fn test_update_flag_state_updates_flagged_only_change() {
        let conn = setup_db();
        let mut m1 = make_mail("m1", "<msg1@example.com>", "A", "2026-07-12T10:00:00");
        m1.uid = 101;
        m1.is_read = true;
        insert_mail(&conn, &m1).unwrap();

        // is_read は変化なしだが is_flagged だけ変わるケースも更新対象になる
        let state: HashMap<u32, (bool, bool)> = [(101, (true, true))].into_iter().collect();
        let updated = update_flag_state(&conn, "acc1", "INBOX", &state).unwrap();
        assert_eq!(updated, 1);
        let mail = get_mail_by_id(&conn, "m1").unwrap();
        assert!(mail.is_flagged);
    }

    #[test]
    fn test_mark_read_updates_row_and_returns_folder_uid() {
        let conn = setup_db();
        let mut mail = make_mail("m1", "<msg1@example.com>", "A", "2026-07-12T10:00:00");
        mail.uid = 42;
        insert_mail(&conn, &mail).unwrap();

        let location = mark_read(&conn, "m1").unwrap();
        assert_eq!(
            location,
            ServerLocation {
                folder: "INBOX".into(),
                uid: 42,
                uid_confirmed: true,
                uid_validity: None,
            }
        );

        let stored = get_mail_by_id(&conn, "m1").unwrap();
        assert!(stored.is_read);
    }

    #[test]
    fn test_mark_read_missing_mail_returns_not_found() {
        let conn = setup_db();
        let result = mark_read(&conn, "nonexistent");
        assert!(matches!(result, Err(AppError::MailNotFound(_))));
    }

    #[test]
    fn test_mark_unread_updates_row_and_returns_folder_uid() {
        let conn = setup_db();
        let mut mail = make_mail("m1", "<msg1@example.com>", "A", "2026-07-12T10:00:00");
        mail.uid = 42;
        mail.is_read = true;
        insert_mail(&conn, &mail).unwrap();

        let location = mark_unread(&conn, "m1").unwrap();
        assert_eq!(
            location,
            ServerLocation {
                folder: "INBOX".into(),
                uid: 42,
                uid_confirmed: true,
                uid_validity: None,
            }
        );

        let stored = get_mail_by_id(&conn, "m1").unwrap();
        assert!(!stored.is_read);
    }

    #[test]
    fn test_mark_unread_missing_mail_returns_not_found() {
        let conn = setup_db();
        let result = mark_unread(&conn, "nonexistent");
        assert!(matches!(result, Err(AppError::MailNotFound(_))));
    }

    #[test]
    fn test_set_flagged_updates_row_and_returns_folder_uid() {
        let conn = setup_db();
        let mut mail = make_mail("m1", "<msg1@example.com>", "A", "2026-07-12T10:00:00");
        mail.uid = 42;
        insert_mail(&conn, &mail).unwrap();

        let location = set_flagged(&conn, "m1", true).unwrap();
        assert_eq!(
            location,
            ServerLocation {
                folder: "INBOX".into(),
                uid: 42,
                uid_confirmed: true,
                uid_validity: None,
            }
        );
        assert!(get_mail_by_id(&conn, "m1").unwrap().is_flagged);

        set_flagged(&conn, "m1", false).unwrap();
        assert!(!get_mail_by_id(&conn, "m1").unwrap().is_flagged);
    }

    #[test]
    fn test_set_flagged_missing_mail_returns_not_found() {
        let conn = setup_db();
        let result = set_flagged(&conn, "nonexistent", true);
        assert!(matches!(result, Err(AppError::MailNotFound(_))));
    }

    #[test]
    fn test_delete_mail_removes_row() {
        let conn = setup_db();
        let mail = make_mail("m1", "<msg1@example.com>", "Bye", "2026-07-12T10:00:00");
        insert_mail(&conn, &mail).unwrap();

        delete_mail(&conn, "m1").unwrap();

        assert!(matches!(
            get_mail_by_id(&conn, "m1"),
            Err(AppError::MailNotFound(_))
        ));
    }

    fn body_row_count(conn: &Connection) -> i64 {
        conn.query_row("SELECT COUNT(*) FROM mail_bodies", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn test_insert_mail_stores_body_in_mail_bodies() {
        let conn = setup_db();
        let mut mail = make_mail("m1", "<msg1@example.com>", "S", "2026-07-12T10:00:00");
        mail.body_html = Some("<p>Hello</p>".into());
        insert_mail(&conn, &mail).unwrap();

        let (text, html): (Option<String>, Option<String>) = conn
            .query_row(
                "SELECT body_text, body_html FROM mail_bodies WHERE mail_id = 'm1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(text, mail.body_text);
        assert_eq!(html, mail.body_html);
    }

    #[test]
    fn test_insert_sent_mail_stores_body_in_mail_bodies() {
        let conn = setup_db();
        let mail = make_mail("s1", "<s1@example.com>", "Sent", "2026-07-12T10:00:00");
        insert_sent_mail_with_next_uid(&conn, &mail).unwrap();

        assert_eq!(
            get_mail_by_id(&conn, "s1").unwrap().body_text,
            mail.body_text
        );
    }

    #[test]
    fn test_delete_mail_removes_body() {
        let conn = setup_db();
        let mail = make_mail("m1", "<msg1@example.com>", "Bye", "2026-07-12T10:00:00");
        insert_mail(&conn, &mail).unwrap();

        delete_mail(&conn, "m1").unwrap();

        assert_eq!(body_row_count(&conn), 0);
    }

    #[test]
    fn test_delete_account_removes_bodies() {
        let conn = setup_db();
        let mail = make_mail("m1", "<msg1@example.com>", "Bye", "2026-07-12T10:00:00");
        insert_mail(&conn, &mail).unwrap();

        crate::db::accounts::delete_account(&conn, "acc1").unwrap();

        assert_eq!(body_row_count(&conn), 0);
    }

    #[test]
    fn test_delete_mail_cascades_project_assignment() {
        use crate::db::{assignments, projects};
        use crate::models::project::CreateProjectRequest;

        let conn = setup_db();
        let mail = make_mail("m1", "<msg1@example.com>", "Deal", "2026-07-12T10:00:00");
        insert_mail(&conn, &mail).unwrap();
        let req = CreateProjectRequest {
            account_id: "acc1".into(),
            name: "Proj".into(),
            description: None,
            color: None,
            parent_id: None,
        };
        let proj = projects::insert_project(&conn, &req).unwrap();
        assignments::assign_mail(&conn, "m1", &proj.id, "user", None).unwrap();

        delete_mail(&conn, "m1").unwrap();

        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM mail_project_assignments WHERE mail_id = 'm1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 0, "割り当ては CASCADE で消える");
    }

    #[test]
    fn test_delete_mail_missing_returns_not_found() {
        let conn = setup_db();
        assert!(matches!(
            delete_mail(&conn, "nonexistent"),
            Err(AppError::MailNotFound(_))
        ));
    }

    #[test]
    fn test_update_folder_moves_mail() {
        let conn = setup_db();
        let mail = make_mail("m1", "<msg1@example.com>", "Keep", "2026-07-12T10:00:00");
        insert_mail(&conn, &mail).unwrap();

        update_folder(&conn, "m1", "Archive").unwrap();

        let stored = get_mail_by_id(&conn, "m1").unwrap();
        assert_eq!(stored.folder, "Archive");
        // INBOX の一覧からは消える
        assert!(get_mails_by_account(&conn, "acc1", "INBOX")
            .unwrap()
            .is_empty());
    }

    #[test]
    fn test_update_folder_does_not_collide_with_the_same_uid_in_the_destination() {
        // INBOX と Archive の uid は別の番号体系なので、同じ値の行が移動先にあるのは正常
        let conn = setup_db();
        let mut archived = make_mail("old", "<old@e>", "A", "2026-07-12T10:00:00Z");
        archived.folder = "Archive".into();
        archived.uid = 5;
        insert_mail(&conn, &archived).unwrap();
        let mut inbox = make_mail("m1", "<m1@e>", "B", "2026-07-12T11:00:00Z");
        inbox.uid = 5;
        insert_mail(&conn, &inbox).unwrap();

        update_folder(&conn, "m1", "Archive").unwrap();

        let moved = get_mail_by_id(&conn, "m1").unwrap();
        assert_eq!(moved.folder, "Archive");
        assert!(!moved.uid_confirmed);
    }

    #[test]
    fn test_server_location_carries_the_uid_validity_of_its_folder() {
        let conn = setup_db();
        let mut mail = make_mail("m1", "<m1@e>", "A", "2026-07-12T10:00:00Z");
        mail.uid = 5;
        insert_mail(&conn, &mail).unwrap();
        apply_uid_validity(&conn, "acc1", "Sent", 999).unwrap();
        assert_eq!(get_server_location(&conn, "m1").unwrap().uid_validity, None);

        apply_uid_validity(&conn, "acc1", "INBOX", 100).unwrap();
        assert_eq!(
            get_server_location(&conn, "m1").unwrap().uid_validity,
            Some(100)
        );
        assert!(matches!(
            get_server_location(&conn, "missing"),
            Err(AppError::MailNotFound(_))
        ));
    }

    #[test]
    fn test_min_uid_ignores_unconfirmed_rows() {
        let conn = setup_db();
        let mut stale = make_mail("m1", "<m1@e>", "A", "2026-07-12T10:00:00Z");
        stale.uid = 1;
        stale.uid_confirmed = false;
        insert_mail(&conn, &stale).unwrap();
        let mut bound = make_mail("m2", "<m2@e>", "B", "2026-07-12T11:00:00Z");
        bound.uid = 40;
        insert_mail(&conn, &bound).unwrap();

        assert_eq!(get_min_uid(&conn, "acc1", "INBOX").unwrap(), 40);
    }

    #[test]
    fn test_update_folder_keeps_project_assignment() {
        use crate::db::{assignments, projects};
        use crate::models::project::CreateProjectRequest;

        let conn = setup_db();
        let mail = make_mail("m1", "<msg1@example.com>", "Deal", "2026-07-12T10:00:00");
        insert_mail(&conn, &mail).unwrap();
        let req = CreateProjectRequest {
            account_id: "acc1".into(),
            name: "Proj".into(),
            description: None,
            color: None,
            parent_id: None,
        };
        let proj = projects::insert_project(&conn, &req).unwrap();
        assignments::assign_mail(&conn, "m1", &proj.id, "user", None).unwrap();

        update_folder(&conn, "m1", "Archive").unwrap();

        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM mail_project_assignments WHERE mail_id = 'm1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1, "アーカイブでは案件割り当てが維持される");
    }

    #[test]
    fn test_update_folder_missing_returns_not_found() {
        let conn = setup_db();
        assert!(matches!(
            update_folder(&conn, "nonexistent", "Archive"),
            Err(AppError::MailNotFound(_))
        ));
    }

    #[test]
    fn test_get_unread_counts_groups_by_project_and_unclassified() {
        use crate::db::{assignments, projects};
        use crate::models::project::CreateProjectRequest;

        let conn = setup_db();
        let req = CreateProjectRequest {
            account_id: "acc1".into(),
            name: "Proj".into(),
            description: None,
            color: None,
            parent_id: None,
        };
        let proj = projects::insert_project(&conn, &req).unwrap();

        // 案件に未読2・既読1、未分類に未読1、Sent（対象外）に未読1
        let mut mails_data = vec![
            ("m1", false, Some(proj.id.clone()), "INBOX"),
            ("m2", false, Some(proj.id.clone()), "INBOX"),
            ("m3", true, Some(proj.id.clone()), "INBOX"),
            ("m4", false, None, "INBOX"),
            ("m5", false, None, "Sent"),
        ];
        for (id, is_read, project_id, folder) in mails_data.drain(..) {
            let mut mail = make_mail(
                id,
                &format!("<{}@example.com>", id),
                "S",
                "2026-07-12T10:00:00",
            );
            mail.is_read = is_read;
            mail.folder = folder.into();
            insert_mail(&conn, &mail).unwrap();
            if let Some(pid) = project_id {
                assignments::assign_mail(&conn, id, &pid, "user", None).unwrap();
            }
        }

        let counts = get_unread_counts(&conn, "acc1").unwrap();
        assert_eq!(counts.by_project.get(&proj.id), Some(&2));
        assert_eq!(counts.unclassified, 1, "Sent の未読は数えない");
    }

    #[test]
    fn test_get_unread_counts_empty() {
        let conn = setup_db();
        let counts = get_unread_counts(&conn, "acc1").unwrap();
        assert!(counts.by_project.is_empty());
        assert_eq!(counts.unclassified, 0);
    }

    #[test]
    fn test_get_mail_id_by_message_id_matches_account_folder() {
        let conn = setup_db();
        let mut sent = make_mail("s1", "<mid@pigeon.local>", "件名", "2026-07-12T10:00:00");
        sent.folder = "Sent".into();
        insert_mail(&conn, &sent).unwrap();

        // 一致
        assert_eq!(
            get_mail_id_by_message_id(&conn, "acc1", "Sent", "<mid@pigeon.local>").unwrap(),
            Some("s1".to_string())
        );
        // folder 違い・message_id 違いは None
        assert_eq!(
            get_mail_id_by_message_id(&conn, "acc1", "INBOX", "<mid@pigeon.local>").unwrap(),
            None
        );
        assert_eq!(
            get_mail_id_by_message_id(&conn, "acc1", "Sent", "<other@pigeon.local>").unwrap(),
            None
        );
    }

    #[test]
    fn test_get_recent_unread_subjects_orders_by_date_desc_and_limits() {
        let conn = setup_db();
        let mut m1 = make_mail("m1", "<m1@example.com>", "Oldest", "2026-07-12T09:00:00");
        m1.is_read = false;
        let mut m2 = make_mail("m2", "<m2@example.com>", "Middle", "2026-07-12T10:00:00");
        m2.is_read = false;
        let mut m3 = make_mail("m3", "<m3@example.com>", "Newest", "2026-07-12T11:00:00");
        m3.is_read = false;
        insert_mail(&conn, &m1).unwrap();
        insert_mail(&conn, &m2).unwrap();
        insert_mail(&conn, &m3).unwrap();

        let subjects = get_recent_unread_subjects(&conn, "acc1", 2).unwrap();
        assert_eq!(subjects, vec!["Newest".to_string(), "Middle".to_string()]);
    }

    #[test]
    fn test_get_recent_unread_subjects_excludes_read_and_other_folders() {
        let conn = setup_db();
        let mut read_mail = make_mail("m1", "<m1@example.com>", "Read", "2026-07-12T10:00:00");
        read_mail.is_read = true;
        let mut sent_mail = make_mail("m2", "<m2@example.com>", "Sent", "2026-07-12T11:00:00");
        sent_mail.is_read = false;
        sent_mail.folder = "Sent".into();
        let mut unread = make_mail("m3", "<m3@example.com>", "Unread", "2026-07-12T12:00:00");
        unread.is_read = false;
        insert_mail(&conn, &read_mail).unwrap();
        insert_mail(&conn, &sent_mail).unwrap();
        insert_mail(&conn, &unread).unwrap();

        let subjects = get_recent_unread_subjects(&conn, "acc1", 10).unwrap();
        assert_eq!(subjects, vec!["Unread".to_string()]);
    }

    #[test]
    fn test_get_recent_unread_subjects_empty() {
        let conn = setup_db();
        let subjects = get_recent_unread_subjects(&conn, "acc1", 3).unwrap();
        assert!(subjects.is_empty());
    }

    #[test]
    fn test_get_max_uid() {
        let conn = setup_db();
        assert_eq!(get_max_uid(&conn, "acc1", "INBOX").unwrap(), 0);
        let mut mail = make_mail("m1", "<msg1@example.com>", "Test", "2026-04-13T10:00:00");
        mail.uid = 42;
        insert_mail(&conn, &mail).unwrap();
        assert_eq!(get_max_uid(&conn, "acc1", "INBOX").unwrap(), 42);
    }

    #[test]
    fn test_get_max_uid_propagates_real_errors() {
        // B-10: 「行なし」は Ok(0) だが、DB 破損等の実エラーを 0 に丸めてはいけない。
        // watermark が誤って 0 になると全件再取得や取りこぼしを誘発するため Err で伝播する
        let conn = setup_db();
        assert_eq!(
            get_max_uid(&conn, "acc1", "INBOX").unwrap(),
            0,
            "行なしは Ok(0)"
        );

        // 実エラーを注入: mails テーブル自体を破壊する
        conn.execute_batch("DROP TABLE mails").unwrap();
        assert!(
            get_max_uid(&conn, "acc1", "INBOX").is_err(),
            "実エラーは 0 に丸めず Err で伝播する"
        );
        assert!(get_min_uid(&conn, "acc1", "INBOX").is_err());
        assert!(get_max_confirmed_uid(&conn, "acc1", "INBOX").is_err());
    }

    #[test]
    fn test_get_min_uid() {
        // バックフィルの起点（ここより古いUIDをサーバーへ問い合わせる）
        let conn = setup_db();
        assert_eq!(get_min_uid(&conn, "acc1", "INBOX").unwrap(), 0);
        let mut m1 = make_mail("m1", "<msg1@example.com>", "Test1", "2026-04-13T10:00:00");
        m1.uid = 42;
        insert_mail(&conn, &m1).unwrap();
        let mut m2 = make_mail("m2", "<msg2@example.com>", "Test2", "2026-04-13T11:00:00");
        m2.uid = 10;
        insert_mail(&conn, &m2).unwrap();
        assert_eq!(get_min_uid(&conn, "acc1", "INBOX").unwrap(), 10);
    }

    #[test]
    fn test_get_max_confirmed_uid_ignores_unconfirmed_rows() {
        // C1 の核心: 送信時の推定 uid（未確定・大きい値）が watermark を汚染しないこと
        let conn = setup_db();
        // 確定済みの同期行（サーバー実 uid=100）
        let mut confirmed = make_mail("s1", "<a@ex.com>", "S1", "2026-07-12T10:00:00");
        confirmed.folder = "Sent".into();
        confirmed.uid = 100;
        confirmed.uid_confirmed = true;
        insert_mail(&conn, &confirmed).unwrap();
        // 送信時の推定 uid（未確定・実 uid より大きい 9999）
        let mut estimated = make_mail("s2", "<b@ex.com>", "S2", "2026-07-12T11:00:00");
        estimated.folder = "Sent".into();
        estimated.uid = 9999;
        estimated.uid_confirmed = false;
        insert_mail(&conn, &estimated).unwrap();

        // get_max_uid は推定値も含めてしまう（汚染された watermark）
        assert_eq!(get_max_uid(&conn, "acc1", "Sent").unwrap(), 9999);
        // get_max_confirmed_uid は確定行のみ → 実 uid が 100 以上のサーバー行を取りこぼさない
        assert_eq!(get_max_confirmed_uid(&conn, "acc1", "Sent").unwrap(), 100);
    }

    #[test]
    fn test_get_max_confirmed_uid_zero_when_all_unconfirmed() {
        let conn = setup_db();
        let mut estimated = make_mail("s1", "<b@ex.com>", "S", "2026-07-12T10:00:00");
        estimated.folder = "Sent".into();
        estimated.uid = 5000;
        estimated.uid_confirmed = false;
        insert_mail(&conn, &estimated).unwrap();
        // 確定行が皆無なら 0 → 初回 Sent 同期として全件対象になる
        assert_eq!(get_max_confirmed_uid(&conn, "acc1", "Sent").unwrap(), 0);
    }

    #[test]
    fn test_get_thread_metas_by_account_spans_folders_and_orders_by_date_desc() {
        // スレッド追従の判定には INBOX 以外（Sent/Archive）のメールも手がかりとして
        // 必要なため、フォルダ横断・date DESC で軽量メタを返すこと
        let conn = setup_db();
        let inbox = make_mail(
            "m1",
            "<msg1@example.com>",
            "Inbox Mail",
            "2026-04-13T10:00:00",
        );
        let mut sent = make_mail(
            "m2",
            "<msg2@example.com>",
            "Sent Mail",
            "2026-04-13T11:00:00",
        );
        sent.folder = "Sent".into();
        sent.in_reply_to = Some("<msg1@example.com>".into());
        sent.references = Some("<msg0@example.com> <msg1@example.com>".into());
        let mut archived = make_mail(
            "m3",
            "<msg3@example.com>",
            "Archived Mail",
            "2026-04-13T09:00:00",
        );
        archived.folder = "Archive".into();
        insert_mail(&conn, &inbox).unwrap();
        insert_mail(&conn, &sent).unwrap();
        insert_mail(&conn, &archived).unwrap();

        let metas = get_thread_metas_by_account(&conn, "acc1").unwrap();
        assert_eq!(metas.len(), 3, "全フォルダのメールを対象にする");
        // date DESC 順
        assert_eq!(metas[0].id, "m2");
        assert_eq!(metas[1].id, "m1");
        assert_eq!(metas[2].id, "m3");
        // スレッド判定に必要なカラムが揃っていること
        assert_eq!(metas[0].message_id, "<msg2@example.com>");
        assert_eq!(metas[0].in_reply_to, Some("<msg1@example.com>".to_string()));
        assert_eq!(
            metas[0].references,
            Some("<msg0@example.com> <msg1@example.com>".to_string())
        );
        assert_eq!(metas[0].subject, "Sent Mail");
        assert_eq!(metas[0].date, "2026-04-13T11:00:00");
    }

    #[test]
    fn test_get_thread_page_by_project_aggregates_subtree_with_relative_paths() {
        let conn = setup_db();
        crate::db::projects::insert_project_with_id(
            &conn,
            "root",
            "acc1",
            "ツアー",
            None,
            None,
            None,
        )
        .unwrap();
        crate::db::projects::insert_project_with_id(
            &conn,
            "mid",
            "acc1",
            "埼玉",
            None,
            None,
            Some("root"),
        )
        .unwrap();
        crate::db::projects::insert_project_with_id(
            &conn,
            "leaf",
            "acc1",
            "音響",
            None,
            None,
            Some("mid"),
        )
        .unwrap();

        for (mid, pid, subj) in [("m1", "root", "全体連絡"), ("m2", "leaf", "音響仕込み")]
        {
            let m = crate::test_helpers::make_mail(
                mid,
                &format!("<{mid}@ex>"),
                subj,
                "2026-07-18T10:00:00",
            );
            crate::db::mails::insert_mail(&conn, &m).unwrap();
            crate::db::assignments::assign_mail(&conn, mid, pid, "user", None).unwrap();
        }

        // root 選択: 両方のメールが見え、leaf 所属スレッドには相対パスチップ
        let threads = get_thread_page_by_project(&conn, "root", 100, 0, false)
            .unwrap()
            .threads;
        assert_eq!(threads.len(), 2);
        let leaf_thread = threads.iter().find(|t| t.subject == "音響仕込み").unwrap();
        assert_eq!(leaf_thread.projects.len(), 1);
        assert_eq!(leaf_thread.projects[0].display_path, "埼玉 > 音響");
        assert_eq!(
            leaf_thread.mails[0].assigned_project_id.as_deref(),
            Some("leaf"),
            "「正しい」の確定先は、選択中の案件ではなくメール自身の割り当て先"
        );
        let root_thread = threads.iter().find(|t| t.subject == "全体連絡").unwrap();
        assert!(
            root_thread.projects.is_empty(),
            "選択ノード直属はチップなし"
        );

        // leaf 選択: 自分の1通のみ
        let threads = get_thread_page_by_project(&conn, "leaf", 100, 0, false)
            .unwrap()
            .threads;
        assert_eq!(threads.len(), 1);
    }

    #[test]
    fn test_get_thread_page_by_project_excludes_archived_descendant_mails() {
        let conn = setup_db();
        crate::db::projects::insert_project_with_id(
            &conn,
            "root",
            "acc1",
            "ツアー",
            None,
            None,
            None,
        )
        .unwrap();
        crate::db::projects::insert_project_with_id(
            &conn,
            "arch_child",
            "acc1",
            "旧公演",
            None,
            None,
            Some("root"),
        )
        .unwrap();

        for (mid, pid, subj) in [
            ("m1", "root", "全体連絡"),
            ("m2", "arch_child", "旧公演の連絡"),
        ] {
            let m = crate::test_helpers::make_mail(
                mid,
                &format!("<{mid}@ex>"),
                subj,
                "2026-07-18T10:00:00",
            );
            crate::db::mails::insert_mail(&conn, &m).unwrap();
            crate::db::assignments::assign_mail(&conn, mid, pid, "user", None).unwrap();
        }

        // 子をアーカイブ
        crate::db::projects::archive_project(&conn, "arch_child").unwrap();

        let threads = get_thread_page_by_project(&conn, "root", 100, 0, false)
            .unwrap()
            .threads;
        assert_eq!(
            threads.len(),
            1,
            "アーカイブ済み子孫のメールは親の集約表示に含めない"
        );
        assert_eq!(threads[0].subject, "全体連絡");
    }

    #[test]
    fn test_get_thread_page_by_project_selected_node_archived_returns_own_mails() {
        let conn = setup_db();
        crate::db::projects::insert_project_with_id(
            &conn,
            "arch",
            "acc1",
            "旧公演",
            None,
            None,
            None,
        )
        .unwrap();
        let m = crate::test_helpers::make_mail("m1", "<m1@ex>", "連絡", "2026-07-18T10:00:00");
        crate::db::mails::insert_mail(&conn, &m).unwrap();
        crate::db::assignments::assign_mail(&conn, "m1", "arch", "user", None).unwrap();

        crate::db::projects::archive_project(&conn, "arch").unwrap();

        // 選択ノード自身がアーカイブ済みでも ProjectNotFound にはならず、自分の
        // メールは表示される（選択ノードは常にフィルタ対象から除外する）
        let threads = get_thread_page_by_project(&conn, "arch", 100, 0, false)
            .unwrap()
            .threads;
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].subject, "連絡");
    }

    #[test]
    fn test_thread_projects_dedup_same_sub_project() {
        // 同一スレッド内に、同じサブ案件に割り当てられたメールが複数あっても
        // Thread.projects には1エントリのみ入る（デドゥプの意図固定）
        let conn = setup_db();
        crate::db::projects::insert_project_with_id(
            &conn,
            "root",
            "acc1",
            "ツアー",
            None,
            None,
            None,
        )
        .unwrap();
        crate::db::projects::insert_project_with_id(
            &conn,
            "sub",
            "acc1",
            "音響",
            None,
            None,
            Some("root"),
        )
        .unwrap();

        // 同じスレッドになるよう In-Reply-To でつなぐ2通を sub に割り当てる
        let mut m1 = crate::test_helpers::make_mail("m1", "<m1@ex>", "件名", "2026-07-18T10:00:00");
        m1.subject = "件名".into();
        let mut m2 =
            crate::test_helpers::make_mail("m2", "<m2@ex>", "Re: 件名", "2026-07-18T11:00:00");
        m2.in_reply_to = Some("<m1@ex>".into());
        crate::db::mails::insert_mail(&conn, &m1).unwrap();
        crate::db::mails::insert_mail(&conn, &m2).unwrap();
        crate::db::assignments::assign_mail(&conn, "m1", "sub", "user", None).unwrap();
        crate::db::assignments::assign_mail(&conn, "m2", "sub", "user", None).unwrap();

        let threads = get_thread_page_by_project(&conn, "root", 100, 0, false)
            .unwrap()
            .threads;
        assert_eq!(threads.len(), 1, "In-Reply-Toで同一スレッドにまとまる");
        assert_eq!(threads[0].mails.len(), 2);
        assert_eq!(
            threads[0].projects.len(),
            1,
            "同じサブ案件は1エントリにデドゥプされる"
        );
        assert_eq!(threads[0].projects[0].project_id, "sub");
    }

    // --- スレッド単位ページング（ADR 0006 決定5） ---

    /// 独立した（互いにスレッド結合しない）メールを n 件作る。
    /// 件名フォールバック結合を避けるため件名も個別にする。
    fn insert_independent_mails(conn: &Connection, n: usize) {
        for i in 0..n {
            let m = make_mail(
                &format!("m{i:04}"),
                &format!("<m{i:04}@ex.com>"),
                &format!("Subject {i:04}"),
                &format!("2026-07-01T00:{:02}:{:02}", i / 60, i % 60),
            );
            insert_mail(conn, &m).unwrap();
        }
    }

    #[test]
    fn test_get_thread_page_by_account_limits_thread_count() {
        let conn = setup_db();
        insert_independent_mails(&conn, 10);

        let page = get_thread_page_by_account(&conn, "acc1", "INBOX", 3, 0).unwrap();
        assert_eq!(page.threads.len(), 3, "limit 件のスレッドだけ返る");
        assert!(page.has_more, "後続があれば has_more");
        // date DESC: 最新スレッドが先頭
        assert_eq!(page.threads[0].subject, "Subject 0009");
    }

    #[test]
    fn test_get_thread_page_by_account_offset_pages_without_overlap() {
        let conn = setup_db();
        insert_independent_mails(&conn, 10);

        let first = get_thread_page_by_account(&conn, "acc1", "INBOX", 4, 0).unwrap();
        let second = get_thread_page_by_account(&conn, "acc1", "INBOX", 4, 4).unwrap();
        let third = get_thread_page_by_account(&conn, "acc1", "INBOX", 4, 8).unwrap();

        assert_eq!(first.threads.len(), 4);
        assert_eq!(second.threads.len(), 4);
        assert_eq!(third.threads.len(), 2, "端数ページ");
        assert!(!third.has_more, "最終ページは has_more = false");

        // 3ページを連結すると全スレッドが重複なく1回ずつ現れる
        let mut ids: Vec<String> = first
            .threads
            .iter()
            .chain(second.threads.iter())
            .chain(third.threads.iter())
            .map(|t| t.thread_id.clone())
            .collect();
        let total = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), total, "ページ間で重複しない");
        assert_eq!(total, 10, "全スレッドを網羅する");
    }

    /// 本 PR の設計判断の核心。メール単位で切ると壊れるケースを固定する:
    /// 5通からなる1スレッドを limit=1 で取っても、5通すべてが揃って返ること。
    #[test]
    fn test_get_thread_page_keeps_threads_whole() {
        let conn = setup_db();
        let root = make_mail("r1", "<r1@ex.com>", "長いスレッド", "2026-07-01T10:00:00");
        insert_mail(&conn, &root).unwrap();
        for i in 0..4 {
            let mut reply = make_mail(
                &format!("c{i}"),
                &format!("<c{i}@ex.com>"),
                "Re: 長いスレッド",
                &format!("2026-07-01T1{}:00:00", i + 1),
            );
            reply.in_reply_to = Some("<r1@ex.com>".into());
            insert_mail(&conn, &reply).unwrap();
        }

        let page = get_thread_page_by_account(&conn, "acc1", "INBOX", 1, 0).unwrap();
        assert_eq!(page.threads.len(), 1);
        assert_eq!(
            page.threads[0].mails.len(),
            5,
            "スレッドは分断されず全メールが揃う（メール単位LIMITだとここが欠ける）"
        );
        assert_eq!(page.threads[0].mail_count, 5);
        assert!(!page.has_more, "5通は1スレッドなので後続なし");
    }

    #[test]
    fn test_get_thread_page_by_account_boundaries() {
        let conn = setup_db();

        // 0件
        let empty = get_thread_page_by_account(&conn, "acc1", "INBOX", 10, 0).unwrap();
        assert!(empty.threads.is_empty());
        assert!(!empty.has_more);

        // 1件
        insert_independent_mails(&conn, 1);
        let one = get_thread_page_by_account(&conn, "acc1", "INBOX", 10, 0).unwrap();
        assert_eq!(one.threads.len(), 1);
        assert!(!one.has_more);

        // 上限ちょうど: 5スレッドを limit=5 で取ると has_more = false
        let conn = setup_db();
        insert_independent_mails(&conn, 5);
        let exact = get_thread_page_by_account(&conn, "acc1", "INBOX", 5, 0).unwrap();
        assert_eq!(exact.threads.len(), 5);
        assert!(
            !exact.has_more,
            "上限ちょうどで後続なしなら has_more = false"
        );

        // limit = 0 は空ページ（後続はある）
        let zero = get_thread_page_by_account(&conn, "acc1", "INBOX", 0, 0).unwrap();
        assert!(zero.threads.is_empty());
        assert!(zero.has_more);

        // offset が全件を超えたら空
        let past = get_thread_page_by_account(&conn, "acc1", "INBOX", 5, 99).unwrap();
        assert!(past.threads.is_empty());
        assert!(!past.has_more);
    }

    /// ページングしても割り当て注釈（⚠ 表示に必要）が落ちないこと
    #[test]
    fn test_get_thread_page_carries_assignment_annotation() {
        let conn = setup_db();
        crate::db::projects::insert_project_with_id(&conn, "p1", "acc1", "P", None, None, None)
            .unwrap();
        insert_independent_mails(&conn, 3);
        crate::db::assignments::assign_mail(&conn, "m0002", "p1", "ai", Some(0.55)).unwrap();

        let page = get_thread_page_by_account(&conn, "acc1", "INBOX", 10, 0).unwrap();
        let mail = page
            .threads
            .iter()
            .flat_map(|t| t.mails.iter())
            .find(|m| m.id == "m0002")
            .unwrap();
        assert_eq!(mail.assigned_by.as_deref(), Some("ai"));
        assert!((mail.confidence.unwrap() - 0.55).abs() < f64::EPSILON);
    }

    /// 一覧は INBOX に限定される（Sent 等が混ざらない）が、スレッド判定の
    /// 手がかりとしての横断メタ取得（get_thread_metas_by_account）は別物
    #[test]
    fn test_get_thread_page_by_account_filters_folder() {
        let conn = setup_db();
        let inbox = make_mail("m1", "<m1@ex.com>", "Inbox", "2026-07-01T10:00:00");
        let mut sent = make_mail("m2", "<m2@ex.com>", "Sent", "2026-07-01T11:00:00");
        sent.folder = "Sent".into();
        insert_mail(&conn, &inbox).unwrap();
        insert_mail(&conn, &sent).unwrap();

        let page = get_thread_page_by_account(&conn, "acc1", "INBOX", 10, 0).unwrap();
        assert_eq!(page.threads.len(), 1);
        assert_eq!(page.threads[0].subject, "Inbox");
    }

    #[test]
    fn test_get_thread_page_by_project_limits_and_keeps_threads_whole() {
        let conn = setup_db();
        crate::db::projects::insert_project_with_id(&conn, "p1", "acc1", "P", None, None, None)
            .unwrap();
        // 独立スレッド3件 + 2通スレッド1件 を p1 に割り当てる
        insert_independent_mails(&conn, 3);
        let mut reply = make_mail(
            "rep",
            "<rep@ex.com>",
            "Re: Subject 0000",
            "2026-07-02T10:00:00",
        );
        reply.in_reply_to = Some("<m0000@ex.com>".into());
        insert_mail(&conn, &reply).unwrap();
        for id in ["m0000", "m0001", "m0002", "rep"] {
            crate::db::assignments::assign_mail(&conn, id, "p1", "user", None).unwrap();
        }

        let page = get_thread_page_by_project(&conn, "p1", 1, 0, false).unwrap();
        assert_eq!(page.threads.len(), 1);
        assert!(page.has_more);
        // 最新スレッドは rep を含む m0000 のスレッド（2通揃う）
        assert_eq!(page.threads[0].mails.len(), 2, "スレッドが分断されない");

        let all = get_thread_page_by_project(&conn, "p1", 10, 0, false).unwrap();
        assert_eq!(all.threads.len(), 3, "全スレッド");
        assert!(!all.has_more);
    }

    #[test]
    fn test_get_thread_page_by_project_unread_only() {
        let conn = setup_db();
        crate::db::projects::insert_project_with_id(&conn, "p1", "acc1", "P", None, None, None)
            .unwrap();
        insert_independent_mails(&conn, 5);
        let mut reply = make_mail(
            "rep",
            "<rep@ex.com>",
            "Re: Subject 0000",
            "2026-07-02T10:00:00",
        );
        reply.in_reply_to = Some("<m0000@ex.com>".into());
        insert_mail(&conn, &reply).unwrap();
        for id in ["m0000", "m0001", "m0002", "m0003", "m0004", "rep"] {
            crate::db::assignments::assign_mail(&conn, id, "p1", "user", None).unwrap();
            mark_read(&conn, id).unwrap();
        }
        // 未読: スレッドの片方 / 単独 2 通 / INBOX 外（未読バッジに数えない）
        for id in ["m0000", "m0001", "m0002", "m0003"] {
            mark_unread(&conn, id).unwrap();
        }
        update_folder(&conn, "m0003", "Archive").unwrap();

        let all = get_thread_page_by_project(&conn, "p1", 10, 0, true).unwrap();
        assert_eq!(all.threads.len(), 3);
        assert!(!all.has_more);
        assert_eq!(all.threads[0].mails.len(), 2, "既読のメールも揃えて返す");

        let first = get_thread_page_by_project(&conn, "p1", 2, 0, true).unwrap();
        assert_eq!(first.threads.len(), 2, "絞ってからページを切る");
        assert!(first.has_more);
    }

    #[test]
    fn test_get_thread_page_by_project_boundaries() {
        let conn = setup_db();
        crate::db::projects::insert_project_with_id(&conn, "p1", "acc1", "P", None, None, None)
            .unwrap();

        let empty = get_thread_page_by_project(&conn, "p1", 10, 0, false).unwrap();
        assert!(empty.threads.is_empty());
        assert!(!empty.has_more);

        insert_independent_mails(&conn, 2);
        for id in ["m0000", "m0001"] {
            crate::db::assignments::assign_mail(&conn, id, "p1", "user", None).unwrap();
        }
        let exact = get_thread_page_by_project(&conn, "p1", 2, 0, false).unwrap();
        assert_eq!(exact.threads.len(), 2);
        assert!(!exact.has_more, "上限ちょうど");

        let past = get_thread_page_by_project(&conn, "p1", 2, 5, false).unwrap();
        assert!(past.threads.is_empty());
    }

    /// 階層集約（サブツリー）の相対パス注釈がページングでも維持されること
    #[test]
    fn test_get_thread_page_by_project_keeps_subtree_annotation() {
        let conn = setup_db();
        crate::db::projects::insert_project_with_id(
            &conn,
            "root",
            "acc1",
            "ツアー",
            None,
            None,
            None,
        )
        .unwrap();
        crate::db::projects::insert_project_with_id(
            &conn,
            "leaf",
            "acc1",
            "音響",
            None,
            None,
            Some("root"),
        )
        .unwrap();
        let m = make_mail("m1", "<m1@ex>", "音響仕込み", "2026-07-18T10:00:00");
        insert_mail(&conn, &m).unwrap();
        crate::db::assignments::assign_mail(&conn, "m1", "leaf", "user", None).unwrap();

        let page = get_thread_page_by_project(&conn, "root", 10, 0, false).unwrap();
        assert_eq!(page.threads.len(), 1);
        assert_eq!(page.threads[0].projects.len(), 1);
        assert_eq!(page.threads[0].projects[0].display_path, "音響");
    }

    #[test]
    fn test_get_thread_page_by_project_missing_project() {
        let conn = setup_db();
        assert!(matches!(
            get_thread_page_by_project(&conn, "no-such", 10, 0, false),
            Err(AppError::ProjectNotFound(_))
        ));
    }

    #[test]
    fn test_get_thread_metas_by_account_excludes_other_accounts() {
        let conn = setup_db();
        conn.execute(
            "INSERT INTO accounts (id, name, email, imap_host, smtp_host, auth_type, provider)
             VALUES ('acc2', 'Other', 'other@example.com', 'imap.example.com', 'smtp.example.com', 'plain', 'other')",
            [],
        )
        .unwrap();
        let mine = make_mail("m1", "<msg1@example.com>", "Mine", "2026-04-13T10:00:00");
        let mut theirs = make_mail("m2", "<msg2@example.com>", "Theirs", "2026-04-13T10:00:00");
        theirs.account_id = "acc2".into();
        insert_mail(&conn, &mine).unwrap();
        insert_mail(&conn, &theirs).unwrap();

        let metas = get_thread_metas_by_account(&conn, "acc1").unwrap();
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].id, "m1");
    }

    #[test]
    fn test_get_mail_reports_database_failure_as_such() {
        // 「存在しない」に丸めると、ロック競合などの一時的な障害で呼び出し側が
        // 削除済みと判断してしまう
        let conn = setup_db();
        conn.execute_batch("PRAGMA foreign_keys = OFF; DROP TABLE mails;")
            .unwrap();
        assert!(matches!(
            get_mail_by_id(&conn, "m1"),
            Err(AppError::Database(_))
        ));
    }
}
