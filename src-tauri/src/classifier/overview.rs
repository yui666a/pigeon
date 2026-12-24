use crate::classifier::parse::extract_json;
use crate::classifier::service::{
    sanitize_proposed_text, PROPOSED_DESCRIPTION_MAX_CHARS, PROPOSED_NAME_MAX_CHARS,
};
use crate::error::AppError;
use crate::models::classifier::MailSummary;
use serde_json::Value;
use std::collections::HashSet;

pub const MAX_CANDIDATES: usize = 20;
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
}
