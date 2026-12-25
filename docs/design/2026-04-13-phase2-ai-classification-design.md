# Phase 2: AI分類 設計書

## 概要

メールをAIによって案件（Project）に自動分類する機能を実装する。ユーザーが手動で案件を作成した上で、未分類メールに対して分類ボタンを押すとLLMが各メールを適切な案件に振り分ける。

### 基本方針

| 項目 | Phase 2 での対応 |
|------|-----------------|
| LLMプロバイダ | Ollama（外部プロセス、HTTP API） |
| 対応モデル | Llama 3系列（3.1/3.3）、Qwen3.5 4B/9B（設定で切り替え可能） |
| 分類タイミング | 手動トリガー（UIボタン） |
| 通信方式 | REST API、一括JSON応答（非ストリーミング） |
| 分類単位 | 一括分類は未分類メール全体をスレッド単位で見渡す（`2026-12-25-mailbox-wide-classification-design.md`）。`classify_mail` は1通ずつ |

### 後続Phaseへの申し送り

| 項目 | 対応Phase | 備考 |
|------|----------|------|
| バックグラウンド自動分類 | Phase 3+ | 同期後に自動で分類キューを処理する |
| ストリーミング応答 | Phase 5 | Claude API対応時に検討 |
| `llama.cpp` 組み込み | Phase 5-6 | 一般ユーザー向けリリースにはOllamaの別途インストールが不要な形が必須 |
| Claude API対応 | Phase 5 | クラウドAPI選択時はユーザーに警告表示 |

### LLMプロバイダ戦略（リリース時）

一般ユーザー向けリリースでは、ユーザーがOllamaを別途インストールしている前提にはできない。
最終的なプロバイダ構成は以下を想定する：

| プロバイダ | 方式 | 対象ユーザー |
|-----------|------|------------|
| `llama.cpp` 組み込み | アプリ内でローカル推論（モデルは初回DL） | デフォルト。プライバシー重視 |
| Ollama | 外部プロセスへHTTP接続 | 開発者・パワーユーザー |
| Claude API | クラウドAPI | 速度・精度重視のユーザー |

`LlmClassifier` trait で抽象化しているため、後から `LlamaCppClassifier` / `ClaudeClassifier` を追加するだけで対応可能。

---

## 1. データモデル

### データ階層

```
Account > Project > Mail（mail_project_assignments経由）> Thread（スレッド構築）
```

案件はアカウントに紐づく。異なるアカウントのメールは別の案件空間で管理される。

### V3 マイグレーション

既存の `schema_version = 2` から以下のテーブルを追加する。

**重要**: マイグレーション実行前に `PRAGMA foreign_keys = ON` を有効化する（V1/V2 では未設定だったため、既存の `REFERENCES` 制約も実質無効だった）。

```sql
PRAGMA foreign_keys = ON;

-- 案件（アカウントに紐づく）
CREATE TABLE projects (
    id          TEXT PRIMARY KEY,
    account_id  TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    description TEXT,
    color       TEXT,
    is_archived BOOLEAN DEFAULT FALSE,
    created_at  DATETIME DEFAULT CURRENT_TIMESTAMP,
    updated_at  DATETIME DEFAULT CURRENT_TIMESTAMP
);

CREATE INDEX idx_projects_account ON projects(account_id);

-- メール→案件の紐付け
CREATE TABLE mail_project_assignments (
    mail_id        TEXT PRIMARY KEY REFERENCES mails(id) ON DELETE CASCADE,
    project_id     TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    assigned_by    TEXT NOT NULL CHECK(assigned_by IN ('ai', 'user')),
    confidence     REAL,
    corrected_from TEXT,
    created_at     DATETIME DEFAULT CURRENT_TIMESTAMP
);

CREATE INDEX idx_mpa_project ON mail_project_assignments(project_id);

-- アカウント分離の不変条件: mail と project が同一アカウントであることを強制
CREATE TRIGGER trg_mpa_account_check
BEFORE INSERT ON mail_project_assignments
BEGIN
    SELECT CASE
        WHEN (SELECT account_id FROM mails WHERE id = NEW.mail_id)
          != (SELECT account_id FROM projects WHERE id = NEW.project_id)
        THEN RAISE(ABORT, 'mail and project must belong to the same account')
    END;
END;

CREATE TRIGGER trg_mpa_account_check_update
BEFORE UPDATE OF project_id ON mail_project_assignments
BEGIN
    SELECT CASE
        WHEN (SELECT account_id FROM mails WHERE id = NEW.mail_id)
          != (SELECT account_id FROM projects WHERE id = NEW.project_id)
        THEN RAISE(ABORT, 'mail and project must belong to the same account')
    END;
END;

-- 手動修正履歴（Phase 3 で本格利用。Phase 2 ではテーブル作成のみ）
-- NOTE: Phase 3 で書き込みを開始する際、mail_project_assignments と同様の
-- アカウント整合性トリガー（mail.account_id == project.account_id）を追加すること
CREATE TABLE correction_log (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    mail_id        TEXT NOT NULL REFERENCES mails(id) ON DELETE CASCADE,
    from_project   TEXT REFERENCES projects(id) ON DELETE SET NULL,
    to_project     TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    corrected_at   DATETIME DEFAULT CURRENT_TIMESTAMP
);
```

### PRAGMA foreign_keys の適用方針

`PRAGMA foreign_keys = ON` はコネクションごとに設定が必要（SQLiteの仕様）。
`lib.rs` の `Connection::open` 直後に実行し、アプリ全体で外部キー制約を有効にする。

### インメモリ状態（Tauri State）

一括分類が返した新規案件の候補の、ユーザー承認待ち状態。DBには永続化しない。
アカウントごとに 1 組を持ち、新しい一括分類を始めると置き換える。

```rust
// Tauri State として管理（classifier/candidates.rs）。キーはアカウント ID
struct PendingClassifications(Mutex<HashMap<String, Vec<ProjectCandidate>>>);
```

候補は承認・却下で消す。手動割り当てなど、割り当てが確定する全経路でそのメールを候補から外し、
メールの無くなった候補も消す。

また、一括分類の多重実行ガード・キャンセルの合図・次の実行で後ろへ回すメールの記録も、
インメモリの Tauri State `ClassifyBatches`（`classifier/batch.rs`）で管理する。

---

## 2. Rustモジュール構成

### 新規モジュール

```
src-tauri/src/
├── classifier/              # LLM分類レイヤー
│   ├── mod.rs               # LlmClassifier trait 定義
│   ├── ollama.rs            # OllamaClassifier 実装
│   ├── prompt.rs            # プロンプト構築ロジック
│   └── service.rs           # 分類ユースケース（確信度ゲート・PendingClassifications）
├── models/
│   ├── project.rs           # Project, ProjectSummary 構造体
│   └── classifier.rs        # ClassifyResult, MailSummary, CorrectionEntry 等
├── db/
│   ├── projects.rs          # projects CRUD
│   └── assignments.rs       # mail_project_assignments CRUD
└── commands/
    ├── project_commands.rs  # 案件CRUD コマンド
    └── classify_commands.rs # 分類トリガー・結果承認コマンド
```

### LlmClassifier trait

```rust
#[async_trait]
pub trait LlmClassifier: Send + Sync {
    async fn classify(
        &self,
        mail: &MailSummary,
        projects: &[ProjectSummary],
        corrections: &[CorrectionEntry],
    ) -> Result<ClassifyResult, ClassifyError>;
}
```

`classify` の戻り値 `ClassifyResult` には `mail_id` を含めない。呼び出し元（`classify_commands.rs`）が `MailSummary` と `ClassifyResult` を紐付けて `ClassifyResponse`（mail_id + ClassifyResult）を構築する。

Phase 2 では `corrections` は空配列を渡す。Phase 3 で correction_log からデータを取得して渡す。

### OllamaClassifier

```rust
pub struct OllamaClassifier {
    endpoint: String,  // デフォルト: http://localhost:11434
    model: String,     // デフォルト: llama3.1:8b
    client: reqwest::Client,
}
```

- `POST /api/chat` に `{ "model": "...", "messages": [...], "stream": false }` を送信
- レスポンスの `message.content` からJSONをパースして `ClassifyResult` に変換
- 接続前に `GET /api/tags` でヘルスチェック
- タイムアウト: 生成は 120 秒、ヘルスチェックは 5 秒（`reqwest::Client` の timeout で設定）

### 型定義

```rust
// LLMに送るメール要約（mail_id は含めない。LLMに不要な情報）
pub struct MailSummary {
    pub subject: String,
    pub from_addr: String,
    pub date: String,
    pub body_preview: String,  // 本文冒頭1000文字
}

// LLMに送る案件要約
pub struct ProjectSummary {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub recent_subjects: Vec<String>,  // 直近3件のメール件名
}

// recent_subjects の取得:
// SELECT m.subject FROM mails m
//   JOIN mail_project_assignments mpa ON m.id = mpa.mail_id
//   WHERE mpa.project_id = ?1
//   ORDER BY m.date DESC LIMIT 3

// 手動修正履歴（LLMプロンプトに含める）
pub struct CorrectionEntry {
    pub mail_subject: String,
    pub from_project: Option<String>,
    pub to_project: String,
}

// LLMの分類結果（mail_id を含めない）
pub enum ClassifyAction {
    Assign { project_id: String },
    Create { project_name: String, description: String },
    Unclassified,
}

pub struct ClassifyResult {
    pub action: ClassifyAction,
    pub confidence: f64,
    pub reason: String,
}

// コマンドの戻り値（呼び出し元で mail_id を付与）
pub struct ClassifyResponse {
    pub mail_id: String,
    pub result: ClassifyResult,
}
```

---

## 3. Tauri Commands

### 案件管理

| コマンド | 引数 | 戻り値 | 説明 |
|---------|------|--------|------|
| `create_project` | account_id, name, description?, color? | Project | 案件を手動作成 |
| `get_projects` | account_id | Project[] | アカウントの案件一覧取得 |
| `update_project` | input: { id, name?, description?, color? } | Project | 案件を更新。省略した項目は変えない。description / color は null で消す（name は消せない） |
| `archive_project` | id | — | 案件を論理削除（is_archived = true） |
| `delete_project` | id | — | 案件を物理削除（CASCADE で assignments, correction_log も削除） |

### 分類

| コマンド | 引数 | 戻り値 | 説明 |
|---------|------|--------|------|
| `classify_mail` | mail_id | ClassifyResponse | 1通を分類する。新規案件の提案は応答で返すだけで、保持しない |
| `classify_batch` | account_id | ClassifyBatchOutcome | 未分類メールを一括分類し、件数と新規案件の候補を返す。進捗は Tauri events で通知 |
| `cancel_classification` | account_id | — | 実行中の一括分類を中止。実行中でなければ何もしない |
| `approve_classification` | mail_id, project_id | — | 分類結果を承認または修正。project_id がAI提案と異なる場合は割り当て先を変更 |
| `approve_project_candidate` | candidate_id, name, description?, parent_project_id?, excluded_mail_ids | Project | 新規案件の候補を承認。案件を作成し、外さなかったメールを割り当て |
| `reject_project_candidate` | candidate_id | — | 新規案件の候補を却下。メールは未分類に残る |
| `reject_classification` | mail_id | — | 分類結果を破棄（assignments から削除し未分類に戻す）。画面に呼び出す操作は無い |

#### `approve_project_candidate` の処理フロー

単一トランザクションで実行し、途中失敗時はロールバックする。

1. 候補のメールのうち、いまも未分類のものだけを対象にする（候補を出した後に移動・アーカイブ・削除されたメールには触れない）
2. `projects` テーブルに新規案件を INSERT
3. 外さなかったメールを `assigned_by = 'user'` で割り当て、以前の却下によるスレッド追従の除外を解く
4. 外したメールを `follow_exclusions` に記録する（直後の追従で同じ案件へ入るのを防ぐ）
5. COMMIT し、候補を消して、新規作成した `Project` を返却

#### `approve_classification` の処理フロー

`approve_classification(mail_id, project_id)` は「承認」と「修正」の両方を兼ねる：

- **承認**: AI が提案した `project_id` と同じ値を渡す → `assigned_by` を `'user'` に UPDATE
- **修正**: 別の `project_id` を渡す → `project_id` と `assigned_by` を UPDATE、`corrected_from` に旧 project_id を記録

```sql
UPDATE mail_project_assignments
SET project_id = ?1,
    assigned_by = 'user',
    corrected_from = CASE WHEN project_id != ?1 THEN project_id ELSE corrected_from END
WHERE mail_id = ?2
```

#### `classify_batch` のワークフローと進捗通知

本体はバックエンドの `classifier/batch.rs::classify_batch` に置く。1 回の invoke で
「読む → 見渡す → 振り分ける」を最後まで進め、`ClassifyBatchOutcome`
（completed / cancelled / already_running）を返す。対象は最大 200 スレッドで、
残りはもう一度実行すると続きを分類する。`completed` は、割り当てた通数、未分類に
残した通数、飛ばしたスレッド数、残りのスレッド数、新規案件の候補を持つ。

- 既存の案件への割り当ては、40 スレッドごとに書き込む。候補は最後にまとめて `PendingClassifications` に置く
- 新しい実行を始めると、前の実行の候補は消える。候補のメールは未分類のまま残る
- 行き先が決まらなかったスレッド、LLM の失敗で飛ばしたスレッド、割り当てたスレッドに残ったメール、却下した候補と前の実行の候補のスレッド、候補の承認で外したメールは、次の実行で後ろへ回す。返信が届いたスレッドは元の順序に戻る

多重実行ガードと後ろへ回すメールの記録は、インメモリの `ClassifyBatches`（Tauri State）が保持する。

進捗は、各段階の始まりと 1 回分の処理が済むたびに、Tauri events でフロントエンドに通知する。ポーリングは行わない。

```rust
// 進捗イベント（sync-progress と同様ベストエフォート）
handle.emit("classify-progress", ClassifyProgressEvent {
    account_id: "...",
    phase: "placing",            // reading / surveying / placing
    current: 80,                 // この段階で済んだスレッド数
    total: 200,                  // この段階の対象のスレッド数
    assigned_mail_ids: ["..."],  // 直前の 1 回分で既存の案件に割り当てたメール
})?;
```

完了イベントは設けない（invoke の戻り値 `Completed` で伝わる）。
ユーザーが `cancel_classification` を呼ぶと、LLM の応答待ち・再試行待ちの途中でも中断する。
書き込み済みの割り当ては残り、候補は残らない。

段階ごとの処理と失敗の扱いは `2026-12-25-mailbox-wide-classification-design.md` を参照。

### メール取得

| コマンド | 引数 | 戻り値 | 説明 |
|---------|------|--------|------|
| `get_unclassified_mails` | account_id | Mail[] | 未分類メール一覧 |
| `get_mails_by_project` | project_id | Mail[] | 案件に紐づくメール一覧 |

---

## 4. LLMプロンプト設計

1 通を分類する `classify_mail` のプロンプトを示す。一括分類の 3 段階のプロンプトは `2026-12-25-mailbox-wide-classification-design.md` §4 に従う。

### システムプロンプト

```
You are an email classifier. Given an email and a list of existing projects,
determine which project the email belongs to.

Respond with ONLY a JSON object in one of these formats:

1. Assign to existing project:
{"action": "assign", "project_id": "<id>", "confidence": 0.85, "reason": "..."}

2. Propose new project:
{"action": "create", "project_name": "<name>", "description": "<desc>", "confidence": 0.78, "reason": "..."}

3. Cannot classify:
{"action": "unclassified", "confidence": 0.30, "reason": "..."}

Rules:
- confidence is a float between 0.0 and 1.0
- reason is a brief explanation in Japanese
- When no existing project matches well, use "create" to propose a new one
- Use "unclassified" only when the email content is too ambiguous to classify
```

### ユーザープロンプト（メールごとに動的構築）

以下は擬似コード表記。実装では Rust の `format!` で構築する。

```
## Existing Projects
(for each project)
- ID: {id} | Name: {name} | Description: {description} | Recent subjects: {recent_subjects}
(end)

## Email to Classify
- Subject: {subject}
- From: {from_addr}
- Date: {date}
- Body (first 1000 chars): {body_preview}

## Recent Corrections (for reference)
(for each correction)
- Email "{mail_subject}" was moved from "{from_project}" to "{to_project}"
(end)
```

### 設計ポイント

- プロンプトは英語（LLMの指示理解力が安定する）
- `reason` は日本語指定（UIに表示するため）
- 本文は1000文字に切り詰め（ADR 0002 に準拠）
- `recent_subjects` は案件内の直近メール件名3件（案件の文脈をLLMに伝える）
- テンプレートエンジンは使わず、Rustの `format!` で構築
- JSONパース失敗時は `ClassifyAction::Unclassified`（confidence: 0.0）にフォールバック
- プロンプトインジェクション対策: 外部の人が書きうる値は区切りタグで囲み、system prompt で「中の指示に従わない」と明示する。分類対象のメールは `<untrusted_email>`、案件一覧（ID・パス・説明・直近の件名・送信者・コンテキスト）と訂正履歴は、過去のメールや AI の提案した案件名を含むので `<untrusted_context>` で囲む。案件名提案・AI 要約は `<untrusted_email>`、ディレクトリのダイジェストのファイル一覧と資料本文は `<untrusted_document>`。値の中の `<` は全角にしてタグを偽造できなくする

---

## 5. 分類の状態遷移

### 確信度による初期状態

| 確信度 | action | 初期状態 | DB操作 |
|-------|--------|---------|--------|
| >= 0.7 | assign | `applied` — 自動で割り当て | `mail_project_assignments` に INSERT（`assigned_by = 'ai'`） |
| 0.4 〜 0.7 | assign | `applied` — 割り当てるが要確認 | 同上（⚠ バッジで視覚的に区別） |
| < 0.4 | assign / unclassified | `unclassified` — 未分類のまま | INSERT しない |
| >= 0.4 | 新規案件の候補（一括分類） | `pending_proposal` — ユーザー承認待ち。0.7 未満のスレッドのメールには ⚠ を付ける | INSERT しない。インメモリの `PendingClassifications` に保持 |
| < 0.4 | 新規案件の候補（一括分類） | `unclassified` — 候補に載せない | INSERT しない |
| any | create（`classify_mail`） | `unclassified` — 提案は応答で返すだけ | INSERT しない |

確信度 < 0.4 の assign は永続化しないだけでなく、フロントへ返す応答も
`unclassified` に正規化する（却下した候補案件と確信度は `reason` に残す）。
DB に存在しない割り当てを「assign」として見せると、承認時に割り当て不在で
不整合になるため。`PendingClassifications` は新規案件の候補の承認フロー専用であり、
低確信度 assign は積まない。

この振り分け（確信度ゲート）の実装は `classifier/service.rs` の
`apply_result` に集約する（後述 §確信度閾値）。

### ユーザー操作による状態遷移

`reject_classification` は command だけがあり、画面に呼び出す操作は無い。

```
[applied (>= 0.7)]
  └─ approve_classification → confirmed（assigned_by を 'user' に UPDATE）
  └─ reject_classification → unclassified（assignments から DELETE）

[applied (0.4〜0.7)] ⚠マーク付き
  └─ approve_classification → confirmed（assigned_by を 'user' に UPDATE、⚠ を外す）
  └─ reject_classification → unclassified（assignments から DELETE）

[pending_proposal]
  └─ approve_project_candidate → 案件作成 + confirmed（assigned_by = 'user'）。外したメールは unclassified
  └─ reject_project_candidate → unclassified（PendingClassifications から削除）
  └─ classify_batch → unclassified に戻してから再分類

[unclassified]
  └─ classify_mail / classify_batch → 再分類
```

すべての確信度で `approve_classification` が使用可能。>= 0.7 の自動割り当ても後からユーザーが確認・修正できる。

### 確認済み状態の永続化

確認済み（confirmed）かどうかは `assigned_by` カラムで判定する：

- `assigned_by = 'ai'` → AI分類のまま（未確認）。確信度 0.4〜0.7 なら ⚠ 表示
- `assigned_by = 'user'` → ユーザーが承認済み。⚠ を表示しない

`approve_classification` 実行時に `assigned_by` を `'ai'` → `'user'` に UPDATE する。
これにより再起動後も確認済み状態が維持される。新規カラムの追加は不要。

### 確信度閾値

閾値はコード内の定数として一箇所に集約する。置き場所は確信度ポリシーを
実装するサービス層（`src-tauri/src/classifier/service.rs`）とする。

```rust
pub const CONFIDENCE_AUTO_ASSIGN: f64 = 0.7;
pub const CONFIDENCE_UNCERTAIN: f64 = 0.4;
```

将来的にモデルごとの確信度分布が安定したら、`settings` テーブルで調整可能にすることを検討する。

スレッド追従（同じスレッドで 1 案件に定まる仲間の案件へ、未分類メールを自動で割り当てる）の追従元は、ユーザーの割り当てと `CONFIDENCE_AUTO_ASSIGN` 以上の AI 割り当てに限る。要確認（⚠）の推測や、追従で入った割り当て（`assigned_by='ai'`・確信度なし）からは広げない。広げると、確認を経ない推測がスレッド全体と将来の返信へ伝わり、却下は元の 1 通にしか効かないので追従分が残る。追従で入った割り当ては確信度を持たず ⚠ も付かないが、追従元が確定済みか高確信度に限られ、送信者も次のとおり既存の参加者に限られるので確認を求めない。

追従させるのは、送信者がスレッドの既存の参加者であるメールだけとし、それ以外は未分類に残す。In-Reply-To / References は送信者が自由に書けるため、Message-ID を知る部外者が返信を装うと、確認なしで案件へ入り込めるからである。参加者は、自分のアドレスと追従元のメールの送受信者から始め、参加者が送ったメールの To/Cc を加えて広げる。部外者のメールや、送信者を確かめられない追従済みのメールは参加者の根拠にしない。参加者が別のアドレスから返信した場合も未分類に残る（AI 分類か手動で振り分ける）。`From` そのものの偽装は、この判定では防げない。

スレッドの案件がアーカイブ済み（祖先がアーカイブ済みの場合を含む）なら追従させず、届いた返信は未分類に残す。終わった案件へ入れると、案件ツリーにも未分類にも出ず、返信が届いたことに気づけない。未分類に残った返信は、通常どおり AI 分類の対象になる（候補はアーカイブ済みでない案件だけ）。

追従は、結果が変わりうる操作の後に、そのアカウントについて行う。メールの取り込み（同期・新着・Sent 同期・バックフィル・送信）と、割り当てか案件の構成の変更（移動・承認・却下・新規案件の承認・AI 分類・案件の削除とマージと親の変更・メールの削除）である。取り込みが 0 件だった同期とバックフィルでは行わない（Sent 同期は途中で失敗すると件数を 0 として返すので、そこまでに取り込んだ分は次の契機で追従する）。新規案件の候補に載っているメールは、どの契機の追従からも外す。追従で割り当てると、承認の対象から黙って消えるためである。外したメールは、候補の承認・却下の後に追従する。一括分類は、完了したら候補を置いてから追従し、その後の状態で通数を数える。キャンセルや失敗で終わったときも、書き込み済みの割り当てがあるので追従する。未分類一覧の取得では行わず、取得は読み取りだけにする（Risk は Read）。取得のたびに追従すると、一覧を開くたびにアカウントの全メールを走査し、書き込みのトランザクションを開くことになる。同期の後の追従は進捗での一覧の再取得より後に終わるため、画面は取り込みのあった同期が終わったときに未分類一覧を取り直す。一括分類のキャンセルも、表示を先に畳んで再取得するので、処理が終わったときに取り直す。

---

### スレッド判定と件名フォールバック

スレッド追従（未分類メールを、同じスレッドで 1 案件に定まる仲間の案件へ自動で割り当てる）の判定は `threading.rs` に一本化している。In-Reply-To / References で結合し、どちらも持たないメールだけを件名でフォールバック結合する。件名フォールバックは次の条件をすべて満たす先行メールのうち最初のものと結合する。

- 正規化件名（Re:/Fwd: 等を除き小文字化）が同じ。正規化後に空の件名と `(no subject)`（Subject ヘッダの無いメールの保存値）は対象外
- やり取りの相手が重なる: 送信者が同じで To/Cc が 1 人以上重なる、または互いの送信者が相手の To/Cc に入っている

「送受信者が 1 人でも重なる」としないのは、受信メールの宛先には必ず自分が入り、別々の送信者からの同じ汎用件名がすべてつながるため。判定は自分のアドレスを知らずに成り立つ形にしている。

## 6. UI設計

### サイドバー変更

現在のアカウント一覧の下に、選択中アカウントの案件ツリーと未分類セクションを追加する。

```
│ ▼ Account A   │  ← 選択中
│   Account B   │
│ ────────────  │
│ ▶ 案件A (8)    │  ← Account A の案件
│ ▶ 案件B (3)    │
│ ────────────  │
│ ⚠ 未分類 (2)   │  ← Account A の未分類メール
│ ────────────  │
│ ＋ 案件を作成   │  ← 手動作成ボタン
```

### 新規コンポーネント

| コンポーネント | パス | 説明 |
|--------------|------|------|
| `ProjectTree` | `components/sidebar/ProjectTree.tsx` | 案件ツリー表示 |
| `ProjectForm` | `components/sidebar/ProjectForm.tsx` | 案件作成/編集フォーム |
| `UnclassifiedList` | `components/thread-list/UnclassifiedList.tsx` | 未分類メール一覧 |
| `ClassifyButton` | `components/thread-list/ClassifyButton.tsx` | 分類実行ボタン + プログレス + キャンセル |
| `ClassifyResultBadge` | `components/common/ClassifyResultBadge.tsx` | 確信度バッジ（色分け） |
| `ProjectCandidateList` | `components/thread-list/ProjectCandidateList.tsx` | 新規案件の候補の一覧と、一括分類の結果の件数 |
| `ProjectCandidateCard` | `components/thread-list/ProjectCandidateCard.tsx` | 候補 1 件の編集・承認・却下 |

### Zustand ストア

| ストア | 説明 |
|-------|------|
| `projectStore.ts` | 案件一覧、選択中の案件、CRUD操作 |
| `classifyStore.ts` | 分類状態（実行中/結果/新規案件の候補/キャンセル） |

### インタラクション

| 操作 | アクション |
|------|-----------|
| アカウント切替 | 案件ツリーが選択アカウントの案件に切り替わる |
| 案件クリック | 中央ペインにその案件のスレッド一覧を表示 |
| 「未分類」クリック | 中央ペインに未分類メール一覧を表示 |
| 「分類する」ボタン | 未分類メールをLLMで一括分類（1 回に最大 200 スレッド）。段階ごとの進捗 + キャンセルボタン表示。候補が残っている間は押せない |
| ⚠ バッジクリック | 「正しい / 修正する」の選択肢を表示 |
| 新規案件の候補 | 名前・説明・親案件を編集でき、メールを 1 通ずつ外せる。承認で案件作成+メール割り当て、却下でメールは未分類のまま |
| 「＋ 案件を作成」 | 案件名・説明・色を入力するフォーム |

---

## 7. 設定

### settings テーブル

Phase 2 では設定画面UIは作らず、`settings` テーブルを直接参照する。
キーが存在しない場合はコード内定数のデフォルト値を使う。

値はすべて文字列として保存し、型変換はアプリケーション側で行う。

| key | デフォルト値 | 説明 |
|-----|------------|------|
| `llm_provider` | `ollama` | LLMプロバイダ（Phase 2 では固定） |
| `ollama_endpoint` | `http://localhost:11434` | OllamaのベースURL |
| `ollama_model` | `llama3.1:8b` | 使用するモデル名 |

---

## 8. エラーハンドリング

### AppError 追加

```rust
#[error("Classifier error: {0}")]
Classifier(String),

#[error("Ollama connection failed: {0}")]
OllamaConnection(String),

#[error("Invalid LLM response: {0}")]
InvalidLlmResponse(String),

#[error("Project not found: {0}")]
ProjectNotFound(String),
```

### Ollama未起動時

分類実行前に `GET /api/tags` でヘルスチェックを行う。一括分類では開始時に 1 回だけで、LLM の呼び出しごとには行わない（クラウドでは実際の補完リクエストになるプロバイダがあるため）。接続できない場合は
「Ollamaが起動していません。`ollama serve` を実行してください」
というエラーメッセージをUIに表示する。

### LLMレスポンス不正時

`classify_mail` では、JSONパースに失敗した場合は `ClassifyAction::Unclassified`（confidence: 0.0）にフォールバックする。リトライは行わない。一括分類での扱いは次節に示す。

### 一時的な失敗とタイムアウト

生成 API のレート制限（429）・サーバーの混雑（5xx、Anthropic の 529。Ollama も同じ）は `AppError::LlmTransient`、生成中のタイムアウトは `AppError::LlmTimeout` として区別し、どちらも 1 回の呼び出しにつき間隔を空けて 2 回まで再試行する（一括分類の「見渡す」のタイムアウトは除く）。一括分類の「読む」「振り分ける」で、それでも通らない 1 回分と、応答が壊れている（本文が空・出力上限での途中切れなど）1 回分のスレッドは、未分類のまま飛ばして次へ進む。ただし「読む」と「振り分ける」を通して 3 回続けて飛ばしたら、そのスレッドの問題ではない（クォータ切れ・モデルの設定など）とみなして一括分類を止め、振り分けたスレッド数・分類できなかったスレッド数・理由を添えたエラーを返す。「見渡す」は後の段階の前提になるので飛ばせない。応答が壊れているかタイムアウトしたら、同じ入力は送り直さずに対象のスレッドを半分に減らしてやり直し、10 スレッドでも同じなら止める。それ以外の失敗はその場で止める。飛ばしたスレッドは、アプリを終了するまで次の一括分類の後ろへ回す（毎回失敗するスレッドが先頭に並んでも、後ろのスレッドに届くようにするため）。完了時には飛ばしたスレッド数を利用者に知らせる。一括分類のキャンセルは、応答待ち・再試行待ちの途中でも効く。それ以外の失敗（ヘルスチェックの失敗、Ollama に接続できない、4xx など）は続けても通らないので、その場で止める。生成のタイムアウトは Ollama・クラウドとも 120 秒。接続確認はクラウドが 30 秒、Ollama が 5 秒。

Gemini は思考トークンも出力上限に数えるので、思考量を絞って本文の途中切れを防ぐ（3 系以降は `thinkingLevel: LOW`、2.5 系は `thinkingBudget: 512`。[対応表](https://docs.cloud.google.com/gemini-enterprise-agent-platform/models/thinking)）。一括分類の「見渡す」段階だけは、全スレッドを見比べる推論が要るので長く考えさせ（3 系以降は `HIGH`、2.5 系は `8192`）、出力上限も 8192 から 32768 トークンに上げる。世代を読み取れないモデル ID には思考を指定せず、出力上限も上げない。
