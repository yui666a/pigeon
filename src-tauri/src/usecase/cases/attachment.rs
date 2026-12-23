//! 添付ファイルの取得の use case。

use serde::Deserialize;

use crate::attachment_cache::{attachments_cache_root, cache_attachments, load_cached_attachments};
use crate::context::Ctx;
use crate::db::{accounts, mails};
use crate::error::AppError;
use crate::mail_sync::imap_client;
use crate::mail_sync::mail_policy::ensure_raw_fetchable;
use crate::mail_sync::sync_service::server_folder_for;
use crate::models::account::Account;
use crate::models::attachment::Attachment;
use crate::models::mail::ServerLocation;
use crate::usecase::{Registry, Risk, UseCase};

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ListAttachmentsInput {
    pub mail_id: String,
}

/// メールの添付（本文中の cid 画像を含む）を返す。キャッシュが無ければ IMAP から
/// 元メールを取得して抽出し、キャッシュする。
pub struct ListAttachmentsUseCase;

#[async_trait::async_trait]
impl UseCase for ListAttachmentsUseCase {
    type Input = ListAttachmentsInput;
    type Output = Vec<Attachment>;

    fn name(&self) -> &'static str {
        "list_attachments"
    }

    /// 画面でメールを開くたびに呼ばれるので、サーバーへ取りに行くときだけ監査に残す
    fn risk(&self, input: &Self::Input, ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(match locate(ctx, &input.mail_id)? {
            Source::Local(_) => Risk::Read,
            Source::Server { .. } => Risk::Reversible,
        })
    }

    fn ui_only(&self) -> bool {
        true
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        let mail_id = input.mail_id.as_str();
        let (location, account) = match locate(ctx, mail_id)? {
            Source::Local(attachments) => return Ok(attachments),
            Source::Server { .. } if ctx.is_read_only() => {
                // 手元にあると判定した後にキャッシュが消えた。監査を通さずに
                // サーバーへ取りに行かないよう、取り直しを求める
                return Err(AppError::AttachmentCacheMissing(mail_id.to_string()));
            }
            Source::Server { location, account } => (location, account),
        };
        let raw = fetch_raw_mail(ctx, &account, location).await?;
        ctx.with_conn(|conn| cache_attachments(conn, &attachments_cache_root(), mail_id, &raw))
    }
}

/// 添付をどこから得るか。
enum Source {
    /// 手元にある（添付の無いメールは空）
    Local(Vec<Attachment>),
    Server {
        location: ServerLocation,
        account: Account,
    },
}

/// 添付の在りかを調べる。手元に無く、サーバーからも取得できないメール（アーカイブ済み・
/// uid 未確定）はエラーにする。`risk` と `run` の両方で使い、判定を揃える。
fn locate(ctx: &Ctx, mail_id: &str) -> Result<Source, AppError> {
    ctx.with_conn(|conn| {
        let mail = mails::get_mail_by_id(conn, mail_id)?;
        if !mail.has_attachments {
            return Ok(Source::Local(Vec::new()));
        }
        if let Some(cached) = load_cached_attachments(conn, mail_id)? {
            return Ok(Source::Local(cached));
        }
        let location = mails::get_server_location(conn, mail_id)?;
        ensure_raw_fetchable(&location.folder, location.uid_confirmed)?;
        let account = accounts::get_account(conn, &mail.account_id)?;
        Ok(Source::Server { location, account })
    })
}

/// 添付・インライン画像の抽出元になる元メールをサーバーから取得する。
/// `location` は取得してよいか（mail_policy::ensure_raw_fetchable）を確かめたもの。
async fn fetch_raw_mail(
    ctx: &Ctx<'_>,
    account: &Account,
    mut location: ServerLocation,
) -> Result<Vec<u8>, AppError> {
    let credentials =
        crate::credentials::resolve_imap_credentials(account, ctx.secure_store()?).await?;
    let mut session = imap_client::connect(account, &credentials).await?;
    let raw = match server_folder_for(ctx.db(), &mut session, &location.folder).await {
        Ok(folder) => {
            location.folder = folder;
            imap_client::fetch_mail_raw(&mut session, &location).await
        }
        Err(e) => Err(e),
    };
    imap_client::close(session).await;
    raw
}

pub fn register_attachment_cases(registry: &mut Registry) {
    registry.register(ListAttachmentsUseCase);
}

#[cfg(test)]
mod tests {

    use serde_json::{json, Value};

    use super::*;
    use crate::classifier::service::{ClassifyBatches, PendingClassifications};
    use crate::models::mail::Mail;
    use crate::state::{DbState, SecureStoreState, SyncLocks};
    use crate::test_helpers::setup_db;
    use crate::usecase::{dispatch, InMemoryAuditSink};

    const MULTIPART_EMAIL: &[u8] = b"From: sender@example.com\r\n\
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
        --BOUNDARY--\r\n";

    /// 添付のあるメール m1 の添付を求め、結果と監査に残った Risk を返す。
    /// サーバーへ取りに行こうとすると、SecureStore を開けずに Stronghold エラーになる。
    async fn list(
        edit: impl FnOnce(&mut Mail),
        cache: Option<&std::path::Path>,
    ) -> (Result<Value, AppError>, Vec<Risk>) {
        let conn = setup_db();
        let mut mail = crate::test_helpers::make_mail("m1", "<m1@e>", "S", "2026-07-12T10:00:00Z");
        mail.has_attachments = true;
        edit(&mut mail);
        mails::insert_mail(&conn, &mail).expect("mail");
        if let Some(dir) = cache {
            cache_attachments(&conn, dir, "m1", MULTIPART_EMAIL).expect("cache");
        }
        let db = DbState::new(conn);
        let store = SecureStoreState::lazy(|| Err(AppError::Stronghold("closed".into())));
        let (pending, batches, locks) = (
            PendingClassifications::new(),
            ClassifyBatches::new(),
            SyncLocks::new(),
        );
        let sink = InMemoryAuditSink::new();
        let ctx = Ctx::new(&db, &store, &pending, &batches, &locks).with_audit_sink(&sink);
        let mut registry = Registry::new();
        register_attachment_cases(&mut registry);

        let input = json!({ "mail_id": "m1" });
        let result = dispatch(&registry, "list_attachments", input, &ctx).await;
        (result, sink.entries().iter().map(|e| e.risk).collect())
    }

    #[tokio::test]
    async fn test_cached_attachments_are_returned_without_contacting_the_server() {
        let dir = tempfile::tempdir().expect("tempdir");

        let (result, audited) = list(|_| {}, Some(dir.path())).await;

        let attachments: Vec<Attachment> =
            serde_json::from_value(result.expect("list")).expect("deserialize");
        assert_eq!(attachments.len(), 1);
        assert_eq!(attachments[0].filename, "report.pdf");
        assert!(audited.is_empty(), "見るだけなら監査に残さない");
    }

    #[tokio::test]
    async fn test_fetching_from_the_server_is_audited() {
        let (result, audited) = list(|_| {}, None).await;

        assert!(matches!(result, Err(AppError::Stronghold(_))), "{result:?}");
        assert_eq!(audited, [Risk::Reversible]);
    }

    #[tokio::test]
    async fn test_unfetchable_mail_is_refused_before_contacting_the_server() {
        let archived = |mail: &mut Mail| mail.folder = "Archive".into();
        let unconfirmed = |mail: &mut Mail| mail.uid_confirmed = false;
        for (result, audited) in [list(archived, None).await, list(unconfirmed, None).await] {
            assert!(matches!(result, Err(AppError::Validation(_))), "{result:?}");
            assert!(audited.is_empty(), "サーバーに触れないので監査に残さない");
        }
    }
}
