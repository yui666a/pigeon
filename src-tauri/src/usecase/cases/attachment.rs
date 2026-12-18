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
        Ok(match cached_attachments(ctx, &input.mail_id)? {
            Some(_) => Risk::Read,
            None => Risk::Reversible,
        })
    }

    fn ui_only(&self) -> bool {
        true
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        let mail_id = input.mail_id.as_str();
        if let Some(cached) = cached_attachments(ctx, mail_id)? {
            return Ok(cached);
        }
        let (location, account) = ctx.with_conn(|conn| {
            let location = mails::get_server_location(conn, mail_id)?;
            ensure_raw_fetchable(&location.folder, location.uid_confirmed)?;
            let mail = mails::get_mail_by_id(conn, mail_id)?;
            Ok((location, accounts::get_account(conn, &mail.account_id)?))
        })?;
        let raw = fetch_raw_mail(ctx, &account, location).await?;
        ctx.with_conn(|conn| cache_attachments(conn, &attachments_cache_root(), mail_id, &raw))
    }
}

/// サーバーに触れずに返せる添付。取得が要るなら None。
fn cached_attachments(ctx: &Ctx, mail_id: &str) -> Result<Option<Vec<Attachment>>, AppError> {
    ctx.with_conn(|conn| {
        if mails::get_mail_by_id(conn, mail_id)?.has_attachments {
            load_cached_attachments(conn, mail_id)
        } else {
            Ok(Some(Vec::new()))
        }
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
    use std::sync::Mutex;

    use serde_json::{json, Value};

    use super::*;
    use crate::classifier::service::{ClassifyBatches, PendingClassifications};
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

    /// メール m1（添付あり）の添付を求め、結果と監査に残った Risk を返す。
    /// SecureStore を開こうとしたら失敗する（サーバーへ取りに行かないことの確認）。
    async fn list(
        folder: &str,
        cache: Option<&std::path::Path>,
    ) -> (Result<Value, AppError>, Vec<Risk>) {
        let conn = setup_db();
        let mut mail = crate::test_helpers::make_mail("m1", "<m1@e>", "S", "2026-07-12T10:00:00Z");
        mail.has_attachments = true;
        mail.folder = folder.into();
        mails::insert_mail(&conn, &mail).expect("mail");
        if let Some(dir) = cache {
            cache_attachments(&conn, dir, "m1", MULTIPART_EMAIL).expect("cache");
        }
        let db = DbState(Mutex::new(conn));
        let store = SecureStoreState::lazy(|| panic!("サーバーへ取りに行かないなら開かない"));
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

        let (result, audited) = list("INBOX", Some(dir.path())).await;

        let attachments: Vec<Attachment> =
            serde_json::from_value(result.expect("list")).expect("deserialize");
        assert_eq!(attachments.len(), 1);
        assert_eq!(attachments[0].filename, "report.pdf");
        assert!(audited.is_empty(), "見るだけなら監査に残さない");
    }

    #[tokio::test]
    async fn test_archived_mail_without_cache_is_refused_before_opening_the_secure_store() {
        let (result, audited) = list("Archive", None).await;

        assert!(matches!(result, Err(AppError::Validation(_))));
        assert_eq!(audited, [Risk::Reversible], "取りに行こうとしたことは残る");
    }
}
