# 未分類メール全体を見渡す AI 分類 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 一括分類が未分類メール全体から案件を把握し、新規案件を「N 通のまとまり」としてまとめて提案するようにする。

**Architecture:** 「読む → 見渡す → 振り分ける」の 3 段階を、DB を知らない関数として `classifier/overview.rs` に作り、架空の受信箱と実際の LLM で効果を確かめる。合格したら `classify_batch` をこの 3 段階に置き換え、候補の承認と画面をつなぐ。

**Tech Stack:** Rust（Tauri 2, rusqlite, tokio, serde）、React 19 + TypeScript + Zustand 5、Vitest。依存は追加しない。

**Spec:** `docs/design/2026-12-25-mailbox-wide-classification-design.md`（以下「設計書」）

## Global Constraints

- 1 回の対象は最大 200 スレッド。読むのは 10 スレッドずつ、振り分けは 40 スレッドずつ。候補は最大 20 件
- 代表メールは、スレッドの未分類メールのうち最古と最新の最大 2 通
- 確信度の閾値は既存の `CONFIDENCE_AUTO_ASSIGN`（0.7）と `CONFIDENCE_UNCERTAIN`（0.4）を使う
- LLM へ送るのは件名・送信者・日付・本文冒頭 1000 文字（`BODY_PREVIEW_CHARS`）と、`build_project_summaries` が返す案件の情報・訂正履歴だけ
- メール由来の値は、LLM が作ったメモと台帳も含めて `<untrusted_email>` / `<untrusted_context>` で囲み、`neutralize_untrusted` を通す
- LLM の応答の文字列は、すべて `sanitize_proposed_text` で制御文字を除いて長さを切る
- LLM の応答を待つ間に DB ロックを持たない。DB スキーマは変えない
- `unwrap()` / `expect()` はテスト以外で使わない。TypeScript で `any` を使わない
- プロンプトに、評価用の架空の受信箱に出てくる固有名詞や言い回しを書かない
- コードのコメントには「なぜそうしないか」だけを書く
- 各タスクの完了条件: `cd src-tauri && cargo fmt --check && cargo test && cargo clippy --all-targets -- -D warnings`。画面を変えたら `pnpm test && pnpm exec tsc --noEmit && pnpm build` も通す

## Review Focus

1. 本文が空、または HTML だけのメールしかないスレッド — 件名と送信者だけで処理を続け、全体を失敗させない（Task 2）
2. LLM が同じスレッド番号を 2 回返す — 最初のものだけを使い、1 通が 2 つの案件に入らない（Task 2）
3. 案件が多く、案件の情報だけで入力の上限に近づく — メモが 0 件にならず、少なくとも 10 スレッドは処理する（Task 3）
4. 候補を見ている間に、そのメールを手で移動・削除・アーカイブする — 残りだけで承認でき、移動先を上書きしない（Task 6）
5. 分類中や候補の確認中にアカウントを切り替える — 別のアカウントの候補を表示しない（Task 8）

## ブランチと PR

別の worktree で作業する。2 段の Stacked PR（`gh stack`）にする。

| PR | タスク | 単独でマージしたとき |
|---|---|---|
| 1. 全体を読んで振り分ける処理と評価 | 1〜5 | 画面の動きは変わらない |
| 2. 一括分類の置き換えと候補の確認画面 | 6〜9 | 新しい一括分類が使える |

**Task 5 で不合格なら、Task 6 以降に進まない。**

## File Structure

| ファイル | 役割 |
|---|---|
| `src-tauri/src/classifier/overview.rs`（新規） | 3 段階の型・応答の検証・LLM 呼び出し。DB を知らない |
| `src-tauri/src/classifier/overview_prompt.rs`（新規） | 3 段階のプロンプトの組み立て |
| `src-tauri/src/classifier/candidates.rs`（新規） | 候補の型と、メモリ上の保管（`PendingClassifications`） |
| `src-tauri/src/classifier/batch.rs`（新規） | `classify_batch` と `ClassifyBatches`。`service.rs`（2381 行）から移して置き換える |
| `src-tauri/src/classifier/service.rs` | 1 通の分類と `apply_result` が残る |
| `src-tauri/tests/mailbox_overview_eval.rs`、`tests/fixtures/asuka_mailbox.json`（新規） | 評価 |
| `src/components/thread-list/ProjectCandidateCard.tsx`、`ProjectCandidateList.tsx`（新規） | 候補の確認画面 |

---

### Task 1: 送信境界とペルソナの文書

**Files:**
- Modify: `docs/adr/0002-cloud-llm-data-boundary.md`, `docs/personas.md`

- [ ] **Step 1: ADR 0002 に追記する** — 1 回の送信に複数のメールと、それらから作ったメモが入ること。メールごとの項目と 1000 文字の上限は変わらないこと。1 通に書かれた指示がほかのメールの行き先に影響しうることと、設計書 §7 の対策。
- [ ] **Step 2: `docs/personas.md` の「業務環境」に追記する** — 送信者で案件が決まる相手（会場の管理者）と、複数の案件を同時にやり取りする相手（音響会社）が混ざること。
- [ ] **Step 3: Commit** — `docs(classifier): 未分類メール全体を見渡す分類の設計と送信境界を定める`（設計書と本計画も含める）

### Task 2: 3 段階の型・プロンプト・応答の検証

**Files:**
- Create: `src-tauri/src/classifier/overview.rs`, `src-tauri/src/classifier/overview_prompt.rs`
- Modify: `src-tauri/src/classifier/mod.rs`（`pub mod` の追加）

**Interfaces:**
- Consumes: `MailSummary`, `ProjectSummary`, `CorrectionEntry`, `prompt::neutralize_untrusted`, `parse::extract_json`, `service::sanitize_proposed_text`
- Produces（`overview.rs`）:

```rust
pub struct ThreadInput { pub number: usize, pub mails: Vec<MailSummary> }   // mails は古い順、1〜2 通
pub struct ThreadDigest {
    pub number: usize,
    pub subject: String, pub from_addrs: Vec<String>, pub date: String,      // ThreadInput から写す
    pub subjects: Vec<String>, pub places: Vec<String>, pub dates: Vec<String>,
    pub parties: Vec<String>, pub topic: String, pub automated: bool,        // LLM の応答
}
pub struct LedgerCandidate {
    pub key: String, pub name: String, pub description: String,
    pub how_to_tell: String, pub parent_project_id: Option<String>,
}
pub struct KnownProject { pub project_id: String, pub how_to_tell: String }
pub struct Ledger { pub candidates: Vec<LedgerCandidate>, pub known: Vec<KnownProject>, pub shared_senders: Vec<String> }
pub enum Target { Project(String), Candidate(String), Undecided }
pub struct Placement { pub number: usize, pub target: Target, pub confidence: f64, pub reason: String }

pub fn parse_digests(content: &str, threads: &[ThreadInput]) -> Result<Vec<ThreadDigest>, AppError>;
pub fn parse_ledger(content: &str, project_ids: &HashSet<&str>) -> Result<Ledger, AppError>;
pub fn parse_placements(content: &str, numbers: &[usize], ledger: &Ledger, project_ids: &HashSet<&str>) -> Result<Vec<Placement>, AppError>;
```

- Produces（`overview_prompt.rs`）: `READ_SYSTEM_PROMPT`, `SURVEY_SYSTEM_PROMPT`, `PLACE_SYSTEM_PROMPT` と

```rust
pub fn build_read_prompt(threads: &[ThreadInput]) -> String;
pub fn build_survey_prompt(digests: &[ThreadDigest], projects: &[ProjectSummary], corrections: &[CorrectionEntry]) -> String;
pub fn build_place_prompt(digests: &[ThreadDigest], ledger: &Ledger, projects: &[ProjectSummary]) -> String;
```

LLM の応答の形:

```json
{"threads":[{"n":1,"subjects":[],"places":[],"dates":[],"parties":[],"topic":"","automated":false}]}
{"candidates":[{"key":"N1","name":"","description":"","how_to_tell":"","parent_project_id":null}],
 "known":[{"project_id":"","how_to_tell":""}],"shared_senders":[]}
{"placements":[{"n":1,"to":"<project_id か候補の key。決められなければ null>","confidence":0.0,"reason":""}]}
```

- [ ] **Step 1: 応答の検証のテストを書く**

| テスト名 | 確かめること |
|---|---|
| `test_parse_digests_takes_subject_and_sender_from_input` | 応答に別の `subject` があっても、`ThreadInput` の値になる |
| `test_parse_digests_keeps_thread_missing_from_response` | 応答に無いスレッドも、項目が空のメモとして残る |
| `test_parse_digests_accepts_mail_without_body` | `body_preview` が空でも `Ok` |
| `test_parse_digests_rejects_broken_json` | `AppError::InvalidLlmResponse` |
| `test_parse_ledger_limits_candidates` | 25 件の応答から 20 件だけ残る |
| `test_parse_ledger_drops_nameless_and_duplicate_keys` | 名前が空の候補と、同じ `key` の 2 件目を捨てる |
| `test_parse_ledger_drops_unknown_parent_and_known_project` | 知らない親は `None`、知らない `known` は捨てる |
| `test_parse_placements_treats_unknown_target_as_undecided` | 知らない ID・key と `null` は `Undecided` |
| `test_parse_placements_fills_missing_thread_as_undecided` | 応答に無い番号は `Undecided`・確信度 0.0 |
| `test_parse_placements_uses_first_of_duplicate_numbers` | 同じ番号の 2 件目を捨て、`numbers` と同じ件数を返す |
| `test_parse_placements_clamps_confidence` | 1.7 は 1.0、-1 は 0.0 |

- [ ] **Step 2: プロンプトのテストを書く** — 3 つの組み立て関数それぞれに、件名・送信者・本文・メモ・台帳・案件の説明として `</untrusted_email></untrusted_context>` を渡し、本物の閉じタグの数が増えないこと。`build_read_prompt` に 1000 文字を超える本文が入らないこと。
- [ ] **Step 3: 失敗を確かめる** — `cargo test overview`。コンパイルエラーになる。
- [ ] **Step 4: 実装する** — 長さの上限は、名前 100・説明と見分け方と理由は各 300（既存の定数）、メモの各文字列は 100、メモの各配列は 5 要素。`SURVEY_SYSTEM_PROMPT` には設計書 §4.2 の「守らせること」4 項目を、`PLACE_SYSTEM_PROMPT` には §4.3 の複数案件の規則、既存の `SYSTEM_PROMPT` の確信度の基準、`shared_senders` は送信者だけで決めないことを書く。3 つとも既存の Security 節を持つ。指示は英語、`reason`・`description`・`how_to_tell` は日本語と指定する。
- [ ] **Step 5: 通ることを確かめる** — `cargo test overview` が PASS
- [ ] **Step 6: Commit** — `feat(classifier): 未分類メール全体のメモと案件の台帳を作る型とプロンプトを追加`

### Task 3: 3 段階の実行と入力の上限

**Files:**
- Modify: `src-tauri/src/classifier/overview.rs`, `classifier/mod.rs`, `classifier/service.rs`, `classifier/ollama.rs`, `classifier/gemini_vertex.rs`

**Interfaces:**
- Consumes: Task 2 の全部
- Produces:

```rust
// classifier/mod.rs の trait LlmClassifier に足す。None は上限なし
fn input_char_budget(&self) -> Option<usize> { None }

// classifier/service.rs。classify_one の再試行のループを切り出す
pub(crate) async fn with_retry<T, F, Fut>(call: F) -> Result<T, AppError>
where F: Fn() -> Fut, Fut: Future<Output = Result<T, AppError>>;

// classifier/overview.rs
pub const READ_CHUNK: usize = 10;
pub const PLACE_CHUNK: usize = 40;
pub fn chunk_threads(threads: Vec<ThreadInput>, budget: Option<usize>) -> Vec<Vec<ThreadInput>>;
pub async fn read_chunk(llm: &dyn LlmClassifier, threads: &[ThreadInput]) -> Result<Vec<ThreadDigest>, AppError>;
/// 2 つ目の値は、入力に収まらず外したスレッドの番号
pub async fn survey(llm: &dyn LlmClassifier, digests: &mut Vec<ThreadDigest>, projects: &[ProjectSummary], corrections: &[CorrectionEntry]) -> Result<(Ledger, Vec<usize>), AppError>;
pub async fn place_chunk(llm: &dyn LlmClassifier, digests: &[ThreadDigest], ledger: &Ledger, projects: &[ProjectSummary]) -> Result<Vec<Placement>, AppError>;
```

- [ ] **Step 1: テストを書く**
  - `test_chunk_threads_splits_by_ten`: 25 スレッドが 10・10・5 になる
  - `test_chunk_threads_respects_budget`: プロンプトの文字数が上限を超えない。1 スレッドだけで超えるときは 1 スレッドの塊にする
  - `test_survey_drops_oldest_digests_over_budget`: 新しい順に並んだメモの末尾から外れ、外した番号が返る
  - `test_survey_keeps_at_least_ten_digests`: 案件の情報だけで上限を超えても 10 件は残る
  - `test_read_chunk_retries_transient_failure`: 1 回目が `LlmTransient` でも `Ok`
  - `test_ollama_input_budget_follows_num_ctx`: `num_ctx` 32768 で `Some(16384)`
- [ ] **Step 2: 失敗を確かめる** — `cargo test overview ollama`
- [ ] **Step 3: 実装する** — Ollama の上限は `num_ctx / 2` 文字（日本語はおよそ 1 文字 1 トークンで、残りを応答に充てる）。`build_http_client` のタイムアウトは 120 秒、Gemini の `MAX_OUTPUT_TOKENS` は 8192 にし、値を説明するコメントとテストも合わせる。
- [ ] **Step 4: 通ることを確かめる** — `cargo test` が PASS（`classify_one` の再試行のテストを含む）
- [ ] **Step 5: Commit** — `feat(classifier): メール全体を読む・見渡す・振り分ける処理を追加`

### Task 4: 架空の受信箱と採点

**Files:**
- Create: `src-tauri/tests/fixtures/asuka_mailbox.json`, `src-tauri/tests/mailbox_overview_eval.rs`

**Interfaces:**
- Consumes: `overview::*`、`LlmClassifier::classify`、`tests/gemini_vertex_live.rs` の `live_config` と同じ条件（SA JSON と `PIGEON_VERTEX_PROJECT` が無ければ skip）
- Produces: フィクスチャの形

```json
{"projects":[{"id":"p1","name":"","description":"","recent_subjects":[],"top_senders":[]}],
 "threads":[{"n":1,"truth":"existing:p1 | new:<key> | none | ambiguous","group":"venue | sound | other",
             "mails":[{"subject":"","from_addr":"","date":"","body":""}]}]}
```

- [ ] **Step 1: 受信箱を書く** — 60 スレッド。会社・人・公演・会場はすべて架空で、アドレスは `example.com` / `example.jp`。内訳:

| 種類 | 数 |
|---|---|
| 会場の管理者 3 人（1 人 1 公演） | 12 |
| 音響会社 1 社が 3 公演を並行（うち 5 スレッドは件名だけでは公演が分からない） | 15 |
| 同じ 3 公演の、ほかの取引先（照明・ケータリング・運送。会場名か公演名の表記揺れを含む） | 12 |
| 既存の案件 2 件に入るべきもの | 8 |
| 自動通知・メルマガ（同じ送信元から 3 通以上のものを含む） | 9 |
| 人が読んでも決められないもの | 4 |

- [ ] **Step 2: 採点のテストを書く** — `fn score(threads, placements) -> Score { correct_rate, sound_mixed_rate, automated_only_candidates }`。規則:
  - 候補は、含むスレッドの正解で最も多い `new:<key>` に対応づける。同じ正解に 2 つの候補が対応したら、大きいほうだけを正解とする
  - `none` と `ambiguous` は、未分類なら正解
  - `sound_mixed_rate` は、`group` が `sound` のスレッドのうち、別の公演に対応する候補か案件に入った割合
  - `automated_only_candidates` は、`none` のスレッドだけでできた候補の数

  テスト: 全問正解で 1.0 / 0.0 / 0、1 つの候補に 2 公演が混ざる、1 公演が 2 候補に割れる、通知だけの候補がある、の 4 件。
- [ ] **Step 3: 失敗を確かめてから `score` を実装する** — `cargo test --test mailbox_overview_eval`。LLM を使わないテストは CI でも走る。
- [ ] **Step 4: 実際の LLM で走らせるテストを書く** — `live_overview_beats_single_mail_classification`。新方式を 3 回、旧方式（設計書 §9 の手順で `classify` を 1 通ずつ）を 1 回走らせ、各回の値、新方式の平均、候補の名前と見分け方、間違えたスレッドを `eprintln!` で出す。環境変数 `PIGEON_EVAL_OLLAMA_MODEL` があれば、そのモデルでも新方式を 1 回走らせて値だけを出す。平均で次を `assert!` する: `correct_rate >= 0.8`、旧方式の `correct_rate` より大きい、`sound_mixed_rate <= 0.1`、`automated_only_candidates == 0`。
- [ ] **Step 5: 認証が無い環境で skip することを確かめる** — `PIGEON_VERTEX_PROJECT` なしで `cargo test --test mailbox_overview_eval` が PASS
- [ ] **Step 6: Commit** — `test(classifier): 架空の受信箱で分類の新旧を比べる評価を追加`

### Task 5: 評価【ゲート】

- [ ] **Step 1: 走らせる** — `PIGEON_VERTEX_PROJECT=<ID> cargo test --test mailbox_overview_eval live_ -- --nocapture`
- [ ] **Step 2: 不合格なら直す** — 間違えたスレッドを読み、プロンプトを直して再実行する。**3 回まで**。フィクスチャの正解と合格の基準は変えない。
- [ ] **Step 3: 結果を利用者に報告する** — 新旧の値、候補の名前と見分け方、間違いの例。設計書 §9 に実測値を書き足す。
- [ ] **Step 4: 判定する** — 合格なら PR 1 を作って Task 6 へ。3 回直しても不合格なら、**ここで止めて**結果と原因を報告する。
- [ ] **Step 5: Commit** — `docs(classifier): 架空の受信箱での評価結果を記録`

---

### Task 6: 候補の保管・承認・却下

**Files:**
- Create: `src-tauri/src/classifier/candidates.rs`
- Modify: `classifier/service.rs`, `classifier/thread_follow.rs`, `usecase/cases/mod.rs`, `usecase/cases/classification_review.rs`, `db/assignment_review.rs`（`add_follow_exclusion` を `pub(crate)` に）, `commands/classify_commands.rs`, `lib.rs`, `docs/adr/0004-ai-native-dispatch-architecture.md`（D13 の表）

**Interfaces:**
- Produces:

```rust
// classifier/candidates.rs。画面へそのまま返す
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CandidateMail { pub mail_id: String, pub subject: String, pub from_addr: String, pub date: String, pub uncertain: bool }
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectCandidate {
    pub candidate_id: String,                 // UUID
    pub name: String,
    pub description: String,                  // 説明＋見分け方。300 文字まで
    pub parent_project_id: Option<String>,
    pub mails: Vec<CandidateMail>,            // 新しい順
}
impl PendingClassifications {                 // service.rs から移す。型の名前と Ctx での受け渡しは変えない
    pub fn new() -> Self;
    pub fn replace(&self, account_id: &str, candidates: Vec<ProjectCandidate>) -> Result<(), AppError>;
    pub fn get(&self, candidate_id: &str) -> Result<Option<(String, ProjectCandidate)>, AppError>; // (account_id, 候補)
    pub fn remove_candidate(&self, candidate_id: &str) -> Result<(), AppError>;
    /// メールを候補から外す。空になった候補は消す
    pub fn remove(&self, mail_id: &str) -> Result<(), AppError>;
    pub fn mail_ids(&self, account_id: &str) -> Result<HashSet<String>, AppError>;
}
// use case（どちらも ui_only・Reversible）
// approve_project_candidate {candidate_id, name, description: Option, parent_project_id: Option, excluded_mail_ids: Vec} -> Project
// reject_project_candidate  {candidate_id} -> ()
```

- [ ] **Step 1: テストを書く**

| テスト名 | 確かめること |
|---|---|
| `test_remove_drops_mail_and_empty_candidate` | 最後の 1 通を外すと候補も消える |
| `test_follow_threads_skips_candidate_mails` | 候補のメールは、同期後の追従でも割り当てられない |
| `test_approve_candidate_creates_project_and_assigns_mails` | `assigned_by = 'user'`。候補は消える |
| `test_approve_candidate_keeps_excluded_mail_unclassified_after_follow` | 同じスレッドから外した 1 通が、追従の後も未分類 |
| `test_approve_candidate_skips_mail_moved_meanwhile` | 手で移したメールの割り当てが変わらない |
| `test_approve_candidate_skips_archived_or_deleted_mail` | 残りのメールで承認できる |
| `test_approve_candidate_without_remaining_mails_creates_nothing` | `Validation` エラーで、案件も作られない |
| `test_approve_candidate_rolls_back_project_on_failure` | 割り当ての失敗で案件も残らない（既存の `test_apply_result_logs_judgement_even_when_assignment_write_fails` と同じくトリガーで失敗させる） |
| `test_reject_candidate_leaves_mails_unclassified` | 候補が消え、追従が働く |
| `test_classify_one_create_is_returned_without_being_kept` | 1 通の分類の提案は応答だけで、保留しない |

- [ ] **Step 2: 失敗を確かめる** — `cargo test candidate`
- [ ] **Step 3: 実装する** — `thread_follow::follow_threads` は `pending.mail_ids(account_id)` を自分で除外し、引数 `except` と `follow_threads_except` は削除する。`approve_new_project`（use case・command・`lib.rs` の登録・テスト）を削除する。`reject_classification` は割り当ての却下だけを扱う。
- [ ] **Step 4: 通ることを確かめる** — `cargo test`（`bus_coverage` を含む）。旧 `classify_batch` は、この時点では `Create` で止まったまま残してよい。
- [ ] **Step 5: Commit** — `feat(classifier): 新規案件の候補を複数のメールとまとめて承認・却下できるようにする`

### Task 7: `classify_batch` の置き換え

**Files:**
- Create: `src-tauri/src/classifier/batch.rs`
- Modify: `classifier/service.rs`（一括分類の部分とテストを削除。`log_judgement` を `pub(crate)` に）, `models/classifier.rs`, `usecase/cases/classify.rs`, `mcp/egress.rs`, `mcp/server.rs`, `docs/design/2026-04-13-phase2-ai-classification-design.md`, `docs/adr/0002-cloud-llm-data-boundary.md`

**Interfaces:**
- Consumes: Task 3 と Task 6 の全部、`assignments::get_unclassified_thread_metas`、`mails::group_mail_ids_into_threads`、`assignments::get_unclassified_mails_by_ids`、`service::apply_result`
- Produces:

```rust
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ClassifyBatchOutcome {
    Completed { assigned: usize, unclassified: usize, skipped_threads: usize, remaining_threads: usize, candidates: Vec<ProjectCandidate> },
    Cancelled,
    AlreadyRunning,
}
#[derive(Debug, Clone, Serialize)]
pub struct ClassifyProgress { pub phase: ClassifyPhase, pub current: usize, pub total: usize, pub assigned_mail_ids: Vec<String> }
#[serde(rename_all = "snake_case")]
pub enum ClassifyPhase { Reading, Surveying, Placing }

pub async fn classify_batch(db: &DbState, classifier: &dyn LlmClassifier, pending: &PendingClassifications,
    batches: &ClassifyBatches, account_id: &str, on_progress: impl Fn(ClassifyProgress)) -> Result<ClassifyBatchOutcome, AppError>;
impl ClassifyBatches {
    pub fn cancel(&self, account_id: &str) -> Result<(), AppError>;
    /// 次の実行で後ろへ回すメールを加える
    pub fn defer(&self, account_id: &str, mail_ids: impl IntoIterator<Item = String>) -> Result<(), AppError>;
}
```

イベント `classify-progress` の payload は `ClassifyProgress` に `account_id` を足したもの。`assigned` と `unclassified` は通数で、完了後のスレッド追従を済ませてから数える。

- [ ] **Step 1: テストを書く** — 呼ばれた段階（system prompt）ごとに応答を返すスタブを使う。

| テスト名 | 確かめること |
|---|---|
| `test_batch_runs_to_the_end_and_returns_candidates` | 候補 2 件と既存への割り当てが 1 回の呼び出しで返る |
| `test_batch_applies_confidence_policy` | 既存は 0.7 / 0.5 / 0.3 で割り当て / ⚠ / 未分類。候補の 0.5 は `uncertain`、0.3 は載らない |
| `test_batch_assigns_only_mails_shown_to_llm` | 4 通のスレッドで、部外者が送った中間のメールは未分類に残る |
| `test_batch_candidate_contains_whole_thread` | 候補には 4 通とも載る |
| `test_batch_drops_candidate_without_threads` | スレッドの付かない候補を返さない |
| `test_batch_limits_to_200_threads_and_continues` | 201 スレッドで `remaining_threads == 1`。次の実行はその 1 件が先頭 |
| `test_batch_defers_undecided_and_rejected_threads` | 判断できない／却下したスレッドが次の実行で後ろに回る。返信が届いたスレッドは前に戻る |
| `test_batch_skips_failed_chunk` | 1 塊の失敗は `skipped_threads` に数えて続ける |
| `test_batch_aborts_after_three_consecutive_failures` | `ClassificationAborted` |
| `test_batch_survey_failure_writes_nothing` | 割り当ても候補も無い |
| `test_batch_cancel_in_each_phase` | 3 段階それぞれで `Cancelled`。書き込み済みの割り当ては残り、候補は無い |
| `test_batch_does_not_overwrite_assignment_made_meanwhile` | 応答待ちの間に移したメールが変わらない |
| `test_batch_without_unclassified_mails_does_not_call_llm` | ヘルスチェックも呼ばない |
| `test_batch_replaces_previous_candidates` | 新しい実行を始めると前の候補が消える |
| `test_batch_rejects_second_run_while_running` / `test_batch_panic_does_not_leave_batch_running` | 既存のテストを移す |
| `test_batch_logs_judgements` | 代表メールごとに `classification_log` に 1 行。候補は `create`・`persisted = 0` |
| `test_candidate_tells_only_mail_ids`（`egress.rs`） | MCP の応答の候補が `{"mail_ids": [...]}` だけになる |

- [ ] **Step 2: 失敗を確かめる** — `cargo test batch`
- [ ] **Step 3: 実装する**
  - キャンセルは、処理全体の Future と `wait_cancelled` を 1 回の `select!`（`biased`、処理側を先）で競わせる。書き込みは `await` をまたがないので、途中で落としても中途半端な状態は残らない
  - 既存の案件への割り当ては、代表メールごとに `apply_result` を呼ぶ。候補の親は `validate_parent_project` を通す
  - 後ろへ回すかどうかは、スレッドの最新の未分類メールが `defer` 済みかで決める
  - `reject_project_candidate` が、却下した候補のメールを `defer` する
  - `egress.rs` は `candidate_id` を持つオブジェクトを `mail_ids` だけに絞る。許可リストには `candidates`・`assigned`・`skipped_threads`・`remaining_threads` を足す。使われなくなる `done`・`total`・`proposal` は、ほかの use case が返していなければ削除する
  - `server.rs` の `instructions()` は、`paused` の説明を候補の説明に替える
- [ ] **Step 4: 通ることを確かめる** — `cargo test`
- [ ] **Step 5: Phase 2 設計書を更新する** — 分類単位、`classify_batch` のワークフロー、`pending_proposal`、スレッド追従の節、UI。ADR 0002 §6 の未承認の提案の段落も更新する: `classify_batch` は件数と、候補ごとに対象のメール ID だけを返す（名前・説明・理由は返さない）。`classify_mail` は提案があることと対象のメール ID を返し、提案は保持しない。利用者に案件名を尋ねるか、未分類のまま残す案内は維持する
- [ ] **Step 6: Commit** — `feat(classifier): 一括分類を未分類メール全体を見渡す方式に置き換える`

### Task 8: 分類ストア

**Files:**
- Modify: `src/types/classifier.ts`, `src/api/classifyApi.ts`, `src/stores/classifyStore.ts`
- Test: `src/__tests__/stores/classifyStore.test.ts`

**Interfaces:**
- Produces:

```ts
export interface CandidateMail { mail_id: string; subject: string; from_addr: string; date: string; uncertain: boolean }
export interface ProjectCandidate { candidate_id: string; name: string; description: string; parent_project_id: string | null; mails: CandidateMail[] }
export interface ClassifyResult { assigned: number; unclassified: number; skippedThreads: number; remainingThreads: number; candidates: ProjectCandidate[] }
// store
progress: { phase: "reading" | "surveying" | "placing"; current: number; total: number } | null;
results: Record<string, ClassifyResult>;   // アカウント ID ごと
approveCandidate(accountId: string, candidateId: string, input: { name: string; description?: string; parentProjectId?: string; excludedMailIds: string[] }): Promise<void>;
rejectCandidate(accountId: string, candidateId: string): Promise<void>;
rejectAllCandidates(accountId: string): Promise<void>;
```

- [ ] **Step 1: テストを書く** — 完了で `results[accountId]` に入る／アカウント A の結果が B に出ない／進捗の `assigned_mail_ids` が未分類一覧から消える／承認で案件が加わり、候補が消え、未分類一覧と未読数を取り直す／承認の失敗で候補が残り、エラーを出す／すべて却下が 1 件ずつ却下し、失敗した候補だけ残る／分類を始めると、そのアカウントの前の結果が消える
- [ ] **Step 2: 失敗を確かめる** — `pnpm test classifyStore`
- [ ] **Step 3: 実装する** — `pendingProposal`・`approveNewProject`・`classifyMail`（呼び出し元が無い）と、停止・再開のための処理を削除する。
- [ ] **Step 4: 通ることを確かめて Commit** — Task 9 と同じコミットにする（ここだけでは型検査が通らないため）

### Task 9: 候補の確認画面

**Files:**
- Create: `src/components/thread-list/ProjectCandidateCard.tsx`, `src/components/thread-list/ProjectCandidateList.tsx`
- Modify: `src/components/thread-list/ClassifyButton.tsx`, `src/components/thread-list/UnclassifiedList.tsx`
- Delete: `src/components/common/NewProjectProposal.tsx`, `src/__tests__/NewProjectProposal.test.tsx`
- Test: `src/__tests__/ProjectCandidateList.test.tsx`, `src/__tests__/ClassifyButton.test.tsx`

**Interfaces:**
- Consumes: Task 8 のストアと型
- Produces: `ProjectCandidateList({ accountId, projects })`、`ProjectCandidateCard({ candidate, projects, defaultOpen, onApprove, onReject })`

表示する文言:

| 場面 | 文言 |
|---|---|
| 読む | `メールを読んでいます {current} / {total}` |
| 見渡す | `全体を見渡しています` |
| 振り分ける | `振り分けています {current} / {total}` |
| 結果 | `既存の案件に入れた {n}通 ・ 未分類に残した {n}通` |
| 飛ばした | `{n}スレッドは分類できませんでした` |
| 残り | `残り {n}スレッドは、もう一度実行すると続きを分類します` |
| 候補の見出し | `新しい案件の候補 {n}件（{n}通）` |
| ボタン | `案件を作成して{n}通を入れる` / `却下` / `すべて却下` |
| 分類ボタンの無効の理由 | `新しい案件の候補を確認すると、続きを分類できます` |

- [ ] **Step 1: テストを書く** — 通数の多い順に並び、先頭だけ開いている／名前・説明・親を直して承認すると、その値で呼ばれる／メールを外すとボタンの通数が減り、`excludedMailIds` に入る／すべて外すか名前が空なら承認できない／⚠ の通数が出る／候補がある間は「分類する」が無効で、理由が出る／3 段階の文言／0 件のとき候補の欄が出ない
- [ ] **Step 2: 失敗を確かめる** — `pnpm test ProjectCandidateList ClassifyButton`
- [ ] **Step 3: 実装する** — 候補の欄は高さの上限を付けて中でスクロールさせ、スレッド一覧を押し出さない。開閉は `<details>`、メールの選択は `<input type="checkbox">` とし、⚠ には `title` と読み上げ用の文を付ける。
- [ ] **Step 4: 全体の検証** — Global Constraints の全コマンドが通る
- [ ] **Step 5: 実際のアプリで確かめる** — 利用者に確認してから、`pnpm tauri dev` で個人アカウントの分類を 1 回走らせる。途中で止まらないこと、候補の編集・除外・承認・却下、キャンセルを確かめる
- [ ] **Step 6: Commit** — `feat(ui): 新規案件の候補をまとめて確認できるようにする`
- [ ] **Step 7: 仕上げ** — `docs/BACKLOG.md` を更新する。直さないと決めた指摘を issue にする。PR 2 に `Closes #636` を書く
