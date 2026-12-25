//! Shared test helper functions used across multiple test modules.
//!
//! This module consolidates duplicated setup_db / make_mail / insert_test_mail
//! helpers that were previously copy-pasted in commands and db test modules.

use crate::db::mails::{row_to_mail_with_assignment, MAIL_BODY_JOIN, MAIL_COLUMNS_PREFIXED};
use crate::db::migrations;
use crate::error::AppError;
use crate::models::mail::Mail;
use rusqlite::{params, Connection};

/// Create an in-memory SQLite database with migrations applied and a default test account.
///
/// The test account has id="acc1", email="test@example.com".
///
/// 本番 (lib.rs) と同様に外部キー強制を明示的に有効化する。
/// bundled SQLite は SQLITE_DEFAULT_FOREIGN_KEYS=1 でビルドされるためデフォルトでも
/// ON になるが、ビルド設定に依存せず本番と同じ挙動を保証するため明示する。
pub fn setup_db() -> Connection {
    crate::db::vec_ext::register();
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    migrations::run_migrations(&conn).unwrap();
    conn.execute(
        "INSERT INTO accounts (id, name, email, imap_host, smtp_host, auth_type, provider)
         VALUES ('acc1', 'Test', 'test@example.com', 'imap.example.com', 'smtp.example.com', 'plain', 'other')",
        [],
    )
    .unwrap();
    conn
}

/// Create a test Mail with the given parameters.
///
/// Uses account_id="acc1" and sensible defaults for other fields.
pub fn make_mail(id: &str, message_id: &str, subject: &str, date: &str) -> Mail {
    Mail {
        id: id.into(),
        account_id: "acc1".into(),
        folder: "INBOX".into(),
        message_id: message_id.into(),
        in_reply_to: None,
        references: None,
        from_addr: "sender@example.com".into(),
        to_addr: "me@example.com".into(),
        cc_addr: None,
        subject: subject.into(),
        body_text: Some("Hello".into()),
        body_html: None,
        date: date.into(),
        has_attachments: false,
        raw_size: None,
        // (account_id, folder, uid) は UNIQUE (migrate_v6) のため、
        // id から決定的に導出して同一アカウント内での衝突を避ける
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

/// Insert a test mail with minimal parameters (for classify tests).
///
/// Creates a mail with the given `id` and `subject`, using defaults for
/// everything else, and inserts it into the database.
/// テスト用の GCP サービスアカウント JSON を返す（プロセス内で1度だけ生成）。
///
/// 秘密鍵はテスト実行時に動的生成する使い捨てで、実在の GCP プロジェクトには
/// 紐づかない。PEM 形式の鍵ブロックをリポジトリにコミットしない
/// （シークレットスキャナ誤検知・悪しき前例化の防止）。
/// **本物のサービスアカウント鍵をテストに埋め込まないこと。**
pub fn test_sa_json() -> &'static str {
    use std::sync::OnceLock;
    static SA_JSON: OnceLock<String> = OnceLock::new();
    SA_JSON.get_or_init(|| {
        use rsa::pkcs8::{EncodePrivateKey, LineEnding};
        let key = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 2048)
            .expect("test RSA key generation failed");
        let pem = key
            .to_pkcs8_pem(LineEnding::LF)
            .expect("test key PEM encoding failed")
            .to_string();
        serde_json::json!({
            "type": "service_account",
            "project_id": "test-project",
            "private_key_id": "testkeyid",
            "private_key": pem,
            "client_email": "test@test-project.iam.gserviceaccount.com",
            "client_id": "123456789",
            "token_uri": "https://oauth2.googleapis.com/token",
        })
        .to_string()
    })
}

/// アーカイブ済みの枝を持つ案件の木と、各案件に 1 通ずつのメール（`m-<案件ID>`）を作る。
///
/// root ─ active
///      └ archived（アーカイブ済み）─ archived-child（アーカイブ済み）
///                                  └ unmarked（印の無い子。過去のマージで作られうる形）
pub fn insert_archived_subtree(conn: &Connection) {
    for (id, parent) in [
        ("root", None),
        ("active", Some("root")),
        ("archived", Some("root")),
        ("archived-child", Some("archived")),
        ("unmarked", Some("archived")),
    ] {
        crate::db::projects::insert_project_with_id(conn, id, "acc1", id, None, None, parent)
            .unwrap();
        let mail_id = format!("m-{id}");
        let message_id = format!("<{id}@ex.com>");
        let mut mail = make_mail(&mail_id, &message_id, id, "2026-07-18T10:00:00");
        mail.body_text = Some("スピーカーの予算".into());
        crate::db::mails::insert_mail(conn, &mail).unwrap();
        crate::db::assignments::assign_mail(conn, &mail_id, id, "user", None).unwrap();
    }
    crate::db::projects::archive_project(conn, "archived").unwrap();
    conn.execute(
        "UPDATE projects SET is_archived = FALSE WHERE id = 'unmarked'",
        [],
    )
    .unwrap();
}

/// 案件の一覧に出るメールの ID（昇順）。
pub fn listed_mail_ids(conn: &Connection, project_id: &str) -> Vec<String> {
    let page =
        crate::db::mails::get_thread_page_by_project(conn, project_id, 100, 0, false).unwrap();
    let mut ids: Vec<String> = page
        .threads
        .into_iter()
        .flat_map(|thread| thread.mails)
        .map(|mail| mail.id)
        .collect();
    ids.sort();
    ids
}

/// どのアカウントのサーバーへ接続したかを数えるための偽の IMAP サーバー。
/// 接続を受けたらすぐに切るので、操作そのものは失敗する。
pub struct FakeImapServer {
    pub port: u16,
    connections: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl FakeImapServer {
    pub fn start() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = connections.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                // 切断より先に数える（操作が戻った時点で数え終わっているように）
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                drop(stream);
            }
        });
        Self { port, connections }
    }

    pub fn connections(&self) -> usize {
        self.connections.load(std::sync::atomic::Ordering::SeqCst)
    }
}

pub fn insert_test_mail(conn: &Connection, id: &str, subject: &str) {
    let mail = make_mail(
        id,
        &format!("<{}@test.com>", id),
        subject,
        "2026-04-13T10:00:00",
    );
    crate::db::mails::insert_mail(conn, &mail).unwrap();
}

/// `insert_test_mail` で入れたメール `parent_id` への返信を入れる。送信者が同じなので、
/// 親を案件へ確定すると、返信はスレッド追従でその案件へ入る。
pub fn insert_reply(conn: &Connection, id: &str, parent_id: &str) {
    let mut mail = make_mail(
        id,
        &format!("<{}@test.com>", id),
        "Re: reply",
        "2026-04-13T11:00:00",
    );
    mail.in_reply_to = Some(format!("<{}@test.com>", parent_id));
    crate::db::mails::insert_mail(conn, &mail).unwrap();
}

/// 指定したメールを載せた新規案件の候補。
pub fn project_candidate(
    candidate_id: &str,
    mail_ids: &[&str],
) -> crate::classifier::candidates::ProjectCandidate {
    crate::classifier::candidates::ProjectCandidate {
        candidate_id: candidate_id.into(),
        name: "候補".into(),
        description: "説明".into(),
        parent_project_id: None,
        mails: mail_ids
            .iter()
            .map(|id| crate::classifier::candidates::CandidateMail {
                mail_id: id.to_string(),
                subject: "件名".into(),
                from_addr: "sender@example.com".into(),
                date: "2026-04-13T10:00:00".into(),
                uncertain: false,
            })
            .collect(),
    }
}

/// メールの割り当て先の案件。未分類なら None。
pub fn assigned_project(conn: &Connection, mail_id: &str) -> Option<String> {
    crate::db::assignments::get_assignment_info(conn, mail_id)
        .unwrap()
        .map(|(project_id, _, _)| project_id)
}

/// フォルダ内のメールを全件返す（date DESC・割り当て注釈つき）。
/// 件数の上限が無いため本番には置かない（ADR 0006 決定5。本番は db::mails のページング版を使う）。
pub fn get_mails_by_account(
    conn: &Connection,
    account_id: &str,
    folder: &str,
) -> Result<Vec<Mail>, AppError> {
    // 未分類メールも返す必要があるため LEFT JOIN。割り当てが無い行では
    // assigned_by / confidence が NULL になり、注釈は None になる
    let mut stmt = conn.prepare(&format!(
        "SELECT {}, mpa.assigned_by, mpa.confidence, mpa.project_id FROM mails m
         {MAIL_BODY_JOIN}
         LEFT JOIN mail_project_assignments mpa ON mpa.mail_id = m.id
         WHERE m.account_id = ?1 AND m.folder = ?2
         ORDER BY m.date DESC",
        *MAIL_COLUMNS_PREFIXED
    ))?;
    let mails = stmt
        .query_map(params![account_id, folder], row_to_mail_with_assignment)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(mails)
}

/// 決まった答えを返し、見せられた文を記録する Confirmer。
pub struct FakeConfirmer {
    answer: bool,
    shown: std::sync::Mutex<Vec<String>>,
}

impl FakeConfirmer {
    pub fn answering(answer: bool) -> Self {
        Self {
            answer,
            shown: std::sync::Mutex::new(Vec::new()),
        }
    }

    pub fn shown(&self) -> Vec<String> {
        self.shown.lock().unwrap().clone()
    }
}

impl crate::usecase::Confirmer for FakeConfirmer {
    fn confirm(&self, summary: &str) -> Result<bool, AppError> {
        self.shown.lock().unwrap().push(summary.to_string());
        Ok(self.answer)
    }
}

/// 登録済みの use case を `driver` として実行し、結果と監査の記録を返す。
pub fn dispatch_as(
    driver: crate::usecase::Driver,
    db: &crate::state::DbState,
    store: &crate::secure_store::SecureStore,
    name: &str,
    input: serde_json::Value,
) -> (
    Result<serde_json::Value, crate::error::AppError>,
    Vec<crate::usecase::AuditEntry>,
) {
    let mut registry = crate::usecase::Registry::new();
    crate::usecase::cases::register_all(&mut registry);
    let (pending, batches, locks) = (
        crate::classifier::service::PendingClassifications::new(),
        crate::classifier::service::ClassifyBatches::new(),
        crate::state::SyncLocks::new(),
    );
    let sink = crate::usecase::InMemoryAuditSink::new();
    let ctx = crate::context::Ctx::new_for_test(db, &pending, &batches, &locks)
        .with_secure_store(store)
        .with_driver(driver)
        .with_audit_sink(&sink);
    let out =
        tauri::async_runtime::block_on(crate::usecase::dispatch(&registry, name, input, &ctx));
    (out, sink.entries())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 本番 (lib.rs) は接続直後に PRAGMA foreign_keys = ON を設定している。
    /// テスト用 DB も同じ設定でなければ FK/CASCADE 依存のバグを検出できないため、
    /// setup_db が返す接続で外部キー強制が有効であることを保証する。
    #[test]
    fn test_setup_db_enables_foreign_keys() {
        let conn = setup_db();
        let fk: i64 = conn
            .query_row("PRAGMA foreign_keys;", [], |row| row.get(0))
            .unwrap();
        assert_eq!(fk, 1, "setup_db must enable PRAGMA foreign_keys");
    }

    /// FK 強制が実際に効いていること（存在しない親への子行挿入が失敗すること）を確認する。
    #[test]
    fn test_setup_db_enforces_foreign_keys() {
        let conn = setup_db();
        let mut mail = make_mail("m1", "<m1@test.com>", "Subject", "2026-04-13T10:00:00");
        mail.account_id = "no-such-account".into();
        let result = crate::db::mails::insert_mail(&conn, &mail);
        assert!(
            result.is_err(),
            "inserting a mail for a nonexistent account must violate FK"
        );
    }
}
