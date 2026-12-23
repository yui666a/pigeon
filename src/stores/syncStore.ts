import { create } from "zustand";
import { listenTo } from "../api/events";
import type { SyncProgress } from "../types/events";
import { mailApi } from "../api/mailApi";
import { errorMessage, isReauthError } from "../api/errors";
import { useErrorStore } from "./errorStore";
import { useAccountStore } from "./accountStore";
import { getViewContext } from "../utils/viewingProject";
import { useMailStore } from "./mailStore";
import { notifyNewMail } from "../utils/notifyNewMail";
import { INBOX_FOLDER } from "../constants/folders";

interface SyncState {
  /** account_id -> 進行中の同期の数（同じアカウントの同期はバックエンドで直列に実行される） */
  syncingAccounts: Record<string, number>;
  /** account_id -> 再認証が必要か */
  reauthAccounts: Record<string, boolean>;
  syncProgress: SyncProgress | null;
  backfilling: boolean;
  backfillProgress: SyncProgress | null;
  /** account_id -> これ以上サーバーに古いメールが無いか（ボタン無効化の判定用） */
  backfillExhausted: Record<string, boolean>;
  /** notifyNewMail: IDLE の新着検知からの同期（取り込んだ新着をバックエンドが通知させる） */
  syncAccount: (accountId: string, notifyNewMail?: boolean) => Promise<number>;
  backfillAccount: (accountId: string, limit: number) => Promise<void>;
  initSyncListener: () => Promise<() => void>;
  initNewMailListener: () => Promise<() => void>;
  initReauthListener: () => Promise<() => void>;
  initBackfillListener: () => Promise<() => void>;
}

/** そのアカウントの同期が進行中か */
export function isSyncing(state: Pick<SyncState, "syncingAccounts">, accountId: string): boolean {
  return (state.syncingAccounts[accountId] ?? 0) > 0;
}

function addCount(counts: Record<string, number>, key: string, delta: number) {
  const next = (counts[key] ?? 0) + delta;
  if (next > 0) return { ...counts, [key]: next };
  return omitKey(counts, key);
}

function omitKey<T>(record: Record<string, T>, key: string): Record<string, T> {
  if (!(key in record)) return record;
  const { [key]: _removed, ...rest } = record;
  return rest;
}

/**
 * 取り込んだメールを一覧へ反映する。そのアカウントを表示中の場合だけ取り直し、
 * 別アカウント・案件ビュー・検索を見ているときに INBOX で上書きしない
 */
function refreshListsIfShowing(accountId: string): void {
  const view = getViewContext();
  if (view.accountId !== accountId) return;
  const mail = useMailStore.getState();
  if (view.viewMode === "threads") {
    void mail.fetchThreads(accountId, INBOX_FOLDER);
  }
  void mail.fetchUnclassified(accountId);
}

/**
 * 同期の後に未分類一覧を取り直す。進捗での取り直しで足りないのは、スレッド追従が
 * 同期の最後に走るため。スレッド一覧は ThreadList が同期の完了後に取り直す
 */
function refreshUnclassifiedIfShowing(accountId: string): void {
  if (getViewContext().accountId !== accountId) return;
  void useMailStore.getState().fetchUnclassified(accountId);
}

/** 再認証が必要な失敗は再ログインの案内に、それ以外はトーストにする */
function reportFailure(accountId: string, e: unknown): void {
  if (isReauthError(e)) markReauthRequired(accountId);
  else useErrorStore.getState().addError(errorMessage(e));
}

function markReauthRequired(accountId: string): void {
  useSyncStore.setState((state) => ({
    reauthAccounts: { ...state.reauthAccounts, [accountId]: true },
  }));
}

export const useSyncStore = create<SyncState>((set, get) => ({
  syncingAccounts: {},
  reauthAccounts: {},
  syncProgress: null,
  backfilling: false,
  backfillProgress: null,
  backfillExhausted: {},

  syncAccount: async (accountId, notifyNewMail = false) => {
    // 同期中でも捨てずに invoke する。バックエンドが進行中の同期への再実行要求に
    // まとめるため、同期中に届いた新着（IDLE）も取りこぼさない
    set((state) => ({
      syncingAccounts: addCount(state.syncingAccounts, accountId, 1),
    }));
    try {
      const count = await mailApi.syncAccount(accountId, notifyNewMail);
      set((state) => ({
        syncingAccounts: addCount(state.syncingAccounts, accountId, -1),
        reauthAccounts: omitKey(state.reauthAccounts, accountId),
        syncProgress: null,
      }));
      // 同期でフラグ再同期（他クライアントの既読変更）が反映されるため取り直す
      void useMailStore.getState().fetchUnreadCounts(accountId);
      if (count > 0) refreshUnclassifiedIfShowing(accountId);
      return count;
    } catch (e) {
      set((state) => ({
        syncingAccounts: addCount(state.syncingAccounts, accountId, -1),
        syncProgress: null,
      }));
      reportFailure(accountId, e);
      // 失敗でも省かないのは、失敗の前に取り込んだ分も追従しているため
      if (!isReauthError(e)) refreshUnclassifiedIfShowing(accountId);
      return 0;
    }
  },

  // ローカル最古メールより古いメールを、新しい→古いの順に limit 件まで遡って取得する
  // （バックログ項目8）。バックエンドの SyncLocks を通常同期と共有しているため多重実行は
  // 防がれるが、無駄な invoke を出さない前段ガードとして backfilling フラグも見る
  // （syncAccount と同型）
  backfillAccount: async (accountId, limit) => {
    if (get().backfilling) return;
    set({ backfilling: true });
    try {
      const outcome = await mailApi.backfillAccount(accountId, limit);
      set((state) => ({
        backfilling: false,
        backfillProgress: null,
        backfillExhausted: { ...state.backfillExhausted, [accountId]: outcome.exhausted },
      }));
      refreshListsIfShowing(accountId);
    } catch (e) {
      set({ backfilling: false, backfillProgress: null });
      reportFailure(accountId, e);
    }
  },

  initSyncListener: async () => {
    const unlisten = await listenTo("sync-progress", (event) => {
      const p = event.payload;
      set({ syncProgress: p });
      // 一覧への順次反映は500件ごと（=5バッチに1回）と完了時のみ。
      // 毎バッチのDB再読込を避ける
      if (p.done % 500 === 0 || p.done === p.total) refreshListsIfShowing(p.account_id);
    });
    return unlisten;
  },

  initBackfillListener: async () => {
    const unlisten = await listenTo("backfill-progress", (event) => {
      set({ backfillProgress: event.payload });
    });
    return unlisten;
  },

  // 新着の監視は再認証が必要になると止まる。知らせないと、新着が来ないことに気づけない
  initReauthListener: () =>
    listenTo("reauth-required", (event) => markReauthRequired(event.payload.account_id)),

  initNewMailListener: async () => {
    // バックエンドの IMAP IDLE 監視が新着を検知したら、既存の同期経路で取り込む。
    // 表示中アカウントと無関係に同期してよい（一覧への反映可否は sync-progress
    // リスナーが判断する）。同じアカウントの同期はバックエンドの SyncLocks が直列にする
    const unlistenDetected = await listenTo("new-mail-detected", (event) => {
      void get().syncAccount(event.payload.account_id, true);
    });
    // 通知は同期の戻り値ではなく、実際に取り込んだ件数をバックエンドから受けて出す。
    // 同期中に届いた新着は進行中の同期のもう 1 周で取り込まれ、呼び出し側には 0 が返るため
    const unlistenImported = await listenTo("new-mail-imported", (event) => {
      void notifyNewMail(event.payload.count, event.payload.account_id);
    });
    return () => {
      unlistenDetected();
      unlistenImported();
    };
  },
}));

// 再認証が済んだアカウントの再ログイン表示を下ろし、同期し直す。同期の完了を待って下ろさないのは、
// 溜まったメールの取得に何分もかかり、ログインに失敗したように見えるため。accountStore から
// 呼ばないのは、accountStore が本ストアを import すると循環し、先に accountStore を読み込んだとき
// 下の subscribe が未初期化の useAccountStore に触れてロードに失敗するため。
useAccountStore.subscribe((state, prev) => {
  if (state.oauthStatus !== "success" || prev.oauthStatus === "success") return;
  const accountId = prev.reauthAccountId;
  if (!accountId) return;
  useSyncStore.setState((s) => ({ reauthAccounts: omitKey(s.reauthAccounts, accountId) }));
  void useSyncStore.getState().syncAccount(accountId);
});
