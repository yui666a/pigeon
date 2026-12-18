import { useMailStore } from "./mailStore";
import { useProjectStore } from "./projectStore";
import { useUiStore } from "./uiStore";
import { getViewContext } from "../utils/viewingProject";

/**
 * 案件の削除・アーカイブ・マージ・親変更のあとに、メール側の表示を取り直す。
 * 影響範囲は計算せず、未分類・未読・表示中の案件の一覧をまとめて取り直す。
 * projectStore からは呼ばない（mailStore が projectStore を import しており循環する）。
 */
export function refreshAfterProjectStructureChange(): void {
  const { accountId, viewMode } = getViewContext();
  if (!accountId) return;
  const mail = useMailStore.getState();
  void mail.fetchUnclassified(accountId);
  void mail.fetchUnreadCounts(accountId);
  if (viewMode !== "project") return;
  // 表示中の案件が消えると projectStore が選択を外す。INBOX へ戻す
  const projectId = useProjectStore.getState().selectedProjectId;
  if (projectId) void mail.fetchThreadsByProject(projectId);
  else useUiStore.getState().setViewMode("threads");
}
