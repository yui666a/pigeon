# アーキテクチャ概要

## 構成

モノリシック構成。Tauri 2 単一プロセス内でReact UI + Rustバックエンドが動作する。

```
┌─ Pigeon (Tauri 2 App) ────────────────────────────────────┐
│                                                             │
│  ┌─ React (WebView) ────────────────────────────────────┐   │
│  │  Zustand / Tailwind CSS v4                            │   │
│  │                                                       │   │
│  │  ┌──────────┬──────────────────────┬────────────────┐ │   │
│  │  │ Sidebar  │ ThreadList           │ MailView       │ │   │
│  │  │          │ Unclassified         │                │ │   │
│  │  │AccountLst│ ThreadItem[]         │ MailHeader /   │ │   │
│  │  │AccountFrm│                      │ Body           │ │   │
│  │  │ProjectTre│                      │                │ │   │
│  │  │ProjectFrm│                      │                │ │   │
│  │  └──────────┴──────────────────────┴────────────────┘ │   │
│  └────────────────────┬──────────────────────────────────┘   │
│                       │ invoke()                             │
│  ┌─ Rust Backend ─────▼──────────────────────────────────┐   │
│  │                                                       │   │
│  │  ┌──────────┐ ┌───────────┐ ┌───────────────────────┐│   │
│  │  │MailSync  │ │Classifier │ │SearchEngine           ││   │
│  │  │  ✅ 実装済│ │  ✅ 実装済 │ │  未実装               ││   │
│  │  └────┬─────┘ └─────┬─────┘ └──────────┬────────────┘│   │
│  │       │             │                  │             │   │
│  │  ┌────▼─────────────▼──────────────────▼───────────┐ │   │
│  │  │                 SQLite DB  ✅ 実装済              │ │   │
│  │  └─────────────────────────────────────────────────┘ │   │
│  └───────────────────────────────────────────────────────┘   │
└─────────────────────────────────────────────────────────────┘
```

## Rustモジュール

| モジュール | 責務 | 状態 |
|-----------|------|------|
| `models` | Account / Mail / Thread / Project / Classifier 構造体、AccountProvider、AppError | ✅ Phase 2 実装済 |
| `db` | SQLiteスキーマ管理・accounts/mails/projects/assignments CRUD・スレッド構築 | ✅ Phase 2 実装済（V3マイグレーション済） |
| `mail_sync` | IMAP接続・差分同期（初回は直近20件）・MIMEパース・OAuth 2.0フロー | ✅ Phase 2 実装済 |
| `commands` | Tauri commandsとしてReactに公開するAPI群（mail/account/auth/project/classify） | ✅ Phase 2 実装済 |
| `secure_store` | Stronghold によるトークン/パスワードの暗号化保存 | ✅ OAuth で追加済 |
| `classifier` | LLM抽象レイヤー（Ollama / Claude API）・プロジェクト分類・確信度スコア | ✅ Phase 2 実装済 |

## Tauri Commands API

### アカウント・メール管理（Phase 1）

| コマンド | 引数 | 戻り値 | 用途 |
|---------|------|--------|------|
| `create_account` | CreateAccountRequest | Account | アカウント作成 |
| `get_accounts` | — | Account[] | アカウント一覧 |
| `remove_account` | id | — | アカウント削除 |
| `sync_account` | account_id | u32 (取得数) | IMAP同期（認証情報はバックエンドで解決） |
| `get_threads` | account_id, folder | Thread[] | スレッド一覧取得 |
| `start_oauth` | provider | — | OAuth 認可フロー開始（ブラウザを開く） |
| `handle_oauth_callback` | url | Account | OAuth コールバック処理・アカウント保存 |

### プロジェクト管理（Phase 2）

| コマンド | 引数 | 戻り値 | 用途 |
|---------|------|--------|------|
| `get_projects` | account_id | Project[] | プロジェクト一覧取得 |
| `create_project` | account_id, name, description?, color? | Project | プロジェクト作成 |
| `update_project` | input: { id, name?, description?, color? } | Project | プロジェクト更新（description / color は null で消す） |
| `archive_project` | id | — | プロジェクトアーカイブ |
| `delete_project` | id | — | プロジェクト削除 |

### AI分類（Phase 2）

| コマンド | 引数 | 戻り値 | 用途 |
|---------|------|--------|------|
| `classify_mail` | mail_id | ClassifyResponse | 単一メールのAI分類 |
| `classify_batch` | account_id | ClassifyBatchOutcome | 未分類メールの一括分類。件数と新規プロジェクトの候補を返す（進捗はイベント通知） |
| `cancel_classification` | account_id | — | 一括分類のキャンセル |
| `approve_classification` | mail_id, project_id | — | AI分類承認 |
| `approve_project_candidate` | candidate_id, name, description?, parent_project_id?, excluded_mail_ids | Project | 新規プロジェクトの候補を承認し、外さなかったメールを割り当てる |
| `reject_project_candidate` | candidate_id | — | 新規プロジェクトの候補を却下（メールは未分類に残る） |
| `reject_classification` | mail_id | — | AI分類却下（画面に呼び出す操作は無い） |
| `get_unclassified_threads` | account_id | Thread[] | 未分類メール一覧取得（スレッド単位） |
| `get_threads_by_project` | project_id | Thread[] | プロジェクト別メール取得（スレッド単位・子案件を含む） |
| `bulk_move_mails` | mail_ids, project_id | BulkResult | メールを案件へ移動（単件も1要素で呼ぶ。ADR 0004 D12） |
| `get_mail_projects` | mail_id | MailProjects | メールの主案件と関連案件の取得 |
| `add_related_project` | mail_id, project_id | MailProjects | 関連案件に追加 |
| `remove_related_project` | mail_id, project_id | MailProjects | 関連案件から外す |

## データフロー

### メール受信（Phase 1 実装済）

```
sync_account コマンド呼び出し (account_id のみ)
  → accounts テーブルからアカウント情報取得
  → provider で分岐:
    Google: Stronghold から OAuth トークン取得 → 必要ならリフレッシュ → XOAUTH2 で IMAP接続
    Other:  Stronghold からパスワード取得 → PLAIN で IMAP接続
  → UID差分フェッチ (since_uid 以降, 初回は直近20件)
  → MIMEパース (mail-parser)
  → SQLite保存 (INSERT OR REPLACE)
  → get_threads でスレッド構築 (Union-Find + 件名フォールバック)
  → フロントエンドに返却
```

### AI分類フロー（Phase 2 実装済）

```
classify_batch コマンド呼び出し (account_id)
  → 未分類メールをスレッドにまとめ、新しい順に最大 200 スレッドを選ぶ
  → LLM のヘルスチェック
  → 読む: 10 スレッドずつ、代表メール（最古と最新）の件名・送信者・日付・本文冒頭1000文字からメモを作る
  → 見渡す: 全スレッドのメモと既存プロジェクト・訂正履歴から、新規プロジェクトの候補と見分け方を作る
  → 振り分ける: 40 スレッドずつ、既存プロジェクト・候補・判断できない のどれかに決める
      既存プロジェクト（確信度 >= 閾値）: 代表メールを mail_project_assignments に保存
      候補（確信度 >= 閾値）: スレッドの未分類メールをすべて候補に載せる
      それ以外: 未分類に残す
  → 候補を PendingClassifications に置き（ユーザー確認待ち）、スレッド追従を行う
  → 件数と候補をフロントエンドに返却

各段階の始まりと、1 回分の処理が済むたびに classify-progress イベントを送信する。
```

### 手動修正 → フィードバック

```
ユーザーがD&Dで案件を変更
  → mail_project_assignments 更新
  → correction_log に記録
  → 次回LLM呼び出し時にプロンプトに含める
```

## 主要クレート

| 用途 | クレート | 状態 |
|------|---------|------|
| IMAP | `async-imap` 0.11 + `async-native-tls` | 使用中 |
| 非同期トレイト | `async-trait` | 使用中（LLM抽象化） |
| MIMEパース | `mail-parser` | 使用中 |
| DB | `rusqlite` (bundled) | 使用中 |
| JSON | `serde` / `serde_json` | 使用中 |
| 非同期 | `tokio` | 使用中 |
| エラー | `thiserror` | 使用中 |
| ID生成 | `uuid` | 使用中 |
| 日時 | `chrono` | 使用中 |
| HTTP | `reqwest` | 使用中（OAuth トークン交換・Ollama API） |
| セキュアストレージ | `iota-stronghold` | 使用中（トークン/パスワード暗号化保存） |
| Deep Link | `tauri-plugin-deep-link` | 使用中（OAuth コールバック受信） |
| PKCE/暗号 | `sha2` + `rand` + `base64` | 使用中（OAuth PKCE フロー） |
| SMTP | `lettre` | 使用中（メール送信） |

## 主要フロントエンドライブラリ

| 用途 | ライブラリ | 状態 |
|------|-----------|------|
| UIフレームワーク | React 19 | 使用中 |
| 状態管理 | Zustand 5 | 使用中 |
| スタイル | Tailwind CSS v4 | 使用中 |
| テスト | Vitest 4 + React Testing Library | 使用中 |
| D&D | マウスイベントによる自前実装 | 使用中 |
| リッチテキスト | TipTap | 使用中（作成画面） |

## フロントエンドストア

| ストア | 責務 | 状態 |
|-------|------|------|
| `accountStore` | アカウント一覧・選択・OAuth フロー管理 | ✅ Phase 2 実装済 |
| `mailStore` | スレッド一覧・メール同期・選択状態 | ✅ Phase 2 実装済 |
| `projectStore` | プロジェクト一覧・CRUD・選択状態 | ✅ Phase 2 実装済 |
| `classifyStore` | AI分類状態・進捗・結果・イベントリスナー | ✅ Phase 2 実装済 |

## DBスキーマバージョン

| バージョン | 追加内容 |
|-----------|---------|
| V1 | accounts / mails テーブル |
| V2 | settings テーブル |
| V3 | projects / mail_project_assignments テーブル |
