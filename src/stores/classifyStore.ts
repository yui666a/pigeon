import { create } from "zustand";
import { listenTo } from "../api/events";
import { classifyApi } from "../api/classifyApi";
import { errorMessage } from "../api/errors";
import { useErrorStore } from "./errorStore";
import { useAccountStore } from "./accountStore";
import { useMailStore } from "./mailStore";
import { useProjectStore } from "./projectStore";
import type {
  ClassifyResponse,
} from "../types/classifier";

/**
 * バッチ分類の制御ストア。
 *
 * ループの本体はバックエンド（classify_batch）にあり、ここは
 * 「1 invoke → create 提案で停止したら承認/却下 → 再 invoke で再開」の
 * 薄い制御と進捗イベントの反映だけを持つ
 * （設計: docs/archive/specs/2026-07-13-classify-batch-backend-design.md）。
 */
interface ClassifyState {
  classifying: boolean;
  progress: { current: number; total: number } | null;
  pendingProposal: ClassifyResponse | null;
  // 内部: 実行中バッチのアカウント（再開・キャンセルの宛先）
  _accountId: string | null;

  classifyMail: (mailId: string) => Promise<void>;
  classifyAll: (accountId: string) => Promise<void>;
  cancelClassification: () => Promise<void>;
  approveNewProject: (
    mailId: string,
    projectName: string,
    description?: string,
    parentProjectId?: string,
  ) => Promise<void>;
  /** AI分類を確定する。projectId が現在と違えば「修正」として訂正が記録される */
  approveClassification: (mailId: string, projectId: string) => Promise<void>;
  rejectClassification: (mailId: string) => Promise<void>;
  /** classify-progress イベントの購読を張る */
  initProgressListener: () => Promise<() => void>;
}

export const useClassifyStore = create<ClassifyState>((set, get) => {
  // キャンセルのたびに進める世代。応答待ちの間にキャンセルされた invoke の
  // paused を捨てるために使う
  let generation = 0;

  // classify_batch を1回 invoke し、戻り値（次の停止点 or 完了）を状態に反映する
  const runBatch = async (accountId: string): Promise<void> => {
    const gen = generation;
    set({ classifying: true, pendingProposal: null, _accountId: accountId });
    try {
      const outcome = await classifyApi.classifyBatch(accountId);
      switch (outcome.status) {
        case "paused":
          // 古い世代の completed / cancelled / エラーは捨てない。キャンセル直後の
          // 再実行が already_running で待っている場合、古いバッチの終了を
          // 知らせるのはこの応答だけなので、捨てると表示が実行中のまま残る
          if (gen !== generation) return;
          // create 提案で停止。承認/却下を待つ（approve/reject が再開する）
          set({
            pendingProposal: outcome.proposal,
            progress: { current: outcome.done, total: outcome.total },
          });
          return;
        case "already_running":
          // 進行中のバッチに任せる（進捗はイベントで届く）
          return;
        default:
          // completed / cancelled
          if (outcome.status === "completed" && outcome.skipped > 0) {
            useErrorStore
              .getState()
              .addError(`${outcome.skipped}通は分類できませんでした（未分類のまま残っています）`);
          }
          set({
            classifying: false,
            progress: null,
            pendingProposal: null,
            _accountId: null,
          });
      }
    } catch (e) {
      useErrorStore.getState().addError(errorMessage(e));
      set({
        classifying: false,
        progress: null,
        pendingProposal: null,
        _accountId: null,
      });
    } finally {
      // キャンセルでは表示を先に畳むので、classifying の立ち下がりでの取り直しが
      // バッチの終了より前に済んでいて、終了後のスレッド追従が一覧に映らない。
      // 応答の種類で絞らないのは、キャンセルと競合して completed やエラーも返るため
      if (gen !== generation && useAccountStore.getState().selectedAccountId === accountId) {
        void useMailStore.getState().fetchUnclassified(accountId);
      }
    }
  };

  return {
    classifying: false,
    progress: null,
    pendingProposal: null,
    _accountId: null,

    classifyMail: async (mailId) => {
      try {
        await classifyApi.classifyMail(mailId);
      } catch (e) {
        useErrorStore.getState().addError(errorMessage(e));
      }
    },

    classifyAll: async (accountId) => {
      await runBatch(accountId);
    },

    cancelClassification: async () => {
      generation++;
      const accountId = get()._accountId;
      if (accountId) {
        try {
          await classifyApi.cancelClassification(accountId);
        } catch (e) {
          useErrorStore.getState().addError(errorMessage(e));
        }
      }
      // 実行中の invoke が返るのを待たず即座に表示を畳む
      //（バックエンドも応答待ちを打ち切ってバッチを破棄する）
      set({
        classifying: false,
        progress: null,
        pendingProposal: null,
        _accountId: null,
      });
    },

    approveNewProject: async (mailId, projectName, description, parentProjectId) => {
      try {
        const project = await classifyApi.approveNewProject(
          mailId,
          projectName,
          description,
          parentProjectId,
        );
        useProjectStore.getState().addProject(project);
      } catch (e) {
        // 承認に失敗しただけなので提案は残す（再試行できる）
        useErrorStore.getState().addError(errorMessage(e));
        return;
      }
      set({ pendingProposal: null });
      // 承認でメールが新案件へ移るため、未読バッジを取り直す
      const selectedAccountId = useAccountStore.getState().selectedAccountId;
      if (selectedAccountId) void useMailStore.getState().fetchUnreadCounts(selectedAccountId);
      const accountId = get()._accountId;
      if (accountId) await runBatch(accountId); // 新案件込みで続きから再開
    },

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

    rejectClassification: async (mailId) => {
      try {
        await classifyApi.rejectClassification(mailId);
      } catch (e) {
        useErrorStore.getState().addError(errorMessage(e));
      }
      set({ pendingProposal: null });
      const accountId = get()._accountId;
      if (accountId) await runBatch(accountId); // 却下メールはスキップして再開
    },

    initProgressListener: async () => {
      const unlisten = await listenTo(
        "classify-progress",
        (event) => {
          // 実行中バッチのアカウントの進捗のみ反映する
          const { _accountId, classifying } = get();
          if (classifying && _accountId === event.payload.account_id) {
            set({
              progress: {
                current: event.payload.current,
                total: event.payload.total,
              },
            });
            // 案件へ確定割り当てされたメールは未分類一覧から即座に消す
            // （バッチ完了を待たずに「移動した」ことが分かるように）
            if (event.payload.assigned_mail_id) {
              useMailStore
                .getState()
                .removeUnclassifiedMail(event.payload.assigned_mail_id);
            }
          }
        },
      );
      return unlisten;
    },
  };
});
