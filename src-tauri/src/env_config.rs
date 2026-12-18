//! 開発時の `.env`（OAuth クライアント ID/シークレット等のビルド時定数）の読み込み。
//!
//! **開発時専用の便宜である。** 実行ファイルが cargo の出力先（`target/` 配下）にあるときだけ、
//! そこから上方探索してプロジェクト直下の `.env` を読む。`cargo run` / `tauri dev` /
//! ローカルで作ったバンドルの `open` 起動（cwd が `/` になる）のいずれでも届く。
//!
//! cwd を起点に探さないのは、CLI と MCP が利用者のプロジェクトを cwd にして起動されるため。
//! そこの `.env` の `PIGEON_DATA_DIR` や `HTTPS_PROXY` が効くと、別のデータを開いたり
//! 通信を他所へ流したりしてしまう。インストール先から上方探索しないのも同じ理由で、
//! `~/Applications` や `~/.cargo/bin` からはホームの `.env` に届く。
//!
//! 配布ビルドの OAuth 定数はビルド時埋め込み（`option_env!`）で供給する（ADR 0003）。

use std::path::{Path, PathBuf};

/// `start` から親方向へ辿り、最初に見つかった `.env` のパスを返す。
/// リポジトリ配置（`.app` は `target/**/` 配下、dev バイナリは `target/` 配下）でも
/// プロジェクト直下の `.env` に到達できる。
fn find_dotenv_upwards(start: &Path) -> Option<PathBuf> {
    for dir in start.ancestors() {
        let candidate = dir.join(".env");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// 実行ファイル `exe` が開発ビルドの出力先にあれば、対応するプロジェクトの `.env` を返す。
fn dev_dotenv_for(exe: &Path) -> Option<PathBuf> {
    let target_dir = exe
        .ancestors()
        .find(|dir| dir.file_name().is_some_and(|name| name == "target"))?;
    find_dotenv_upwards(target_dir)
}

/// 開発ビルドならプロジェクトの `.env` を読み込む。配布ビルドでは何もしない。
pub fn load_dotenv() {
    if let Some(env_path) = std::env::current_exe()
        .ok()
        .and_then(|exe| dev_dotenv_for(&exe))
    {
        let _ = dotenvy::from_path(&env_path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn test_finds_dotenv_in_start_dir() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join(".env"), "K=V").unwrap();
        let found = find_dotenv_upwards(dir.path()).unwrap();
        assert_eq!(found, dir.path().join(".env"));
    }

    #[test]
    fn test_dev_builds_read_the_project_dotenv() {
        let root = TempDir::new().unwrap();
        fs::write(root.path().join(".env"), "K=V").unwrap();
        for exe in [
            "src-tauri/target/debug/pigeon-cli",
            "src-tauri/target/release/bundle/macos/Pigeon.app/Contents/MacOS/pigeon",
        ] {
            assert_eq!(
                dev_dotenv_for(&root.path().join(exe)),
                Some(root.path().join(".env")),
                "{exe}"
            );
        }
    }

    #[test]
    fn test_installed_builds_ignore_dotenv_above_the_install_location() {
        // ホーム直下に .env がある利用者の環境
        let home = TempDir::new().unwrap();
        fs::write(home.path().join(".env"), "PIGEON_DATA_DIR=/elsewhere").unwrap();
        for exe in [
            "Applications/Pigeon.app/Contents/MacOS/pigeon",
            ".cargo/bin/pigeon-cli",
        ] {
            assert_eq!(dev_dotenv_for(&home.path().join(exe)), None, "{exe}");
        }
    }

    #[test]
    fn test_returns_none_when_no_dotenv() {
        let dir = TempDir::new().unwrap();
        assert!(find_dotenv_upwards(dir.path()).is_none());
    }

    #[test]
    fn test_picks_nearest_dotenv() {
        // 途中ディレクトリにも .env があれば、より近い方（子側）を優先する
        let root = TempDir::new().unwrap();
        fs::write(root.path().join(".env"), "ROOT=1").unwrap();
        let mid = root.path().join("a/b");
        fs::create_dir_all(&mid).unwrap();
        fs::write(mid.join(".env"), "MID=1").unwrap();
        let start = mid.join("c");
        fs::create_dir_all(&start).unwrap();

        assert_eq!(find_dotenv_upwards(&start).unwrap(), mid.join(".env"));
    }
}
