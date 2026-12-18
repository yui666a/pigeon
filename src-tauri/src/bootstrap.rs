//! GUI（Tauri）と CLI / MCP プロセスで共通の初期化処理。
//!
//! データディレクトリの解決、DB の open とマイグレーション、SecureStore の
//! マスター鍵解決と open を一箇所にまとめる。**手順が食い違うとデータが
//! 読めなくなる**ため、両者から必ずこの関数を呼ぶこと。

use crate::db::migrations;
use crate::error::AppError;
use crate::secure_store::{self, MasterKeyMigration, SecureStore};
use rusqlite::Connection;
use std::path::{Path, PathBuf};

/// データディレクトリの差し替えに使う環境変数。
///
/// 既定では OS のデータディレクトリ配下（macOS なら
/// `~/Library/Application Support/Pigeon`）を使う。これを上書きできないと
/// CLI の自動テストが実ユーザーのプロファイルと OS キーチェーンに触りに行く
/// ため、テストと検証用に差し替え口を用意している。
pub const DATA_DIR_ENV: &str = "PIGEON_DATA_DIR";

/// アプリのデータディレクトリの場所。ディスク上のデータの置き場所はすべてここから
/// 決める（一部だけ差し替わると、検証用のデータが実ユーザーのプロファイルに混ざる）。
pub fn data_dir_path() -> PathBuf {
    match std::env::var_os(DATA_DIR_ENV) {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => dirs::data_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Pigeon"),
    }
}

/// アプリのデータディレクトリ（`~/Library/Application Support/Pigeon` 等）を作って返す。
pub fn resolve_data_dir() -> Result<PathBuf, AppError> {
    let data_dir = data_dir_path();
    std::fs::create_dir_all(&data_dir).map_err(|e| {
        AppError::FileIo(format!(
            "failed to create data directory {}: {e}",
            data_dir.display()
        ))
    })?;
    Ok(data_dir)
}

/// `pigeon.db` を開き、拡張登録・外部キー有効化・マイグレーションまで済ませる。
pub fn open_db(data_dir: &Path) -> Result<Connection, AppError> {
    let db_path = data_dir.join("pigeon.db");
    crate::db::vec_ext::register();
    let conn = Connection::open(&db_path)?;
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    migrations::run_migrations(&conn)?;
    Ok(conn)
}

/// SecureStore を開く。マスター鍵はデバイス固有の乱数を OS キーチェーンに
/// 保管する（ADR 0003）。旧固定鍵のスナップショットは開いた時点で新鍵へ
/// 再暗号化する。
pub fn open_secure_store(data_dir: &Path) -> Result<(SecureStore, MasterKeyMigration), AppError> {
    let stronghold_path = data_dir.join("pigeon.stronghold");
    let key_backend = secure_store::default_master_key_backend(
        data_dir,
        stronghold_path.exists().then(|| stronghold_path.clone()),
    );
    let key = secure_store::resolve_master_key(key_backend.as_ref())?;
    SecureStore::open_with_migration(stronghold_path, &key)
}

/// マスター鍵移行の結果を stderr に通知する。GUI / CLI で表示を揃える。
pub fn report_master_key_migration(migration: &MasterKeyMigration) {
    match migration {
        MasterKeyMigration::MigratedFromLegacy => {
            eprintln!("[info] secure store: 旧固定鍵のスナップショットを新しいマスター鍵で再暗号化しました");
        }
        MasterKeyMigration::UnreadableBackedUp { backup } => {
            eprintln!(
                "[warn] secure store: 既存スナップショットを復号できなかったため {} に退避しました。アカウントの再認証が必要です",
                backup.display()
            );
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attachment_cache::attachments_cache_root;
    use std::sync::Mutex;

    /// 環境変数はプロセス全体で共有されるため、書き換えるテストは直列化する。
    static ENV_GUARD: Mutex<()> = Mutex::new(());

    #[test]
    fn test_data_dir_can_be_overridden_by_env() {
        let _guard = ENV_GUARD.lock().expect("env guard");
        let tmp = tempfile::tempdir().expect("tempdir");
        let want = tmp.path().join("custom-profile");

        std::env::set_var(DATA_DIR_ENV, &want);
        let got = resolve_data_dir().expect("resolve");
        let attachments = attachments_cache_root();
        std::env::remove_var(DATA_DIR_ENV);

        assert_eq!(got, want, "環境変数で差し替えたディレクトリを使う");
        assert_eq!(attachments, want.join("attachments"));
        assert!(got.is_dir(), "存在しなければ作成する");
    }

    #[test]
    fn test_empty_env_falls_back_to_default() {
        let _guard = ENV_GUARD.lock().expect("env guard");
        std::env::set_var(DATA_DIR_ENV, "");
        let got = resolve_data_dir().expect("resolve");
        let attachments = attachments_cache_root();
        std::env::remove_var(DATA_DIR_ENV);

        assert!(
            got.ends_with("Pigeon"),
            "空文字は未設定と同じに扱う: {}",
            got.display()
        );
        // 変えると、保存済みの添付が孤立する
        assert_eq!(attachments, got.join("attachments"));
    }
}
