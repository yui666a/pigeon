# Pigeon - エージェント指示書

## プロジェクト概要

PigeonはAIによってメールを案件ごとに自動グルーピングするデスクトップメールクライアント。
従来のフォルダベースの整理ではなく「案件 > スレッド > メール」の階層でメールを管理する。

詳細な設計は `docs/design/2026-04-12-pigeon-design.md` を参照すること。

## 技術スタック

- **フレームワーク**: Tauri 2
- **バックエンド**: Rust
- **フロントエンド**: React 19 + TypeScript
- **パッケージマネージャ**: pnpm
- **ツールチェーン管理**: mise (`mise.toml` でバージョン固定)
- **DB**: SQLite + FTS5
- **LLM**: Ollama（デフォルト）/ Claude API・Vertex AI（Claude / Gemini）（オプション）
- **状態管理**: Zustand 5
- **スタイル**: Tailwind CSS v4
- **テスト**: Vitest + React Testing Library (フロント) / cargo test (Rust)
- **D&D**: マウスイベントによる自前実装（`src/hooks/useMailDrag.ts`、`src/stores/dragStore.ts`）

## 開発ルール

### 設計書ファースト

- コードを変更する前に `docs/design/` 配下の設計書と `docs/adr/` の該当ADRを確認すること
- 横断的な設計判断（LLM抽象化、クラウド送信境界、機密情報保管、AI-Nativeアーキ、メール同期規約）は `docs/adr/` を正とすること
- 設計書に記載のない機能追加や仕様変更を行う場合は、先に設計書を更新すること
- 設計書と実装が矛盾する場合は、設計書を正とし実装を修正すること

### TDD（テスト駆動開発）

- 新機能の実装は必ずテストを先に書く
- Red → Green → Refactor のサイクルを守る
- Rust: `#[cfg(test)]` モジュール内にユニットテスト、`tests/` に統合テスト
- React: Vitest + React Testing Library でコンポーネントテスト

### Git 戦略

- GitHub Flow を採用する
- `main` への取り込みは必ず Pull Request（PR）経由で行う
- PR は 1 つの変更目的（Single Concern）に限定する
- 変更目的と無関係な「ついでのリファクタリング」は別 PR に分離する
- 大きな変更は Stacked PR（依存する PR を数珠つなぎ）で分割してよい
- Stacked PR の場合は依存関係（親 PR / 子 PR）を説明に明記する
- コミットは作業完了後の 1 コミットではなく、意味のある粒度で分ける（1コミット = 1意図）

### コミットメッセージ

Conventional Commits 形式を使用する:

```
<type>(<scope>): <description>

<body>
```

type: feat, fix, docs, style, refactor, perf, test, chore
scope: mail-sync, classifier, search, ui, db 等

例:
- `feat(mail-sync): IMAP IDLEによるリアルタイム同期を追加`
- `fix(classifier): 確信度スコアの計算ロジックを修正`
- `test(db): correction_logのCRUD操作テストを追加`

### 不具合修正方針（負債を残しにくくする）

このプロダクトは個人開発であり、既存挙動の形式的な互換維持よりも設計の健全性を優先できる。

- 症状を一時的に抑えるだけのパッチではなく、原因に対する修正を優先する
- 修正時は周辺設計との整合性を取り、将来の変更コストが下がる形を選ぶ
- その場しのぎの分岐・例外処理・フラグ追加で逃げない
- 必要であれば、関連モジュールを含めて責務分離やデータ構造を見直す
- 「最小工数でとりあえず直す」より「再発しにくい設計」を優先する

## Rust コーディング規約

### エラーハンドリング

- `unwrap()` / `expect()` はテストコード以外で使用しない
- アプリケーションエラーは `thiserror` で定義する
- Tauri commandsでは `Result<T, AppError>` を返す

### 命名

- モジュール名: snake_case (`mail_sync`, `classifier`)
- 構造体/列挙型: PascalCase (`MailSummary`, `ClassifyResult`)
- 関数/メソッド: snake_case (`fetch_emails`, `classify_mail`)

### モジュール構成

```
src-tauri/src/
├── main.rs          # エントリポイント
├── lib.rs           # Tauri アプリの組み立て
├── bin/             # pigeon-cli
├── commands/        # Tauri commands（UIに公開するAPI）
├── usecase/         # UseCase・dispatch・Risk ゲート・監査（ADR 0004）
├── cli/             # CLI の実行環境
├── mcp/             # MCP サーバー
├── mail_sync/       # IMAP/SMTP/MIMEパース
├── classifier/      # LLM抽象レイヤー
├── embedding/       # 埋め込み生成
├── pca/             # 埋め込みマップ用の次元削減
├── project_context/ # 案件ディレクトリ連携
├── db/              # SQLiteスキーマ・CRUD（全文検索・ベクトル検索を含む）
└── models/          # 共有データ型
```

## React/TypeScript コーディング規約

### コンポーネント設計

- 関数コンポーネントのみ使用（クラスコンポーネント禁止）
- 1ファイル1コンポーネント
- Props は interface で定義する

### 型定義

- `any` は使用しない
- Tauri invoke のレスポンスには必ず型を付ける
- 共通型は `src/types/` にまとめる

### 状態管理

- グローバル状態は Zustand のストアに集約
- コンポーネントローカルの状態は useState
- サーバー状態（メールデータ等）はストア経由で管理

### ディレクトリ構成

```
src/
├── components/      # UIコンポーネント
│   ├── sidebar/     # 左ペイン（案件ツリー）
│   ├── thread-list/ # 中央ペイン（スレッド一覧）
│   ├── mail-view/   # 右ペイン（メール本文）
│   └── common/      # 共通コンポーネント
├── stores/          # Zustand ストア
├── hooks/           # カスタムフック
├── types/           # TypeScript 型定義
├── utils/           # ユーティリティ関数
└── main.tsx         # エントリポイント
```

## セキュリティルール

- パスワード、OAuthトークン、APIキーはOSキーチェーンに保存する。SQLiteに平文で保存しない
- LLMへ送信するデータは、件名・送信者・本文冒頭1000文字、および案件ディレクトリ連携のコンテキスト（`docs/design/2026-07-09-project-directory-context-design.md` の送信可否ポリシーに従う）に限定する。クラウドLLMへのファイル由来データの送信はユーザーが明示的に許可したものに限る。MCP の出力も同じ境界に収める（ADR 0002 §6）
- デフォルトLLMはOllama（ローカル）。クラウドAPI選択時はユーザーに警告を表示する
- `.env` ファイルをコミットしない（.gitignoreに記載済み）
