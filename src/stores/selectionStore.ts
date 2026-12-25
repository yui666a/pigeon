import { create } from "zustand";
import type { Thread } from "../types/mail";

interface SelectionState {
  /** 選択中のスレッドID集合。選択粒度はスレッド単位（部分選択なし） */
  selectedThreadIds: Set<string>;
  /** 範囲選択の起点。最後にクリックしたスレッド */
  anchorThreadId: string | null;
  setAnchor: (threadId: string) => void;
  toggleThread: (thread: Thread) => void;
  /** 起点から thread までを、一覧の並び順で選択に加える。
   * 起点が一覧に無ければ thread だけを加える */
  selectRange: (threads: Thread[], thread: Thread) => void;
  selectAll: (threads: Thread[]) => void;
  clear: () => void;
  isSelected: (threadId: string) => boolean;
  /** 選択中スレッドの全メールIDをフラット化して返す（一括操作の入力用）。
   * Thread 実体は持たず、呼び出し側が保持する最新の Thread[] と突き合わせる */
  selectedMailIds: (threads: Thread[]) => string[];
}

/**
 * 一覧（未分類一覧・案件別一覧・INBOX一覧）横断の複数選択状態。
 * mailStore とは独立させ、ビュー切替時は clear() で選択解除する
 * （設計書 2026-07-13-bulk-actions-design.md）
 */
export const useSelectionStore = create<SelectionState>((set, get) => ({
  selectedThreadIds: new Set(),
  anchorThreadId: null,

  setAnchor: (threadId) => set({ anchorThreadId: threadId }),

  toggleThread: (thread) => {
    const next = new Set(get().selectedThreadIds);
    if (next.has(thread.thread_id)) {
      next.delete(thread.thread_id);
    } else {
      next.add(thread.thread_id);
    }
    set({ selectedThreadIds: next, anchorThreadId: thread.thread_id });
  },

  selectRange: (threads, thread) => {
    const ids = threads.map((t) => t.thread_id);
    const to = ids.indexOf(thread.thread_id);
    const anchor = ids.indexOf(get().anchorThreadId ?? "");
    const from = anchor === -1 ? to : anchor;
    const range = ids.slice(Math.min(from, to), Math.max(from, to) + 1);
    set({
      selectedThreadIds: new Set([...get().selectedThreadIds, ...range]),
      anchorThreadId: thread.thread_id,
    });
  },

  selectAll: (threads) =>
    set({ selectedThreadIds: new Set(threads.map((t) => t.thread_id)) }),

  clear: () => set({ selectedThreadIds: new Set(), anchorThreadId: null }),

  isSelected: (threadId) => get().selectedThreadIds.has(threadId),

  selectedMailIds: (threads) => {
    const selected = get().selectedThreadIds;
    return threads
      .filter((t) => selected.has(t.thread_id))
      .flatMap((t) => t.mails.map((m) => m.id));
  },
}));
