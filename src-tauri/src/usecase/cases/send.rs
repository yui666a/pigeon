//! 送信の Sensitive use case（Phase 4-3）。本体は send_commands::send_mail_service。

use crate::commands::send_commands::{send_mail_service, SendMailRequest};
use crate::context::Ctx;
use crate::error::AppError;
use crate::usecase::{Registry, Risk, UseCase};

/// メール送信。取り消し不能な外向き操作の代表であり、常に Sensitive。
pub struct SendMailUseCase;

#[async_trait::async_trait]
impl UseCase for SendMailUseCase {
    type Input = SendMailRequest;
    type Output = ();

    fn name(&self) -> &'static str {
        "send_mail"
    }

    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Sensitive)
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        send_mail_service(
            ctx.db(),
            ctx.secure_store()?,
            ctx.approved_attachments(),
            input,
        )
        .await
    }
}

pub fn register_send_cases(registry: &mut Registry) {
    registry.register(SendMailUseCase);
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::classifier::service::{ClassifyBatches, PendingClassifications};
    use crate::state::{DbState, SyncLocks};
    use crate::test_helpers::setup_db;

    fn build_states() -> (DbState, PendingClassifications, ClassifyBatches, SyncLocks) {
        (
            DbState(Mutex::new(setup_db())),
            PendingClassifications::new(),
            ClassifyBatches::new(),
            SyncLocks::new(),
        )
    }

    fn make_request() -> SendMailRequest {
        SendMailRequest {
            account_id: "acc1".into(),
            to: vec!["to@example.com".into()],
            cc: vec![],
            bcc: vec![],
            subject: "件名".into(),
            body_text: "本文".into(),
            body_html: None,
            reply_to_mail_id: None,
            attachments: vec![],
        }
    }

    #[test]
    fn test_send_mail_is_always_sensitive() {
        let (db, pending, batches, locks) = build_states();
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks);
        assert_eq!(
            SendMailUseCase.risk(&make_request(), &ctx).unwrap(),
            Risk::Sensitive
        );
    }

    #[tokio::test]
    async fn test_send_without_attachments_does_not_need_an_approved_list() {
        // CLI など許可リストを持たない Ctx でも、添付が無ければ送信の手前まで進む
        let (db, pending, batches, locks) = build_states();
        let store = crate::secure_store::SecureStore::in_memory();
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks).with_secure_store(&store);

        let err = SendMailUseCase
            .run(make_request(), &ctx)
            .await
            .expect_err("資格情報が無いので SMTP の手前で止まる");
        assert!(
            !err.to_string().contains("approved attachments"),
            "許可リストの未設定で止まってはならない: {err}"
        );
    }

    #[tokio::test]
    async fn test_attachments_are_rejected_without_an_approved_list() {
        // ダイアログを経ない driver からは任意のパスを添付させない
        let (db, pending, batches, locks) = build_states();
        let store = crate::secure_store::SecureStore::in_memory();
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks).with_secure_store(&store);
        let req = SendMailRequest {
            attachments: vec!["/etc/passwd".into()],
            ..make_request()
        };

        let err = SendMailUseCase.run(req, &ctx).await.expect_err("rejected");
        assert!(matches!(err, AppError::FileIo(_)), "{err}");
    }
}
