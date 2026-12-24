import { create } from "zustand";
import { listenTo } from "../api/events";
import type { BulkResult, Mail, MailProjects, Thread, ThreadPage, UnreadCounts } from "../types/mail";
import type { MailAssignedEvent } from "../types/events";
import { mailApi } from "../api/mailApi";
import { errorMessage, isReauthError } from "../api/errors";
import { useErrorStore } from "./errorStore";
import { useAccountStore } from "./accountStore";
import { useProjectStore } from "./projectStore";
import { patchMail, removeFromThreads, removeMail } from "./mailTree";
import { buildProjectTree, collectSubtreeIds } from "./projectTree";
import { getViewContext } from "../utils/viewingProject";
import { INBOX_FOLDER } from "../constants/folders";
import { THREAD_PAGE_SIZE } from "../constants/paging";

interface MailState {
  threads: Thread[];
  selectedThread: Thread | null;
  selectedMail: Mail | null;
  /**
   * 直前の操作で移動・削除・アーカイブできたメール。classifyStore が購読し、候補から外す。
   * classifyStore を直接呼ばないのは、mailStore を import しており循環するため
   */
  handledMailIds: string[];
  /** 未分類メール（スレッド単位）。メール単位の件数は selectUnclassifiedCount で導出する */
  unclassifiedThreads: Thread[];
  unreadCounts: UnreadCounts;
  /** サーバ側にまだ後続スレッドがあるか（一覧の「もっと見る」の表示判定） */
  hasMoreThreads: boolean;
  /** 未分類一覧にまだ後続スレッドがあるか */
  hasMoreUnclassified: boolean;
  /** 案件ビューの一覧を未読のあるスレッドに絞るか */
  unreadOnly: boolean;
  setUnreadOnly: (unreadOnly: boolean) => void;
  fetchThreads: (accountId: string, folder: string) => Promise<void>;
  fetchThreadsByProject: (projectId: string) => Promise<void>;
  /** 現在の一覧の続きを1ページ分追加取得する（案件ビュー / INBOX を自動判別） */
  fetchMoreThreads: () => Promise<void>;
  /** 未分類一覧の続きを1ページ分追加取得する */
  fetchMoreUnclassified: (accountId: string) => Promise<void>;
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
  /** 埋め込みマップでの手動割り当て（mail-assigned）を表示へ反映する */
  handleMailAssigned: (payload: MailAssignedEvent) => void;
  /** メールが案件へ移った後の表示反映の唯一の入口（一覧からの除去・未読の取り直し・移動先の再取得） */
  onMailsMoved: (mailIds: string[], projectId: string) => void;
  initMailAssignedListener: () => Promise<() => void>;
  bulkDeleteMails: (accountId: string, mailIds: string[]) => Promise<BulkResult | null>;
  bulkArchiveMails: (accountId: string, mailIds: string[]) => Promise<BulkResult | null>;
  bulkMoveMails: (mailIds: string[], projectId: string) => Promise<BulkResult | null>;
  /** 関連案件を付け外しし、操作後の所属を返す。失敗したら null */
  setRelatedProject: (
    mail: Mail,
    projectId: string,
    related: boolean,
  ) => Promise<MailProjects | null>;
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

/** 読み込み済みの未分類メールの件数 */
export const selectUnclassifiedCount = (s: MailState): number =>
  s.unclassifiedThreads.reduce((n, t) => n + t.mails.length, 0);

export const useMailStore = create<MailState>((set, get) => ({
  threads: [],
  selectedThread: null,
  selectedMail: null,
  handledMailIds: [],
  unclassifiedThreads: [],
  unreadCounts: { by_project: {}, unclassified: 0 },
  hasMoreThreads: false,
  hasMoreUnclassified: false,
  unreadOnly: false,

  setUnreadOnly: (unreadOnly) => set({ unreadOnly }),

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
  // 反映しない（syncStore の「表示中のみ反映」方針と同じ）
  fetchThreadsByProject: async (projectId) => {
    const seq = ++threadsSeq;
    try {
      const page = toPage(
        await mailApi.fetchThreadsByProject(projectId, THREAD_PAGE_SIZE, 0, get().unreadOnly),
      );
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
  // スレッド数」＝次に読むべき位置。未読のみのときは、表示中に既読になった
  // スレッドがサーバ側の並びから抜けているので、未読が残る分だけを数える。
  // 案件ビューか INBOX かは選択状態で判別する
  fetchMoreThreads: async () => {
    const { threads, hasMoreThreads, unreadOnly } = get();
    if (!hasMoreThreads) return;
    const seq = threadsSeq;
    const { accountId, viewingProjectId: projectId } = getViewContext();
    const offset =
      projectId && unreadOnly ? threads.filter(hasUnreadInInbox).length : threads.length;
    try {
      const raw = projectId
        ? await mailApi.fetchThreadsByProject(projectId, THREAD_PAGE_SIZE, offset, unreadOnly)
        : accountId
          ? await mailApi.fetchThreads(accountId, INBOX_FOLDER, THREAD_PAGE_SIZE, offset)
          : null;
      if (!raw) return;
      const page = toPage(raw);
      // 取得中に一覧が取り直されていたら追記しない（別アカウント・別ビューのページを混ぜない）
      if (seq !== threadsSeq || get().threads.length !== threads.length) return;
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
        hasMoreUnclassified: page.has_more,
      }));
    } catch (e) {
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
    set((state) => patchMail(state, mail.id, { is_read: true }));
    mailApi
      .markRead(mail.id)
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
    set((state) => patchMail(state, mail.id, { is_flagged: next }));
    try {
      await mailApi.setFlagged(mail.id, next);
    } catch (e) {
      set((state) => patchMail(state, mail.id, { is_flagged: !next }));
      useErrorStore.getState().addError(errorMessage(e));
    }
  },

  // 未読に戻す。mark_read の逆で DB は即時更新・サーバー反映はベストエフォート
  // だが、未読化した本文を表示したままだと selectMail の自動既読化で即座に
  // 既読へ戻ってしまうため、成功時は選択を解除する（設計書「自動既読化との干渉回避」）
  markMailUnread: async (mail) => {
    set((state) => patchMail(state, mail.id, { is_read: false }));
    try {
      await mailApi.markUnread(mail.id);
      set({ selectedMail: null });
      void get().fetchUnreadCounts(mail.account_id);
    } catch (e) {
      // ロールバック: 既読状態に戻す
      set((state) => patchMail(state, mail.id, { is_read: true }));
      useErrorStore.getState().addError(errorMessage(e));
    }
  },

  // 削除は破壊的操作のため楽観更新しない: サーバー反映（invoke）が成功した
  // 場合のみローカル状態から除去する。失敗時はエラー表示のみで状態は変えない
  deleteMail: async (mail) => {
    if (acquireMailIds([mail.id]).length === 0) return;
    try {
      await mailApi.deleteMail(mail.id);
      set((state) => ({ ...removeMail(state, mail.id), handledMailIds: [mail.id] }));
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
      await mailApi.archiveMail(mail.id);
      set((state) => ({ ...removeMail(state, mail.id), handledMailIds: [mail.id] }));
      void get().fetchUnreadCounts(mail.account_id);
      useErrorStore.getState().addSuccess("アーカイブしました");
    } catch (e) {
      useErrorStore.getState().addError(errorMessage(e));
    } finally {
      releaseMailIds([mail.id]);
    }
  },

  // アーカイブ解除。一覧からは除かない（アーカイブ済みが見える案件ビュー・検索に
  // 解除後も表示し続けるのが自然なため）。v1 はローカルの folder 更新のみで、
  // サーバー反映はしない（UID を追跡できないため。設計書「アーカイブ解除」参照）
  unarchiveMail: async (mail) => {
    if (acquireMailIds([mail.id]).length === 0) return;
    try {
      await mailApi.unarchiveMail(mail.id);
      set((state) => patchMail(state, mail.id, { folder: INBOX_FOLDER }));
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
      if (getViewContext().accountId !== accountId) return;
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
      const page = toPage(
        await mailApi.fetchUnclassifiedThreads(accountId, THREAD_PAGE_SIZE, 0),
      );
      if (seq !== unclassifiedSeq) return;
      set({
        unclassifiedThreads: page.threads,
        hasMoreUnclassified: page.has_more,
      });
    } catch (e) {
      useErrorStore.getState().addError(errorMessage(e));
    }
  },

  removeUnclassifiedMail: (mailId) => {
    set((state) => ({
      unclassifiedThreads: removeFromThreads(state.unclassifiedThreads, mailId),
    }));
  },

  applyAssignmentApproved: (mailId, projectId) => {
    // 別案件へ修正すると案件別の未読数が変わる
    const { accountId, viewingProjectId: viewing } = getViewContext();
    if (accountId) void get().fetchUnreadCounts(accountId);
    // 確定先が今見ている案件のサブツリーの外へ出た場合だけ取り除く
    // （一括移動と同じ楽観更新の挙動に揃える）。集約表示では子案件も表示対象
    const inView =
      !viewing ||
      collectSubtreeIds(
        buildProjectTree(useProjectStore.getState().projects),
        viewing,
      ).has(projectId);
    if (viewing && !inView) {
      set((state) => removeMail(state, mailId));
      // 表示中の案件が関連案件なら、主案件が外へ出ても一覧に残る
      void get().fetchThreadsByProject(viewing);
      return;
    }
    set((state) => patchMail(state, mailId, assignedByUser(projectId)));
  },

  onMailsMoved: (mailIds, projectId) => {
    if (mailIds.length === 0) return;
    set({ handledMailIds: mailIds });
    const { accountId, viewMode, viewingProjectId: viewing } = getViewContext();
    if (viewing !== null && !isInProjectSubtree(viewing, projectId)) {
      set((state) => {
        let next: MailState = state;
        for (const mailId of mailIds) {
          next = { ...next, ...removeMail(next, mailId) };
        }
        return next;
      });
      // 表示中の案件が関連案件なら、主案件が外へ出ても一覧に残る
      void get().fetchThreadsByProject(viewing);
    } else {
      // INBOX・検索は割り当てに関係なくメールを出し続け、移動先の案件ビューにも残るので、
      // threads と開いているメールからは除かない（未分類ビューの選択だけは外す）
      for (const mailId of mailIds) {
        get().removeUnclassifiedMail(mailId);
        set((state) => patchMail(state, mailId, assignedByUser(projectId)));
      }
      if (viewing !== null) {
        void get().fetchThreadsByProject(viewing);
      } else if (viewMode === "unclassified") {
        const { selectedMail } = get();
        if (selectedMail && mailIds.includes(selectedMail.id)) {
          set({ selectedMail: null, selectedThread: null });
        }
      }
    }
    if (accountId) void get().fetchUnreadCounts(accountId);
  },

  handleMailAssigned: (payload) => {
    // 分類済みメールの移動も含め、全状態からの除去・未読・移動先の再取得は onMailsMoved が担う
    get().onMailsMoved([payload.mail_id], payload.project_id);
  },

  initMailAssignedListener: async () => {
    // 埋め込みマップウィンドウが割り当て成功時に emit する（設計書
    // 2026-07-22-embedding-map-window-design.md §4.4）
    const unlisten = await listenTo("mail-assigned", (event) => {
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
      const result = await mailApi.bulkDeleteMails(mailIds);
      set({ handledMailIds: result.succeeded });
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
      const result = await mailApi.bulkArchiveMails(mailIds);
      set({ handledMailIds: result.succeeded });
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
      // できるようにする（削除フローと同じ removeMail を再利用）
      get().onMailsMoved(result.succeeded, projectId);
      reportBulkResult(result, "案件への移動");
      return result;
    } catch (e) {
      useErrorStore.getState().addError(errorMessage(e));
      return null;
    }
  },

  setRelatedProject: async (mail, projectId, related) => {
    try {
      const result = related
        ? await mailApi.addRelatedProject(mail.id, projectId)
        : await mailApi.removeRelatedProject(mail.id, projectId);
      void get().fetchUnreadCounts(mail.account_id);
      const { viewingProjectId } = getViewContext();
      if (viewingProjectId) void get().fetchThreadsByProject(viewingProjectId);
      return result;
    } catch (e) {
      useErrorStore.getState().addError(errorMessage(e));
      return null;
    }
  },
}));

/** 利用者の操作で案件が決まったメールの、割り当ての注釈 */
function assignedByUser(projectId: string): Partial<Mail> {
  return { assigned_by: "user", assigned_project_id: projectId };
}

/** 未読バッジと同じく INBOX の未読だけを数える */
function hasUnreadInInbox(thread: Thread): boolean {
  return thread.mails.some((m) => m.folder === INBOX_FOLDER && !m.is_read);
}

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
  const summary =
    succeeded.length > 0
      ? `${actionLabel}しました（${succeeded.length}件、失敗 ${failed.length}件）`
      : `${actionLabel}に失敗しました（${failed.length}件）`;
  // 件数だけでは、やり直しても直らないこと（再認証が要ること）が伝わらない
  const needsReauth = failed.some(([, message]) => isReauthError(message));
  useErrorStore
    .getState()
    .addError(needsReauth ? `${summary}。アカウントの再認証が必要です` : summary);
}

// アカウントを切り替えたら前アカウントの一覧を即座に空にする。応答待ちの間や取得失敗時に
// 前アカウントのメールが残ると、新しいアカウントのメールに見え、気づかずに削除や
// アーカイブをしてしまう。進行中の取得も世代を進めて捨てる。
useAccountStore.subscribe((state, prev) => {
  if (state.selectedAccountId === prev.selectedAccountId) return;
  threadsSeq++;
  unclassifiedSeq++;
  useMailStore.setState({
    threads: [],
    unclassifiedThreads: [],
    hasMoreThreads: false,
    hasMoreUnclassified: false,
  });
});
