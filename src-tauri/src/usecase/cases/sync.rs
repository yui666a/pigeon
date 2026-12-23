//! アカウント同期の use case。多重起動ガード（SyncLocks）と進捗送出を
//! ここに集約し、driver（GUI / CLI / MCP）に依存しない形にする。
//! 進捗は ProgressSink 経由で送るため、イベント名 "sync-progress" と
//! payload のキー（account_id / done / total）は frontend の
//! `SyncProgress` 型（src/types/events.ts）と一致させること。

use serde::{Deserialize, Serialize};

use crate::context::Ctx;
use crate::credentials::resolve_imap_credentials;
use crate::db::accounts;
use crate::error::AppError;
use crate::mail_sync::sync_service;
use crate::state::SyncLockGuard;
use crate::usecase::{Registry, Risk, UseCase};

#[derive(Deserialize, schemars::JsonSchema)]
pub struct SyncAccountInput {
    pub account_id: String,
    /// 新着を取り込んだら "new-mail-imported" を送る（IDLE の新着検知からの同期）。
    /// 初回同期・画面表示の同期で通知を出さないよう、呼び出し側が明示する
    #[serde(default)]
    pub notify_new_mail: bool,
}

pub struct SyncAccountUseCase;

#[async_trait::async_trait]
impl UseCase for SyncAccountUseCase {
    type Input = SyncAccountInput;
    type Output = u32;

    fn name(&self) -> &'static str {
        "sync_account"
    }

    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Reversible)
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        // 同一アカウントの同期が進行中なら再実行要求を残して 0 件を返す。
        // 取り込みと新着通知は保持者のもう 1 周が担う
        let Some(running) = ctx
            .sync_locks()
            .begin_or_request_rerun(&input.account_id, input.notify_new_mail)
        else {
            return Ok(0);
        };
        let account_id = input.account_id.as_str();
        let imported = run_with_reruns(
            &running,
            input.notify_new_mail,
            || run_locked(account_id, ctx),
            |count| {
                ctx.progress().emit(
                    "new-mail-imported",
                    &serde_json::json!({ "account_id": account_id, "count": count }),
                );
            },
        )
        .await;
        release_then_follow(running, &imported, || {
            super::follow_threads(ctx, account_id)
        });
        imported
    }
}

/// 同期のロックを手放してから、取り込みがあればスレッド追従する。
///
/// ロックを持ったまま追従しないのは、その間に届いた新着の同期要求が再実行待ちに
/// 記録され、ロックの解放とともに消えて取り込まれないため。失敗でも追従を省かないのは、
/// 失敗の前のバッチが取り込み済みでありうるため。
fn release_then_follow(
    running: SyncLockGuard<'_>,
    imported: &Result<u32, AppError>,
    follow: impl FnOnce(),
) {
    drop(running);
    if !matches!(imported, Ok(0)) {
        follow();
    }
}

/// 1 周同期し、再実行要求がある限り繰り返す。新着通知を求めた周（最初の呼び出し、
/// または通知つきの再実行要求）で取り込みがあれば `on_new_mail(件数)` を呼ぶ。
/// 戻り値は全周の取り込み件数の合計。
async fn run_with_reruns<F, Fut>(
    running: &SyncLockGuard<'_>,
    notify_first: bool,
    mut run_once: F,
    mut on_new_mail: impl FnMut(u32),
) -> Result<u32, AppError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<u32, AppError>>,
{
    let mut notify = notify_first;
    let mut total = 0;
    loop {
        let count = run_once().await?;
        total += count;
        if notify && count > 0 {
            on_new_mail(count);
        }
        match running.take_rerun() {
            Some(next_notify) => notify = next_notify,
            None => return Ok(total),
        }
    }
}

/// ロック取得後の同期本体。ドメインロジックは mail_sync::sync_service に委譲し、
/// ここでは資格情報解決の注入と進捗送出のみを行う。
async fn run_locked(account_id: &str, ctx: &Ctx<'_>) -> Result<u32, AppError> {
    let account = ctx.with_conn(|conn| accounts::get_account(conn, account_id))?;
    let secure_store = ctx.secure_store()?;
    sync_service::sync_account(
        ctx.db(),
        &account,
        || resolve_imap_credentials(&account, secure_store),
        |done, total| {
            // 進捗はベストエフォート（送出失敗で同期は止めない）
            ctx.progress().emit(
                "sync-progress",
                &sync_progress_payload(account_id, done, total),
            );
        },
    )
    .await
}

/// sync-progress イベントの payload。
///
/// キー名は frontend の `SyncProgress`（src/types/events.ts）がそのまま読むため、
/// 変更すると進捗表示が壊れる。純関数に切り出して wire contract をテストで固定している
/// （コールバックは同期ループの奥でしか発火せず、そのままでは検証できないため）。
fn sync_progress_payload(account_id: &str, done: usize, total: usize) -> serde_json::Value {
    serde_json::json!({
        "account_id": account_id,
        "done": done,
        "total": total,
    })
}

/// 1 回の遡りで取得する上限。画面が指定する件数（Sidebar.tsx の BACKFILL_LIMIT）と同じ。
/// MCP からも呼べるので、INBOX 全体の取得を 1 回で始められないようにする。
const MAX_BACKFILL: u32 = 5000;

#[derive(Deserialize, schemars::JsonSchema)]
pub struct BackfillAccountInput {
    pub account_id: String,
    /// 取得する最大件数。5000 を超える値は 5000 として扱う。続きは、exhausted が true に
    /// なるまで繰り返し呼んで取得する。
    ///
    /// fetched が 0 で exhausted が false なら、起点になるメールが無いか、同期中である。
    /// 繰り返しても進まないので、先に sync_account を呼ぶ。一度も同期していない
    /// アカウントでは、サーバーにメールがあっても exhausted が true になる。
    #[serde(deserialize_with = "capped_backfill_limit")]
    pub limit: u32,
}

/// 入力を読むときに切り詰めるのは、上限の適用を実行側で忘れないようにするため。
fn capped_backfill_limit<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    Ok(u32::deserialize(d)?.min(MAX_BACKFILL))
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct BackfillOutcome {
    pub fetched: u32,
    /// true なら、これ以上サーバーに遡れる古いメールが無い
    pub exhausted: bool,
}

/// 手元で最も古いメール（INBOX）より前のメールを、新しい→古いの順に最大 limit 件
/// サーバーから取得する。SyncLocks は通常の同期と共有し、同じアカウントの同期と
/// 同時に走らせない。
pub struct BackfillAccountUseCase;

#[async_trait::async_trait]
impl UseCase for BackfillAccountUseCase {
    type Input = BackfillAccountInput;
    type Output = BackfillOutcome;

    fn name(&self) -> &'static str {
        "backfill_account"
    }

    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        Ok(Risk::Reversible)
    }

    async fn run(&self, input: Self::Input, ctx: &Ctx) -> Result<Self::Output, AppError> {
        let Some(running) = ctx.sync_locks().try_begin(&input.account_id) else {
            return Ok(BackfillOutcome {
                fetched: 0,
                exhausted: false,
            });
        };
        let result = backfill_locked(&input, ctx).await;
        // 失敗でも省かないのは、失敗の前のバッチが取り込み済みでありうるため
        if !matches!(result, Ok(BackfillOutcome { fetched: 0, .. })) {
            super::follow_threads(ctx, &input.account_id);
        }
        release_and_resend_new_mail(running, &input.account_id, ctx);
        result
    }
}

async fn backfill_locked(
    input: &BackfillAccountInput,
    ctx: &Ctx<'_>,
) -> Result<BackfillOutcome, AppError> {
    let account_id = input.account_id.as_str();
    let secure_store = ctx.secure_store()?;
    let account = ctx.with_conn(|conn| accounts::get_account(conn, account_id))?;
    let result = sync_service::backfill_account(
        ctx.db(),
        &account,
        || resolve_imap_credentials(&account, secure_store),
        input.limit,
        |done, total| {
            // sync-progress と分けるのは、同じアカウントの同期の進捗と区別するため
            ctx.progress().emit(
                "backfill-progress",
                &sync_progress_payload(account_id, done, total),
            );
        },
    )
    .await?;
    Ok(BackfillOutcome {
        fetched: result.fetched as u32,
        exhausted: result.exhausted,
    })
}

/// 同期のロックを手放す。ロック中に届いた IDLE の新着検知は同期を走らせられなかったので、
/// 手放した後に検知を送り直してフロントに同期させる。
fn release_and_resend_new_mail(running: SyncLockGuard<'_>, account_id: &str, ctx: &Ctx) {
    let missed = running.take_rerun() == Some(true);
    drop(running);
    if missed {
        ctx.progress().emit(
            "new-mail-detected",
            &serde_json::json!({ "account_id": account_id }),
        );
    }
}

pub fn register_sync_cases(registry: &mut Registry) {
    registry.register(SyncAccountUseCase);
    registry.register(BackfillAccountUseCase);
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

    #[tokio::test]
    async fn test_sync_requested_during_another_sync_returns_at_once() {
        // 待たずに再実行要求だけを残す。保持者が終わりにもう 1 周する
        let (db, pending, batches, sync_locks) = build_states();
        let running = sync_locks.try_begin("acct-1").expect("begin");

        let ctx = Ctx::new_for_test(&db, &pending, &batches, &sync_locks);
        let out = SyncAccountUseCase
            .run(
                SyncAccountInput {
                    account_id: "acct-1".into(),
                    notify_new_mail: true,
                },
                &ctx,
            )
            .await
            .expect("run");
        assert_eq!(out, 0);
        assert_eq!(running.take_rerun(), Some(true));
    }

    #[test]
    fn test_sync_lock_is_released_before_following_threads() {
        // 追従の間に届いた新着の同期要求は、保持者のもう 1 周が取り込まない。
        // ロックを持ったままだと、要求が解放とともに消えて誰も同期しない
        let locks = SyncLocks::new();
        for (imported, follows) in [
            (Ok(3), true),
            (Err(AppError::Imap("切断".into())), true),
            (Ok(0), false),
        ] {
            let running = locks.try_begin("acc1").expect("begin");
            let mut could_sync = None;

            release_then_follow(running, &imported, || {
                could_sync = Some(locks.begin_or_request_rerun("acc1", true).is_some());
            });

            assert_eq!(could_sync, follows.then_some(true), "{imported:?}");
        }
    }

    #[tokio::test]
    async fn test_failed_sync_still_follows_threads() {
        // 失敗する前のバッチは取り込み済みでありうる。ここでは資格情報の解決で失敗させる
        let (db, pending, batches, sync_locks) = build_states();
        db.with_conn(|conn| {
            crate::db::projects::insert_project_with_id(
                conn, "p1", "acc1", "p1", None, None, None,
            )?;
            crate::test_helpers::insert_test_mail(conn, "m1", "件名");
            crate::test_helpers::insert_reply(conn, "m2", "m1");
            crate::db::assignments::assign_mail(conn, "m1", "p1", "user", None)
        })
        .unwrap();
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &sync_locks);

        SyncAccountUseCase
            .run(
                SyncAccountInput {
                    account_id: "acc1".into(),
                    notify_new_mail: false,
                },
                &ctx,
            )
            .await
            .expect_err("資格情報が無い");

        let followed = db
            .with_conn(|conn| Ok(crate::test_helpers::assigned_project(conn, "m2")))
            .unwrap();
        assert_eq!(followed.as_deref(), Some("p1"));
    }

    #[test]
    fn test_backfill_limit_is_capped() {
        for (requested, expected) in [(100, 100), (5000, 5000), (5001, 5000), (u32::MAX, 5000)] {
            let input: BackfillAccountInput = serde_json::from_value(
                serde_json::json!({ "account_id": "a", "limit": requested }),
            )
            .expect("deserialize");
            assert_eq!(input.limit, expected, "{requested}");
        }
    }

    #[tokio::test]
    async fn test_backfill_during_a_sync_returns_at_once() {
        let (db, pending, batches, sync_locks) = build_states();
        let running = sync_locks.try_begin("acc1").expect("begin");
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &sync_locks);

        let out = BackfillAccountUseCase
            .run(
                BackfillAccountInput {
                    account_id: "acc1".into(),
                    limit: 100,
                },
                &ctx,
            )
            .await
            .expect("run");

        // まだ遡れるかもしれないので、尽きたとは言わない
        assert_eq!(
            out,
            BackfillOutcome {
                fetched: 0,
                exhausted: false
            }
        );
        assert_eq!(running.take_rerun(), None, "同期の再実行は求めない");
    }

    #[tokio::test]
    async fn test_failed_backfill_releases_the_lock_and_resends_missed_mail() {
        use crate::state::SecureStoreState;

        let (db, pending, batches, _) = build_states();
        // 初期化の処理は 'static を求めるので、ロックを共有するには leak する
        let sync_locks: &'static SyncLocks = Box::leak(Box::new(SyncLocks::new()));
        // 遡っている最中に IDLE の新着が届き、その後で失敗する
        let store = SecureStoreState::lazy(|| {
            assert!(sync_locks.begin_or_request_rerun("acc1", true).is_none());
            Err(AppError::Stronghold("keychain denied".into()))
        });
        let sink = crate::usecase::progress::RecordingProgressSink::new();
        let ctx = Ctx::new(&db, &store, &pending, &batches, sync_locks).with_progress(&sink);

        BackfillAccountUseCase
            .run(
                BackfillAccountInput {
                    account_id: "acc1".into(),
                    limit: 100,
                },
                &ctx,
            )
            .await
            .expect_err("SecureStore を開けない");

        assert!(sync_locks.try_begin("acc1").is_some());
        let events = sink.events.lock().expect("lock");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].0, "new-mail-detected");
    }

    #[test]
    fn test_new_mail_detected_during_backfill_is_sent_again_after_the_lock_is_released() {
        /// 通知を受けた時点で、同じアカウントの同期を始められたか
        struct Probe<'a>(&'a SyncLocks, Mutex<Vec<(String, serde_json::Value, bool)>>);
        impl crate::usecase::ProgressSink for Probe<'_> {
            fn emit(&self, event: &str, payload: &serde_json::Value) {
                let can_sync = self.0.try_begin("acc1").is_some();
                self.1
                    .lock()
                    .expect("lock")
                    .push((event.into(), payload.clone(), can_sync));
            }
        }

        // 通知を求めない再実行要求（画面からの同期）では送らない
        for (requested_by_idle, expected) in [(true, 1), (false, 0)] {
            let (db, pending, batches, sync_locks) = build_states();
            let probe = Probe(&sync_locks, Mutex::new(Vec::new()));
            let ctx = Ctx::new_for_test(&db, &pending, &batches, &sync_locks).with_progress(&probe);
            let running = sync_locks.try_begin("acc1").expect("begin");
            assert!(sync_locks
                .begin_or_request_rerun("acc1", requested_by_idle)
                .is_none());

            release_and_resend_new_mail(running, "acc1", &ctx);

            let events = probe.1.lock().expect("lock");
            assert_eq!(events.len(), expected);
            for event in events.iter() {
                let payload = serde_json::json!({ "account_id": "acc1" });
                assert_eq!(event, &("new-mail-detected".to_string(), payload, true));
            }
        }
    }

    #[tokio::test]
    async fn test_rerun_imports_and_notifies_mail_that_arrived_during_the_sync() {
        let locks = SyncLocks::new();
        let running = locks.begin_or_request_rerun("acc1", false).expect("begin");
        let mut calls = 0;
        let mut notified = Vec::new();
        let total = run_with_reruns(
            &running,
            false,
            || {
                calls += 1;
                // 1 周目の最中に IDLE の新着（通知あり）が届く
                if calls == 1 {
                    assert!(locks.begin_or_request_rerun("acc1", true).is_none());
                }
                let n = if calls == 1 { 10 } else { 2 };
                async move { Ok(n) }
            },
            |n| notified.push(n),
        )
        .await
        .unwrap();
        assert_eq!(calls, 2, "要求はもう 1 周にまとまる");
        assert_eq!(total, 12);
        assert_eq!(notified, vec![2], "通知は新着を求めた周の取り込み件数だけ");
    }

    #[tokio::test]
    async fn test_direct_new_mail_sync_notifies_its_own_import() {
        let locks = SyncLocks::new();
        let running = locks.begin_or_request_rerun("acc1", true).expect("begin");
        let mut notified = Vec::new();
        run_with_reruns(&running, true, || async { Ok(3) }, |n| notified.push(n))
            .await
            .unwrap();
        assert_eq!(notified, vec![3]);
    }

    #[tokio::test]
    async fn test_sync_risk_is_reversible() {
        let (db, pending, batches, sync_locks) = build_states();
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &sync_locks);
        let input = SyncAccountInput {
            account_id: "acct-1".into(),
            notify_new_mail: false,
        };
        assert_eq!(
            SyncAccountUseCase.risk(&input, &ctx).expect("risk"),
            Risk::Reversible
        );
    }

    #[tokio::test]
    async fn test_lock_is_released_after_run() {
        // ロック取得に成功した実行は、失敗してもロックを解放する
        // （アカウント未登録で run_locked は Err になる経路）
        let (db, pending, batches, sync_locks) = build_states();
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &sync_locks);
        let _ = SyncAccountUseCase
            .run(
                SyncAccountInput {
                    account_id: "missing".into(),
                    notify_new_mail: false,
                },
                &ctx,
            )
            .await;
        assert!(
            sync_locks.try_begin("missing").is_some(),
            "run 後にロックが解放されていること"
        );
    }

    #[test]
    fn test_progress_payload_matches_frontend_contract() {
        // キー名は src/types/events.ts の SyncProgress と一致させる。
        // 変更すると進捗表示が無言で壊れる（コンパイルも実行も通ってしまう）
        let payload = sync_progress_payload("acct-1", 3, 10);
        assert_eq!(
            payload,
            serde_json::json!({
                "account_id": "acct-1",
                "done": 3,
                "total": 10,
            })
        );
    }

    #[test]
    fn test_registered_in_registry() {
        let mut registry = Registry::new();
        register_sync_cases(&mut registry);
        assert!(registry.names().contains(&"sync_account"));
    }
}
