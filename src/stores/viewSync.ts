import type { Mail } from "../types/mail";
import { INBOX_FOLDER } from "../constants/folders";
import { useMailStore } from "./mailStore";
import { useProjectStore } from "./projectStore";
import { useUiStore } from "./uiStore";
import { getViewContext } from "../utils/viewingProject";

/**
 * 案件の削除・アーカイブ・マージ・親変更のあとに、メール側の表示を取り直す。
 * 影響範囲は計算せず、未分類・未読・表示中の一覧をまとめて取り直す。
 * projectStore からは呼ばない（mailStore が projectStore を import しており循環する）。
 */
export function refreshAfterProjectStructureChange(): void {
  const { accountId, viewMode } = getViewContext();
  if (!accountId) return;
  const mail = useMailStore.getState();
  void mail.fetchUnclassified(accountId);
  void mail.fetchUnreadCounts(accountId);
  closeStaleSelection();
  if (viewMode === "threads") void mail.fetchThreads(accountId, INBOX_FOLDER);
  if (viewMode !== "project") return;
  // 表示中の案件が消えると projectStore が選択を外す。INBOX へ戻す
  const projectId = useProjectStore.getState().selectedProjectId;
  if (projectId) void mail.fetchThreadsByProject(projectId);
  else useUiStore.getState().setViewMode("threads");
}

/** 開いているメールが消えた案件を指していたら閉じる（古い割り当て先で承認させない） */
function closeStaleSelection(): void {
  const live = new Set(useProjectStore.getState().projects.map((p) => p.id));
  const isStale = (m: Mail) => !!m.assigned_project_id && !live.has(m.assigned_project_id);
  const { selectedThread, selectedMail } = useMailStore.getState();
  if (selectedThread?.mails.some(isStale) || (selectedMail && isStale(selectedMail))) {
    useMailStore.setState({ selectedThread: null, selectedMail: null });
  }
}
