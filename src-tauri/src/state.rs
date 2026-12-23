use rusqlite::Connection;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use tauri::async_runtime::JoinHandle;

use crate::error::AppError;
use crate::secure_store::SecureStore;

pub struct DbState {
    writer: Mutex<Connection>,
    /// 画面の読み取り専用の接続（GUI のみ）。WAL では、同期や分類の書き込みが
    /// 進行中でも待たずに読める。
    reader: Option<Mutex<Connection>>,
}

impl DbState {
    /// 接続 1 本で読み書きする（CLI / MCP とテスト）。
    pub fn new(conn: Connection) -> Self {
        Self {
            writer: Mutex::new(conn),
            reader: None,
        }
    }

    /// 書き込み用と読み取り専用の接続を分けて持つ（GUI）。`reader` は同じ DB
    /// ファイルを `bootstrap::open_read_conn` で開いたものであること。
    pub fn with_reader(writer: Connection, reader: Connection) -> Self {
        Self {
            writer: Mutex::new(writer),
            reader: Some(Mutex::new(reader)),
        }
    }

    /// 書き込み用の接続のロックを取る。待つ間は、tokio のワーカーに載っているほかの
    /// タスクを別のスレッドへ逃がす。早期 return が多く `with_conn` のクロージャに
    /// 収まらない処理（分類・案件フォルダの走査・IDLE）が使う。ガードを持ったまま
    /// await しないこと。
    pub fn lock_writer(&self) -> Result<std::sync::MutexGuard<'_, Connection>, AppError> {
        off_worker(|| self.writer.lock().map_err(AppError::lock_err))
    }

    /// テストで書き込み用の接続を直接触るためのもの。本番のコードが生の Mutex を
    /// ロックすると、ロック待ちがワーカーを塞ぐ。
    #[cfg(test)]
    pub fn writer(&self) -> &Mutex<Connection> {
        &self.writer
    }

    /// DB 接続のロック取得とロックエラー変換を共通化するヘルパ。
    /// クロージャの間ロックを保持するため、await を挟む処理には使わないこと。
    pub fn with_conn<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, AppError>,
    ) -> Result<T, AppError> {
        off_worker(|| {
            let conn = self.writer.lock().map_err(AppError::lock_err)?;
            f(&conn)
        })
    }

    /// `with_conn` の可変版（`Connection::transaction` 等で &mut が必要な場合）。
    pub fn with_conn_mut<T>(
        &self,
        f: impl FnOnce(&mut Connection) -> Result<T, AppError>,
    ) -> Result<T, AppError> {
        off_worker(|| {
            let mut conn = self.writer.lock().map_err(AppError::lock_err)?;
            f(&mut conn)
        })
    }

    /// 読み取りだけを行う。書き込もうとするとエラーになる。
    /// 読み取り専用の接続が無いときは書き込み用の接続を借り、その間だけ
    /// `query_only` にする。接続 1 本の構成でも、読み取りのつもりの処理が
    /// 書き込んでいればテストで気づける。
    pub fn with_read_conn<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, AppError>,
    ) -> Result<T, AppError> {
        off_worker(|| {
            if let Some(reader) = &self.reader {
                let conn = reader.lock().map_err(AppError::lock_err)?;
                // 文ごとに読む時点が変わると、間に挟まった書き込み（案件の削除など）で
                // 1 回の読み取りの中の結果が食い違うため、読み取りトランザクションで包む
                let tx = conn.unchecked_transaction()?;
                let result = f(&tx)?;
                tx.commit()?;
                return Ok(result);
            }
            let conn = self.writer.lock().map_err(AppError::lock_err)?;
            let _query_only = QueryOnly::on(&conn)?;
            // 読み取り用の接続と同じく包み、読み取りの中で入れ子のトランザクションを
            // 張る処理を、接続 1 本のテストでも検出できるようにする
            let tx = conn.unchecked_transaction()?;
            let result = f(&tx)?;
            tx.commit()?;
            Ok(result)
        })
    }
}

/// tokio のマルチスレッドのワーカー上なら、ロック待ちと DB の処理の間、そのワーカーに
/// 載っているほかのタスクを別のスレッドへ逃がす（ADR 0006 決定 2）。呼び出し側ごとに
/// `spawn_blocking` へ載せる形は、DB を使う use case と command のすべてに漏れなく
/// 入れる必要があるため採らない。current_thread のランタイム（テストの既定）では
/// `block_in_place` が使えないので、そのまま実行する。
fn off_worker<T>(f: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(f)
        }
        _ => f(),
    }
}

/// 書き込み用の接続を一時的に `query_only` にし、エラーやパニックで抜けても戻す。
struct QueryOnly<'c>(&'c Connection);

impl<'c> QueryOnly<'c> {
    fn on(conn: &'c Connection) -> Result<Self, AppError> {
        conn.pragma_update(None, "query_only", true)?;
        Ok(Self(conn))
    }
}

impl Drop for QueryOnly<'_> {
    fn drop(&mut self) {
        if let Err(e) = self.0.pragma_update(None, "query_only", false) {
            eprintln!("[warn] db: failed to make the connection writable again: {e}");
        }
    }
}

/// SecureStore の遅延初期化ホルダ（ADR 0006 決定 1）。
///
/// Stronghold のオープンはスナップショット暗号化時の scrypt が支配的で、
/// 保管件数に依存せず固定で数十秒かかる。これを `tauri::Builder` 構築前に
/// 実行すると、ウィンドウが存在しない状態で待つことになりユーザーには完全な
/// 無反応に見える。SecureStore は起動時には一切使われず、実際の利用は
/// `sync_account` の資格情報解決などユーザー操作時であるため、最初に秘密情報を
/// 必要とする操作の時点まで初期化を遅延させる。
///
/// 初期化に失敗した場合は panic せず `AppError` を呼び出し元のコマンドへ伝播する
/// （AGENTS.md の unwrap/expect 禁止規約。遅延化後の失敗は既にウィンドウが出ている
/// 時点で起きるため、落とすのは体験上最悪である）。失敗は記憶されないため、
/// 次回アクセス時に再試行される。
///
/// ## ProcessLock との関係（重要）
///
/// GUI と CLI が同じ Stronghold スナップショットを同時に開くと、後から commit
/// した側が先の書き込みを丸ごと上書きしてシークレットが無言で消える
/// （`cli::lock` のコメント参照）。したがって **`init` が実際に呼ばれる時点で
/// `ProcessLock` が保持されていなければならない**。
///
/// GUI ではこれを次のスコープ規則で保証している。`lib.rs::run()` が
/// `ProcessLock` を `_process_lock` としてローカル変数に束縛し、その後
/// `tauri::Builder::…::run()` をブロッキング呼び出しする。`run()` はイベント
/// ループが終了するまで戻らないため、アプリが動いている間ずっと
/// `_process_lock` は `run()` のスタックフレーム上で生存する。この
/// `SecureStoreState` へアクセスしうるのは Tauri コマンドとイベントループ上に
/// spawn されたタスクだけで、いずれもイベントループより長生きできない。
/// よって遅延初期化がいつ走ろうと、必ずロック保持中である。
pub struct SecureStoreState {
    cell: OnceLock<SecureStore>,
    /// 実体を生成するクロージャ。本番は Stronghold のオープン、テストは InMemory。
    /// 初期化が数十秒かかるため、並行アクセスを直列化して二重初期化を防ぐ。
    init: Mutex<Box<dyn Fn() -> Result<SecureStore, AppError> + Send + Sync>>,
}

impl SecureStoreState {
    /// 遅延初期化する SecureStoreState を作る。`init` は最初のアクセス時に呼ばれ、
    /// 一度成功したら二度と呼ばれない（失敗した場合のみ次回アクセスで再試行する）。
    pub fn lazy(init: impl Fn() -> Result<SecureStore, AppError> + Send + Sync + 'static) -> Self {
        Self {
            cell: OnceLock::new(),
            init: Mutex::new(Box::new(init)),
        }
    }

    /// 初期化済みの実体から作る（テスト用途）。
    pub fn ready(store: SecureStore) -> Self {
        let cell = OnceLock::new();
        // 生成直後の空セルへの set なので必ず成功する
        let _ = cell.set(store);
        Self {
            cell,
            init: Mutex::new(Box::new(|| {
                Err(AppError::Stronghold(
                    "secure store already initialized".into(),
                ))
            })),
        }
    }

    /// SecureStore への参照を得る。未初期化なら**この時点で**初期化する
    /// （数十秒かかりうる）。初期化に失敗した場合はエラーを返し、実体は
    /// 未初期化のまま残す（次回アクセスで再試行される）。
    pub fn get(&self) -> Result<&SecureStore, AppError> {
        // 高速パス: 初期化済みならロックを取らずに返す
        if let Some(store) = self.cell.get() {
            return Ok(store);
        }
        // 低速パス: 初期化は数十秒かかるため、並行アクセスを直列化して
        // 同じスナップショットを二重に開かないようにする
        let init = self.init.lock().map_err(AppError::lock_err)?;
        // ロック待ちの間に別スレッドが初期化を終えている可能性がある
        if let Some(store) = self.cell.get() {
            return Ok(store);
        }
        let store = init()?;
        // 上で未初期化を確認しロックも保持しているため set は成功する。
        // 万一競合しても既存の実体を返せばよい（捨てる側の値は使わない）
        let _ = self.cell.set(store);
        self.cell.get().ok_or_else(|| {
            AppError::Stronghold("secure store initialization raced unexpectedly".into())
        })
    }

    /// 初期化済みなら実体を返す。未初期化でも初期化を始めず、進行中でも待たない。
    pub fn get_if_initialized(&self) -> Option<&SecureStore> {
        self.cell.get()
    }

    /// 既に初期化済みかどうか（起動パスに初期化が漏れていないことの検証用）。
    pub fn is_initialized(&self) -> bool {
        self.cell.get().is_some()
    }
}

/// アカウント単位の同期実行ロック。
/// スレッド一覧は表示のたびに sync_account を呼ぶため、画面遷移や
/// React 開発モードの二重 effect で同一アカウントの同期が並行し得る。
/// 並行すると全員が同期前の max_uid を見て同じメールを多重取り込みするので、
/// ここで直列化する。
///
/// 同期中に来た同期要求は捨てず「再実行要求」として残し、保持者が終わりに
/// もう 1 周する（UID 一覧は同期開始時に固定されるため、同期中に届いた新着は
/// その周では取り込まれない）。要求は何件来ても 1 周にまとまる。
/// バックフィルは `try_begin` で、同期中なら諦めるだけで再実行は求めない。
#[derive(Default)]
pub struct SyncLocks(Mutex<HashMap<String, RerunRequest>>);

/// 進行中の同期に対する再実行要求。
#[derive(Default)]
struct RerunRequest {
    requested: bool,
    /// 要求のどれかが新着通知を求めたか（IDLE の新着検知由来）
    notify_new_mail: bool,
}

impl SyncLocks {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, RerunRequest>> {
        // 毒化していても使う。開始を拒むとこのアカウントは再起動まで同期できない
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 同期を開始できればガードを返す。同じアカウントの同期が進行中なら None。
    /// ガードを落とすと（早期 return・panic を含む）終了が記録される。
    pub fn try_begin(&self, account_id: &str) -> Option<SyncLockGuard<'_>> {
        let mut in_flight = self.lock();
        if in_flight.contains_key(account_id) {
            return None;
        }
        in_flight.insert(account_id.to_string(), RerunRequest::default());
        Some(SyncLockGuard {
            locks: self,
            account_id: account_id.to_string(),
        })
    }

    /// 同期を開始できればガードを返す。進行中なら再実行要求を残して None。
    pub fn begin_or_request_rerun(
        &self,
        account_id: &str,
        notify_new_mail: bool,
    ) -> Option<SyncLockGuard<'_>> {
        let mut in_flight = self.lock();
        if let Some(request) = in_flight.get_mut(account_id) {
            request.requested = true;
            request.notify_new_mail |= notify_new_mail;
            return None;
        }
        in_flight.insert(account_id.to_string(), RerunRequest::default());
        Some(SyncLockGuard {
            locks: self,
            account_id: account_id.to_string(),
        })
    }
}

/// 進行中の同期 1 本。Drop で SyncLocks から外れる。
#[must_use = "ガードを落とした時点で同期の終了が記録される"]
pub struct SyncLockGuard<'a> {
    locks: &'a SyncLocks,
    account_id: String,
}

impl SyncLockGuard<'_> {
    /// 再実行要求があれば取り下げて Some(新着通知を求めたか) を返す。
    pub fn take_rerun(&self) -> Option<bool> {
        let mut in_flight = self.locks.lock();
        let request = in_flight.get_mut(&self.account_id)?;
        let taken = std::mem::take(request);
        taken.requested.then_some(taken.notify_new_mail)
    }
}

impl Drop for SyncLockGuard<'_> {
    fn drop(&mut self) {
        self.locks.lock().remove(&self.account_id);
    }
}

/// 送信添付として許可されたファイルパスの集合。
///
/// 添付は `pick_attachment_files`（ネイティブダイアログ）で選択されたパスのみを
/// 許可し、`send_mail` はこの集合に無いパスを読み取らない。フロントエンドが
/// XSS 等で侵害されても、任意の絶対パス（SSH 鍵等）を添付として外部送出する
/// 経路を塞ぐ（`attachment_commands.rs` が保存先をダイアログ限定にしたのと
/// 同じ防御思想）。プロセス内メモリのためアプリ再起動で消える（下書きは
/// 添付パスを永続化しないため問題にならない）。
#[derive(Default)]
pub struct ApprovedAttachments(Mutex<HashSet<String>>);

impl ApprovedAttachments {
    pub fn new() -> Self {
        Self::default()
    }

    /// ダイアログで選択されたパスを許可リストへ登録する。
    pub fn approve(&self, paths: impl IntoIterator<Item = String>) -> Result<(), AppError> {
        let mut set = self.0.lock().map_err(AppError::lock_err)?;
        set.extend(paths);
        Ok(())
    }

    /// パスが許可済みか。
    pub fn contains(&self, path: &str) -> Result<bool, AppError> {
        let set = self.0.lock().map_err(AppError::lock_err)?;
        Ok(set.contains(path))
    }
}

/// 案件への紐付けを許可したディレクトリの集合。`ApprovedAttachments` と同じ方式で、
/// `pick_project_directory`（ネイティブダイアログ）で選ばれたパスだけが入る。
/// 型を分けるのは、添付に選んだパスを紐付けに（またはその逆に）使わせないため。
#[derive(Default)]
pub struct ApprovedDirectories(Mutex<HashSet<String>>);

impl ApprovedDirectories {
    pub fn approve(&self, path: String) -> Result<(), AppError> {
        self.0.lock().map_err(AppError::lock_err)?.insert(path);
        Ok(())
    }

    pub fn contains(&self, path: &str) -> Result<bool, AppError> {
        Ok(self.0.lock().map_err(AppError::lock_err)?.contains(path))
    }
}

/// アカウント毎の IMAP IDLE 監視タスク（mail_sync::idle）の管理。
/// 開始（insert）・停止（stop）を account_id 単位で行う。
/// 起動時・アカウント追加・OAuth 完了時に開始し、アカウント削除時に停止する
#[derive(Default)]
pub struct IdleWatchers(Mutex<HashMap<String, JoinHandle<()>>>);

impl IdleWatchers {
    pub fn new() -> Self {
        Self::default()
    }

    /// 監視タスクを登録する。同一アカウントの既存タスクは中断して置き換える
    /// （OAuth 再認証後の監視再開もこの置き換えで実現する）
    pub fn insert(&self, account_id: &str, handle: JoinHandle<()>) {
        match self.0.lock() {
            Ok(mut map) => {
                if let Some(old) = map.insert(account_id.to_string(), handle) {
                    old.abort();
                }
            }
            // ロックが毒化していたら登録できない。渡されたタスクは停止しておく
            Err(_) => handle.abort(),
        }
    }

    /// 監視タスクを中断して登録解除する（アカウント削除時）
    pub fn stop(&self, account_id: &str) {
        if let Ok(mut map) = self.0.lock() {
            if let Some(handle) = map.remove(account_id) {
                handle.abort();
            }
        }
    }

    /// 監視タスクが登録されているか
    pub fn is_watching(&self, account_id: &str) -> bool {
        self.0
            .lock()
            .map(|map| map.contains_key(account_id))
            .unwrap_or(false)
    }
}

/// 埋め込みパス（embedding::worker::run_embedding_pass）の多重起動ガード。
/// 起動時スキャンと同期完了後の両方から spawn され得るため、片方が
/// 走行中はもう片方を即 return させる（キューの奪い合い・二重 DB ロック待ちを防ぐ）。
#[derive(Default, Clone)]
pub struct EmbeddingRunGuard(std::sync::Arc<AtomicBool>);

impl EmbeddingRunGuard {
    pub fn new() -> Self {
        Self::default()
    }

    /// 開始できればガードを返す（走行中フラグを立てる）。既に走行中なら None。
    /// ガードを落とすと（早期 return・panic を含む）フラグが下りる。
    pub fn try_begin(&self) -> Option<EmbeddingRunning<'_>> {
        self.0
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
            .then_some(EmbeddingRunning(self))
    }
}

/// 走行中の埋め込みパス。Drop で走行中フラグを下ろす。
#[must_use = "ガードを落とした時点で走行中フラグが下りる"]
pub struct EmbeddingRunning<'a>(&'a EmbeddingRunGuard);

impl Drop for EmbeddingRunning<'_> {
    fn drop(&mut self) {
        self.0 .0.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_task() -> JoinHandle<()> {
        tauri::async_runtime::spawn(async {
            // 監視タスクの代役: abort されるまで待つだけ
            std::future::pending::<()>().await;
        })
    }

    fn count_accounts(conn: &Connection) -> Result<i64, AppError> {
        Ok(conn.query_row("SELECT COUNT(*) FROM accounts", [], |r| r.get(0))?)
    }

    const INSERT_ACCOUNT: &str = "INSERT INTO accounts (id, name, email, imap_host, smtp_host, auth_type, provider)
         VALUES ('acc2', 'Second', 'b@example.com', 'imap.example.com', 'smtp.example.com', 'plain', 'other')";

    #[test]
    fn test_read_conn_refuses_writes_and_leaves_the_writer_writable() {
        let db = DbState::new(crate::test_helpers::setup_db());

        let refused = db.with_read_conn(|conn| Ok(conn.execute(INSERT_ACCOUNT, [])?));
        assert!(refused.is_err(), "読み取りのつもりの処理は書き込めない");

        db.with_conn(|conn| Ok(conn.execute(INSERT_ACCOUNT, [])?))
            .expect("読み取りの後も書き込める");
        assert_eq!(db.with_read_conn(count_accounts).unwrap(), 2);
    }

    /// ワーカー 1 本のランタイムで、DB のロック待ちがほかのタスクを止めないこと。
    #[test]
    fn test_waiting_for_the_db_lets_other_tasks_run() {
        use std::sync::atomic::AtomicUsize;
        use std::sync::Arc;
        use std::time::Duration;

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let db = Arc::new(DbState::new(crate::test_helpers::setup_db()));
        let ticks = Arc::new(AtomicUsize::new(0));

        rt.block_on(async {
            let (locked_tx, locked_rx) = tokio::sync::oneshot::channel();
            let holder = {
                let db = db.clone();
                tokio::task::spawn_blocking(move || {
                    db.with_conn(|_| {
                        let _ = locked_tx.send(());
                        std::thread::sleep(Duration::from_millis(400));
                        Ok(())
                    })
                })
            };
            locked_rx.await.unwrap();

            let ticker = {
                let ticks = ticks.clone();
                tokio::spawn(async move {
                    loop {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                        ticks.fetch_add(1, Ordering::SeqCst);
                    }
                })
            };
            let waiter = {
                let db = db.clone();
                tokio::spawn(async move { db.with_conn(count_accounts) })
            };

            assert_eq!(waiter.await.unwrap().unwrap(), 1);
            holder.await.unwrap().unwrap();
            ticker.abort();
        });

        assert!(
            ticks.load(Ordering::SeqCst) >= 5,
            "ロック待ちの間もほかのタスクが進む（{} 回）",
            ticks.load(Ordering::SeqCst)
        );
    }

    #[test]
    fn test_reads_do_not_wait_for_an_open_write_transaction() {
        let dir = tempfile::tempdir().expect("tempdir");
        let writer = crate::bootstrap::open_db(dir.path()).expect("open writer");
        writer
            .execute(
                "INSERT INTO accounts (id, name, email, imap_host, smtp_host, auth_type, provider)
                 VALUES ('acc1', 'First', 'a@example.com', 'imap.example.com', 'smtp.example.com', 'plain', 'other')",
                [],
            )
            .unwrap();
        let reader = crate::bootstrap::open_read_conn(dir.path()).expect("open reader");
        let db = DbState::with_reader(writer, reader);
        assert!(
            db.with_read_conn(|conn| Ok(conn.execute(INSERT_ACCOUNT, [])?))
                .is_err(),
            "読み取り用の接続は書き込めない"
        );

        db.with_conn_mut(|conn| {
            let tx = conn.transaction()?;
            tx.execute(INSERT_ACCOUNT, [])?;
            assert_eq!(
                db.with_read_conn(count_accounts)?,
                1,
                "書き込み中でも、確定済みの内容をすぐ読める"
            );
            tx.commit()?;
            Ok(())
        })
        .unwrap();

        assert_eq!(
            db.with_read_conn(count_accounts).unwrap(),
            2,
            "確定した書き込みは読み取り側にすぐ見える"
        );
    }

    #[test]
    fn test_idle_watchers_insert_and_stop() {
        let watchers = IdleWatchers::new();
        assert!(!watchers.is_watching("acc1"));

        watchers.insert("acc1", dummy_task());
        assert!(watchers.is_watching("acc1"));
        assert!(!watchers.is_watching("acc2"), "別アカウントには影響しない");

        watchers.stop("acc1");
        assert!(!watchers.is_watching("acc1"));
    }

    #[test]
    fn test_idle_watchers_insert_replaces_existing_task() {
        let watchers = IdleWatchers::new();
        watchers.insert("acc1", dummy_task());
        // 置き換えても二重登録にならない（旧タスクは abort される）
        watchers.insert("acc1", dummy_task());
        assert!(watchers.is_watching("acc1"));
        watchers.stop("acc1");
        assert!(!watchers.is_watching("acc1"));
    }

    #[test]
    fn test_idle_watchers_stop_unknown_account_is_noop() {
        let watchers = IdleWatchers::new();
        watchers.stop("missing"); // panic しない
        assert!(!watchers.is_watching("missing"));
    }

    #[test]
    fn test_second_begin_is_rejected_while_in_flight() {
        let locks = SyncLocks::new();
        let _running = locks.try_begin("acc1").expect("begin");
        assert!(
            locks.try_begin("acc1").is_none(),
            "同一アカウントの多重開始は拒否"
        );
    }

    #[test]
    fn test_different_accounts_run_concurrently() {
        let locks = SyncLocks::new();
        let _a = locks.try_begin("acc1").expect("begin");
        assert!(
            locks.try_begin("acc2").is_some(),
            "別アカウントは並行してよい"
        );
    }

    #[test]
    fn test_dropping_the_guard_allows_next_sync() {
        let locks = SyncLocks::new();
        drop(locks.try_begin("acc1").expect("begin"));
        assert!(locks.try_begin("acc1").is_some(), "終了後は再び開始できる");
    }

    #[test]
    fn test_sync_lock_is_released_when_the_sync_panics() {
        // async タスク内の panic でもプロセスは生き続ける。ロックが残ると
        // そのアカウントは再起動まで同期できなくなる
        let locks = SyncLocks::new();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _running = locks.try_begin("acc1").expect("begin");
            panic!("sync failed");
        }));
        assert!(result.is_err());
        assert!(locks.try_begin("acc1").is_some());
    }

    #[test]
    fn test_requests_during_a_sync_merge_into_one_rerun() {
        // 同期中に何度要求が来ても、保持者がもう 1 周するだけ（待ち行列が伸びない）
        let locks = SyncLocks::new();
        let running = locks.begin_or_request_rerun("acc1", false).expect("begin");
        for _ in 0..5 {
            assert!(locks.begin_or_request_rerun("acc1", false).is_none());
        }
        assert_eq!(running.take_rerun(), Some(false));
        assert_eq!(running.take_rerun(), None, "1 周分にまとまる");
    }

    #[test]
    fn test_rerun_remembers_that_a_new_mail_notification_was_requested() {
        let locks = SyncLocks::new();
        let running = locks.begin_or_request_rerun("acc1", false).expect("begin");
        assert!(locks.begin_or_request_rerun("acc1", true).is_none());
        assert!(locks.begin_or_request_rerun("acc1", false).is_none());
        assert_eq!(running.take_rerun(), Some(true));
    }

    #[test]
    fn test_try_begin_does_not_request_a_rerun() {
        // バックフィルは同期中なら諦めるだけで、同期の再実行は求めない
        let locks = SyncLocks::new();
        let running = locks.begin_or_request_rerun("acc1", false).expect("begin");
        assert!(locks.try_begin("acc1").is_none());
        assert_eq!(running.take_rerun(), None);
    }

    #[test]
    fn test_embedding_run_guard_rejects_second_begin_while_running() {
        let guard = EmbeddingRunGuard::new();
        let _running = guard.try_begin().expect("begin");
        assert!(guard.try_begin().is_none(), "走行中の多重起動は拒否");
    }

    #[test]
    fn test_embedding_run_guard_drop_allows_next_run() {
        let guard = EmbeddingRunGuard::new();
        drop(guard.try_begin().expect("begin"));
        assert!(guard.try_begin().is_some(), "終了後は再び開始できる");
    }

    // --- SecureStoreState の遅延初期化（ADR 0006 決定 1） ---
    //
    // 実 Stronghold はスナップショット I/O が 1 回 55 秒かかるため、
    // ここでは一切使わない。初期化の「回数」と「タイミング」だけを検証する。

    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    /// 初期化回数を数える遅延ストア。init は InMemory を返すだけで I/O しない。
    fn counting_lazy_store() -> (SecureStoreState, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let state = SecureStoreState::lazy(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(SecureStore::in_memory())
        });
        (state, calls)
    }

    #[test]
    fn test_secure_store_not_initialized_before_first_access() {
        // 起動パスの再現: manage 相当の構築を行っただけでは初期化されない。
        // これが数十秒の起動ブロックを外せている根拠になる
        let (state, calls) = counting_lazy_store();
        assert!(!state.is_initialized(), "構築のみでは初期化されない");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "初期化クロージャは一度も呼ばれない"
        );
    }

    #[test]
    fn test_secure_store_initialized_on_first_access() {
        let (state, calls) = counting_lazy_store();
        state.get().expect("初回アクセスで初期化される");
        assert!(state.is_initialized());
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "初回アクセスで1回だけ初期化"
        );
    }

    #[test]
    fn test_secure_store_initializes_only_once_across_accesses() {
        // warming と sync_account が続けて呼んでも二重初期化しない
        let (state, calls) = counting_lazy_store();
        state.get().expect("1回目");
        state.get().expect("2回目");
        state.get().expect("3回目");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "初期化は高々1回");
    }

    #[test]
    fn test_secure_store_shares_the_same_instance() {
        // 同じ実体を共有すること（アクセスごとに別ストアを作らない）
        let (state, _) = counting_lazy_store();
        state.get().expect("get").insert("k", b"v").expect("insert");
        assert_eq!(
            state.get().expect("get").get("k").expect("get key"),
            Some(b"v".to_vec()),
            "2回目のアクセスは1回目と同じ実体を返す"
        );
    }

    #[test]
    fn test_secure_store_init_failure_returns_error_instead_of_panicking() {
        // 遅延化後の失敗はウィンドウ表示後に起きる。panic せず
        // 呼び出し元のコマンドへ伝播すること（AGENTS.md の expect 禁止規約）
        let state =
            SecureStoreState::lazy(|| Err(AppError::Stronghold("keychain unavailable".into())));
        let err = match state.get() {
            Err(e) => e,
            Ok(_) => panic!("初期化失敗はエラーとして返る"),
        };
        assert!(
            err.to_string().contains("keychain unavailable"),
            "原因が隠蔽されずに伝播する: {err}"
        );
        assert!(
            !state.is_initialized(),
            "失敗した初期化は記憶されない（サイレントに壊れた状態を残さない）"
        );
    }

    #[test]
    fn test_secure_store_retries_after_failure() {
        // 失敗は記憶しない: キーチェーンの許可ダイアログを一度拒否しても、
        // 次の操作で再試行できる（恒久的に使用不能にしない）
        let attempts = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&attempts);
        let state = SecureStoreState::lazy(move || {
            if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(AppError::Stronghold("transient failure".into()));
            }
            Ok(SecureStore::in_memory())
        });

        assert!(state.get().is_err(), "1回目は失敗する");
        state.get().expect("2回目は再試行して成功する");
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn test_secure_store_concurrent_access_initializes_once() {
        // 起動直後のバックグラウンド warming と、ユーザー操作による
        // sync_account が同時に来ても二重初期化しないこと。
        // 二重に開くとスナップショットの後勝ち上書きでシークレットが消える
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let state = Arc::new(SecureStoreState::lazy(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            // 初期化は本番では数十秒かかる。競合窓を広げて検証する
            std::thread::sleep(std::time::Duration::from_millis(50));
            Ok(SecureStore::in_memory())
        }));

        let handles: Vec<_> = (0..8)
            .map(|_| {
                let state = Arc::clone(&state);
                std::thread::spawn(move || state.get().map(|_| ()))
            })
            .collect();
        for handle in handles {
            handle
                .join()
                .expect("スレッドは panic しない")
                .expect("各スレッドが取得に成功する");
        }

        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "並行アクセスでも初期化は1回だけ"
        );
    }

    #[test]
    fn test_secure_store_ready_is_initialized_without_init() {
        let state = SecureStoreState::ready(SecureStore::in_memory());
        assert!(state.is_initialized(), "実体を渡した場合は初期化済み");
        state.get().expect("init を呼ばずに取得できる");
    }
}
