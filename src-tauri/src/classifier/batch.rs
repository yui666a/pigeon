//! 未分類メール全体を見渡す一括分類。段階ごとの LLM の呼び出しは `overview` にあり、
//! ここでは対象の選択、書き込み、失敗とキャンセルの扱いを受け持つ。
//!
//! 設計: docs/design/2026-12-25-mailbox-wide-classification-design.md

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use rusqlite::Connection;
use tokio::sync::Notify;

use crate::classifier::candidates::{CandidateMail, PendingClassifications, ProjectCandidate};
use crate::classifier::overview::{
    chunk_digests, chunk_threads, place_chunk, read_chunk, survey, Ledger, LedgerCandidate,
    Placement, Target, ThreadDigest, ThreadInput,
};
use crate::classifier::project_summaries::build_project_summaries;
use crate::classifier::service::{
    apply_result, validate_parent_project, CONFIDENCE_AUTO_ASSIGN, CONFIDENCE_UNCERTAIN,
    CORRECTION_HISTORY_LIMIT, PROPOSED_DESCRIPTION_MAX_CHARS,
};
use crate::classifier::thread_follow::follow_threads;
use crate::classifier::LlmClassifier;
use crate::db::{assignments, mails};
use crate::error::AppError;
use crate::models::classifier::{
    ClassifyAction, ClassifyBatchOutcome, ClassifyPhase, ClassifyProgress, ClassifyResult,
    MailSummary, ProjectSummary,
};
use crate::state::DbState;
use crate::threading::ThreadMailMeta;

const MAX_THREADS: usize = 200;

/// 読む・振り分けるの 1 回分を、続けて飛ばしてよい回数。達したら中断する。
const MAX_CONSECUTIVE_FAILURES: usize = 3;

/// 一括分類の実行状態（アカウント単位）。Tauri State として管理する。
#[derive(Default)]
pub struct ClassifyBatches {
    /// 実行中のアカウントと、キャンセルの合図
    running: Mutex<HashMap<String, Arc<Notify>>>,
    /// 次の実行で後ろへ回すメール。対象の順序にしか使わないので永続化しない
    deferred: Mutex<HashMap<String, DeferredMails>>,
}

#[derive(Default)]
struct DeferredMails {
    /// 対象を選んだ回数
    run: u64,
    /// メール ID と、後ろへ回したときの `run`
    mails: HashMap<String, u64>,
}

impl ClassifyBatches {
    pub fn new() -> Self {
        Self::default()
    }

    /// 実行を始める。同じアカウントの実行中なら None。
    fn begin<'a>(&'a self, account_id: &'a str) -> Result<Option<RunningBatch<'a>>, AppError> {
        let mut running = self.running.lock().map_err(AppError::lock_err)?;
        if running.contains_key(account_id) {
            return Ok(None);
        }
        let cancelled = Arc::new(Notify::new());
        running.insert(account_id.to_string(), Arc::clone(&cancelled));
        Ok(Some(RunningBatch {
            batches: self,
            account_id,
            cancelled,
        }))
    }

    /// 実行中の一括分類を、LLM の応答待ちの途中でも止める。実行中でなければ何もしない。
    pub fn cancel(&self, account_id: &str) -> Result<(), AppError> {
        let running = self.running.lock().map_err(AppError::lock_err)?;
        if let Some(cancelled) = running.get(account_id) {
            cancelled.notify_one();
        }
        Ok(())
    }

    /// 次の実行で後ろへ回すメールを加える。
    pub fn defer(
        &self,
        account_id: &str,
        mail_ids: impl IntoIterator<Item = String>,
    ) -> Result<(), AppError> {
        let mut deferred = self.deferred.lock().map_err(AppError::lock_err)?;
        let deferred = deferred.entry(account_id.to_string()).or_default();
        let run = deferred.run;
        deferred
            .mails
            .extend(mail_ids.into_iter().map(|id| (id, run)));
        Ok(())
    }

    /// 新しい順の `threads`（未分類のスレッドすべて）を、対象にする順へ並べ替える。
    /// 後ろへ回していないスレッドを先に、残りは後ろへ回したのが古い順に置く。
    /// 後ろへ回したかどうかだけで分けないのは、すべてのスレッドを回し終えた後に、
    /// 新しいスレッドばかりを選び続けるのを防ぐため。
    /// 最新のメールだけで決めるのは、返信が届いたスレッドを前に戻すため。
    ///
    /// 後ろへ回していないスレッドの数を返す。並べ替えの後は、先頭からこの数だけが
    /// まだ読んでいないスレッドになる。
    fn order_for_new_run(
        &self,
        account_id: &str,
        threads: &mut [Vec<String>],
    ) -> Result<usize, AppError> {
        let mut deferred = self.deferred.lock().map_err(AppError::lock_err)?;
        let deferred = deferred.entry(account_id.to_string()).or_default();
        deferred.run += 1;
        let unclassified: HashSet<&String> = threads.iter().flatten().collect();
        deferred.mails.retain(|id, _| unclassified.contains(id));
        // None は Some より前に並ぶ
        let deferred_in = |ids: &Vec<String>| ids.last().and_then(|id| deferred.mails.get(id));
        threads.sort_by_key(|ids| deferred_in(ids).copied());
        Ok(threads.partition_point(|ids| deferred_in(ids).is_none()))
    }
}

/// 実行中の印。panic や Future の破棄で抜けても消えるように Drop で消す。
/// 残ると、再起動するまで AlreadyRunning を返し続ける。
struct RunningBatch<'a> {
    batches: &'a ClassifyBatches,
    account_id: &'a str,
    cancelled: Arc<Notify>,
}

impl Drop for RunningBatch<'_> {
    fn drop(&mut self) {
        self.batches
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(self.account_id);
    }
}

/// 未分類メールを新しい順に最大 `MAX_THREADS` スレッド読み、全体を見渡して振り分ける。
///
/// 既存の案件への割り当ては `PLACE_CHUNK` スレッドごとに書き込み、新規案件の候補は
/// 最後にまとめて `pending` へ置く。完了したときのスレッド追従はここで済ませる。
/// キャンセルと失敗のときは、呼び出し元が追従を行う。
pub async fn classify_batch(
    db: &DbState,
    classifier: &dyn LlmClassifier,
    pending: &PendingClassifications,
    batches: &ClassifyBatches,
    account_id: &str,
    on_progress: impl Fn(ClassifyProgress),
) -> Result<ClassifyBatchOutcome, AppError> {
    let Some(running) = batches.begin(account_id)? else {
        return Ok(ClassifyBatchOutcome::AlreadyRunning);
    };
    let run = BatchRun {
        db,
        classifier,
        pending,
        batches,
        account_id,
        on_progress,
    };
    // 書き込みは await をまたがないので、待ちの途中で落としても中途半端な状態は残らない
    tokio::select! {
        biased;
        outcome = run.run() => outcome,
        () = running.cancelled.notified() => Ok(ClassifyBatchOutcome::Cancelled),
    }
}

/// 対象のスレッド。値は未分類メールで、古い順。
type Threads = HashMap<usize, Vec<ThreadMailMeta>>;

struct Selection {
    threads: Threads,
    /// 新しい順。後ろへ回すスレッドは末尾
    inputs: Vec<ThreadInput>,
    /// まだ読んでいないスレッドの数。対象にしなかったものを含む。
    /// 番号がこれ以下のスレッドが、まだ読んでいないもの
    unread: usize,
}

#[derive(Default)]
struct Tally {
    placed_threads: usize,
    skipped_threads: usize,
    consecutive_failures: usize,
}

/// 候補の番号（`LedgerCandidate::key`）ごとのメール。
type CandidateMails = HashMap<String, Vec<CandidateMail>>;

struct BatchRun<'a, F> {
    db: &'a DbState,
    classifier: &'a dyn LlmClassifier,
    pending: &'a PendingClassifications,
    batches: &'a ClassifyBatches,
    account_id: &'a str,
    on_progress: F,
}

impl<F: Fn(ClassifyProgress)> BatchRun<'_, F> {
    async fn run(&self) -> Result<ClassifyBatchOutcome, AppError> {
        self.discard_previous_candidates()?;
        let Selection {
            mut threads,
            inputs,
            unread,
        } = self.select_threads()?;
        // 前の実行で読んだスレッドは残りに数えない。数えると、すべて読み終えた後も
        // 続きがあるように見え、費用のかかる実行を繰り返させる
        let mut remaining = unread.saturating_sub(MAX_THREADS);
        let mut tally = Tally::default();
        let mut candidates = Vec::new();
        let mut candidate_mails = CandidateMails::new();

        if !threads.is_empty() {
            self.classifier.health_check().await?;
            let mut digests = self.read(inputs, &threads, &mut tally).await?;
            if !digests.is_empty() {
                let (ledger, dropped) = self.survey(&mut digests, &threads).await?;
                for number in &dropped {
                    threads.remove(number);
                }
                remaining += dropped.iter().filter(|&&number| number <= unread).count();
                candidate_mails = self.place(digests, &ledger, &threads, &mut tally).await?;
                candidates = ledger.candidates;
            }
        }
        self.complete(
            &threads,
            candidates,
            candidate_mails,
            tally.skipped_threads,
            remaining,
        )
    }

    fn discard_previous_candidates(&self) -> Result<(), AppError> {
        self.batches
            .defer(self.account_id, self.pending.mail_ids(self.account_id)?)?;
        self.pending.replace(self.account_id, Vec::new())
    }

    fn select_threads(&self) -> Result<Selection, AppError> {
        self.db.with_conn(|conn| {
            let metas = assignments::get_unclassified_thread_metas(conn, self.account_id)?;
            let mut groups = mails::group_mail_ids_into_threads(&metas);
            let unread = self
                .batches
                .order_for_new_run(self.account_id, &mut groups)?;
            groups.truncate(MAX_THREADS);

            let mut metas_by_id: HashMap<String, ThreadMailMeta> =
                metas.into_iter().map(|m| (m.id.clone(), m)).collect();
            let selected: Vec<(usize, Vec<ThreadMailMeta>)> = groups
                .iter()
                .map(|ids| ids.iter().filter_map(|id| metas_by_id.remove(id)).collect())
                .enumerate()
                .map(|(index, mails)| (index + 1, mails))
                .collect();

            let shown_ids: Vec<String> = selected
                .iter()
                .flat_map(|(_, mails)| representatives(mails))
                .map(|mail| mail.id.clone())
                .collect();
            let mut summaries: HashMap<String, MailSummary> =
                assignments::get_unclassified_mails_by_ids(conn, &shown_ids)?
                    .iter()
                    .map(|mail| (mail.id.clone(), MailSummary::from_mail(mail)))
                    .collect();
            let inputs = selected
                .iter()
                .map(|(number, mails)| ThreadInput {
                    number: *number,
                    mails: representatives(mails)
                        .filter_map(|mail| summaries.remove(&mail.id))
                        .collect(),
                })
                .collect();
            Ok(Selection {
                threads: selected.into_iter().collect(),
                inputs,
                unread,
            })
        })
    }

    async fn read(
        &self,
        inputs: Vec<ThreadInput>,
        threads: &Threads,
        tally: &mut Tally,
    ) -> Result<Vec<ThreadDigest>, AppError> {
        let total = inputs.len();
        self.report(ClassifyPhase::Reading, 0, total, Vec::new());
        let mut digests = Vec::new();
        let mut current = 0;
        for chunk in chunk_threads(inputs, self.classifier.input_char_budget()) {
            match read_chunk(self.classifier, &chunk).await {
                Ok(read) => {
                    tally.consecutive_failures = 0;
                    digests.extend(read);
                }
                Err(e) => {
                    let numbers: Vec<usize> = chunk.iter().map(|t| t.number).collect();
                    self.skip_chunk(e, &numbers, threads, tally)?;
                }
            }
            current += chunk.len();
            self.report(ClassifyPhase::Reading, current, total, Vec::new());
        }
        Ok(digests)
    }

    async fn survey(
        &self,
        digests: &mut Vec<ThreadDigest>,
        threads: &Threads,
    ) -> Result<(Ledger, Vec<usize>), AppError> {
        self.report(ClassifyPhase::Surveying, 0, digests.len(), Vec::new());
        let surveyed = survey(self.classifier, digests, || {
            let corrections = self.db.with_conn(|conn| {
                assignments::get_recent_corrections(conn, self.account_id, CORRECTION_HISTORY_LIMIT)
            })?;
            Ok((self.project_summaries()?, corrections))
        })
        .await;
        // 後ろへ回さないと、次の実行も同じスレッドを読み直して同じ所で失敗する
        if matches!(
            surveyed,
            Err(AppError::InvalidLlmResponse(_) | AppError::LlmTimeout(_))
        ) {
            let numbers: Vec<usize> = digests.iter().map(|d| d.number).collect();
            self.defer_threads(&numbers, threads)?;
        }
        surveyed
    }

    fn project_summaries(&self) -> Result<Vec<ProjectSummary>, AppError> {
        self.db.with_conn(|conn| {
            build_project_summaries(conn, self.account_id, self.classifier.is_cloud())
        })
    }

    async fn place(
        &self,
        digests: Vec<ThreadDigest>,
        ledger: &Ledger,
        threads: &Threads,
        tally: &mut Tally,
    ) -> Result<CandidateMails, AppError> {
        let total = digests.len();
        self.report(ClassifyPhase::Placing, 0, total, Vec::new());
        let budget = self.classifier.input_char_budget();
        let mut candidate_mails = CandidateMails::new();
        let mut current = 0;
        for chunk in chunk_digests(digests, ledger, &self.project_summaries()?, budget) {
            let mut assigned = Vec::new();
            // 最初に読んだものを使い回さない。実行中に送信の許可を取り消した
            // コンテキストそのものや、アーカイブした案件を送り続けることになるため。
            // 台帳は作り直さない（ADR 0002 §7）
            let projects = self.project_summaries()?;
            match place_chunk(self.classifier, &chunk, ledger, &projects).await {
                Ok(placements) => {
                    tally.consecutive_failures = 0;
                    tally.placed_threads += chunk.len();
                    assigned =
                        self.apply_placements(&placements, ledger, threads, &mut candidate_mails)?;
                }
                Err(e) => {
                    let numbers: Vec<usize> = chunk.iter().map(|d| d.number).collect();
                    self.skip_chunk(e, &numbers, threads, tally)?;
                }
            }
            current += chunk.len();
            self.report(ClassifyPhase::Placing, current, total, assigned);
        }
        Ok(candidate_mails)
    }

    /// 既存の案件への割り当てを書き込み、割り当てたメールの ID を返す。
    /// 候補に入るスレッドは `candidate_mails` に加え、行き先の無いスレッドは後ろへ回す。
    fn apply_placements(
        &self,
        placements: &[Placement],
        ledger: &Ledger,
        threads: &Threads,
        candidate_mails: &mut CandidateMails,
    ) -> Result<Vec<String>, AppError> {
        let model_id = self.classifier.model_id();
        let mut assigned = Vec::new();
        let mut undecided = Vec::new();
        self.db.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            for placement in placements {
                let Some(mails) = threads.get(&placement.number) else {
                    continue;
                };
                let result = placement_result(placement, ledger);
                let mut has_destination = false;
                // 割り当てるのは LLM に見せたメールだけ。スレッドの残りまで入れると、
                // 返信を装った部外者のメールが確認なしに案件へ入る
                for mail in representatives(mails) {
                    let applied =
                        apply_result(&tx, self.pending, &mail.id, result.clone(), Some(&model_id))?;
                    if matches!(applied.action, ClassifyAction::Assign { .. }) {
                        assigned.push(mail.id.clone());
                        has_destination = true;
                    }
                }
                if let Target::Candidate(key) = &placement.target {
                    if placement.confidence >= CONFIDENCE_UNCERTAIN {
                        let uncertain = placement.confidence < CONFIDENCE_AUTO_ASSIGN;
                        candidate_mails
                            .entry(key.clone())
                            .or_default()
                            .extend(mails.iter().map(|mail| candidate_mail(mail, uncertain)));
                        has_destination = true;
                    }
                }
                if !has_destination {
                    undecided.push(placement.number);
                }
            }
            Ok(tx.commit()?)
        })?;
        self.defer_threads(&undecided, threads)?;
        Ok(assigned)
    }

    /// 候補を置いてスレッド追従を行い、結果を数える。
    fn complete(
        &self,
        threads: &Threads,
        candidates: Vec<LedgerCandidate>,
        mut candidate_mails: CandidateMails,
        skipped_threads: usize,
        remaining_threads: usize,
    ) -> Result<ClassifyBatchOutcome, AppError> {
        // 1 つの DB ロックの中で行う。分けると、間に入ったスレッド追従が、
        // 候補に載せるメールを割り当ててしまう
        self.db.with_conn(|conn| {
            let unclassified = self.unclassified_ids(conn)?;
            let candidates: Vec<ProjectCandidate> = candidates
                .into_iter()
                .filter_map(|candidate| {
                    let mut mails = candidate_mails.remove(&candidate.key)?;
                    mails.retain(|mail| unclassified.contains(&mail.mail_id));
                    mails.sort_by(|a, b| b.date.cmp(&a.date));
                    (!mails.is_empty()).then(|| ProjectCandidate {
                        candidate_id: uuid::Uuid::new_v4().to_string(),
                        description: candidate_description(&candidate),
                        parent_project_id: validate_parent_project(
                            conn,
                            self.account_id,
                            candidate.parent_project_id.as_deref(),
                        ),
                        name: candidate.name,
                        mails,
                    })
                })
                .collect();
            self.pending.replace(self.account_id, candidates.clone())?;
            // 割り当ては確定済みなので、追従の失敗を一括分類の失敗にしない
            if let Err(e) = follow_threads(conn, self.pending, self.account_id) {
                eprintln!(
                    "[warn] thread follow failed for account {}: {e}",
                    self.account_id
                );
            }

            let assigned = assignments::get_assignment_map_by_account(conn, self.account_id)?;
            let mut unclassified = self.unclassified_ids(conn)?;
            for mail_id in self.pending.mail_ids(self.account_id)? {
                unclassified.remove(&mail_id);
            }
            let mail_ids = || threads.values().flatten().map(|mail| &mail.id);
            // 割り当てたスレッドに残ったメール（部外者のメールなど）も、次の実行の先頭に
            // 居座らせない
            let left: Vec<String> = mail_ids()
                .filter(|id| unclassified.contains(*id))
                .cloned()
                .collect();
            let unclassified = left.len();
            self.batches.defer(self.account_id, left)?;
            Ok(ClassifyBatchOutcome::Completed {
                assigned: mail_ids().filter(|id| assigned.contains_key(*id)).count(),
                unclassified,
                skipped_threads,
                remaining_threads,
                candidates,
            })
        })
    }

    fn unclassified_ids(&self, conn: &Connection) -> Result<HashSet<String>, AppError> {
        Ok(
            assignments::get_unclassified_mail_ids(conn, self.account_id)?
                .into_iter()
                .collect(),
        )
    }

    /// 1 回分の失敗を、そのスレッドだけの問題として飛ばす。
    /// 接続や認証の失敗と、続けて起きる失敗は、ほかの分も通らないので中断する。
    fn skip_chunk(
        &self,
        error: AppError,
        numbers: &[usize],
        threads: &Threads,
        tally: &mut Tally,
    ) -> Result<(), AppError> {
        if !matches!(
            error,
            AppError::LlmTransient(_) | AppError::LlmTimeout(_) | AppError::InvalidLlmResponse(_)
        ) {
            return Err(error);
        }
        eprintln!(
            "[warn] {} スレッドの分類を飛ばします: {error}",
            numbers.len()
        );
        self.defer_threads(numbers, threads)?;
        tally.skipped_threads += numbers.len();
        tally.consecutive_failures += 1;
        if tally.consecutive_failures < MAX_CONSECUTIVE_FAILURES {
            return Ok(());
        }
        Err(AppError::ClassificationAborted {
            processed: tally.placed_threads,
            skipped: tally.skipped_threads,
            reason: error.to_string(),
        })
    }

    fn defer_threads(&self, numbers: &[usize], threads: &Threads) -> Result<(), AppError> {
        let mail_ids = numbers
            .iter()
            .filter_map(|number| threads.get(number))
            .flatten()
            .map(|mail| mail.id.clone());
        self.batches.defer(self.account_id, mail_ids)
    }

    fn report(
        &self,
        phase: ClassifyPhase,
        current: usize,
        total: usize,
        assigned_mail_ids: Vec<String>,
    ) {
        (self.on_progress)(ClassifyProgress {
            phase,
            current,
            total,
            assigned_mail_ids,
        });
    }
}

/// LLM に見せる代表メール（最古と最新）。`mails` は古い順。
fn representatives(mails: &[ThreadMailMeta]) -> impl Iterator<Item = &ThreadMailMeta> {
    mails
        .first()
        .into_iter()
        .chain(mails.get(1..).and_then(<[_]>::last))
}

fn placement_result(placement: &Placement, ledger: &Ledger) -> ClassifyResult {
    let action = match &placement.target {
        Target::Project(id) => ClassifyAction::Assign {
            project_id: id.clone(),
        },
        Target::Candidate(key) => ledger.candidates.iter().find(|c| c.key == *key).map_or(
            ClassifyAction::Unclassified,
            |candidate| ClassifyAction::Create {
                project_name: candidate.name.clone(),
                description: candidate.description.clone(),
                parent_project_id: candidate.parent_project_id.clone(),
            },
        ),
        Target::Undecided => ClassifyAction::Unclassified,
    };
    ClassifyResult {
        action,
        confidence: placement.confidence,
        reason: placement.reason.clone(),
    }
}

fn candidate_mail(mail: &ThreadMailMeta, uncertain: bool) -> CandidateMail {
    CandidateMail {
        mail_id: mail.id.clone(),
        subject: mail.subject.clone(),
        from_addr: mail.from_addr.clone(),
        date: mail.date.clone(),
        uncertain,
    }
}

/// 説明と見分け方をつなぐ。収まらないときは説明を削る。見分け方は、承認した後の
/// 分類で手がかりになるため。
fn candidate_description(candidate: &LedgerCandidate) -> String {
    let how_to_tell = &candidate.how_to_tell;
    let room = PROPOSED_DESCRIPTION_MAX_CHARS.saturating_sub(how_to_tell.chars().count() + 1);
    let description: String = candidate.description.chars().take(room).collect();
    format!("{description} {how_to_tell}").trim().to_string()
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use futures::FutureExt;

    use super::*;
    use crate::classifier::overview::PLACE_CHUNK;
    use crate::classifier::overview_prompt::{
        PLACE_SYSTEM_PROMPT, READ_SYSTEM_PROMPT, SURVEY_SYSTEM_PROMPT,
    };
    use crate::classifier::TextGenerator;
    use crate::db::projects;
    use crate::state::SyncLocks;
    use crate::test_helpers::{assigned_project, make_mail, project_candidate, setup_db};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Call {
        Health,
        Read,
        Survey,
        Place,
    }

    enum Reply {
        Answer,
        Fail(AppError),
        /// 応答を返さない
        Hang,
    }

    fn broken() -> Reply {
        Reply::Fail(AppError::InvalidLlmResponse("途中切れ".into()))
    }

    fn timed_out() -> Reply {
        Reply::Fail(AppError::LlmTimeout("時間切れ".into()))
    }

    type PlaceFn<'a> = dyn Fn(&str) -> (&'static str, f64) + Send + Sync + 'a;

    /// 段階（system prompt）ごとに応答を返すスタブ。
    struct StageLlm<'a> {
        /// スレッドの最古のメールの件名から、行き先と確信度を決める
        place: Box<PlaceFn<'a>>,
        /// 応答の前に呼ばれる。2 つ目の引数は、その段階の何回目の呼び出しか（1 から）
        before: Box<dyn Fn(Call, usize) -> Reply + Send + Sync + 'a>,
        budget: Option<usize>,
        calls: Mutex<Vec<(Call, String)>>,
    }

    impl<'a> StageLlm<'a> {
        fn placing(place: impl Fn(&str) -> (&'static str, f64) + Send + Sync + 'a) -> Self {
            Self {
                place: Box::new(place),
                before: Box::new(|_, _| Reply::Answer),
                budget: None,
                calls: Mutex::default(),
            }
        }

        /// すべて「判断できない」と答える。
        fn undecided() -> Self {
            Self::placing(|_| ("", 0.0))
        }

        fn before(mut self, before: impl Fn(Call, usize) -> Reply + Send + Sync + 'a) -> Self {
            self.before = Box::new(before);
            self
        }

        async fn reply(&self, call: Call, prompt: &str) -> Result<(), AppError> {
            let nth = {
                let mut calls = self.calls.lock().unwrap();
                calls.push((call, prompt.to_string()));
                calls.iter().filter(|(c, _)| *c == call).count()
            };
            match (self.before)(call, nth) {
                Reply::Answer => Ok(()),
                Reply::Fail(e) => Err(e),
                Reply::Hang => std::future::pending().await,
            }
        }

        fn count(&self, call: Call) -> usize {
            let calls = self.calls.lock().unwrap();
            calls.iter().filter(|(c, _)| *c == call).count()
        }

        /// 読む段階で見せた件名（渡した順）。
        fn shown_subjects(&self) -> Vec<String> {
            let calls = self.calls.lock().unwrap();
            calls
                .iter()
                .filter(|(call, _)| *call == Call::Read)
                .flat_map(|(_, prompt)| prompt.lines())
                .filter_map(|line| line.strip_prefix("Subject: "))
                .map(str::to_string)
                .collect()
        }
    }

    #[async_trait]
    impl TextGenerator for StageLlm<'_> {
        async fn generate_text(&self, system: &str, user: &str) -> Result<String, AppError> {
            let call = match system {
                READ_SYSTEM_PROMPT => Call::Read,
                SURVEY_SYSTEM_PROMPT => Call::Survey,
                PLACE_SYSTEM_PROMPT => Call::Place,
                other => panic!("想定外の system prompt: {other}"),
            };
            self.reply(call, user).await?;
            let response = match call {
                Call::Read => serde_json::json!({ "threads": [] }),
                Call::Survey => serde_json::json!({ "candidates": [
                    { "key": "N1", "name": "夏祭り", "description": "会場の準備。",
                      "how_to_tell": "会場名で見分ける。", "parent_project_id": "p1" },
                    { "key": "N2", "name": "改装", "description": "", "how_to_tell": "" },
                ] }),
                _ => {
                    let mut placements = Vec::new();
                    let mut number = 0;
                    for line in user.lines() {
                        if let Some(n) = line.strip_prefix("- n: ") {
                            number = n.parse().unwrap();
                        } else if let Some(subject) = line.strip_prefix("  Subject: ") {
                            let (to, confidence) = (self.place)(subject);
                            placements.push(serde_json::json!(
                                { "n": number, "to": to, "confidence": confidence }
                            ));
                        }
                    }
                    serde_json::json!({ "placements": placements })
                }
            };
            Ok(response.to_string())
        }
    }

    #[async_trait]
    impl LlmClassifier for StageLlm<'_> {
        fn model_id(&self) -> String {
            "stub:test".into()
        }

        fn input_char_budget(&self) -> Option<usize> {
            self.budget
        }

        async fn health_check(&self) -> Result<(), AppError> {
            self.reply(Call::Health, "").await
        }
    }

    struct Fixture {
        db: DbState,
        pending: PendingClassifications,
        batches: ClassifyBatches,
    }

    impl Fixture {
        /// 案件 p1・p2 と、独立したスレッド `ids`（新しい順。件名は ID と同じ）がある DB。
        fn new(ids: &[&str]) -> Self {
            let conn = setup_db();
            for id in ["p1", "p2"] {
                projects::insert_project_with_id(&conn, id, "acc1", id, None, None, None).unwrap();
            }
            let f = Self {
                db: DbState::new(conn),
                pending: PendingClassifications::new(),
                batches: ClassifyBatches::new(),
            };
            for (index, id) in ids.iter().rev().enumerate() {
                f.add_mail(id, index, None);
            }
            f
        }

        /// 独立したスレッド t0（最新）〜 t{count-1} がある DB。
        fn with_threads(count: usize) -> Self {
            let ids: Vec<String> = (0..count).map(|i| format!("t{i}")).collect();
            Self::new(&ids.iter().map(String::as_str).collect::<Vec<_>>())
        }

        /// `minute` が大きいほど新しい。
        fn add_mail(&self, id: &str, minute: usize, reply_to: Option<&str>) {
            self.add_mail_from("sender@example.com", id, minute, reply_to);
        }

        fn add_mail_from(&self, from: &str, id: &str, minute: usize, reply_to: Option<&str>) {
            let date = format!("2026-07-13T{:02}:{:02}:00", minute / 60, minute % 60);
            let mut mail = make_mail(id, &format!("<{id}@ex.com>"), id, &date);
            mail.from_addr = from.into();
            mail.in_reply_to = reply_to.map(|parent| format!("<{parent}@ex.com>"));
            self.db
                .with_conn(|conn| mails::insert_mail(conn, &mail))
                .unwrap();
        }

        /// 部外者が 2 通目に割り込んだ 4 通のスレッド m1〜m4。
        fn with_four_mail_thread() -> Self {
            let f = Self::new(&[]);
            f.add_mail("m1", 1, None);
            f.add_mail_from("outsider@example.net", "m2", 2, Some("m1"));
            f.add_mail("m3", 3, Some("m1"));
            f.add_mail("m4", 4, Some("m1"));
            f
        }

        async fn run(&self, llm: &StageLlm<'_>) -> Result<ClassifyBatchOutcome, AppError> {
            self.run_reporting(llm, |_| {}).await
        }

        async fn run_reporting(
            &self,
            llm: &StageLlm<'_>,
            on_progress: impl Fn(ClassifyProgress),
        ) -> Result<ClassifyBatchOutcome, AppError> {
            let run = classify_batch(
                &self.db,
                llm,
                &self.pending,
                &self.batches,
                "acc1",
                on_progress,
            );
            tokio::time::timeout(std::time::Duration::from_secs(20), run)
                .await
                .expect("終わらない")
        }

        async fn complete(&self, llm: &StageLlm<'_>) -> Completed {
            completed(self.run(llm).await.unwrap())
        }

        async fn dispatch(&self, name: &str, input: serde_json::Value) {
            let locks = SyncLocks::new();
            let ctx =
                crate::context::Ctx::new_for_test(&self.db, &self.pending, &self.batches, &locks);
            let mut registry = crate::usecase::Registry::new();
            crate::usecase::cases::register_all(&mut registry);
            crate::usecase::dispatch(&registry, name, input, &ctx)
                .await
                .unwrap();
        }

        fn project_of(&self, mail_id: &str) -> Option<String> {
            self.db
                .with_conn(|conn| Ok(assigned_project(conn, mail_id)))
                .unwrap()
        }

        fn assigned_count(&self) -> usize {
            self.db
                .with_conn(|conn| assignments::get_assignment_map_by_account(conn, "acc1"))
                .unwrap()
                .len()
        }

        fn has_candidates(&self) -> bool {
            !self.pending.mail_ids("acc1").unwrap().is_empty()
        }
    }

    #[derive(Debug)]
    struct Completed {
        assigned: usize,
        unclassified: usize,
        skipped: usize,
        remaining: usize,
        candidates: Vec<ProjectCandidate>,
    }

    fn completed(outcome: ClassifyBatchOutcome) -> Completed {
        match outcome {
            ClassifyBatchOutcome::Completed {
                assigned,
                unclassified,
                skipped_threads,
                remaining_threads,
                candidates,
            } => Completed {
                assigned,
                unclassified,
                skipped: skipped_threads,
                remaining: remaining_threads,
                candidates,
            },
            other => panic!("完了していない: {other:?}"),
        }
    }

    fn mail_ids(candidate: &ProjectCandidate) -> Vec<&str> {
        candidate.mails.iter().map(|m| m.mail_id.as_str()).collect()
    }

    #[tokio::test]
    async fn test_batch_runs_to_the_end_and_returns_candidates() {
        let f = Fixture::new(&["a", "b", "c"]);
        let llm = StageLlm::placing(|subject| match subject {
            "a" => ("N1", 0.9),
            "b" => ("N2", 0.9),
            _ => ("p1", 0.9),
        });
        let progress = Mutex::new(Vec::new());

        let outcome = f
            .run_reporting(&llm, |p| {
                progress
                    .lock()
                    .unwrap()
                    .push((p.phase, p.current, p.total, p.assigned_mail_ids))
            })
            .await
            .unwrap();

        let done = completed(outcome);
        assert_eq!((done.assigned, done.unclassified), (1, 0));
        assert_eq!((done.skipped, done.remaining), (0, 0));
        assert_eq!(f.project_of("c").as_deref(), Some("p1"));
        let [summer, renovation] = &done.candidates[..] else {
            panic!("候補が 2 件ではない: {:?}", done.candidates);
        };
        assert_eq!(summer.name, "夏祭り");
        assert_eq!(summer.description, "会場の準備。 会場名で見分ける。");
        assert_eq!(summer.parent_project_id.as_deref(), Some("p1"));
        assert_eq!(mail_ids(summer), ["a"]);
        assert_eq!(renovation.parent_project_id, None);
        assert_eq!(mail_ids(renovation), ["b"]);
        let (owner, _) = f.pending.get(&summer.candidate_id).unwrap().unwrap();
        assert_eq!(owner, "acc1");
        for call in [Call::Health, Call::Read, Call::Survey, Call::Place] {
            assert_eq!(llm.count(call), 1, "{call:?}");
        }
        use ClassifyPhase::*;
        assert_eq!(
            *progress.lock().unwrap(),
            [
                (Reading, 0, 3, vec![]),
                (Reading, 3, 3, vec![]),
                (Surveying, 0, 3, vec![]),
                (Placing, 0, 3, vec![]),
                (Placing, 3, 3, vec!["c".to_string()]),
            ]
        );
    }

    #[tokio::test]
    async fn test_batch_applies_confidence_policy() {
        let f = Fixture::new(&["p7", "p5", "p3", "n7", "n5", "n3"]);
        let llm = StageLlm::placing(|subject| match subject {
            "p7" => ("p1", 0.7),
            "p5" => ("p1", 0.5),
            "p3" => ("p1", 0.3),
            "n7" => ("N1", 0.7),
            "n5" => ("N1", 0.5),
            _ => ("N1", 0.3),
        });

        let done = f.complete(&llm).await;

        for (id, confidence) in [("p7", Some(0.7)), ("p5", Some(0.5)), ("p3", None)] {
            let info =
                f.db.with_conn(|conn| assignments::get_assignment_info(conn, id))
                    .unwrap();
            assert_eq!(info.and_then(|(_, _, c)| c), confidence, "{id}");
        }
        let mails: Vec<_> = done.candidates[0]
            .mails
            .iter()
            .map(|m| (m.mail_id.as_str(), m.uncertain))
            .collect();
        assert_eq!(mails, [("n7", false), ("n5", true)]);
        assert_eq!((done.assigned, done.unclassified), (2, 2));
    }

    #[tokio::test]
    async fn test_batch_assigns_only_mails_shown_to_llm() {
        let f = Fixture::with_four_mail_thread();
        let llm = StageLlm::placing(|_| ("p1", 0.9));

        let done = f.complete(&llm).await;

        assert_eq!(llm.shown_subjects(), ["m1", "m4"]);
        assert_eq!(f.project_of("m1").as_deref(), Some("p1"));
        assert_eq!(f.project_of("m4").as_deref(), Some("p1"));
        assert_eq!(f.project_of("m2"), None, "部外者のメールは入れない");
        assert_eq!(
            f.project_of("m3").as_deref(),
            Some("p1"),
            "参加者のメールは追従する"
        );
        assert_eq!(
            (done.assigned, done.unclassified),
            (3, 1),
            "追従の後に数える"
        );
    }

    #[tokio::test]
    async fn test_batch_candidate_contains_whole_thread() {
        let f = Fixture::with_four_mail_thread();
        let llm = StageLlm::placing(|_| ("N1", 0.5));

        let done = f.complete(&llm).await;

        assert_eq!(mail_ids(&done.candidates[0]), ["m4", "m3", "m2", "m1"]);
        assert!(done.candidates[0].mails.iter().all(|m| m.uncertain));
        assert_eq!((done.assigned, done.unclassified), (0, 0));
    }

    #[tokio::test]
    async fn test_batch_drops_candidate_without_threads() {
        let f = Fixture::new(&["a"]);
        let done = f.complete(&StageLlm::placing(|_| ("N2", 0.9))).await;

        assert_eq!(done.candidates.len(), 1);
        assert_eq!(done.candidates[0].name, "改装");
    }

    #[tokio::test]
    async fn test_batch_limits_to_200_threads_and_continues() {
        let f = Fixture::with_threads(MAX_THREADS + 1);

        let done = f.complete(&StageLlm::undecided()).await;
        assert_eq!((done.remaining, done.unclassified), (1, MAX_THREADS));

        let llm = StageLlm::undecided();
        f.complete(&llm).await;
        assert_eq!(llm.shown_subjects()[..2], ["t200", "t0"]);
    }

    #[tokio::test]
    async fn test_batch_reaches_every_thread_when_all_stay_unclassified() {
        let count = MAX_THREADS + 50;
        let f = Fixture::with_threads(count);
        let mut runs = Vec::new();
        let mut remaining = Vec::new();
        for _ in 0..6 {
            let llm = StageLlm::undecided();
            remaining.push(f.complete(&llm).await.remaining);
            runs.push(llm.shown_subjects());
        }

        assert_eq!(remaining, [50, 0, 0, 0, 0, 0], "読んだものは残りに数えない");

        for (index, pair) in runs.windows(2).enumerate() {
            let read: HashSet<&String> = pair.iter().flatten().collect();
            assert_eq!(read.len(), count, "{} 回目と次の実行", index + 1);
        }
        assert_eq!(runs[1][0], "t200", "まだ読んでいない分が先");
        assert_eq!(runs[1][50], "t0");
        assert_eq!(runs[2][0], "t150", "後ろへ回したのが古い分が先");
        assert_eq!(runs[2][50], "t0", "同じ実行の中では新しい順");
    }

    #[tokio::test]
    async fn test_batch_forgets_deferred_mails_that_are_no_longer_unclassified() {
        let f = Fixture::new(&["a", "b"]);
        f.complete(&StageLlm::undecided()).await;
        f.db.with_conn(|conn| assignments::assign_mail(conn, "a", "p1", "user", Some(1.0)))
            .unwrap();

        f.complete(&StageLlm::undecided()).await;

        let deferred = f.batches.deferred.lock().unwrap();
        assert!(!deferred["acc1"].mails.contains_key("a"));
        assert!(deferred["acc1"].mails.contains_key("b"));
    }

    #[tokio::test]
    async fn test_batch_defers_undecided_and_rejected_threads() {
        let f = Fixture::new(&["undecided", "rejected", "unsure"]);
        let done = f
            .complete(&StageLlm::placing(|subject| match subject {
                "rejected" => ("N1", 0.9),
                "unsure" => ("N1", 0.3),
                _ => ("", 0.0),
            }))
            .await;
        f.dispatch(
            "reject_project_candidate",
            serde_json::json!({ "candidate_id": done.candidates[0].candidate_id }),
        )
        .await;
        f.add_mail("older", 0, None);

        let llm = StageLlm::undecided();
        f.complete(&llm).await;
        assert_eq!(
            llm.shown_subjects(),
            ["older", "undecided", "rejected", "unsure"]
        );

        f.add_mail("reply", 100, Some("unsure"));
        let llm = StageLlm::undecided();
        f.complete(&llm).await;
        assert_eq!(
            llm.shown_subjects()[..2],
            ["unsure", "reply"],
            "返信が届いたスレッドは前に戻る"
        );
    }

    #[tokio::test]
    async fn test_batch_defers_mails_left_in_assigned_threads() {
        let f = Fixture::with_four_mail_thread();
        f.complete(&StageLlm::placing(|_| ("p1", 0.9))).await;
        f.add_mail("older", 0, None);

        let llm = StageLlm::undecided();
        f.complete(&llm).await;

        assert_eq!(llm.shown_subjects(), ["older", "m2"]);
    }

    #[tokio::test]
    async fn test_batch_defers_mails_excluded_on_approval() {
        let f = Fixture::new(&["excluded", "included"]);
        let done = f.complete(&StageLlm::placing(|_| ("N1", 0.9))).await;
        f.dispatch(
            "approve_project_candidate",
            serde_json::json!({
                "candidate_id": done.candidates[0].candidate_id,
                "name": "夏祭り",
                "excluded_mail_ids": ["excluded"],
            }),
        )
        .await;
        f.add_mail("older", 0, None);

        let llm = StageLlm::undecided();
        f.complete(&llm).await;

        assert_eq!(llm.shown_subjects(), ["older", "excluded"]);
    }

    #[tokio::test]
    async fn test_batch_skips_failed_chunk() {
        for failing in [Call::Read, Call::Place] {
            let count = if failing == Call::Read { 11 } else { 41 };
            let f = Fixture::with_threads(count);
            let llm = StageLlm::placing(|_| ("p1", 0.9)).before(move |call, nth| {
                if call == failing && nth == 1 {
                    broken()
                } else {
                    Reply::Answer
                }
            });

            let done = f.complete(&llm).await;

            assert_eq!(done.skipped, count - 1, "{failing:?}");
            assert_eq!((done.assigned, done.unclassified), (1, count - 1));
            assert_eq!(done.remaining, 0);

            f.add_mail("older", 0, None);
            let llm = StageLlm::undecided();
            f.complete(&llm).await;
            assert_eq!(llm.shown_subjects()[0], "older", "飛ばした分は後ろへ回る");
        }
    }

    #[tokio::test]
    async fn test_batch_retries_transient_failure() {
        let f = Fixture::new(&["a"]);
        let llm = StageLlm::placing(|_| ("p1", 0.9)).before(|call, nth| {
            if call == Call::Read && nth < 3 {
                Reply::Fail(AppError::LlmTransient("429".into()))
            } else {
                Reply::Answer
            }
        });

        let done = f.complete(&llm).await;

        assert_eq!((done.assigned, done.skipped), (1, 0));
    }

    #[tokio::test]
    async fn test_batch_does_not_survey_when_nothing_was_read() {
        let f = Fixture::new(&["a"]);
        let llm = StageLlm::undecided().before(|call, _| match call {
            Call::Read => broken(),
            _ => Reply::Answer,
        });

        let done = f.complete(&llm).await;

        assert_eq!((done.skipped, done.unclassified), (1, 1));
        assert_eq!(llm.count(Call::Survey), 0);
    }

    #[tokio::test]
    async fn test_batch_aborts_after_three_consecutive_failures() {
        type Failing = fn(Call, usize) -> bool;
        // (スレッド数, 失敗する呼び出し, 振り分けた数, 飛ばした数)
        let cases: [(usize, Failing, usize, usize); 3] = [
            (40, |call, _| call == Call::Read, 0, 30),
            // 読む段階の終わりと振り分けの始まりの失敗は、続けて起きたものとして数える
            (
                30,
                |call, nth| call == Call::Place || (call == Call::Read && nth > 1),
                0,
                30,
            ),
            (160, |call, nth| call == Call::Place && nth > 1, 40, 120),
        ];
        for (count, failing, expected_processed, expected_skipped) in cases {
            let f = Fixture::with_threads(count);
            let llm = StageLlm::placing(|subject| match subject {
                "t0" => ("N1", 0.9),
                _ => ("p1", 0.9),
            })
            .before(move |call, nth| {
                if failing(call, nth) {
                    broken()
                } else {
                    Reply::Answer
                }
            });

            let error = f.run(&llm).await.unwrap_err();

            match &error {
                AppError::ClassificationAborted {
                    processed,
                    skipped,
                    reason,
                } => {
                    assert_eq!(
                        (*processed, *skipped),
                        (expected_processed, expected_skipped)
                    );
                    assert!(reason.contains("途中切れ"), "{reason}");
                }
                other => panic!("{other}"),
            }
            assert_eq!(
                f.assigned_count(),
                expected_processed.saturating_sub(1),
                "書き込み済みの割り当ては残る"
            );
            assert!(!f.has_candidates());
        }
    }

    #[tokio::test]
    async fn test_batch_stops_at_once_when_connection_fails() {
        for failing in [Call::Health, Call::Read, Call::Survey, Call::Place] {
            let f = Fixture::with_threads(PLACE_CHUNK + 1);
            let llm = StageLlm::undecided().before(move |call, _| {
                if call == failing {
                    Reply::Fail(AppError::OllamaConnection("refused".into()))
                } else {
                    Reply::Answer
                }
            });

            let error = f.run(&llm).await.unwrap_err();

            assert!(matches!(error, AppError::OllamaConnection(_)), "{error}");
            assert_eq!(llm.count(failing), 1);
            f.complete(&StageLlm::undecided()).await;
        }
    }

    #[tokio::test]
    async fn test_batch_survey_failure_writes_nothing() {
        let f = Fixture::new(&["a", "b"]);
        let llm = StageLlm::placing(|_| ("p1", 0.9)).before(|call, _| match call {
            Call::Survey => broken(),
            _ => Reply::Answer,
        });

        let error = f.run(&llm).await.unwrap_err();

        assert!(matches!(error, AppError::InvalidLlmResponse(_)), "{error}");
        assert_eq!(f.assigned_count(), 0);
        assert!(!f.has_candidates());
        assert_eq!(llm.count(Call::Place), 0);
    }

    #[tokio::test]
    async fn test_batch_continues_with_fewer_threads_when_survey_response_is_broken() {
        let f = Fixture::with_threads(25);
        let llm = StageLlm::undecided().before(|call, nth| match (call, nth) {
            (Call::Survey, 1) => broken(),
            _ => Reply::Answer,
        });

        let done = f.complete(&llm).await;

        assert_eq!((done.remaining, done.unclassified), (13, 12));
    }

    #[tokio::test]
    async fn test_batch_gets_past_threads_whose_survey_keeps_failing() {
        for fail in [broken, timed_out] {
            let f = Fixture::with_threads(12);
            let llm = StageLlm::undecided().before(|call, _| match call {
                Call::Survey => fail(),
                _ => Reply::Answer,
            });
            f.run(&llm).await.unwrap_err();
            assert_eq!(llm.count(Call::Survey), 2);

            let llm = StageLlm::undecided();
            f.complete(&llm).await;

            assert_eq!(llm.shown_subjects()[..3], ["t10", "t11", "t0"]);
        }
    }

    #[tokio::test]
    async fn test_batch_skips_chunk_that_keeps_timing_out() {
        let f = Fixture::with_threads(11);
        let llm = StageLlm::undecided().before(|call, nth| match (call, nth) {
            (Call::Read, 1..=3) => timed_out(),
            _ => Reply::Answer,
        });

        let done = f.complete(&llm).await;

        assert_eq!(done.skipped, 10);
        assert_eq!(llm.count(Call::Read), 4);
    }

    #[tokio::test]
    async fn test_batch_cancel_in_each_phase() {
        for (phase, nth_call, assigned) in [
            (Call::Health, 1, 0),
            (Call::Read, 2, 0),
            (Call::Survey, 1, 0),
            (Call::Place, 2, PLACE_CHUNK - 1),
        ] {
            let f = Fixture::with_threads(PLACE_CHUNK + 1);
            let llm = StageLlm::placing(|subject| match subject {
                "t0" => ("N1", 0.9),
                _ => ("p1", 0.9),
            })
            .before(|call, nth| {
                if (call, nth) == (phase, nth_call) {
                    f.batches.cancel("acc1").unwrap();
                    Reply::Hang
                } else {
                    Reply::Answer
                }
            });

            let outcome = f.run(&llm).await.unwrap();

            assert!(
                matches!(outcome, ClassifyBatchOutcome::Cancelled),
                "{phase:?}: {outcome:?}"
            );
            assert_eq!(f.assigned_count(), assigned, "{phase:?}");
            assert!(!f.has_candidates(), "{phase:?}");
            f.complete(&StageLlm::undecided()).await;
        }
    }

    #[test]
    fn test_cancel_without_running_batch_does_not_affect_the_next_run() {
        let batches = ClassifyBatches::new();
        batches.cancel("acc1").unwrap();

        let running = batches.begin("acc1").unwrap().unwrap();

        assert!(running.cancelled.notified().now_or_never().is_none());
    }

    #[tokio::test]
    async fn test_batch_does_not_overwrite_assignment_made_meanwhile() {
        let f = Fixture::new(&["a", "b", "c"]);
        let llm = StageLlm::placing(|subject| match subject {
            "a" => ("p1", 0.9),
            _ => ("N1", 0.9),
        })
        .before(|call, _| {
            if call == Call::Place {
                f.db.with_conn(|conn| {
                    for id in ["a", "b"] {
                        assignments::assign_mail(conn, id, "p2", "user", Some(1.0))?;
                    }
                    Ok(())
                })
                .unwrap();
            }
            Reply::Answer
        });

        let done = f.complete(&llm).await;

        assert_eq!(f.project_of("a").as_deref(), Some("p2"));
        assert_eq!(f.project_of("b").as_deref(), Some("p2"));
        assert_eq!(mail_ids(&done.candidates[0]), ["c"]);
    }

    /// 1 回目の `stage` の応答を待つ間に許可を取り消し、その段階の各プロンプトに
    /// コンテキストが入っていたかを返す。
    async fn context_sent_when_revoked_during(
        stage: Call,
        first_reply: fn() -> Reply,
    ) -> Vec<bool> {
        let f = Fixture::with_threads(PLACE_CHUNK + 1);
        let allow = |allowed| {
            f.db.with_conn(|conn| {
                crate::db::project_contexts::set_allow_cloud_context(conn, "p1", allowed)
            })
            .unwrap();
        };
        f.db.with_conn(|conn| {
            crate::db::project_contexts::upsert_generated(conn, "p1", "許可した資料の内容", "h1")
        })
        .unwrap();
        allow(true);
        let llm = StageLlm::undecided().before(|call, nth| {
            if (call, nth) == (stage, 1) {
                allow(false);
                return first_reply();
            }
            Reply::Answer
        });

        f.complete(&llm).await;

        let calls = llm.calls.lock().unwrap();
        calls
            .iter()
            .filter(|(call, _)| *call == stage)
            .map(|(_, prompt)| prompt.contains("許可した資料の内容"))
            .collect()
    }

    #[tokio::test]
    async fn test_batch_stops_sending_context_revoked_meanwhile() {
        let placing = context_sent_when_revoked_during(Call::Place, || Reply::Answer).await;
        assert_eq!(placing, [true, false]);

        let surveying = context_sent_when_revoked_during(Call::Survey, broken).await;
        assert_eq!(surveying, [true, false], "対象を減らしたやり直し");
    }

    #[tokio::test]
    async fn test_batch_without_unclassified_mails_does_not_call_llm() {
        let f = Fixture::new(&[]);
        let llm = StageLlm::undecided();

        let done = f.complete(&llm).await;

        assert_eq!((done.assigned, done.unclassified), (0, 0));
        assert!(llm.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_batch_replaces_previous_candidates() {
        let f = Fixture::new(&["a", "b"]);
        f.pending
            .replace("acc1", vec![project_candidate("old", &["a"])])
            .unwrap();
        let llm = StageLlm::placing(|_| ("N1", 0.9)).before(|call, _| {
            if call == Call::Health {
                assert!(!f.has_candidates(), "始めた時点で消える");
            }
            Reply::Answer
        });

        let done = f.complete(&llm).await;

        assert_eq!(
            llm.shown_subjects(),
            ["b", "a"],
            "前の候補のスレッドは後ろへ回る"
        );
        assert!(f.pending.get("old").unwrap().is_none());
        assert_eq!(mail_ids(&done.candidates[0]), ["a", "b"]);
    }

    #[tokio::test]
    async fn test_batch_rejects_second_run_while_running() {
        let f = Fixture::new(&["a"]);
        f.pending
            .replace("acc1", vec![project_candidate("c1", &["a"])])
            .unwrap();
        let _running = f.batches.begin("acc1").unwrap().unwrap();
        let llm = StageLlm::undecided();

        let outcome = f.run(&llm).await.unwrap();

        assert!(matches!(outcome, ClassifyBatchOutcome::AlreadyRunning));
        assert!(llm.calls.lock().unwrap().is_empty());
        assert!(f.has_candidates(), "実行中の側の候補に触れない");
        assert!(f.batches.begin("acc2").unwrap().is_some());
    }

    #[tokio::test]
    async fn test_batch_panic_does_not_leave_batch_running() {
        // async タスク内の panic でもプロセスは生き続ける
        let f = Fixture::new(&["a"]);
        let llm = StageLlm::undecided().before(|call, _| match call {
            Call::Read => panic!("スタブの panic"),
            _ => Reply::Answer,
        });

        let result = std::panic::AssertUnwindSafe(f.run(&llm))
            .catch_unwind()
            .await;

        assert!(result.is_err());
        f.complete(&StageLlm::undecided()).await;
    }

    #[tokio::test]
    async fn test_batch_logs_judgements() {
        let f = Fixture::with_four_mail_thread();
        f.add_mail("a", 10, None);
        f.add_mail("b", 9, None);
        let llm = StageLlm::placing(|subject| match subject {
            "m1" => ("N1", 0.9),
            "a" => ("p1", 0.9),
            _ => ("", 0.2),
        });

        f.complete(&llm).await;

        let rows: Vec<(String, String, bool, Option<String>)> =
            f.db.with_conn(|conn| {
                Ok(conn
                    .prepare(
                        "SELECT mail_id, action, persisted, proposed_name
                         FROM classification_log ORDER BY mail_id",
                    )?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .unwrap();
        let rows: Vec<_> = rows
            .iter()
            .map(|(id, action, persisted, name)| {
                (id.as_str(), action.as_str(), *persisted, name.as_deref())
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("a", "assign", true, None),
                ("b", "unclassified", false, None),
                ("m1", "create", false, Some("夏祭り")),
                ("m4", "create", false, Some("夏祭り")),
            ]
        );
    }

    #[tokio::test]
    async fn test_batch_counts_threads_that_do_not_fit_as_remaining() {
        let f = Fixture::with_threads(12);
        let llm = StageLlm {
            budget: Some(1),
            ..StageLlm::undecided()
        };

        let done = f.complete(&llm).await;

        assert_eq!((done.remaining, done.unclassified), (2, 10));
        assert_eq!(done.skipped, 0);
        let llm = StageLlm::undecided();
        f.complete(&llm).await;
        assert_eq!(
            llm.shown_subjects()[..3],
            ["t10", "t11", "t0"],
            "対象から外した分は後ろへ回さない"
        );

        let llm = StageLlm {
            budget: Some(1),
            ..StageLlm::undecided()
        };
        assert_eq!(
            f.complete(&llm).await.remaining,
            0,
            "前に読んだ分は数えない"
        );
    }

    #[test]
    fn test_candidate_description_keeps_how_to_tell() {
        let describe = |description: usize, how_to_tell: usize| {
            candidate_description(&LedgerCandidate {
                key: "N1".into(),
                name: "案件".into(),
                description: "説".repeat(description),
                how_to_tell: "見".repeat(how_to_tell),
                parent_project_id: None,
            })
        };
        assert_eq!(describe(2, 2), "説説 見見");
        assert_eq!(describe(2, 0), "説説");
        assert_eq!(describe(0, 2), "見見");
        let cut = describe(300, 100);
        assert_eq!(cut.chars().count(), PROPOSED_DESCRIPTION_MAX_CHARS);
        assert!(cut.ends_with(&"見".repeat(100)));
        assert_eq!(describe(300, 300), "見".repeat(300));
    }
}
