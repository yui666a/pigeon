import { useAccountStore } from "../stores/accountStore";
import { useProjectStore } from "../stores/projectStore";
import { useUiStore } from "../stores/uiStore";

/**
 * 今まさに案件ビューで表示している案件ID。
 * selectedProjectId は「最後にクリックした案件」として案件ビューを離れても残るため、
 * 表示中の案件を知りたい箇所は必ずこちらを使う。
 */
export function getViewingProjectId(): string | null {
  return useUiStore.getState().viewMode === "project"
    ? useProjectStore.getState().selectedProjectId
    : null;
}

export function useViewingProjectId(): string | null {
  const viewMode = useUiStore((s) => s.viewMode);
  const selected = useProjectStore((s) => s.selectedProjectId);
  return viewMode === "project" ? selected : null;
}

/** ストアの外側の「いま何を表示しているか」。再取得や除去の判断はこれを見て行う */
export function getViewContext() {
  return {
    accountId: useAccountStore.getState().selectedAccountId,
    viewMode: useUiStore.getState().viewMode,
    viewingProjectId: getViewingProjectId(),
  };
}
