//! 利用者の確認を待つ、新規案件の候補の保管。

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::error::AppError;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CandidateMail {
    pub mail_id: String,
    pub subject: String,
    pub from_addr: String,
    pub date: String,
    pub uncertain: bool,
}

/// 新規案件の候補。画面へそのまま返す。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectCandidate {
    pub candidate_id: String,
    pub name: String,
    /// 説明と見分け方
    pub description: String,
    pub parent_project_id: Option<String>,
    /// 新しい順
    pub mails: Vec<CandidateMail>,
}

/// アカウントごとの候補。
///
/// 割り当てが決まったメールは `remove` で外す。外し忘れると、振り分け済みのメールが
/// 候補の一覧に残る。DB には保存しない。再起動で消えてもメールは未分類のままなので、
/// もう一度分類すればよい。
///
/// DB ロックと両方要るときは、DB ロックを先に取る（`with_conn` の中から呼ぶ）。
/// このロックはメソッドの中で放すので、逆順にはならない。
#[derive(Default)]
pub struct PendingClassifications(Mutex<HashMap<String, Vec<ProjectCandidate>>>);

impl PendingClassifications {
    pub fn new() -> Self {
        Self::default()
    }

    /// アカウントの候補を置き換える。
    pub fn replace(
        &self,
        account_id: &str,
        candidates: Vec<ProjectCandidate>,
    ) -> Result<(), AppError> {
        let mut map = self.0.lock().map_err(AppError::lock_err)?;
        map.insert(account_id.to_string(), candidates);
        Ok(())
    }

    /// 候補と、その持ち主のアカウント ID を返す。
    pub fn get(&self, candidate_id: &str) -> Result<Option<(String, ProjectCandidate)>, AppError> {
        let map = self.0.lock().map_err(AppError::lock_err)?;
        Ok(map.iter().find_map(|(account_id, candidates)| {
            candidates
                .iter()
                .find(|c| c.candidate_id == candidate_id)
                .map(|c| (account_id.clone(), c.clone()))
        }))
    }

    /// 候補を消す（無ければ何もしない）。
    pub fn remove_candidate(&self, candidate_id: &str) -> Result<(), AppError> {
        let mut map = self.0.lock().map_err(AppError::lock_err)?;
        for candidates in map.values_mut() {
            candidates.retain(|c| c.candidate_id != candidate_id);
        }
        Ok(())
    }

    /// メールを候補から外す。空になった候補は消す。
    pub fn remove(&self, mail_id: &str) -> Result<(), AppError> {
        let mut map = self.0.lock().map_err(AppError::lock_err)?;
        for candidates in map.values_mut() {
            for candidate in candidates.iter_mut() {
                candidate.mails.retain(|m| m.mail_id != mail_id);
            }
            candidates.retain(|c| !c.mails.is_empty());
        }
        Ok(())
    }

    /// アカウントの候補に載っている全メールの ID。
    pub fn mail_ids(&self, account_id: &str) -> Result<HashSet<String>, AppError> {
        let map = self.0.lock().map_err(AppError::lock_err)?;
        Ok(map
            .get(account_id)
            .into_iter()
            .flatten()
            .flat_map(|c| &c.mails)
            .map(|m| m.mail_id.clone())
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::project_candidate;

    fn pending_with(candidates: Vec<ProjectCandidate>) -> PendingClassifications {
        let pending = PendingClassifications::new();
        pending.replace("acc1", candidates).unwrap();
        pending
    }

    #[test]
    fn test_remove_drops_mail_and_empty_candidate() {
        let pending = pending_with(vec![
            project_candidate("c1", &["m1", "m2"]),
            project_candidate("c2", &["m3"]),
        ]);

        pending.remove("m1").unwrap();
        let (_, c1) = pending.get("c1").unwrap().unwrap();
        assert_eq!(c1.mails.len(), 1);
        assert_eq!(c1.mails[0].mail_id, "m2");

        pending.remove("m2").unwrap();
        assert!(pending.get("c1").unwrap().is_none());
        assert!(pending.get("c2").unwrap().is_some());
    }

    #[test]
    fn test_replace_and_mail_ids_are_per_account() {
        let pending = pending_with(vec![project_candidate("c1", &["m1"])]);
        pending
            .replace("acc2", vec![project_candidate("c2", &["m2"])])
            .unwrap();

        pending
            .replace("acc1", vec![project_candidate("c3", &["m3"])])
            .unwrap();

        assert!(pending.get("c1").unwrap().is_none());
        assert_eq!(pending.get("c2").unwrap().unwrap().0, "acc2");
        assert_eq!(
            pending.mail_ids("acc1").unwrap(),
            HashSet::from(["m3".to_string()])
        );
    }

    #[test]
    fn test_remove_candidate_leaves_the_others() {
        let pending = pending_with(vec![
            project_candidate("c1", &["m1"]),
            project_candidate("c2", &["m2"]),
        ]);

        pending.remove_candidate("c1").unwrap();

        assert!(pending.get("c1").unwrap().is_none());
        assert!(pending.get("c2").unwrap().is_some());
    }
}
