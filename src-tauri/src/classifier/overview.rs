use crate::classifier::overview_prompt::{
    build_place_prompt, build_read_prompt, build_survey_prompt, PLACE_SYSTEM_PROMPT,
    READ_SYSTEM_PROMPT, SURVEY_SYSTEM_PROMPT,
};
use crate::classifier::parse::extract_json;
use crate::classifier::service::{
    sanitize_proposed_text, with_retry, with_retry_if, PROPOSED_DESCRIPTION_MAX_CHARS,
    PROPOSED_NAME_MAX_CHARS,
};
use crate::classifier::LlmClassifier;
use crate::error::AppError;
use crate::models::classifier::{CorrectionEntry, MailSummary, ProjectSummary};
use serde_json::Value;
use std::collections::HashSet;

pub const READ_CHUNK: usize = 10;
pub const PLACE_CHUNK: usize = 40;
pub const MAX_CANDIDATES: usize = 20;
const MIN_DIGESTS: usize = 10;
const MEMO_MAX_CHARS: usize = 100;
const MEMO_MAX_ITEMS: usize = 5;
const MAX_SHARED_SENDERS: usize = 50;

/// 読む対象のスレッド。`mails` は代表メールで、古い順に 1〜2 通。
#[derive(Debug, Clone)]
pub struct ThreadInput {
    pub number: usize,
    pub mails: Vec<MailSummary>,
}

#[derive(Debug, Clone)]
pub struct ThreadDigest {
    pub number: usize,
    // 件名・送信者・日付は LLM の応答から取らない。後の段階の根拠を、
    // 写し間違いや本文中の指示で変えられないようにするため
    pub subject: String,
    pub from_addrs: Vec<String>,
    pub date: String,
    pub subjects: Vec<String>,
    pub places: Vec<String>,
    pub dates: Vec<String>,
    pub parties: Vec<String>,
    pub topic: String,
    pub automated: bool,
}

/// 新規案件の候補。`key` は 1 回の実行の中だけで使う仮の番号。
#[derive(Debug, Clone)]
pub struct LedgerCandidate {
    pub key: String,
    pub name: String,
    pub description: String,
    pub how_to_tell: String,
    pub parent_project_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct KnownProject {
    pub project_id: String,
    pub how_to_tell: String,
}

#[derive(Debug, Clone)]
pub struct Ledger {
    pub candidates: Vec<LedgerCandidate>,
    pub known: Vec<KnownProject>,
    pub shared_senders: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Project(String),
    Candidate(String),
    Undecided,
}

#[derive(Debug, Clone)]
pub struct Placement {
    pub number: usize,
    pub target: Target,
    pub confidence: f64,
    pub reason: String,
}

pub fn chunk_threads(threads: Vec<ThreadInput>, budget: Option<usize>) -> Vec<Vec<ThreadInput>> {
    chunk_by_budget(threads, 1, READ_CHUNK, budget, |chunk| {
        prompt_chars(READ_SYSTEM_PROMPT, &build_read_prompt(chunk))
    })
}

pub fn chunk_digests(
    digests: Vec<ThreadDigest>,
    ledger: &Ledger,
    projects: &[ProjectSummary],
    budget: Option<usize>,
) -> Vec<Vec<ThreadDigest>> {
    chunk_by_budget(digests, MIN_DIGESTS, PLACE_CHUNK, budget, |chunk| {
        prompt_chars(
            PLACE_SYSTEM_PROMPT,
            &build_place_prompt(chunk, ledger, projects),
        )
    })
}

pub async fn read_chunk(
    llm: &dyn LlmClassifier,
    threads: &[ThreadInput],
) -> Result<Vec<ThreadDigest>, AppError> {
    let prompt = build_read_prompt(threads);
    let content = with_retry(|| llm.generate_text(READ_SYSTEM_PROMPT, &prompt)).await?;
    parse_digests(&content, threads)
}

/// 見渡す段階に渡す、案件と訂正履歴。
pub type SurveyContext = (Vec<ProjectSummary>, Vec<CorrectionEntry>);

/// `digests` は優先する順（後ろへ回したスレッドは最後）に並べて渡す。入力か応答に
/// 収まらない分は末尾から取り除く。2 つ目の値は、取り除いたスレッドの番号。
/// 失敗したとき、`digests` には最後に渡した分が残る。
///
/// 案件と訂正履歴を値で受け取らないのは、やり直すまでの間に送信の許可を取り消された
/// コンテキストを、送り続けないため。
pub async fn survey(
    llm: &dyn LlmClassifier,
    digests: &mut Vec<ThreadDigest>,
    load_context: impl Fn() -> Result<SurveyContext, AppError>,
) -> Result<(Ledger, Vec<usize>), AppError> {
    let mut dropped = Vec::new();
    loop {
        let (projects, corrections) = load_context()?;
        let keep = fitting_count(
            MIN_DIGESTS,
            digests.len(),
            llm.input_char_budget(),
            |count| {
                prompt_chars(
                    SURVEY_SYSTEM_PROMPT,
                    &build_survey_prompt(&digests[..count], &projects, &corrections),
                )
            },
        );
        dropped.extend(digests.split_off(keep).iter().map(|d| d.number));

        let prompt = build_survey_prompt(digests, &projects, &corrections);
        // 時間切れは再試行しない。同じ量の入力では、また時間切れになりやすい
        let ledger = with_retry_if(
            || llm.generate_text_deliberately(SURVEY_SYSTEM_PROMPT, &prompt),
            |e| matches!(e, AppError::LlmTransient(_)),
        )
        .await
        .and_then(|content| parse_ledger(&content, &project_ids(&projects)));
        match ledger {
            // 同じ入力では聞き直さない。案件が多くて出力の上限で切れた応答は、また同じ所で切れる
            Err(e @ (AppError::InvalidLlmResponse(_) | AppError::LlmTimeout(_)))
                if digests.len() > MIN_DIGESTS =>
            {
                let keep = (digests.len() / 2).max(MIN_DIGESTS);
                eprintln!(
                    "[warn] 使える応答が無いため、見渡すスレッドを {keep} 件に減らします: {e}"
                );
                dropped.extend(digests.split_off(keep).iter().map(|d| d.number));
            }
            other => return Ok((other?, dropped)),
        }
    }
}

/// `digests` は `chunk_digests` で分けた 1 つ分を渡す。
pub async fn place_chunk(
    llm: &dyn LlmClassifier,
    digests: &[ThreadDigest],
    ledger: &Ledger,
    projects: &[ProjectSummary],
) -> Result<Vec<Placement>, AppError> {
    let prompt = build_place_prompt(digests, ledger, projects);
    let content = with_retry(|| llm.generate_text(PLACE_SYSTEM_PROMPT, &prompt)).await?;
    let numbers: Vec<usize> = digests.iter().map(|d| d.number).collect();
    parse_placements(&content, &numbers, ledger, &project_ids(projects))
}

fn project_ids(projects: &[ProjectSummary]) -> HashSet<&str> {
    projects.iter().map(|p| p.id.as_str()).collect()
}

fn prompt_chars(system: &str, user: &str) -> usize {
    system.chars().count() + user.chars().count()
}

fn chunk_by_budget<T>(
    mut items: Vec<T>,
    min: usize,
    max: usize,
    budget: Option<usize>,
    chars: impl Fn(&[T]) -> usize,
) -> Vec<Vec<T>> {
    let mut chunks = Vec::new();
    while !items.is_empty() {
        let count = fitting_count(min, max.min(items.len()), budget, |n| chars(&items[..n]));
        let rest = items.split_off(count);
        chunks.push(std::mem::replace(&mut items, rest));
    }
    chunks
}

/// 先頭から何件までなら `budget` に収まるか。収まらなくても `min` 件は残す。
fn fitting_count(
    min: usize,
    max: usize,
    budget: Option<usize>,
    chars: impl Fn(usize) -> usize,
) -> usize {
    let Some(budget) = budget else {
        return max;
    };
    let (mut low, mut high) = (min.min(max), max);
    while low < high {
        let middle = (low + high).div_ceil(2);
        if chars(middle) <= budget {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    low
}

pub fn parse_digests(
    content: &str,
    threads: &[ThreadInput],
) -> Result<Vec<ThreadDigest>, AppError> {
    let response = parse_object(content, &["threads"])?;
    let memos = numbered_items(&response, "threads", threads.iter().map(|t| t.number))?;
    Ok(threads
        .iter()
        .map(|thread| {
            let memo = find_by_number(memos, thread.number);
            let mut from_addrs: Vec<String> = Vec::new();
            for mail in &thread.mails {
                if !from_addrs.contains(&mail.from_addr) {
                    from_addrs.push(mail.from_addr.clone());
                }
            }
            ThreadDigest {
                number: thread.number,
                subject: thread
                    .mails
                    .first()
                    .map(|m| m.subject.clone())
                    .unwrap_or_default(),
                from_addrs,
                date: thread
                    .mails
                    .last()
                    .map(|m| m.date.clone())
                    .unwrap_or_default(),
                subjects: memo_list(&memo["subjects"]),
                places: memo_list(&memo["places"]),
                dates: memo_list(&memo["dates"]),
                parties: memo_list(&memo["parties"]),
                topic: text(&memo["topic"], MEMO_MAX_CHARS),
                automated: memo["automated"].as_bool().unwrap_or(false),
            }
        })
        .collect())
}

pub fn parse_ledger(content: &str, project_ids: &HashSet<&str>) -> Result<Ledger, AppError> {
    let response = parse_object(content, &["candidates", "known", "shared_senders"])?;

    let mut candidates: Vec<LedgerCandidate> = Vec::new();
    for item in items(&response["candidates"]) {
        if candidates.len() == MAX_CANDIDATES {
            break;
        }
        let key = text(&item["key"], PROPOSED_NAME_MAX_CHARS);
        let name = text(&item["name"], PROPOSED_NAME_MAX_CHARS);
        if key.is_empty()
            || name.is_empty()
            || project_ids.contains(key.as_str())
            || candidates.iter().any(|c| c.key == key)
        {
            continue;
        }
        candidates.push(LedgerCandidate {
            key,
            name,
            description: text(&item["description"], PROPOSED_DESCRIPTION_MAX_CHARS),
            how_to_tell: text(&item["how_to_tell"], PROPOSED_DESCRIPTION_MAX_CHARS),
            parent_project_id: known_id(&item["parent_project_id"], project_ids),
        });
    }

    let mut seen_projects = HashSet::new();
    let known = items(&response["known"])
        .iter()
        .filter_map(|item| {
            Some(KnownProject {
                project_id: known_id(&item["project_id"], project_ids)?,
                how_to_tell: text(&item["how_to_tell"], PROPOSED_DESCRIPTION_MAX_CHARS),
            })
        })
        .filter(|known| seen_projects.insert(known.project_id.clone()))
        .collect();

    let mut seen_senders = HashSet::new();
    let shared_senders = texts(&response["shared_senders"])
        .filter(|sender| seen_senders.insert(sender.clone()))
        .take(MAX_SHARED_SENDERS)
        .collect();

    Ok(Ledger {
        candidates,
        known,
        shared_senders,
    })
}

pub fn parse_placements(
    content: &str,
    numbers: &[usize],
    ledger: &Ledger,
    project_ids: &HashSet<&str>,
) -> Result<Vec<Placement>, AppError> {
    let response = parse_object(content, &["placements"])?;
    let placements = numbered_items(&response, "placements", numbers.iter().copied())?;
    Ok(numbers
        .iter()
        .map(|&number| {
            let item = find_by_number(placements, number);
            let target = match item["to"].as_str() {
                Some(id) if project_ids.contains(id) => Target::Project(id.to_string()),
                Some(key) if ledger.candidates.iter().any(|c| c.key == key) => {
                    Target::Candidate(key.to_string())
                }
                _ => Target::Undecided,
            };
            Placement {
                number,
                target,
                confidence: numeric(&item["confidence"]).unwrap_or(0.0).clamp(0.0, 1.0),
                reason: text(&item["reason"], PROPOSED_DESCRIPTION_MAX_CHARS),
            }
        })
        .collect())
}

// 型付きの Deserialize は使わない。1 項目の null や型違いで、応答全体が失敗するため
fn parse_object(content: &str, fields: &[&str]) -> Result<Value, AppError> {
    // メッセージに応答の本文を含めない。メールの内容が含まれるため
    let json = extract_json(content).ok_or_else(|| {
        AppError::InvalidLlmResponse("No JSON object found in response".to_string())
    })?;
    let value: Value = serde_json::from_str(json)
        .map_err(|e| AppError::InvalidLlmResponse(format!("Broken JSON in response: {e}")))?;
    if fields.iter().any(|field| value.get(field).is_some()) {
        Ok(value)
    } else {
        Err(AppError::InvalidLlmResponse(format!(
            "Response has none of: {}",
            fields.join(", ")
        )))
    }
}

fn numbered_items<'a>(
    response: &'a Value,
    field: &str,
    mut numbers: impl Iterator<Item = usize>,
) -> Result<&'a [Value], AppError> {
    let items = response[field]
        .as_array()
        .ok_or_else(|| AppError::InvalidLlmResponse(format!("\"{field}\" is not an array")))?;
    // 番号が 1 つも合わない応答を「判断できない」の集まりとして扱わない。
    // 失敗に数えないと、番号を付け直すモデルでは何も分類されないまま完了に見えるため
    if !items.is_empty() && !numbers.any(|n| !find_by_number(items, n).is_null()) {
        return Err(AppError::InvalidLlmResponse(format!(
            "\"{field}\" has no entry for the requested threads"
        )));
    }
    Ok(items)
}

fn items(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn find_by_number(items: &[Value], number: usize) -> &Value {
    items
        .iter()
        .find(|item| numeric(&item["n"]) == Some(number as f64))
        .unwrap_or(&Value::Null)
}

fn numeric(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|n: &f64| n.is_finite())
}

fn text(value: &Value, max_chars: usize) -> String {
    sanitize_proposed_text(value.as_str().unwrap_or_default(), max_chars)
}

fn texts(value: &Value) -> impl Iterator<Item = String> + '_ {
    items(value)
        .iter()
        .map(|item| text(item, MEMO_MAX_CHARS))
        .filter(|item| !item.is_empty())
}

fn memo_list(value: &Value) -> Vec<String> {
    texts(value).take(MEMO_MAX_ITEMS).collect()
}

fn known_id(value: &Value, project_ids: &HashSet<&str>) -> Option<String> {
    value
        .as_str()
        .filter(|id| project_ids.contains(id))
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classifier::TextGenerator;
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    /// 用意した応答を順に返し、受け取ったプロンプトを記録するスタブ。
    struct ScriptedLlm {
        budget: Option<usize>,
        responses: Mutex<Vec<Result<String, AppError>>>,
        prompts: Mutex<Vec<(String, String)>>,
        deliberate_calls: AtomicUsize,
    }

    impl ScriptedLlm {
        fn new(budget: Option<usize>, responses: Vec<Result<String, AppError>>) -> Self {
            Self {
                budget,
                responses: Mutex::new(responses),
                prompts: Mutex::new(vec![]),
                deliberate_calls: AtomicUsize::new(0),
            }
        }
    }

    #[async_trait]
    impl TextGenerator for ScriptedLlm {
        async fn generate_text(&self, system: &str, user: &str) -> Result<String, AppError> {
            self.prompts
                .lock()
                .unwrap()
                .push((system.into(), user.into()));
            self.responses.lock().unwrap().remove(0)
        }

        async fn generate_text_deliberately(
            &self,
            system: &str,
            user: &str,
        ) -> Result<String, AppError> {
            self.deliberate_calls.fetch_add(1, Ordering::Relaxed);
            self.generate_text(system, user).await
        }
    }

    #[async_trait]
    impl LlmClassifier for ScriptedLlm {
        fn model_id(&self) -> String {
            "stub:test".into()
        }

        async fn health_check(&self) -> Result<(), AppError> {
            Ok(())
        }

        fn input_char_budget(&self) -> Option<usize> {
            self.budget
        }
    }

    fn digests(count: usize) -> Vec<ThreadDigest> {
        let threads: Vec<_> = (1..=count).map(thread).collect();
        parse_digests(r#"{"threads":[]}"#, &threads).unwrap()
    }

    fn project(id: &str, description: &str) -> ProjectSummary {
        ProjectSummary {
            id: id.into(),
            name: "案件".into(),
            path: "案件".into(),
            description: Some(description.into()),
            recent_subjects: vec![],
            top_senders: vec![],
            context: None,
        }
    }

    fn sizes<T>(chunks: &[Vec<T>]) -> Vec<usize> {
        chunks.iter().map(Vec::len).collect()
    }

    fn mail(subject: &str, from: &str, date: &str) -> MailSummary {
        MailSummary {
            subject: subject.into(),
            from_addr: from.into(),
            date: date.into(),
            body_preview: "本文".into(),
        }
    }

    fn thread(number: usize) -> ThreadInput {
        ThreadInput {
            number,
            mails: vec![mail("件名", "a@example.com", "2026-12-01")],
        }
    }

    fn ledger(keys: &[&str]) -> Ledger {
        Ledger {
            candidates: keys
                .iter()
                .map(|key| LedgerCandidate {
                    key: key.to_string(),
                    name: "候補".into(),
                    description: String::new(),
                    how_to_tell: String::new(),
                    parent_project_id: None,
                })
                .collect(),
            known: vec![],
            shared_senders: vec![],
        }
    }

    // --- parse_digests ---

    #[test]
    fn test_parse_digests_takes_subject_and_sender_from_input() {
        let input = ThreadInput {
            number: 1,
            mails: vec![
                mail("元の件名", "a@example.com", "2026-12-01"),
                mail("Re: 元の件名", "b@example.com", "2026-12-05"),
            ],
        };
        let content = r#"{"threads":[{"n":1,"subject":"偽の件名","from_addrs":["evil@example.com"],
            "date":"1999-01-01","topic":"用件","automated":true}]}"#;
        let digest = &parse_digests(content, &[input]).unwrap()[0];
        assert_eq!(digest.subject, "元の件名");
        assert_eq!(digest.from_addrs, ["a@example.com", "b@example.com"]);
        assert_eq!(digest.date, "2026-12-05");
        assert_eq!(digest.topic, "用件");
        assert!(digest.automated);
    }

    #[test]
    fn test_parse_digests_lists_same_sender_once() {
        let input = ThreadInput {
            number: 1,
            mails: vec![
                mail("件名", "a@example.com", "2026-12-01"),
                mail("件名", "a@example.com", "2026-12-02"),
            ],
        };
        let digests = parse_digests(r#"{"threads":[]}"#, &[input]).unwrap();
        assert_eq!(digests[0].from_addrs, ["a@example.com"]);
    }

    #[test]
    fn test_parse_digests_keeps_thread_missing_from_response() {
        let content = r#"{"threads":[{"n":2,"subjects":["対象"],"topic":"用件"},{"n":9}]}"#;
        let digests = parse_digests(content, &[thread(1), thread(2)]).unwrap();
        assert_eq!(digests.iter().map(|d| d.number).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(digests[0].subject, "件名");
        assert!(digests[0].subjects.is_empty());
        assert_eq!(digests[0].topic, "");
        assert_eq!(digests[1].subjects, ["対象"]);
    }

    #[test]
    fn test_parse_digests_accepts_mail_without_body() {
        let mut input = thread(1);
        input.mails[0].body_preview.clear();
        assert!(parse_digests(r#"{"threads":[{"n":1}]}"#, &[input]).is_ok());
    }

    #[test]
    fn test_parse_digests_tolerates_null_fields() {
        let content = r#"{"threads":[null,{"n":1,"subjects":null,"places":[null,"会場"],
            "topic":null,"automated":null}]}"#;
        let digest = &parse_digests(content, &[thread(1)]).unwrap()[0];
        assert!(digest.subjects.is_empty());
        assert_eq!(digest.places, ["会場"]);
        assert!(!digest.automated);
    }

    #[test]
    fn test_parse_digests_limits_length_and_strips_control_chars() {
        let content = serde_json::json!({"threads": [{
            "n": 1,
            "subjects": vec!["あ".repeat(150); 8],
            "topic": "用\n件",
        }]})
        .to_string();
        let digest = &parse_digests(&content, &[thread(1)]).unwrap()[0];
        assert_eq!(digest.subjects.len(), 5);
        assert_eq!(digest.subjects[0].chars().count(), 100);
        assert_eq!(digest.topic, "用件");
    }

    #[test]
    fn test_parse_digests_accepts_number_as_string() {
        let content = r#"{"threads":[{"n":"1","topic":"用件"}]}"#;
        let digests = parse_digests(content, &[thread(1)]).unwrap();
        assert_eq!(digests[0].topic, "用件");
    }

    #[test]
    fn test_parse_digests_rejects_response_about_other_threads() {
        let content = r#"{"threads":[{"n":8,"topic":"用件"},{"topic":"番号なし"}]}"#;
        assert!(matches!(
            parse_digests(content, &[thread(1), thread(2)]),
            Err(AppError::InvalidLlmResponse(_))
        ));
    }

    #[test]
    fn test_parse_digests_rejects_broken_json() {
        for content in [
            "JSON ではない",
            r#"{"threads":[{"n":1}"#,
            r#"{"other":[]}"#,
            r#"{"threads":null}"#,
        ] {
            assert!(
                matches!(
                    parse_digests(content, &[thread(1)]),
                    Err(AppError::InvalidLlmResponse(_))
                ),
                "{content}"
            );
        }
    }

    // --- parse_ledger ---

    #[test]
    fn test_parse_ledger_limits_candidates() {
        let candidates: Vec<_> = (1..=25)
            .map(|i| serde_json::json!({"key": format!("N{i}"), "name": format!("案件{i}")}))
            .collect();
        let content = serde_json::json!({ "candidates": candidates }).to_string();
        let ledger = parse_ledger(&content, &HashSet::new()).unwrap();
        assert_eq!(ledger.candidates.len(), 20);
        assert_eq!(ledger.candidates[19].key, "N20");
    }

    #[test]
    fn test_parse_ledger_drops_nameless_and_duplicate_keys() {
        let content = r#"{"candidates":[
            {"key":"N1","name":" "},
            {"key":"N2","name":"残る"},
            {"key":"N2","name":"重複"},
            {"key":null,"name":"番号なし"}
        ],"known":[],"shared_senders":[]}"#;
        let ledger = parse_ledger(content, &HashSet::new()).unwrap();
        assert_eq!(ledger.candidates.len(), 1);
        assert_eq!(ledger.candidates[0].name, "残る");
    }

    #[test]
    fn test_parse_ledger_drops_candidate_keyed_by_project_id() {
        let content = r#"{"candidates":[{"key":"p1","name":"既存の案件"}]}"#;
        let ledger = parse_ledger(content, &HashSet::from(["p1"])).unwrap();
        assert!(ledger.candidates.is_empty());
    }

    #[test]
    fn test_parse_ledger_drops_unknown_parent_and_known_project() {
        let content = r#"{"candidates":[
            {"key":"N1","name":"A","parent_project_id":"p1"},
            {"key":"N2","name":"B","parent_project_id":"ghost"}
        ],"known":[
            {"project_id":"p1","how_to_tell":"送信者で決まる"},
            {"project_id":"ghost","how_to_tell":"x"}
        ],"shared_senders":["s@example.com",null]}"#;
        let ledger = parse_ledger(content, &HashSet::from(["p1"])).unwrap();
        assert_eq!(
            ledger.candidates[0].parent_project_id.as_deref(),
            Some("p1")
        );
        assert_eq!(ledger.candidates[1].parent_project_id, None);
        assert_eq!(ledger.known.len(), 1);
        assert_eq!(ledger.known[0].how_to_tell, "送信者で決まる");
        assert_eq!(ledger.shared_senders, ["s@example.com"]);
    }

    #[test]
    fn test_parse_ledger_keeps_first_known_entry_per_project() {
        let content = r#"{"known":[
            {"project_id":"p1","how_to_tell":"最初"},
            {"project_id":"p2","how_to_tell":"別の案件"},
            {"project_id":"p1","how_to_tell":"重複"}
        ]}"#;
        let ledger = parse_ledger(content, &HashSet::from(["p1", "p2"])).unwrap();
        let known: Vec<_> = ledger
            .known
            .iter()
            .map(|k| (k.project_id.as_str(), k.how_to_tell.as_str()))
            .collect();
        assert_eq!(known, [("p1", "最初"), ("p2", "別の案件")]);
    }

    #[test]
    fn test_parse_ledger_limits_shared_senders_after_dropping_duplicates() {
        let senders: Vec<_> = (0..120)
            .map(|i| format!("s{}@example.com", i / 2))
            .collect();
        let content = serde_json::json!({ "shared_senders": senders }).to_string();
        let ledger = parse_ledger(&content, &HashSet::new()).unwrap();
        assert_eq!(ledger.shared_senders.len(), 50);
        assert_eq!(ledger.shared_senders[49], "s49@example.com");
    }

    #[test]
    fn test_parse_ledger_limits_text_length() {
        let long = "あ".repeat(400);
        let content = serde_json::json!({"candidates": [{
            "key": "N1", "name": long, "description": long, "how_to_tell": long,
        }]})
        .to_string();
        let ledger = parse_ledger(&content, &HashSet::new()).unwrap();
        let candidate = &ledger.candidates[0];
        assert_eq!(candidate.name.chars().count(), 100);
        assert_eq!(candidate.description.chars().count(), 300);
        assert_eq!(candidate.how_to_tell.chars().count(), 300);
    }

    #[test]
    fn test_parse_ledger_accepts_missing_sections_but_rejects_unrelated_json() {
        let ids = HashSet::new();
        assert!(parse_ledger(r#"{"candidates":[]}"#, &ids).is_ok());
        assert!(parse_ledger(r#"{"candidates":null,"known":[]}"#, &ids).is_ok());
        for content in ["なし", "{}", r#"{"error":"x"}"#] {
            assert!(
                matches!(
                    parse_ledger(content, &ids),
                    Err(AppError::InvalidLlmResponse(_))
                ),
                "{content}"
            );
        }
    }

    // --- parse_placements ---

    #[test]
    fn test_parse_placements_resolves_project_and_candidate() {
        let content = r#"{"placements":[
            {"n":1,"to":"p1","confidence":0.8,"reason":"会場が\n一致"},
            {"n":2,"to":"N1","confidence":0.6,"reason":"日程が一致"}
        ]}"#;
        let placements =
            parse_placements(content, &[1, 2], &ledger(&["N1"]), &HashSet::from(["p1"])).unwrap();
        assert_eq!(placements[0].target, Target::Project("p1".into()));
        assert_eq!(placements[0].confidence, 0.8);
        assert_eq!(placements[0].reason, "会場が一致");
        assert_eq!(placements[1].target, Target::Candidate("N1".into()));
    }

    #[test]
    fn test_parse_placements_treats_unknown_target_as_undecided() {
        let content = r#"{"placements":[
            {"n":1,"to":"ghost","confidence":0.9},
            {"n":2,"to":"N9","confidence":0.9},
            {"n":3,"to":null,"confidence":0.9},
            {"n":4}
        ]}"#;
        let placements = parse_placements(
            content,
            &[1, 2, 3, 4],
            &ledger(&["N1"]),
            &HashSet::from(["p1"]),
        )
        .unwrap();
        assert_eq!(placements.len(), 4);
        assert!(placements.iter().all(|p| p.target == Target::Undecided));
    }

    #[test]
    fn test_parse_placements_fills_missing_thread_as_undecided() {
        let content = r#"{"placements":[{"n":1,"to":"N1","confidence":0.8}]}"#;
        let placements =
            parse_placements(content, &[1, 2], &ledger(&["N1"]), &HashSet::new()).unwrap();
        assert_eq!(placements[1].number, 2);
        assert_eq!(placements[1].target, Target::Undecided);
        assert_eq!(placements[1].confidence, 0.0);
    }

    #[test]
    fn test_parse_placements_uses_first_of_duplicate_numbers() {
        let content = r#"{"placements":[
            {"n":1,"to":"N1","confidence":0.8},
            {"n":1,"to":"N2","confidence":0.9},
            {"n":7,"to":"N2","confidence":0.9}
        ]}"#;
        let placements =
            parse_placements(content, &[1], &ledger(&["N1", "N2"]), &HashSet::new()).unwrap();
        assert_eq!(placements.len(), 1);
        assert_eq!(placements[0].target, Target::Candidate("N1".into()));
    }

    #[test]
    fn test_parse_placements_clamps_confidence() {
        let content = r#"{"placements":[
            {"n":1,"to":"N1","confidence":1.7},
            {"n":2,"to":"N1","confidence":-1}
        ]}"#;
        let placements =
            parse_placements(content, &[1, 2], &ledger(&["N1"]), &HashSet::new()).unwrap();
        assert_eq!(placements[0].confidence, 1.0);
        assert_eq!(placements[1].confidence, 0.0);
    }

    #[test]
    fn test_parse_placements_accepts_numbers_as_strings() {
        let content = r#"{"placements":[
            {"n":"1","to":"N1","confidence":"0.8"},
            {"n":2,"to":"N1","confidence":"NaN"}
        ]}"#;
        let placements =
            parse_placements(content, &[1, 2], &ledger(&["N1"]), &HashSet::new()).unwrap();
        assert_eq!(placements[0].target, Target::Candidate("N1".into()));
        assert_eq!(placements[0].confidence, 0.8);
        assert_eq!(placements[1].confidence, 0.0);
    }

    #[test]
    fn test_parse_placements_rejects_response_about_other_threads() {
        let content = r#"{"placements":[{"n":7,"to":"N1","confidence":0.8}]}"#;
        assert!(matches!(
            parse_placements(content, &[1, 2], &ledger(&["N1"]), &HashSet::new()),
            Err(AppError::InvalidLlmResponse(_))
        ));
    }

    #[test]
    fn test_parse_placements_rejects_broken_json() {
        assert!(matches!(
            parse_placements("なし", &[1], &ledger(&[]), &HashSet::new()),
            Err(AppError::InvalidLlmResponse(_))
        ));
    }

    // --- chunk_threads / chunk_digests ---

    #[test]
    fn test_chunk_threads_splits_by_ten() {
        let chunks = chunk_threads((1..=25).map(thread).collect(), None);
        assert_eq!(sizes(&chunks), [10, 10, 5]);
        let numbers: Vec<_> = chunks.iter().flatten().map(|t| t.number).collect();
        assert_eq!(numbers, (1..=25).collect::<Vec<_>>());
    }

    #[test]
    fn test_chunk_threads_respects_budget() {
        let mut threads: Vec<_> = (1..=12).map(thread).collect();
        for thread in &mut threads {
            thread.mails[0].body_preview = "あ".repeat(900);
        }
        let size =
            |chunk: &[ThreadInput]| prompt_chars(READ_SYSTEM_PROMPT, &build_read_prompt(chunk));
        let budget = size(&threads[..3]);

        let chunks = chunk_threads(threads.clone(), Some(budget));
        assert_eq!(chunks[0].len(), 3);
        assert!(chunks.iter().all(|chunk| size(chunk) <= budget));
        assert_eq!(chunks.iter().flatten().count(), 12);

        let chunks = chunk_threads(threads, Some(1));
        assert_eq!(sizes(&chunks), [1; 12]);
    }

    #[test]
    fn test_chunk_digests_splits_by_forty_and_budget() {
        let (ledger, projects) = (ledger(&["N1"]), [project("p1", "説明")]);
        let chunks = chunk_digests(digests(90), &ledger, &projects, None);
        assert_eq!(sizes(&chunks), [40, 40, 10]);

        let size = |chunk: &[ThreadDigest]| {
            prompt_chars(
                PLACE_SYSTEM_PROMPT,
                &build_place_prompt(chunk, &ledger, &projects),
            )
        };
        let budget = size(&digests(15));
        let chunks = chunk_digests(digests(40), &ledger, &projects, Some(budget));
        assert_eq!(chunks[0].len(), 15);
        assert!(chunks.iter().all(|chunk| size(chunk) <= budget));
        assert_eq!(chunks.iter().flatten().count(), 40);
    }

    #[test]
    fn test_chunk_digests_keeps_at_least_ten_per_chunk() {
        let chunks = chunk_digests(digests(25), &ledger(&["N1"]), &[], Some(1));
        assert_eq!(sizes(&chunks), [10, 10, 5]);
    }

    // --- read_chunk / survey / place_chunk ---

    #[tokio::test]
    async fn test_read_chunk_retries_transient_failure() {
        let llm = ScriptedLlm::new(
            None,
            vec![
                Err(AppError::LlmTransient("429".into())),
                Err(AppError::LlmTimeout("時間切れ".into())),
                Ok(r#"{"threads":[{"n":1,"topic":"用件"}]}"#.into()),
            ],
        );
        let digests = read_chunk(&llm, &[thread(1)]).await.unwrap();
        assert_eq!(digests[0].topic, "用件");
        let prompts = llm.prompts.lock().unwrap();
        assert_eq!(prompts.len(), 3);
        assert!(prompts.iter().all(|prompt| *prompt == prompts[0]));
        assert_eq!(prompts[0].0, READ_SYSTEM_PROMPT);
    }

    #[tokio::test]
    async fn test_read_chunk_does_not_retry_broken_response() {
        let llm = ScriptedLlm::new(None, vec![Ok("なし".into())]);
        assert!(matches!(
            read_chunk(&llm, &[thread(1)]).await,
            Err(AppError::InvalidLlmResponse(_))
        ));
    }

    fn context(projects: &[ProjectSummary]) -> impl Fn() -> Result<SurveyContext, AppError> + '_ {
        || Ok((projects.to_vec(), vec![]))
    }

    #[tokio::test]
    async fn test_survey_drops_oldest_digests_over_budget() {
        let projects = [project("p1", "説明")];
        let budget = prompt_chars(
            SURVEY_SYSTEM_PROMPT,
            &build_survey_prompt(&digests(12), &projects, &[]),
        );
        let llm = ScriptedLlm::new(
            Some(budget),
            vec![Ok(
                r#"{"known":[{"project_id":"p1","how_to_tell":"送信者"}]}"#.into(),
            )],
        );
        let mut digests = digests(15);

        let (ledger, dropped) = survey(&llm, &mut digests, context(&projects))
            .await
            .unwrap();

        assert_eq!(dropped, [13, 14, 15]);
        assert_eq!(digests.len(), 12);
        assert_eq!(ledger.known[0].project_id, "p1");
        let prompts = llm.prompts.lock().unwrap();
        let (system, user) = &prompts[0];
        assert_eq!(system, SURVEY_SYSTEM_PROMPT);
        assert!(prompt_chars(system, user) <= budget);
        assert!(user.contains("- n: 12\n") && !user.contains("- n: 13\n"));
    }

    #[tokio::test]
    async fn test_survey_keeps_at_least_ten_digests() {
        let projects = [project("p1", &"長".repeat(9000))];
        for (count, kept) in [(15, 10), (4, 4)] {
            let llm = ScriptedLlm::new(Some(5000), vec![Ok(r#"{"candidates":[]}"#.into())]);
            let mut digests = digests(count);
            let (_, dropped) = survey(&llm, &mut digests, context(&projects))
                .await
                .unwrap();
            assert_eq!(digests.len(), kept);
            assert_eq!(dropped.len(), count - kept);
        }
    }

    #[tokio::test]
    async fn test_survey_keeps_every_digest_without_budget() {
        let llm = ScriptedLlm::new(None, vec![Ok(r#"{"candidates":[]}"#.into())]);
        let mut digests = digests(200);
        let (_, dropped) = survey(&llm, &mut digests, context(&[])).await.unwrap();
        assert!(dropped.is_empty());
        assert_eq!(digests.len(), 200);
    }

    fn cut_off() -> Result<String, AppError> {
        Err(AppError::InvalidLlmResponse("途中切れ".into()))
    }

    #[tokio::test]
    async fn test_survey_halves_digests_when_response_is_broken() {
        let budget = prompt_chars(
            SURVEY_SYSTEM_PROMPT,
            &build_survey_prompt(&digests(50), &[], &[]),
        );
        let llm = ScriptedLlm::new(
            Some(budget),
            vec![
                cut_off(),
                Ok(r#"{"candidates":[{"key":"N1""#.into()),
                Ok(r#"{"candidates":[]}"#.into()),
            ],
        );
        let mut digests = digests(52);

        let (_, mut dropped) = survey(&llm, &mut digests, context(&[])).await.unwrap();

        dropped.sort_unstable();
        assert_eq!(dropped, (13..=52).collect::<Vec<_>>());
        assert_eq!(digests.len(), 12);
        let prompts = llm.prompts.lock().unwrap();
        for (prompt, last) in prompts.iter().zip([50, 25, 12]) {
            assert!(prompt.1.contains(&format!("- n: {last}\n")));
            assert!(!prompt.1.contains(&format!("- n: {}\n", last + 1)));
        }
    }

    #[tokio::test]
    async fn test_survey_gives_up_at_the_minimum() {
        for (count, calls) in [(12, 2), (10, 1), (4, 1)] {
            let llm = ScriptedLlm::new(None, vec![cut_off(), cut_off()]);
            let mut digests = digests(count);

            let error = survey(&llm, &mut digests, context(&[])).await.unwrap_err();

            assert!(matches!(error, AppError::InvalidLlmResponse(_)), "{error}");
            assert_eq!(llm.prompts.lock().unwrap().len(), calls);
            assert_eq!(
                digests.len(),
                count.min(MIN_DIGESTS),
                "最後に渡した分が残る"
            );
        }
    }

    #[tokio::test]
    async fn test_survey_halves_digests_on_timeout_without_resending() {
        let timeout = || Err(AppError::LlmTimeout("時間切れ".into()));
        let llm = ScriptedLlm::new(None, vec![timeout(), Ok(r#"{"candidates":[]}"#.into())]);
        let mut remaining = digests(40);
        let (_, dropped) = survey(&llm, &mut remaining, context(&[])).await.unwrap();
        assert_eq!(dropped, (21..=40).collect::<Vec<_>>());
        assert_eq!(remaining.len(), 20);
        assert_eq!(llm.prompts.lock().unwrap().len(), 2);

        let llm = ScriptedLlm::new(None, vec![timeout()]);
        let mut remaining = digests(MIN_DIGESTS);
        let error = survey(&llm, &mut remaining, context(&[]))
            .await
            .unwrap_err();
        assert!(matches!(error, AppError::LlmTimeout(_)), "{error}");
        assert_eq!(remaining.len(), MIN_DIGESTS);
    }

    #[tokio::test]
    async fn test_survey_does_not_halve_on_transient_failure() {
        let busy = || Err(AppError::LlmTransient("429".into()));
        let llm = ScriptedLlm::new(None, vec![busy(), busy(), busy()]);
        let mut digests = digests(40);

        let error = survey(&llm, &mut digests, context(&[])).await.unwrap_err();

        assert!(matches!(error, AppError::LlmTransient(_)), "{error}");
        assert_eq!(digests.len(), 40);
        assert_eq!(llm.prompts.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn test_place_chunk_returns_one_placement_per_digest() {
        let llm = ScriptedLlm::new(
            None,
            vec![Ok(r#"{"placements":[
                {"n":1,"to":"p1","confidence":0.8},
                {"n":2,"to":"N1","confidence":0.6}
            ]}"#
            .into())],
        );
        let placements = place_chunk(
            &llm,
            &digests(3),
            &ledger(&["N1"]),
            &[project("p1", "説明")],
        )
        .await
        .unwrap();
        let targets: Vec<_> = placements.into_iter().map(|p| p.target).collect();
        assert_eq!(
            targets,
            [
                Target::Project("p1".into()),
                Target::Candidate("N1".into()),
                Target::Undecided
            ]
        );
        assert_eq!(llm.prompts.lock().unwrap()[0].0, PLACE_SYSTEM_PROMPT);
    }

    #[tokio::test]
    async fn test_only_survey_generates_deliberately() {
        let llm = ScriptedLlm::new(
            None,
            vec![
                Ok(r#"{"threads":[]}"#.into()),
                Ok(r#"{"placements":[]}"#.into()),
                Ok(r#"{"candidates":[]}"#.into()),
            ],
        );
        read_chunk(&llm, &[thread(1)]).await.unwrap();
        place_chunk(&llm, &digests(1), &ledger(&[]), &[])
            .await
            .unwrap();
        assert_eq!(llm.deliberate_calls.load(Ordering::Relaxed), 0);

        survey(&llm, &mut digests(1), || Ok((vec![], vec![])))
            .await
            .unwrap();
        assert_eq!(llm.deliberate_calls.load(Ordering::Relaxed), 1);
    }
}
