//! 架空の受信箱で、受信箱全体を見渡す分類と 1 通ずつの分類を比べる評価。
//!
//! LLM を使うテストは手動で実行する。環境変数が無ければ自動で skip する:
//!   - Gemini: `PIGEON_VERTEX_PROJECT`（リポジトリ直下の `secrets/pigeon-vertex-sa.json` も要る）
//!   - Ollama: `PIGEON_EVAL_OLLAMA_MODEL`（値を出すだけで、合否には使わない）
//!
//! 合否の判定:
//!   PIGEON_VERTEX_PROJECT=your-project cargo test --test mailbox_overview_eval live_overview_beats -- --nocapture
//!
//! 合否を付けず、全体を見渡す分類だけを `PIGEON_EVAL_RUNS` 回走らせて、ばらつきを見る:
//!   PIGEON_VERTEX_PROJECT=your-project PIGEON_EVAL_RUNS=10 cargo test --test mailbox_overview_eval live_overview_only -- --nocapture

use async_trait::async_trait;
use futures::stream::{self, StreamExt};
use pigeon_lib::classifier::gemini_vertex::GeminiVertexClassifier;
use pigeon_lib::classifier::ollama::OllamaClassifier;
use pigeon_lib::classifier::overview::{
    chunk_digests, chunk_threads, place_chunk, read_chunk, survey, Target, ThreadInput,
};
use pigeon_lib::classifier::service::CONFIDENCE_UNCERTAIN;
use pigeon_lib::classifier::{LlmClassifier, TextGenerator};
use pigeon_lib::error::AppError;
use pigeon_lib::models::classifier::{
    ClassifyAction, ClassifyResult, MailSummary, ProjectSummary, BODY_PREVIEW_CHARS,
};
use serde::Deserialize;
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const SINGLE_MAIL: &str = "1 通ずつ";
const OVERVIEW_RUNS: usize = 3;
const CONCURRENT_REQUESTS: usize = 4;
const CONCURRENT_RUNS: usize = 2;
/// `LlmClassifier::classify` が、読めない応答を未分類に置き換えたときの理由の書き出し。
const UNPARSED_REASON: &str = "LLMの応答を解析できませんでした";

#[derive(Deserialize)]
struct Mailbox {
    projects: Vec<FixtureProject>,
    threads: Vec<FixtureThread>,
}

#[derive(Deserialize)]
struct FixtureProject {
    id: String,
    name: String,
    description: String,
    recent_subjects: Vec<String>,
    top_senders: Vec<String>,
}

#[derive(Deserialize)]
struct FixtureThread {
    n: usize,
    /// `existing:<案件 ID>` / `new:<公演>` / `none` / `ambiguous`
    truth: String,
    group: String,
    /// 古い順
    mails: Vec<FixtureMail>,
}

#[derive(Deserialize)]
struct FixtureMail {
    subject: String,
    from_addr: String,
    date: String,
    body: String,
}

impl FixtureMail {
    fn summary(&self) -> MailSummary {
        MailSummary {
            subject: self.subject.clone(),
            from_addr: self.from_addr.clone(),
            date: self.date.clone(),
            body_preview: self.body.chars().take(BODY_PREVIEW_CHARS).collect(),
        }
    }
}

impl FixtureThread {
    fn newest(&self) -> &FixtureMail {
        self.mails.last().expect("スレッドにメールがある")
    }

    fn input(&self) -> ThreadInput {
        let mut mails = vec![self.mails[0].summary()];
        if self.mails.len() > 1 {
            mails.push(self.newest().summary());
        }
        ThreadInput {
            number: self.n,
            mails,
        }
    }
}

fn load_mailbox() -> Mailbox {
    serde_json::from_str(include_str!("fixtures/asuka_mailbox.json")).expect("フィクスチャを読める")
}

fn project_summaries(mailbox: &Mailbox) -> Vec<ProjectSummary> {
    mailbox
        .projects
        .iter()
        .map(|p| ProjectSummary {
            id: p.id.clone(),
            name: p.name.clone(),
            path: p.name.clone(),
            description: Some(p.description.clone()),
            recent_subjects: p.recent_subjects.clone(),
            top_senders: p.top_senders.clone(),
            context: None,
        })
        .collect()
}

// --- 採点 ---

/// スレッド番号ごとの行き先。載っていないスレッドは未分類。
type Placements = HashMap<usize, Target>;

#[derive(Debug, Clone, PartialEq)]
struct Score {
    correct_rate: f64,
    sound_mixed_rate: f64,
    automated_only_candidates: usize,
}

struct CandidateMatch {
    size: usize,
    /// 含むスレッドの正解で最も多い `new:<公演>`。新規案件のスレッドが無ければ None
    truth: Option<String>,
    /// 同じ公演に対応する候補のうち、いちばん大きいもの
    is_primary: bool,
    automated_only: bool,
}

fn match_candidates(
    threads: &[FixtureThread],
    placements: &Placements,
) -> BTreeMap<String, CandidateMatch> {
    let mut members: BTreeMap<&str, Vec<&FixtureThread>> = BTreeMap::new();
    for thread in threads {
        if let Target::Candidate(key) = target_of(placements, thread.n) {
            members.entry(key).or_default().push(thread);
        }
    }

    let mut matches = BTreeMap::new();
    let mut largest: BTreeMap<String, (usize, String)> = BTreeMap::new();
    for (key, members) in members {
        let mut shows: BTreeMap<&str, usize> = BTreeMap::new();
        for thread in &members {
            if thread.truth.starts_with("new:") {
                *shows.entry(&thread.truth).or_default() += 1;
            }
        }
        let truth = shows
            .into_iter()
            .max_by_key(|&(_, count)| count)
            .map(|(show, _)| show.to_string());
        let size = members.len();
        if let Some(show) = &truth {
            let best = largest.entry(show.clone()).or_default();
            if size > best.0 {
                *best = (size, key.to_string());
            }
        }
        matches.insert(
            key.to_string(),
            CandidateMatch {
                size,
                truth,
                is_primary: false,
                automated_only: members.iter().all(|t| t.truth == "none"),
            },
        );
    }
    for (_, key) in largest.into_values() {
        if let Some(matched) = matches.get_mut(&key) {
            matched.is_primary = true;
        }
    }
    matches
}

fn is_correct(
    thread: &FixtureThread,
    target: &Target,
    candidates: &BTreeMap<String, CandidateMatch>,
) -> bool {
    match target {
        Target::Undecided => matches!(thread.truth.as_str(), "none" | "ambiguous"),
        Target::Project(id) => thread.truth.strip_prefix("existing:") == Some(id),
        Target::Candidate(key) => candidates
            .get(key)
            .is_some_and(|c| c.is_primary && c.truth.as_ref() == Some(&thread.truth)),
    }
}

fn score(threads: &[FixtureThread], placements: &Placements) -> Score {
    let candidates = match_candidates(threads, placements);
    let correct = threads
        .iter()
        .filter(|t| is_correct(t, target_of(placements, t.n), &candidates))
        .count();
    let sound: Vec<_> = threads.iter().filter(|t| t.group == "sound").collect();
    let mixed = sound
        .iter()
        .filter(|t| match target_of(placements, t.n) {
            Target::Undecided => false,
            Target::Project(_) => true,
            Target::Candidate(key) => candidates
                .get(key)
                .is_some_and(|c| c.truth.as_ref() != Some(&t.truth)),
        })
        .count();
    Score {
        correct_rate: correct as f64 / threads.len() as f64,
        // 音響会社のスレッドが無い入力で NaN にしない
        sound_mixed_rate: mixed as f64 / sound.len().max(1) as f64,
        automated_only_candidates: candidates.values().filter(|c| c.automated_only).count(),
    }
}

#[derive(Debug, PartialEq)]
struct Spread {
    mean: f64,
    min: f64,
    max: f64,
}

impl Spread {
    fn of(values: &[f64]) -> Self {
        Self {
            mean: values.iter().sum::<f64>() / values.len() as f64,
            min: values.iter().copied().fold(f64::INFINITY, f64::min),
            max: values.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        }
    }
}

#[derive(Debug, PartialEq)]
struct Summary {
    correct_rate: Spread,
    sound_mixed_rate: Spread,
    /// 全回の合計
    automated_only_candidates: usize,
    /// 1 回でも間違えたスレッドの番号と、間違えた回数（多い順、同数なら番号順）
    misses: Vec<(usize, usize)>,
}

/// `runs` は 1 回以上。
fn summarize(threads: &[FixtureThread], runs: &[Placements]) -> Summary {
    let scores: Vec<Score> = runs.iter().map(|run| score(threads, run)).collect();
    let spread = |value: fn(&Score) -> f64| {
        let values: Vec<f64> = scores.iter().map(value).collect();
        Spread::of(&values)
    };

    let mut counts: BTreeMap<usize, usize> = BTreeMap::new();
    for run in runs {
        let candidates = match_candidates(threads, run);
        for thread in threads {
            if !is_correct(thread, target_of(run, thread.n), &candidates) {
                *counts.entry(thread.n).or_default() += 1;
            }
        }
    }
    let mut misses: Vec<_> = counts.into_iter().collect();
    misses.sort_by_key(|&(_, count)| Reverse(count));

    Summary {
        correct_rate: spread(|s| s.correct_rate),
        sound_mixed_rate: spread(|s| s.sound_mixed_rate),
        automated_only_candidates: scores.iter().map(|s| s.automated_only_candidates).sum(),
        misses,
    }
}

fn target_of(placements: &Placements, number: usize) -> &Target {
    placements.get(&number).unwrap_or(&Target::Undecided)
}

// --- 分類の実行 ---

struct Outcome {
    placements: Placements,
    candidates: BTreeMap<String, CandidateInfo>,
    /// 応答を読めず、製品の規則で未分類になった呼び出しの数
    unparsed: usize,
}

struct CandidateInfo {
    name: String,
    /// 見分け方（1 通ずつの分類では説明）
    how_to_tell: String,
    parent: Option<String>,
}

/// LLM の呼び出しの失敗で評価を打ち切る。
// 未分類として数えない。環境の問題が一方の成績だけを下げ、比較の結論を変えるため
fn or_invalid<T>(label: &str, result: Result<T, AppError>) -> T {
    result.unwrap_or_else(|e| {
        panic!("[{label}] 評価は無効（合否の判定ではない）。LLM の呼び出しに失敗した: {e}")
    })
}

fn name_of(projects: &[ProjectSummary], id: Option<&str>) -> Option<String> {
    let project = projects.iter().find(|p| Some(p.id.as_str()) == id)?;
    Some(project.name.clone())
}

async fn run_overview(llm: &dyn LlmClassifier, mailbox: &Mailbox, label: &str) -> Outcome {
    let projects = project_summaries(mailbox);
    let budget = llm.input_char_budget();

    let chunks = chunk_threads(
        mailbox.threads.iter().map(FixtureThread::input).collect(),
        budget,
    );
    let mut reads = stream::iter(&chunks)
        .map(|chunk| read_chunk(llm, chunk))
        .buffered(CONCURRENT_REQUESTS);
    let mut digests = Vec::new();
    while let Some(result) = reads.next().await {
        digests.extend(or_invalid(label, result));
        eprintln!("[{label}] 読んだスレッド: {}", digests.len());
    }
    digests.sort_by(|a, b| b.date.cmp(&a.date));

    let (ledger, dropped) = or_invalid(
        label,
        survey(llm, &mut digests, || Ok((projects.clone(), vec![]))).await,
    );
    eprintln!(
        "[{label}] 候補 {} 件、入力に収まらず外したスレッド {} 件",
        ledger.candidates.len(),
        dropped.len()
    );

    let chunks = chunk_digests(digests, &ledger, &projects, budget);
    let mut places = stream::iter(&chunks)
        .map(|chunk| place_chunk(llm, chunk, &ledger, &projects))
        .buffered(CONCURRENT_REQUESTS);
    let mut placements = Placements::new();
    while let Some(result) = places.next().await {
        placements.extend(
            or_invalid(label, result)
                .into_iter()
                .filter(|p| p.confidence >= CONFIDENCE_UNCERTAIN)
                .map(|p| (p.number, p.target)),
        );
    }
    drop(places);
    eprintln!("[{label}] 振り分けが終わった");

    Outcome {
        placements,
        candidates: ledger
            .candidates
            .into_iter()
            .map(|c| {
                let info = CandidateInfo {
                    name: c.name,
                    how_to_tell: c.how_to_tell,
                    parent: name_of(&projects, c.parent_project_id.as_deref()),
                };
                (c.key, info)
            })
            .collect(),
        unparsed: 0,
    }
}

async fn classify_with_retry(
    llm: &dyn LlmClassifier,
    mail: &MailSummary,
    projects: &[ProjectSummary],
) -> Result<ClassifyResult, AppError> {
    for delay in [2, 8] {
        match llm.classify(mail, projects, &[]).await {
            Err(AppError::LlmTransient(_)) => tokio::time::sleep(Duration::from_secs(delay)).await,
            other => return other,
        }
    }
    llm.classify(mail, projects, &[]).await
}

fn clean(value: &str, max_chars: usize) -> String {
    let kept: String = value
        .chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect();
    kept.trim().to_string()
}

/// 割り当てたメールを、次のメールの分類で案件の手がかりとして見えるようにする。
/// `assigned` は、この実行で同じ案件に割り当てたメール（新しい順）。
fn refresh_hints(
    project: &mut ProjectSummary,
    original: Option<&FixtureProject>,
    assigned: &[&FixtureMail],
) {
    let past_subjects = original.map_or(&[][..], |p| &p.recent_subjects);
    project.recent_subjects = assigned
        .iter()
        .map(|m| &m.subject)
        .chain(past_subjects)
        .take(10)
        .cloned()
        .collect();

    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for mail in assigned {
        *counts.entry(&mail.from_addr).or_default() += 1;
    }
    let mut frequent: Vec<_> = counts.into_iter().collect();
    frequent.sort_by_key(|&(_, count)| Reverse(count));
    // 既存の案件の送信者は、過去の通数が多いものとして先に置く
    let mut senders = original.map_or_else(Vec::new, |p| p.top_senders.clone());
    for (sender, _) in frequent {
        if !senders.iter().any(|s| s == sender) {
            senders.push(sender.to_string());
        }
    }
    senders.truncate(5);
    project.top_senders = senders;
}

/// 1 通ずつの分類を、全スレッドの全メールへ新しい順に行う。
///
/// - 新規案件の提案はすべて承認したものとし、以後の分類の候補に加える（同名は 1 つにまとめる）
/// - 行き先が決まったスレッドの残りのメールは分類しない（製品のスレッド追従の近似）。
///   未分類になったスレッドは、より古いメールで改めて試す
async fn run_single_mail(llm: &dyn LlmClassifier, mailbox: &Mailbox) -> Outcome {
    let mut projects = project_summaries(mailbox);
    let mut assigned: HashMap<String, Vec<&FixtureMail>> = HashMap::new();
    let mut candidates = BTreeMap::new();
    let mut placements = Placements::new();
    let mut unparsed = 0;

    let mut mails: Vec<_> = mailbox
        .threads
        .iter()
        .flat_map(|t| t.mails.iter().map(move |mail| (t.n, mail)))
        .collect();
    mails.sort_by(|(_, a), (_, b)| b.date.cmp(&a.date));

    for (index, &(number, mail)) in mails.iter().enumerate() {
        if index % 10 == 0 {
            eprintln!("[{SINGLE_MAIL}] {index} / {}", mails.len());
        }
        if placements.contains_key(&number) {
            continue;
        }
        let result = or_invalid(
            SINGLE_MAIL,
            classify_with_retry(llm, &mail.summary(), &projects).await,
        );
        if result.reason.starts_with(UNPARSED_REASON) {
            unparsed += 1;
        }
        let project_id = match result.action {
            ClassifyAction::Assign { project_id }
                if result.confidence >= CONFIDENCE_UNCERTAIN
                    && projects.iter().any(|p| p.id == project_id) =>
            {
                project_id
            }
            ClassifyAction::Create {
                project_name,
                description,
                parent_project_id,
            } => {
                let name = clean(&project_name, 100);
                if name.is_empty() {
                    continue;
                }
                if let Some(same) = projects.iter().find(|p| p.name == name) {
                    same.id.clone()
                } else {
                    let id = format!("created-{:02}", candidates.len() + 1);
                    let description = clean(&description, 300);
                    let parent = name_of(&projects, parent_project_id.as_deref());
                    let path = parent_project_id
                        .and_then(|parent| projects.iter().find(|p| p.id == parent))
                        .map_or_else(|| name.clone(), |p| format!("{} > {name}", p.path));
                    candidates.insert(
                        id.clone(),
                        CandidateInfo {
                            name: name.clone(),
                            how_to_tell: description.clone(),
                            parent,
                        },
                    );
                    projects.push(ProjectSummary {
                        id: id.clone(),
                        name,
                        path,
                        description: Some(description),
                        recent_subjects: vec![],
                        top_senders: vec![],
                        context: None,
                    });
                    id
                }
            }
            _ => continue,
        };

        let assigned_mails = assigned.entry(project_id.clone()).or_default();
        assigned_mails.push(mail);
        if let Some(project) = projects.iter_mut().find(|p| p.id == project_id) {
            let original = mailbox.projects.iter().find(|p| p.id == project_id);
            refresh_hints(project, original, assigned_mails);
        }
        let target = if candidates.contains_key(&project_id) {
            Target::Candidate(project_id)
        } else {
            Target::Project(project_id)
        };
        placements.insert(number, target);
    }

    Outcome {
        placements,
        candidates,
        unparsed,
    }
}

fn report(label: &str, llm: &dyn LlmClassifier, mailbox: &Mailbox, outcome: &Outcome) -> Score {
    let result = score(&mailbox.threads, &outcome.placements);
    let matches = match_candidates(&mailbox.threads, &outcome.placements);
    eprintln!("\n===== {label}（{}） =====", llm.model_id());
    eprintln!("{result:?} 読めなかった応答: {}", outcome.unparsed);
    for (key, info) in &outcome.candidates {
        let matched = matches.get(key).map_or_else(
            || "スレッドなし".to_string(),
            |m| format!("{} スレッド、{:?}", m.size, m.truth),
        );
        eprintln!(
            "候補 {key}「{}」（{matched}、親: {}）: {}",
            info.name,
            info.parent.as_deref().unwrap_or("なし"),
            info.how_to_tell
        );
    }
    for thread in &mailbox.threads {
        let target = target_of(&outcome.placements, thread.n);
        if !is_correct(thread, target, &matches) {
            eprintln!(
                "不正解 #{} [{}] 正解 {} → {target:?}: {}",
                thread.n, thread.group, thread.truth, thread.mails[0].subject
            );
        }
    }
    result
}

/// `PIGEON_VERTEX_PROJECT` が無ければ None（＝skip）。
// 鍵ファイルが無いときは skip にしない。評価を走らせたつもりで、成功に見えるため
fn live_gemini() -> Option<GeminiVertexClassifier> {
    let project = std::env::var("PIGEON_VERTEX_PROJECT").ok()?;
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../secrets/pigeon-vertex-sa.json"
    );
    let sa = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{path} を読めない: {e}"));
    let location = std::env::var("PIGEON_VERTEX_LOCATION").unwrap_or_else(|_| "global".to_string());
    let model = std::env::var("PIGEON_VERTEX_GEMINI_MODEL")
        .unwrap_or_else(|_| "gemini-3.5-flash".to_string());
    Some(
        GeminiVertexClassifier::new(&sa, project, location, model).expect("SA JSON をロードできる"),
    )
}

#[tokio::test]
async fn live_overview_beats_single_mail_classification() {
    let Some(llm) = live_gemini() else {
        eprintln!("skip: PIGEON_VERTEX_PROJECT が無いため評価をスキップ");
        return;
    };
    llm.health_check().await.expect("LLM に接続できる");
    let mailbox = load_mailbox();

    let single_run = async {
        let outcome = run_single_mail(&llm, &mailbox).await;
        report(SINGLE_MAIL, &llm, &mailbox, &outcome)
    };
    let overview_runs = async {
        let mut scores = Vec::new();
        for run in 1..=OVERVIEW_RUNS {
            let label = format!("全体 {run} 回目");
            let outcome = run_overview(&llm, &mailbox, &label).await;
            scores.push(report(&label, &llm, &mailbox, &outcome));
        }
        scores
    };
    let (single, scores) = tokio::join!(single_run, overview_runs);

    let average =
        |value: fn(&Score) -> f64| scores.iter().map(value).sum::<f64>() / scores.len() as f64;
    let correct_rate = average(|s| s.correct_rate);
    let sound_mixed_rate = average(|s| s.sound_mixed_rate);
    let automated_only = average(|s| s.automated_only_candidates as f64);
    eprintln!("\n===== 平均 =====");
    eprintln!("全体: correct_rate={correct_rate:.3} sound_mixed_rate={sound_mixed_rate:.3} automated_only_candidates={automated_only:.2}");
    eprintln!("1 通ずつ: correct_rate={:.3}", single.correct_rate);

    assert!(correct_rate >= 0.8, "正しい行き先が 80% 以上");
    assert!(correct_rate > single.correct_rate, "1 通ずつの分類を上回る");
    assert!(
        sound_mixed_rate <= 0.1,
        "音響会社のスレッドの混同が 10% 以下"
    );
    assert_eq!(automated_only, 0.0, "自動通知だけの候補が無い");
}

#[tokio::test]
async fn live_overview_only_reports_score() {
    let Ok(runs) = std::env::var("PIGEON_EVAL_RUNS") else {
        eprintln!("skip: PIGEON_EVAL_RUNS が無いため評価をスキップ");
        return;
    };
    let runs: usize = runs
        .parse()
        .ok()
        .filter(|&runs| runs > 0)
        .expect("PIGEON_EVAL_RUNS は 1 以上の数");
    let Some(llm) = live_gemini() else {
        eprintln!("skip: PIGEON_VERTEX_PROJECT が無いため評価をスキップ");
        return;
    };
    llm.health_check().await.expect("LLM に接続できる");
    let mailbox = load_mailbox();

    let (llm, mailbox) = (&llm, &mailbox);
    let placements: Vec<Placements> = stream::iter(1..=runs)
        .map(|run| async move {
            let label = format!("全体 {run} 回目");
            let outcome = run_overview(llm, mailbox, &label).await;
            report(&label, llm, mailbox, &outcome);
            outcome.placements
        })
        .buffer_unordered(CONCURRENT_RUNS)
        .collect()
        .await;

    let summary = summarize(&mailbox.threads, &placements);
    eprintln!("\n===== {runs} 回のまとめ（{}） =====", llm.model_id());
    for (name, spread) in [
        ("correct_rate", &summary.correct_rate),
        ("sound_mixed_rate", &summary.sound_mixed_rate),
    ] {
        eprintln!(
            "{name}: 平均 {:.3} 最小 {:.3} 最大 {:.3}",
            spread.mean, spread.min, spread.max
        );
    }
    eprintln!(
        "automated_only_candidates: 合計 {}",
        summary.automated_only_candidates
    );
    for (number, count) in &summary.misses {
        for thread in mailbox.threads.iter().filter(|t| t.n == *number) {
            eprintln!(
                "不正解 {count}/{runs} 回 #{number} 正解 {}: {}",
                thread.truth, thread.mails[0].subject
            );
        }
    }
}

#[tokio::test]
async fn live_overview_with_ollama_reports_score() {
    let Ok(model) = std::env::var("PIGEON_EVAL_OLLAMA_MODEL") else {
        eprintln!("skip: PIGEON_EVAL_OLLAMA_MODEL が無いため評価をスキップ");
        return;
    };
    let llm = OllamaClassifier::new("http://localhost:11434", &model)
        .expect("Ollama のクライアントを作れる");
    llm.health_check().await.expect("Ollama に接続できる");
    let mailbox = load_mailbox();
    let outcome = run_overview(&llm, &mailbox, "全体").await;
    report("全体", &llm, &mailbox, &outcome);
}

// --- LLM を使わないテスト ---

/// 常に同じ応答を返し、呼ばれた回数を数えるスタブ。None なら失敗を返す。
struct FixedLlm {
    response: Option<&'static str>,
    calls: AtomicUsize,
}

impl FixedLlm {
    fn new(response: Option<&'static str>) -> Self {
        Self {
            response,
            calls: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl TextGenerator for FixedLlm {
    async fn generate_text(&self, _system: &str, _user: &str) -> Result<String, AppError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.response
            .map(str::to_string)
            .ok_or_else(|| AppError::InvalidLlmResponse("stub".into()))
    }
}

#[async_trait]
impl LlmClassifier for FixedLlm {
    fn model_id(&self) -> String {
        "stub:fixed".into()
    }

    async fn health_check(&self) -> Result<(), AppError> {
        Ok(())
    }
}

#[tokio::test]
async fn single_mail_run_skips_the_rest_of_a_placed_thread() {
    let mailbox = load_mailbox();
    let llm = FixedLlm::new(Some(
        r#"{"action":"create","project_name":"案件","description":"","confidence":0.9,"reason":""}"#,
    ));
    let outcome = run_single_mail(&llm, &mailbox).await;
    assert_eq!(llm.calls.into_inner(), mailbox.threads.len());
    assert_eq!(outcome.placements.len(), mailbox.threads.len());
    assert_eq!(outcome.candidates.len(), 1);
    assert_eq!(outcome.unparsed, 0);
}

#[tokio::test]
async fn single_mail_run_tries_every_mail_and_counts_unparsed_responses() {
    let mailbox = load_mailbox();
    let mails: usize = mailbox.threads.iter().map(|t| t.mails.len()).sum();
    let llm = FixedLlm::new(Some("JSON ではない"));
    let outcome = run_single_mail(&llm, &mailbox).await;
    assert_eq!(llm.calls.into_inner(), mails);
    assert!(outcome.placements.is_empty());
    assert_eq!(outcome.unparsed, mails);
}

#[tokio::test]
#[should_panic(expected = "[1 通ずつ] 評価は無効")]
async fn single_mail_run_is_invalid_when_the_llm_fails() {
    run_single_mail(&FixedLlm::new(None), &load_mailbox()).await;
}

#[tokio::test]
#[should_panic(expected = "[全体] 評価は無効")]
async fn overview_run_is_invalid_when_the_llm_fails() {
    run_overview(&FixedLlm::new(None), &load_mailbox(), "全体").await;
}

fn thread(n: usize, truth: &str, group: &str) -> FixtureThread {
    FixtureThread {
        n,
        truth: truth.into(),
        group: group.into(),
        mails: vec![],
    }
}

fn candidate(key: &str) -> Target {
    Target::Candidate(key.into())
}

#[test]
fn score_is_perfect_when_every_thread_reaches_its_truth() {
    let threads = [
        thread(1, "new:a", "venue"),
        thread(2, "new:a", "sound"),
        thread(3, "new:b", "sound"),
        thread(4, "existing:p1", "other"),
        thread(5, "none", "other"),
        thread(6, "ambiguous", "other"),
    ];
    let placements = HashMap::from([
        (1, candidate("N1")),
        (2, candidate("N1")),
        (3, candidate("N2")),
        (4, Target::Project("p1".into())),
        (5, Target::Undecided),
    ]);
    assert_eq!(
        score(&threads, &placements),
        Score {
            correct_rate: 1.0,
            sound_mixed_rate: 0.0,
            automated_only_candidates: 0,
        }
    );
}

#[test]
fn score_counts_sound_threads_mixed_into_another_show_or_project() {
    let threads = [
        thread(1, "new:a", "sound"),
        thread(2, "new:a", "sound"),
        thread(3, "new:b", "sound"),
        thread(4, "new:b", "sound"),
    ];
    let placements = HashMap::from([
        (1, candidate("N1")),
        (2, candidate("N1")),
        (3, candidate("N1")),
        (4, Target::Project("p1".into())),
    ]);
    let result = score(&threads, &placements);
    assert_eq!(result.correct_rate, 0.5);
    assert_eq!(result.sound_mixed_rate, 0.5);
}

#[test]
fn score_accepts_only_the_larger_candidate_of_a_split_show() {
    let threads = [
        thread(1, "new:a", "sound"),
        thread(2, "new:a", "sound"),
        thread(3, "new:a", "sound"),
        thread(4, "new:a", "sound"),
    ];
    let placements = HashMap::from([
        (1, candidate("N1")),
        (2, candidate("N2")),
        (3, candidate("N2")),
        (4, candidate("N2")),
    ]);
    let result = score(&threads, &placements);
    assert_eq!(result.correct_rate, 0.75);
    assert_eq!(result.sound_mixed_rate, 0.0);
}

#[test]
fn score_counts_candidates_made_only_of_automated_mail() {
    let threads = [
        thread(1, "none", "other"),
        thread(2, "none", "other"),
        thread(3, "none", "other"),
        thread(4, "new:a", "venue"),
    ];
    let placements = HashMap::from([
        (1, candidate("N1")),
        (2, candidate("N1")),
        (3, candidate("N2")),
        (4, candidate("N2")),
    ]);
    let result = score(&threads, &placements);
    assert_eq!(result.automated_only_candidates, 1);
    assert_eq!(result.correct_rate, 0.25);
}

#[test]
fn summary_shows_the_spread_and_the_most_missed_threads_first() {
    let threads = [
        thread(1, "new:a", "sound"),
        thread(2, "none", "other"),
        thread(3, "new:a", "sound"),
        thread(4, "existing:p1", "other"),
    ];
    let p1 = || Target::Project("p1".into());
    let runs = [
        HashMap::from([(1, candidate("N1")), (3, candidate("N1")), (4, p1())]),
        HashMap::from([
            (1, candidate("N1")),
            (2, candidate("N2")),
            (3, p1()),
            (4, p1()),
        ]),
        HashMap::from([(1, candidate("N1")), (2, candidate("N2")), (4, p1())]),
        HashMap::from([(2, candidate("N2")), (3, candidate("N1")), (4, p1())]),
    ];
    assert_eq!(
        summarize(&threads, &runs),
        Summary {
            correct_rate: Spread {
                mean: 0.625,
                min: 0.5,
                max: 1.0,
            },
            sound_mixed_rate: Spread {
                mean: 0.125,
                min: 0.0,
                max: 0.5,
            },
            automated_only_candidates: 3,
            misses: vec![(2, 3), (3, 2), (1, 1)],
        }
    );
}

#[test]
fn mailbox_has_the_planned_mix_of_threads() {
    let mailbox = load_mailbox();
    let mut counts: BTreeMap<(&str, &str), usize> = BTreeMap::new();
    for thread in &mailbox.threads {
        let kind = thread.truth.split(':').next().unwrap();
        *counts.entry((kind, thread.group.as_str())).or_default() += 1;
    }
    assert_eq!(
        counts,
        BTreeMap::from([
            (("new", "venue"), 12),
            (("new", "sound"), 15),
            (("new", "other"), 12),
            (("existing", "other"), 8),
            (("none", "other"), 9),
            (("ambiguous", "other"), 4),
        ])
    );

    let shows = |group: &str| -> HashSet<&str> {
        mailbox
            .threads
            .iter()
            .filter(|t| t.group == group)
            .filter_map(|t| t.truth.strip_prefix("new:"))
            .collect()
    };
    assert_eq!(shows("venue").len(), 3);
    assert_eq!(shows("venue"), shows("sound"));
    assert_eq!(shows("venue"), shows("other"));

    let project_ids: HashSet<_> = mailbox.projects.iter().map(|p| p.id.as_str()).collect();
    for thread in &mailbox.threads {
        if let Some(id) = thread.truth.strip_prefix("existing:") {
            assert!(project_ids.contains(id), "#{}: {id}", thread.n);
        }
    }
}

#[test]
fn mailbox_threads_are_numbered_newest_first() {
    let mailbox = load_mailbox();
    let mut newer: Option<chrono::DateTime<chrono::FixedOffset>> = None;
    for (index, thread) in mailbox.threads.iter().enumerate() {
        assert_eq!(thread.n, index + 1);
        assert!((1..=3).contains(&thread.mails.len()), "#{}", thread.n);
        let dates: Vec<_> = thread
            .mails
            .iter()
            .map(|m| chrono::DateTime::parse_from_rfc3339(&m.date).unwrap())
            .collect();
        assert!(dates.is_sorted(), "#{}", thread.n);
        let newest = *dates.last().unwrap();
        assert!(newer.is_none_or(|n| newest <= n), "#{}", thread.n);
        newer = Some(newest);
    }
}

#[test]
fn mailbox_uses_only_reserved_domains() {
    let raw = include_str!("fixtures/asuka_mailbox.json");
    assert!(!raw.contains("://"));
    let mailbox = load_mailbox();
    let mails = mailbox.threads.iter().flat_map(|t| &t.mails);
    let senders = mails
        .map(|m| &m.from_addr)
        .chain(mailbox.projects.iter().flat_map(|p| &p.top_senders));
    for sender in senders {
        let (_, domain) = sender.trim_end_matches('>').rsplit_once('@').unwrap();
        assert!(
            domain.ends_with(".example.com") || domain.ends_with(".example.jp"),
            "{sender}"
        );
    }
}
