import { create } from "zustand";
import type { SearchResult } from "../types/mail";
import type { SearchMode } from "../types/search";
import { searchApi } from "../api/searchApi";
import { errorMessage } from "../api/errors";
import { useAccountStore } from "./accountStore";
import { useProjectStore } from "./projectStore";
import { useErrorStore } from "./errorStore";

/** 検索モードの永続化キー。保存先は既存の通知トグルと統一（localStorage 直読み書き）。 */
export const SEARCH_MODE_KEY = "pigeon.searchMode";

/** localStorage から検索モードを読む。不正値・未設定は "fulltext" にフォールバック。 */
function readPersistedMode(): SearchMode {
  const v = localStorage.getItem(SEARCH_MODE_KEY);
  return v === "semantic" ? "semantic" : "fulltext";
}

interface SearchState {
  /** 現在の検索モード（fulltext / semantic）。初期値は localStorage から復元 */
  mode: SearchMode;
  query: string;
  results: SearchResult[];
  searching: boolean;
  /** 検索結果リスト内の選択位置（j/kナビ用）。未選択は -1 */
  selectedIndex: number;
  /** 「この案件内で検索」トグルの状態。選択案件が変わっても維持する（OFFに戻さない） */
  scopeToProject: boolean;
  /** projectId を渡すと scopeToProject=true の場合のみ検索範囲をそのサブツリーに限定する */
  search: (accountId: string, query: string, projectId?: string | null) => Promise<void>;
  /**
   * 画面から検索を起動する唯一の入口。アカウントと案件スコープは表示中の状態から読む。
   * mode はその検索にだけ使う（省略時は保存された既定値）。アカウント未選択なら false
   */
  runSearch: (query: string, mode?: SearchMode) => boolean;
  /** モードを変更し localStorage に永続化する。再検索は行わない（呼び出し側の責務） */
  setMode: (mode: SearchMode) => void;
  /** localStorage から永続化済みモードを読む（不正値は fulltext） */
  loadPersistedMode: () => SearchMode;
  /** 案件内検索トグルを変更する（再検索は呼び出し側の責務。モード切替と異なり自動再検索はしない） */
  setScopeToProject: (scope: boolean) => void;
  clearSearch: () => void;
  /** 選択位置を direction 分移動する。境界で止まる（ループしない） */
  moveSelection: (direction: 1 | -1) => void;
  setSelectedIndex: (index: number) => void;
}

/** 検索リクエストの世代。最新の検索・クリア以外の応答は捨てる（モード切替の即再検索で追い越されるため） */
let searchSeq = 0;

export const useSearchStore = create<SearchState>((set, get) => ({
  mode: readPersistedMode(),
  query: "",
  results: [],
  searching: false,
  selectedIndex: -1,
  scopeToProject: false,

  search: async (accountId, query, projectId) => {
    const seq = ++searchSeq;
    if (!query.trim()) {
      set({ query: "", results: [], searching: false, selectedIndex: -1 });
      return;
    }
    set({ query, searching: true, selectedIndex: -1 });
    try {
      const searchFn =
        get().mode === "semantic"
          ? searchApi.semanticSearch
          : searchApi.searchMails;
      const scopedProjectId = get().scopeToProject && projectId ? projectId : undefined;
      const results = await searchFn(accountId, query, scopedProjectId);
      if (seq !== searchSeq) return;
      set({ results, searching: false });
    } catch (e) {
      if (seq !== searchSeq) return;
      set({ results: [], searching: false });
      useErrorStore.getState().addError(errorMessage(e));
    }
  },

  runSearch: (query, mode) => {
    const accountId = useAccountStore.getState().selectedAccountId;
    if (!accountId) return false;
    set({ mode: mode ?? readPersistedMode() });
    void get().search(accountId, query, useProjectStore.getState().selectedProjectId);
    return true;
  },

  setMode: (mode) => {
    localStorage.setItem(SEARCH_MODE_KEY, mode);
    set({ mode });
  },

  setScopeToProject: (scope) => set({ scopeToProject: scope }),

  loadPersistedMode: () => readPersistedMode(),

  clearSearch: () => {
    searchSeq++;
    set({
      mode: readPersistedMode(),
      query: "",
      results: [],
      searching: false,
      selectedIndex: -1,
    });
  },

  moveSelection: (direction) => {
    const { results, selectedIndex } = get();
    if (results.length === 0) return;
    // 未選択時は「次」で先頭を選択。「前」は存在しないので止まる
    if (selectedIndex === -1) {
      if (direction === 1) set({ selectedIndex: 0 });
      return;
    }
    const next = selectedIndex + direction;
    if (next < 0 || next >= results.length) return;
    set({ selectedIndex: next });
  },

  setSelectedIndex: (index) => set({ selectedIndex: index }),
}));
