import { create } from "zustand";
import { listen } from "@tauri-apps/api/event";
import type { BulkResult, Mail, Thread, ThreadPage, UnreadCounts } from "../types/mail";
import type {
  MailAssignedEvent,
  NewMailEvent,
  NewMailImportedEvent,
  SyncProgress,
} from "../types/events";
import { mailApi } from "../api/mailApi";
import { errorMessage, isReauthError } from "../api/errors";
import { useErrorStore } from "./errorStore";
import { useAccountStore } from "./accountStore";
import { useProjectStore } from "./projectStore";
import { useUiStore } from "./uiStore";
import { buildProjectTree, collectSubtreeIds } from "./projectTree";
import { getViewingProjectId } from "../utils/viewingProject";
import { notifyNewMail } from "../utils/notifyNewMail";
import { INBOX_FOLDER } from "../constants/folders";
import { THREAD_PAGE_SIZE } from "../constants/paging";

interface MailState {
  threads: Thread[];
  selectedThread: Thread | null;
  selectedMail: Mail | null;
  /** account_id -> 進行中の同期の数（同じアカウントの同期はバックエンドで直列に実行される） */
  syncingAccounts: Record<string, number>;
  /** account_id -> 再認証が必要か */
  reauthAccounts: Record<string, boolean>;
  unclassifiedMails: Mail[];
  /** 未分類メールのスレッド表示用（unclassifiedMails と同一内容のスレッド版） */
  unclassifiedThreads: Thread[];
  syncProgress: SyncProgress | null;
  unreadCounts: UnreadCounts;
  backfilling: boolean;
  backfillProgress: SyncProgress | null;
  /** account_id -> これ以上サーバーに古いメールが無いか（ボタン無効化の判定用） */
  backfillExhausted: Record<string, boolean>;
  /** サーバ側にまだ後続スレッドがあるか（一覧の「もっと見る」の表示判定） */
  hasMoreThreads: boolean;
  /** 未分類一覧にまだ後続スレッドがあるか */
  hasMoreUnclassified: boolean;
  fetchThreads: (accountId: string, folder: string) => Promise<void>;
  fetchThreadsByProject: (projectId: string) => Promise<void>;
  /** 現在の一覧の続きを1ページ分追加取得する（案件ビュー / INBOX を自動判別） */
  fetchMoreThreads: () => Promise<void>;
  /** 未分類一覧の続きを1ページ分追加取得する */
  fetchMoreUnclassified: (accountId: string) => Promise<void>;
  /** notifyNewMail: IDLE の新着検知からの同期（取り込んだ新着をバックエンドが通知させる） */
  syncAccount: (accountId: string, notifyNewMail?: boolean) => Promise<number>;
  backfillAccount: (accountId: string, limit: number) => Promise<void>;
  setThreads: (threads: Thread[]) => void;
  selectThread: (thread: Thread | null) => void;
  selectMail: (mail: Mail | null) => void;
  markMailRead: (mail: Mail) => void;
  toggleFlagged: (mail: Mail) => Promise<void>;
  markMailUnread: (mail: Mail) => Promise<void>;
  deleteMail: (mail: Mail) => Promise<void>;
  archiveMail: (mail: Mail) => Promise<void>;
  unarchiveMail: (mail: Mail) => Promise<void>;
  fetchUnreadCounts: (accountId: string) => Promise<void>;
  fetchUnclassified: (accountId: string) => Promise<void>;
  removeUnclassifiedMail: (mailId: string) => void;
  /** AI分類の確定を表示へ反映する。案件が変わった場合は現在の案件ビューから取り除く */
  applyAssignmentApproved: (mailId: string, projectId: string) => void;
  initSyncListener: () => Promise<() => void>;
  initNewMailListener: () => Promise<() => void>;
  /** 埋め込みマップでの手動割り当て（mail-assigned）を表示へ反映する */
  handleMailAssigned: (payload: MailAssignedEvent) => void;
  /** メールが案件へ移った後の表示反映の唯一の入口（一覧からの除去・未読の取り直し・移動先の再取得） */
  onMailsMoved: (mailIds: string[], projectId: string) => void;
  initMailAssignedListener: () => Promise<() => void>;
  initBackfillListener: () => Promise<() => void>;
  bulkDeleteMails: (accountId: string, mailIds: string[]) => Promise<BulkResult | null>;
  bulkArchiveMails: (accountId: string, mailIds: string[]) => Promise<BulkResult | null>;
  bulkMoveMails: (mailIds: string[], projectId: string) => Promise<BulkResult | null>;
}

/** そのアカウントの同期が進行中か */
export function isSyncing(state: Pick<MailState, "syncingAccounts">, accountId: string): boolean {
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

function markReadInMails(mails: Mail[], mailId: string): Mail[] {
  return mails.map((m) => (m.id === mailId ? { ...m, is_read: true } : m));
}

function markReadInThread(thread: Thread, mailId: string): Thread {
  if (!thread.mails.some((m) => m.id === mailId)) return thread;
  return { ...thread, mails: markReadInMails(thread.mails, mailId) };
}

/** スレッドからメールを除去する。空になったら null（スレッドごと除去） */
function removeMailFromThread(thread: Thread, mailId: string): Thread | null {
  if (!thread.mails.some((m) => m.id === mailId)) return thread;
  const mails = thread.mails.filter((m) => m.id !== mailId);
  if (mails.length === 0) return null;
  return {
    ...thread,
    mails,
    mail_count: mails.length,
    last_date: mails[mails.length - 1].date,
  };
}

function setFlaggedInMails(mails: Mail[], mailId: string, flagged: boolean): Mail[] {
  return mails.map((m) => (m.id === mailId ? { ...m, is_flagged: flagged } : m));
}

function setFlaggedInThread(thread: Thread, mailId: string, flagged: boolean): Thread {
  if (!thread.mails.some((m) => m.id === mailId)) return thread;
  return { ...thread, mails: setFlaggedInMails(thread.mails, mailId, flagged) };
}

/** スター/フラグを表示用の全状態へ反映する（toggleFlagged の楽観更新・失敗時のロールバック共用） */
function setFlaggedInState(
  state: MailState,
  mailId: string,
  flagged: boolean,
): Partial<MailState> {
  return {
    threads: state.threads.map((t) => setFlaggedInThread(t, mailId, flagged)),
    selectedThread: state.selectedThread
      ? setFlaggedInThread(state.selectedThread, mailId, flagged)
      : null,
    selectedMail:
      state.selectedMail?.id === mailId
        ? { ...state.selectedMail, is_flagged: flagged }
        : state.selectedMail,
    unclassifiedMails: setFlaggedInMails(state.unclassifiedMails, mailId, flagged),
    unclassifiedThreads: state.unclassifiedThreads.map((t) =>
      setFlaggedInThread(t, mailId, flagged),
    ),
  };
}

function markUnreadInMails(mails: Mail[], mailId: string): Mail[] {
  return mails.map((m) => (m.id === mailId ? { ...m, is_read: false } : m));
}

function markUnreadInThread(thread: Thread, mailId: string): Thread {
  if (!thread.mails.some((m) => m.id === mailId)) return thread;
  return { ...thread, mails: markUnreadInMails(thread.mails, mailId) };
}

function setFolderInMails(mails: Mail[], mailId: string, folder: string): Mail[] {
  return mails.map((m) => (m.id === mailId ? { ...m, folder } : m));
}

function setFolderInThread(thread: Thread, mailId: string, folder: string): Thread {
  if (!thread.mails.some((m) => m.id === mailId)) return thread;
  return { ...thread, mails: setFolderInMails(thread.mails, mailId, folder) };
}

/** アーカイブ解除成功後に、表示用の全状態で該当メールの folder を更新する。
 * 除去はしない: アーカイブ済みメールが見えるのは案件ビュー・検索であり、
 * 解除後も同じ場所に表示され続けるのが自然なため（設計書「アーカイブ解除」） */
function setFolderInState(
  state: MailState,
  mailId: string,
  folder: string,
): Partial<MailState> {
  return {
    threads: state.threads.map((t) => setFolderInThread(t, mailId, folder)),
    selectedThread: state.selectedThread
      ? setFolderInThread(state.selectedThread, mailId, folder)
      : null,
    selectedMail:
      state.selectedMail?.id === mailId
        ? { ...state.selectedMail, folder }
        : state.selectedMail,
    unclassifiedMails: setFolderInMails(state.unclassifiedMails, mailId, folder),
  };
}

/** 削除・アーカイブ成功後に、表示用の全状態から該当メールを取り除く */
function setAssignedByInMails(mails: Mail[], mailId: string, assignedBy: string): Mail[] {
  return mails.map((m) => (m.id === mailId ? { ...m, assigned_by: assignedBy } : m));
}

function setAssignedByInThread(thread: Thread, mailId: string, assignedBy: string): Thread {
  if (!thread.mails.some((m) => m.id === mailId)) return thread;
  return { ...thread, mails: setAssignedByInMails(thread.mails, mailId, assignedBy) };
}

/** 分類の確定（assigned_by='user'）を表示用の全状態へ反映する */
function setAssignedByInState(
  state: MailState,
  mailId: string,
  assignedBy: string,
): Partial<MailState> {
  return {
    threads: state.threads.map((t) => setAssignedByInThread(t, mailId, assignedBy)),
    selectedThread: state.selectedThread
      ? setAssignedByInThread(state.selectedThread, mailId, assignedBy)
      : null,
    selectedMail:
      state.selectedMail?.id === mailId
        ? { ...state.selectedMail, assigned_by: assignedBy }
        : state.selectedMail,
    unclassifiedMails: setAssignedByInMails(state.unclassifiedMails, mailId, assignedBy),
    unclassifiedThreads: state.unclassifiedThreads.map((t) =>
      setAssignedByInThread(t, mailId, assignedBy),
    ),
  };
}

function removeMailFromState(state: MailState, mailId: string): Partial<MailState> {
  return {
    threads: state.threads
      .map((t) => removeMailFromThread(t, mailId))
      .filter((t): t is Thread => t !== null),
    selectedThread: state.selectedThread
      ? removeMailFromThread(state.selectedThread, mailId)
      : null,
    selectedMail: state.selectedMail?.id === mailId ? null : state.selectedMail,
    unclassifiedMails: state.unclassifiedMails.filter((m) => m.id !== mailId),
    unclassifiedThreads: state.unclassifiedThreads
      .map((t) => removeMailFromThread(t, mailId))
      .filter((t): t is Thread => t !== null),
  };
}

/**
 * ThreadPage を安全に取り出す。バックエンドは常に { threads, has_more } を
 * 返すが、想定外の形が来ても一覧を undefined にして描画を壊さない。
 */
function toPage(page: ThreadPage | undefined | null): ThreadPage {
  return {
    threads: page?.threads ?? [],
    has_more: page?.has_more ?? false,
  };
}

/**
 * 処理中のメール ID。連打・二度押しで同じメールの COPY→\Deleted→EXPUNGE が別接続で
 * 並行すると、一般 IMAP では後続の COPY が黙って成功して Archive に重複する。
 * 同じメールへの操作は完了するまで捨てる。
 */
const inFlightMailIds = new Set<string>();

/** ids のうち処理中でないものを確保して返す。呼び出し側は必ず release する */
function acquireMailIds(ids: string[]): string[] {
  const free = ids.filter((id) => !inFlightMailIds.has(id));
  for (const id of free) inFlightMailIds.add(id);
  return free;
}

/** 処理中のメールを除外したことを利用者に知らせる */
function reportSkipped(count: number): void {
  if (count > 0) {
    useErrorStore.getState().addError(`${count} 件は処理中のためスキップしました`);
  }
}

function releaseMailIds(ids: string[]): void {
  for (const id of ids) inFlightMailIds.delete(id);
}

/**
 * 一覧の取得世代。取り直しのたびに進め、取得前後で照合して古い応答を捨てる。
 * 件数の一致だけで判定すると、別アカウントの先頭ページが同じ件数で置き換わった
 * ときに古い続きページが追記される。
 */
let threadsSeq = 0;
let unclassifiedSeq = 0;

// j/k の連打で未読数の取り直しが DB ロックを奪い合わないよう、落ち着いてから1回にする
const UNREAD_REFRESH_DELAY_MS = 300;
let unreadRefreshTimer: ReturnType<typeof setTimeout> | undefined;

export const useMailStore = create<MailState>((set, get) => ({
  threads: [],
  selectedThread: null,
  selectedMail: null,
  syncingAccounts: {},
  reauthAccounts: {},
  unclassifiedMails: [],
  unclassifiedThreads: [],
  syncProgress: null,
  unreadCounts: { by_project: {}, unclassified: 0 },
  backfilling: false,
  backfillProgress: null,
  backfillExhausted: {},
  hasMoreThreads: false,
  hasMoreUnclassified: false,

  // 一覧の先頭ページを取得する（再取得のたびに先頭へ戻す）
  fetchThreads: async (accountId, folder) => {
    const seq = ++threadsSeq;
    try {
      const page = toPage(await mailApi.fetchThreads(accountId, folder, THREAD_PAGE_SIZE, 0));
      if (seq !== threadsSeq) return;
      set({ threads: page.threads, hasMoreThreads: page.has_more });
    } catch (e) {
      useErrorStore.getState().addError(errorMessage(e));
    }
  },

  // 案件ビューのスレッド一覧を取得する。取得中に別案件へ切り替わった場合は
  // 反映しない（sync-progress リスナーの「表示中のみ反映」方針と同じ）
  fetchThreadsByProject: async (projectId) => {
    const seq = ++threadsSeq;
    try {
      const page = toPage(await mailApi.fetchThreadsByProject(projectId, THREAD_PAGE_SIZE, 0));
      if (seq !== threadsSeq) return;
      if (useProjectStore.getState().selectedProjectId !== projectId) return;
      set({ threads: page.threads, hasMoreThreads: page.has_more });
    } catch (e) {
      // 失敗時に前のビューの一覧を残すと紛らわしいためクリアする
      if (seq === threadsSeq && useProjectStore.getState().selectedProjectId === projectId) {
        set({ threads: [], hasMoreThreads: false });
      }
      useErrorStore.getState().addError(errorMessage(e));
    }
  },

  // 続きのページを取得して現在の一覧に追記する。offset は「今表示している
  // スレッド数」＝次に読むべき位置。案件ビューか INBOX かは選択状態で判別する
  fetchMoreThreads: async () => {
    const { threads, hasMoreThreads } = get();
    if (!hasMoreThreads) return;
    const offset = threads.length;
    const seq = threadsSeq;
    const projectId = getViewingProjectId();
    const accountId = useAccountStore.getState().selectedAccountId;
    try {
      const raw = projectId
        ? await mailApi.fetchThreadsByProject(projectId, THREAD_PAGE_SIZE, offset)
        : accountId
          ? await mailApi.fetchThreads(accountId, INBOX_FOLDER, THREAD_PAGE_SIZE, offset)
          : null;
      if (!raw) return;
      const page = toPage(raw);
      // 取得中に一覧が取り直されていたら追記しない（別アカウント・別ビューのページを混ぜない）
      if (seq !== threadsSeq || get().threads.length !== offset) return;
      set((state) => ({
        threads: [...state.threads, ...page.threads],
        hasMoreThreads: page.has_more,
      }));
    } catch (e) {
      useErrorStore.getState().addError(errorMessage(e));
    }
  },

  fetchMoreUnclassified: async (accountId) => {
    const { unclassifiedThreads, hasMoreUnclassified } = get();
    if (!hasMoreUnclassified) return;
    const offset = unclassifiedThreads.length;
    const seq = unclassifiedSeq;
    try {
      const page = toPage(
        await mailApi.fetchUnclassifiedThreads(accountId, THREAD_PAGE_SIZE, offset),
      );
      if (seq !== unclassifiedSeq || get().unclassifiedThreads.length !== offset) return;
      set((state) => ({
        unclassifiedThreads: [...state.unclassifiedThreads, ...page.threads],
        unclassifiedMails: [...state.unclassifiedMails, ...page.threads.flatMap((t) => t.mails)],
        hasMoreUnclassified: page.has_more,
      }));
    } catch (e) {
      useErrorStore.getState().addError(errorMessage(e));
    }
  },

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
      void get().fetchUnreadCounts(accountId);
      return count;
    } catch (e) {
      const isReauth = isReauthError(e);
      set((state) => ({
        syncingAccounts: addCount(state.syncingAccounts, accountId, -1),
        reauthAccounts: isReauth
          ? { ...state.reauthAccounts, [accountId]: true }
          : state.reauthAccounts,
        syncProgress: null,
      }));
      if (!isReauth) {
        useErrorStore.getState().addError(errorMessage(e));
      }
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
      // 表示中アカウント・ビューのみ再取得する（syncAccount の sync-progress
      // リスナーと同じ「別アカウント表示中は上書きしない」方針）
      const selectedAccountId = useAccountStore.getState().selectedAccountId;
      if (selectedAccountId === accountId) {
        if (useUiStore.getState().viewMode === "threads") {
          void get().fetchThreads(accountId, INBOX_FOLDER);
        }
        void get().fetchUnclassified(accountId);
      }
    } catch (e) {
      set({ backfilling: false, backfillProgress: null });
      useErrorStore.getState().addError(errorMessage(e));
    }
  },

  setThreads: (threads) => set({ threads }),

  selectThread: (thread) => {
    set({ selectedThread: thread, selectedMail: null });
    // スレッド選択時は末尾（最新）のメールが本文表示される
    const displayed = thread?.mails[thread.mails.length - 1];
    if (displayed && !displayed.is_read) {
      get().markMailRead(displayed);
    }
  },

  selectMail: (mail) => {
    set({ selectedMail: mail });
    if (mail && !mail.is_read) {
      get().markMailRead(mail);
    }
  },

  markMailRead: (mail) => {
    if (mail.is_read) return;
    // ローカルは即時確定。サーバーへの \Seen 反映はバックエンドが
    // バックグラウンドでベストエフォート実行する（失敗しても既読は維持）
    set((state) => ({
      threads: state.threads.map((t) => markReadInThread(t, mail.id)),
      selectedThread: state.selectedThread
        ? markReadInThread(state.selectedThread, mail.id)
        : state.selectedThread,
      selectedMail:
        state.selectedMail?.id === mail.id
          ? { ...state.selectedMail, is_read: true }
          : state.selectedMail,
      unclassifiedMails: markReadInMails(state.unclassifiedMails, mail.id),
      unclassifiedThreads: state.unclassifiedThreads.map((t) =>
        markReadInThread(t, mail.id),
      ),
    }));
    mailApi
      .markRead(mail.account_id, mail.id)
      .then(() => {
        clearTimeout(unreadRefreshTimer);
        unreadRefreshTimer = setTimeout(
          () => void get().fetchUnreadCounts(mail.account_id),
          UNREAD_REFRESH_DELAY_MS,
        );
      })
      .catch((e) => {
        console.error("mark_read failed:", e);
      });
  },

  // スター/フラグは既読と同様に楽観更新するが、既読と違い頻繁にトグルされ
  // 誤操作の是正もしやすいため、失敗時はロールバックしてエラー表示する
  // （既読の「サーバー失敗はログのみ」より一段階ユーザーに見える形にする）
  toggleFlagged: async (mail) => {
    const next = !mail.is_flagged;
    set((state) => setFlaggedInState(state, mail.id, next));
    try {
      await mailApi.setFlagged(mail.account_id, mail.id, next);
    } catch (e) {
      set((state) => setFlaggedInState(state, mail.id, !next));
      useErrorStore.getState().addError(errorMessage(e));
    }
  },

  // 未読に戻す。mark_read の逆で DB は即時更新・サーバー反映はベストエフォート
  // だが、未読化した本文を表示したままだと selectMail の自動既読化で即座に
  // 既読へ戻ってしまうため、成功時は選択を解除する（設計書「自動既読化との干渉回避」）
  markMailUnread: async (mail) => {
    set((state) => ({
      threads: state.threads.map((t) => markUnreadInThread(t, mail.id)),
      selectedThread: state.selectedThread
        ? markUnreadInThread(state.selectedThread, mail.id)
        : state.selectedThread,
      unclassifiedMails: markUnreadInMails(state.unclassifiedMails, mail.id),
      unclassifiedThreads: state.unclassifiedThreads.map((t) =>
        markUnreadInThread(t, mail.id),
      ),
    }));
    try {
      await mailApi.markUnread(mail.account_id, mail.id);
      set({ selectedMail: null });
      void get().fetchUnreadCounts(mail.account_id);
    } catch (e) {
      // ロールバック: 既読状態に戻す
      set((state) => ({
        threads: state.threads.map((t) => markReadInThread(t, mail.id)),
        selectedThread: state.selectedThread
          ? markReadInThread(state.selectedThread, mail.id)
          : state.selectedThread,
        unclassifiedMails: markReadInMails(state.unclassifiedMails, mail.id),
        unclassifiedThreads: state.unclassifiedThreads.map((t) =>
          markReadInThread(t, mail.id),
        ),
      }));
      useErrorStore.getState().addError(errorMessage(e));
    }
  },

  // 削除は破壊的操作のため楽観更新しない: サーバー反映（invoke）が成功した
  // 場合のみローカル状態から除去する。失敗時はエラー表示のみで状態は変えない
  deleteMail: async (mail) => {
    if (acquireMailIds([mail.id]).length === 0) return;
    try {
      await mailApi.deleteMail(mail.account_id, mail.id);
      set((state) => removeMailFromState(state, mail.id));
      void get().fetchUnreadCounts(mail.account_id);
      useErrorStore.getState().addSuccess("削除しました");
    } catch (e) {
      useErrorStore.getState().addError(errorMessage(e));
    } finally {
      releaseMailIds([mail.id]);
    }
  },

  archiveMail: async (mail) => {
    if (acquireMailIds([mail.id]).length === 0) return;
    try {
      await mailApi.archiveMail(mail.account_id, mail.id);
      set((state) => removeMailFromState(state, mail.id));
      void get().fetchUnreadCounts(mail.account_id);
      useErrorStore.getState().addSuccess("アーカイブしました");
    } catch (e) {
      useErrorStore.getState().addError(errorMessage(e));
    } finally {
      releaseMailIds([mail.id]);
    }
  },

  // アーカイブ解除。v1 はローカルの folder 更新のみ（サーバー反映はバック
  // エンドが行わない: UID を追跡できないため。設計書「アーカイブ解除」参照）。
  // 成功時のみ folder を 'INBOX' へ更新する（除去はしない）
  unarchiveMail: async (mail) => {
    if (acquireMailIds([mail.id]).length === 0) return;
    try {
      await mailApi.unarchiveMail(mail.account_id, mail.id);
      set((state) => setFolderInState(state, mail.id, INBOX_FOLDER));
      void get().fetchUnreadCounts(mail.account_id);
    } catch (e) {
      useErrorStore.getState().addError(errorMessage(e));
    } finally {
      releaseMailIds([mail.id]);
    }
  },

  fetchUnreadCounts: async (accountId) => {
    try {
      const counts = await mailApi.fetchUnreadCounts(accountId);
      // バッジは表示中アカウントのもの。別アカウントの同期完了で置き換えない
      if (useAccountStore.getState().selectedAccountId !== accountId) return;
      set({
        unreadCounts: {
          by_project: counts?.by_project ?? {},
          unclassified: counts?.unclassified ?? 0,
        },
      });
    } catch (e) {
      // 未読バッジは補助情報のためトーストは出さない（前回値を維持）
      console.error("get_unread_counts failed:", e);
    }
  },

  fetchUnclassified: async (accountId) => {
    const seq = ++unclassifiedSeq;
    try {
      // スレッド単位で取得し、メール一覧はフラット化して両方の状態を一致させる
      const page = toPage(
        await mailApi.fetchUnclassifiedThreads(accountId, THREAD_PAGE_SIZE, 0),
      );
      if (seq !== unclassifiedSeq) return;
      set({
        unclassifiedThreads: page.threads,
        unclassifiedMails: page.threads.flatMap((t) => t.mails),
        hasMoreUnclassified: page.has_more,
      });
    } catch (e) {
      useErrorStore.getState().addError(errorMessage(e));
    }
  },

  removeUnclassifiedMail: (mailId) => {
    set((state) => ({
      unclassifiedMails: state.unclassifiedMails.filter((m) => m.id !== mailId),
      unclassifiedThreads: state.unclassifiedThreads
        .map((t) => removeMailFromThread(t, mailId))
        .filter((t): t is Thread => t !== null),
    }));
  },

  applyAssignmentApproved: (mailId, projectId) => {
    // 別案件へ修正すると案件別の未読数が変わる
    const accountId = useAccountStore.getState().selectedAccountId;
    if (accountId) void get().fetchUnreadCounts(accountId);
    const viewing = getViewingProjectId();
    // 確定先が今見ている案件のサブツリーの外へ出た場合だけ取り除く
    // （一括移動と同じ楽観更新の挙動に揃える）。集約表示では子案件も表示対象
    const inView =
      !viewing ||
      collectSubtreeIds(
        buildProjectTree(useProjectStore.getState().projects),
        viewing,
      ).has(projectId);
    if (!inView) {
      set((state) => removeMailFromState(state, mailId));
      return;
    }
    set((state) => setAssignedByInState(state, mailId, "user"));
  },

  initSyncListener: async () => {
    const unlisten = await listen<SyncProgress>("sync-progress", (event) => {
      const p = event.payload;
      set({ syncProgress: p });
      // 一覧への順次反映は500件ごと（=5バッチに1回）と完了時のみ。
      // 毎バッチのDB再読込を避ける
      if (p.done % 500 === 0 || p.done === p.total) {
        // 同期中アカウントを表示している場合のみ一覧へ順次反映する。
        // 別アカウント・案件ビュー・検索を見ているときに INBOX で上書きしない
        const selectedAccountId = useAccountStore.getState().selectedAccountId;
        if (selectedAccountId !== p.account_id) return;
        if (useUiStore.getState().viewMode === "threads") {
          void get().fetchThreads(p.account_id, INBOX_FOLDER);
        }
        void get().fetchUnclassified(p.account_id);
      }
    });
    return unlisten;
  },

  initBackfillListener: async () => {
    const unlisten = await listen<SyncProgress>("backfill-progress", (event) => {
      set({ backfillProgress: event.payload });
    });
    return unlisten;
  },

  initNewMailListener: async () => {
    // バックエンドの IMAP IDLE 監視が新着を検知したら、既存の同期経路で取り込む。
    // 表示中アカウントと無関係に同期してよい（一覧への反映可否は sync-progress
    // リスナーが判断する）。同じアカウントの同期はバックエンドの SyncLocks が直列にする
    const unlistenDetected = await listen<NewMailEvent>("new-mail-detected", (event) => {
      void get().syncAccount(event.payload.account_id, true);
    });
    // 通知は同期の戻り値ではなく、実際に取り込んだ件数をバックエンドから受けて出す。
    // 同期中に届いた新着は進行中の同期のもう 1 周で取り込まれ、呼び出し側には 0 が返るため
    const unlistenImported = await listen<NewMailImportedEvent>("new-mail-imported", (event) => {
      void notifyNewMail(event.payload.count, event.payload.account_id);
    });
    return () => {
      unlistenDetected();
      unlistenImported();
    };
  },

  onMailsMoved: (mailIds, projectId) => {
    if (mailIds.length === 0) return;
    const viewing = getViewingProjectId();
    if (viewing !== null && !isInProjectSubtree(viewing, projectId)) {
      set((state) => {
        let next: MailState = state;
        for (const mailId of mailIds) {
          next = { ...next, ...removeMailFromState(next, mailId) };
        }
        return next;
      });
    } else {
      // INBOX・検索は割り当てに関係なくメールを出し続け、移動先の案件ビューにも残るので、
      // threads と開いているメールには触らない（未分類ビューの選択だけは外す）
      for (const mailId of mailIds) get().removeUnclassifiedMail(mailId);
      if (viewing !== null) {
        void get().fetchThreadsByProject(viewing);
      } else if (useUiStore.getState().viewMode === "unclassified") {
        const { selectedMail } = get();
        if (selectedMail && mailIds.includes(selectedMail.id)) {
          set({ selectedMail: null, selectedThread: null });
        }
      }
    }
    const accountId = useAccountStore.getState().selectedAccountId;
    if (accountId) void get().fetchUnreadCounts(accountId);
  },

  handleMailAssigned: (payload) => {
    // 分類済みメールの移動も含め、全状態からの除去・未読・移動先の再取得は onMailsMoved が担う
    get().onMailsMoved([payload.mail_id], payload.project_id);
  },

  initMailAssignedListener: async () => {
    // 埋め込みマップウィンドウが割り当て成功時に emit する（設計書
    // 2026-07-22-embedding-map-window-design.md §4.4）
    const unlisten = await listen<MailAssignedEvent>("mail-assigned", (event) => {
      get().handleMailAssigned(event.payload);
    });
    return unlisten;
  },

  // 一括操作。呼び出し元（ThreadList / UnclassifiedList）が結果を見て
  // 一覧再読み込みと選択解除を行う（設計書 2026-07-13-bulk-actions-design.md）
  bulkDeleteMails: async (accountId, requestedIds) => {
    const mailIds = acquireMailIds(requestedIds);
    reportSkipped(requestedIds.length - mailIds.length);
    if (mailIds.length === 0) return null;
    try {
      const result = await mailApi.bulkDeleteMails(accountId, mailIds);
      reportBulkResult(result, "削除");
      void get().fetchUnreadCounts(accountId);
      return result;
    } catch (e) {
      useErrorStore.getState().addError(errorMessage(e));
      return null;
    } finally {
      releaseMailIds(mailIds);
    }
  },

  bulkArchiveMails: async (accountId, requestedIds) => {
    const mailIds = acquireMailIds(requestedIds);
    reportSkipped(requestedIds.length - mailIds.length);
    if (mailIds.length === 0) return null;
    try {
      const result = await mailApi.bulkArchiveMails(accountId, mailIds);
      reportBulkResult(result, "アーカイブ");
      void get().fetchUnreadCounts(accountId);
      return result;
    } catch (e) {
      useErrorStore.getState().addError(errorMessage(e));
      return null;
    } finally {
      releaseMailIds(mailIds);
    }
  },

  bulkMoveMails: async (mailIds, projectId) => {
    try {
      const result = await mailApi.bulkMoveMails(mailIds, projectId);
      // 移動が確定したメールは表示中のリスト（案件ビュー・未分類ビュー）から
      // 除去し、移動したことが一目で分かるようにする。失敗分は残して再操作
      // できるようにする（削除フローと同じ removeMailFromState を再利用）
      get().onMailsMoved(result.succeeded, projectId);
      reportBulkResult(result, "案件への移動");
      return result;
    } catch (e) {
      useErrorStore.getState().addError(errorMessage(e));
      return null;
    }
  },
}));

/** projectId が viewing 自身またはその配下か（集約表示の対象か） */
function isInProjectSubtree(viewing: string, projectId: string): boolean {
  if (viewing === projectId) return true;
  return collectSubtreeIds(
    buildProjectTree(useProjectStore.getState().projects),
    viewing,
  ).has(projectId);
}

/** 一括操作の結果をトーストで要約表示する。失敗が1件でも混在する場合は
 * 成功件数を含めてもエラートーストにする（一部失敗を成功扱いに見せない） */
function reportBulkResult(result: BulkResult, actionLabel: string): void {
  const { succeeded, failed } = result;
  if (failed.length === 0) {
    useErrorStore.getState().addSuccess(`${actionLabel}しました（${succeeded.length}件）`);
    return;
  }
  console.error(`bulk ${actionLabel} partial failure:`, failed);
  if (succeeded.length > 0) {
    useErrorStore
      .getState()
      .addError(`${actionLabel}しました（${succeeded.length}件、失敗 ${failed.length}件）`);
  } else {
    useErrorStore.getState().addError(`${actionLabel}に失敗しました（${failed.length}件）`);
  }
}

// 再認証が済んだアカウントを同期し直す（成功すれば再ログイン表示も下りる）。accountStore から
// 呼ばないのは、accountStore が本ストアを import すると循環し、先に accountStore を読み込んだとき
// 下の subscribe が未初期化の useAccountStore に触れてロードに失敗するため。
useAccountStore.subscribe((state, prev) => {
  if (state.oauthStatus !== "success" || prev.oauthStatus === "success") return;
  if (prev.reauthAccountId) void useMailStore.getState().syncAccount(prev.reauthAccountId);
});

// アカウントを切り替えたら前アカウントの一覧を即座に空にする。応答待ちの間や取得失敗時に
// 前アカウントのメールが残ると、そのまま一括操作が「新アカウント × 前アカウントのメール」で
// 実行されてしまう。進行中の取得も世代を進めて捨てる。
useAccountStore.subscribe((state, prev) => {
  if (state.selectedAccountId === prev.selectedAccountId) return;
  threadsSeq++;
  unclassifiedSeq++;
  useMailStore.setState({
    threads: [],
    unclassifiedThreads: [],
    unclassifiedMails: [],
    hasMoreThreads: false,
    hasMoreUnclassified: false,
  });
});
