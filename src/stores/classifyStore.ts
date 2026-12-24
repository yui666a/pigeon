import { create } from "zustand";
import { listenTo } from "../api/events";
import { classifyApi } from "../api/classifyApi";
import { errorMessage } from "../api/errors";
import { useErrorStore } from "./errorStore";
import { useAccountStore } from "./accountStore";
import { useMailStore } from "./mailStore";
import { useProjectStore } from "./projectStore";
import type { CandidateApproval, ClassifyProgress, ClassifyResult } from "../types/classifier";

/**
 * 一括分類の実行と、新規案件の候補の確認を担うストア。
 *
 * 分類の本体はバックエンド（classify_batch）にあり、1 回の呼び出しで最後まで進む
 * （設計: docs/design/2026-12-25-mailbox-wide-classification-design.md）。
 */
interface ClassifyState {
  /** 一括分類の実行中か。同時に実行するのは、全アカウントを通して 1 つだけ */
  classifying: boolean;
  progress: ClassifyProgress | null;
  /** 直近の一括分類の結果（アカウント ID ごと） */
  results: Record<string, ClassifyResult>;
  /** 候補の承認か却下の応答待ち */
  reviewing: boolean;
  // 内部: 実行中の一括分類のアカウント
  _accountId: string | null;

  classifyAll: (accountId: string) => Promise<void>;
  cancelClassification: () => Promise<void>;
  approveCandidate: (
    accountId: string,
    candidateId: string,
    input: CandidateApproval,
  ) => Promise<void>;
  rejectCandidate: (accountId: string, candidateId: string) => Promise<void>;
  rejectAllCandidates: (accountId: string) => Promise<void>;
  /** AI分類を確定する。projectId が現在と違えば「修正」として訂正が記録される */
  approveClassification: (mailId: string, projectId: string) => Promise<void>;
  /** classify-progress イベントの購読を張る */
  initProgressListener: () => Promise<() => void>;
}

const IDLE = { classifying: false, progress: null, _accountId: null };

const isSelected = (accountId: string) =>
  useAccountStore.getState().selectedAccountId === accountId;

function withoutResult(
  results: Record<string, ClassifyResult>,
  accountId: string,
): Record<string, ClassifyResult> {
  const { [accountId]: _removed, ...rest } = results;
  return rest;
}

export const useClassifyStore = create<ClassifyState>((set, get) => {
  // 実行とキャンセルのたびに進める世代。キャンセルした実行の応答を見分ける
  let generation = 0;
  // 応答待ちの classify_batch（アカウント ID ごと）。キャンセルした実行も、応答が届くまで残る
  const invocations = new Map<string, Promise<void>>();

  const runBatch = async (accountId: string, run: number): Promise<void> => {
    try {
      const outcome = await classifyApi.classifyBatch(accountId);
      // already_running では表示を畳まない。進行中の分類の進捗がイベントで届く
      if (run !== generation || outcome.status === "already_running") return;
      if (outcome.status === "completed") {
        const result: ClassifyResult = {
          assigned: outcome.assigned,
          unclassified: outcome.unclassified,
          skippedThreads: outcome.skipped_threads,
          remainingThreads: outcome.remaining_threads,
          candidates: [...outcome.candidates].sort((a, b) => b.mails.length - a.mails.length),
        };
        set({ results: { ...get().results, [accountId]: result } });
      }
      set(IDLE);
    } catch (e) {
      useErrorStore.getState().addError(errorMessage(e));
      if (run === generation) set(IDLE);
    } finally {
      invocations.delete(accountId);
      // キャンセルでは表示を先に畳むので、classifying の立ち下がりでの取り直しが
      // 分類の終了より前に済んでいて、終了後のスレッド追従が一覧に映らない。
      // 応答の種類で絞らないのは、キャンセルと競合して completed やエラーも返るため
      if (run !== generation && isSelected(accountId)) {
        void useMailStore.getState().fetchUnclassified(accountId);
      }
      // 途中で終わった分類も、書き込み済みの割り当てで案件ごとの未読数が変わっている
      if (isSelected(accountId)) void useMailStore.getState().fetchUnreadCounts(accountId);
    }
  };

  // 候補の確認を 1 つずつ実行し、終わったら一覧と未読数を取り直す。
  // 画面から該当のメールを消すだけにしないのは、承認や却下の後のスレッド追従で
  // 動いたメールを画面側では判断できないため
  const review = async (accountId: string, action: () => Promise<void>): Promise<void> => {
    if (get().reviewing) return;
    set({ reviewing: true });
    try {
      await action();
    } catch (e) {
      useErrorStore.getState().addError(errorMessage(e));
    } finally {
      set({ reviewing: false });
    }
    if (isSelected(accountId)) {
      void useMailStore.getState().fetchUnclassified(accountId);
      void useMailStore.getState().fetchUnreadCounts(accountId);
    }
  };

  const removeCandidate = (accountId: string, candidateId: string) => {
    const result = get().results[accountId];
    if (!result) return;
    const candidates = result.candidates.filter((c) => c.candidate_id !== candidateId);
    set({ results: { ...get().results, [accountId]: { ...result, candidates } } });
  };

  const reject = async (accountId: string, candidateId: string) => {
    await classifyApi.rejectProjectCandidate(candidateId);
    removeCandidate(accountId, candidateId);
  };

  return {
    ...IDLE,
    results: {},
    reviewing: false,

    classifyAll: async (accountId) => {
      if (get().classifying) return;
      const run = ++generation;
      set({
        classifying: true,
        progress: null,
        _accountId: accountId,
        results: withoutResult(get().results, accountId),
      });
      // キャンセルした分類が終わる前に呼ぶと already_running が返り、新しい分類が始まらない
      const cancelled = invocations.get(accountId);
      if (cancelled) {
        await cancelled;
        if (run !== generation) return;
      }
      const invocation = runBatch(accountId, run);
      invocations.set(accountId, invocation);
      await invocation;
    },

    cancelClassification: async () => {
      const accountId = get()._accountId;
      generation++;
      // 中止の応答を待たない。バックエンドも LLM の応答待ちを打ち切る
      set(IDLE);
      if (!accountId) return;
      try {
        await classifyApi.cancelClassification(accountId);
      } catch (e) {
        useErrorStore.getState().addError(errorMessage(e));
      }
    },

    approveCandidate: (accountId, candidateId, input) =>
      review(accountId, async () => {
        const project = await classifyApi.approveProjectCandidate(candidateId, input);
        // 案件の一覧は表示中のアカウントのものなので、待つ間に切り替わっていたら加えない
        if (isSelected(accountId)) useProjectStore.getState().addProject(project);
        const approved = get().results[accountId]?.candidates.find(
          (c) => c.candidate_id === candidateId,
        );
        removeCandidate(accountId, candidateId);
        const mailIds = (approved?.mails ?? [])
          .map((m) => m.mail_id)
          .filter((id) => !input.excludedMailIds.includes(id));
        useMailStore.getState().onMailsMoved(mailIds, project.id);
      }),

    rejectCandidate: (accountId, candidateId) =>
      review(accountId, () => reject(accountId, candidateId)),

    rejectAllCandidates: (accountId) =>
      review(accountId, async () => {
        for (const { candidate_id } of get().results[accountId]?.candidates ?? []) {
          try {
            await reject(accountId, candidate_id);
          } catch (e) {
            useErrorStore.getState().addError(errorMessage(e));
          }
        }
      }),

    approveClassification: async (mailId, projectId) => {
      try {
        await classifyApi.approveClassification(mailId, projectId);
      } catch (e) {
        // 確定できていないので表示は変えない（⚠ を残して再試行できる）
        useErrorStore.getState().addError(errorMessage(e));
        return;
      }
      useMailStore.getState().applyAssignmentApproved(mailId, projectId);
    },

    initProgressListener: () =>
      listenTo("classify-progress", ({ payload }) => {
        const { _accountId, classifying } = get();
        if (!classifying || _accountId !== payload.account_id) return;
        const { phase, current, total } = payload;
        set({ progress: { phase, current, total } });
        // 完了を待たずに、割り当てたメールを未分類一覧から消す
        for (const mailId of payload.assigned_mail_ids) {
          useMailStore.getState().removeUnclassifiedMail(mailId);
        }
      }),
  };
});

// 一覧で動かしたメールを候補から外し、空になった候補を消す。残すと承認の通数が
// 実際と食い違い、空の候補は承認できないまま次の分類を妨げる
useMailStore.subscribe((state, prev) => {
  if (state.handledMailIds === prev.handledMailIds) return;
  const handled = new Set(state.handledMailIds);
  const { results } = useClassifyStore.getState();
  const next = Object.entries(results).map(([accountId, result]) => {
    const candidates = result.candidates
      .map((c) => ({ ...c, mails: c.mails.filter((m) => !handled.has(m.mail_id)) }))
      .filter((c) => c.mails.length > 0);
    return [accountId, { ...result, candidates }] as const;
  });
  useClassifyStore.setState({ results: Object.fromEntries(next) });
});

// 削除したアカウントは選べず、キャンセルのボタンを出せない。残すと、他のアカウントの分類も
// 始められなくなる
useAccountStore.subscribe((state, prev) => {
  const { _accountId, cancelClassification } = useClassifyStore.getState();
  const has = (accounts: typeof state.accounts) => accounts.some((a) => a.id === _accountId);
  if (has(prev.accounts) && !has(state.accounts)) void cancelClassification();
});

// 確認する候補の無い結果は、そのアカウントを離れたら消す。候補が残る結果を消さないのは、
// 候補を確認する手段がこの画面にしか無いため
useAccountStore.subscribe((state, prev) => {
  const left = prev.selectedAccountId;
  if (!left || left === state.selectedAccountId) return;
  const { results } = useClassifyStore.getState();
  if (results[left]?.candidates.length === 0) {
    useClassifyStore.setState({ results: withoutResult(results, left) });
  }
});
