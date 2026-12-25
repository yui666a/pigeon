import { useEffect, useRef } from "react";
import { useAccountStore } from "../../stores/accountStore";
import { useClassifyStore } from "../../stores/classifyStore";
import { selectUnclassifiedCount, useMailStore } from "../../stores/mailStore";
import { useProjectStore } from "../../stores/projectStore";
import { useSelectionStore } from "../../stores/selectionStore";
import { ClassifyButton } from "./ClassifyButton";
import { ThreadItem } from "./ThreadItem";
import { SelectAllCheckbox } from "./SelectAllCheckbox";
import { BulkActionBar } from "./BulkActionBar";
import { NewProjectFromSelectionForm } from "./NewProjectFromSelectionForm";
import { NewProjectProposal } from "../common/NewProjectProposal";
import { useLoadMore } from "../../hooks/useLoadMore";
import { useBulkActions } from "../../hooks/useBulkActions";
import { useCreateProjectFromSelection } from "../../hooks/useCreateProjectFromSelection";
import { openEmbeddingMapWindow } from "../embedding-map/openMapWindow";
import type { Thread } from "../../types/mail";

// memo した ThreadItem に渡すため、描画ごとに作り直さない
const selectRangeTo = (thread: Thread) =>
  useSelectionStore
    .getState()
    .selectRange(useMailStore.getState().unclassifiedThreads, thread);

export function UnclassifiedList() {
  const selectedAccountId = useAccountStore((s) => s.selectedAccountId);
  const pendingProposal = useClassifyStore((s) => s.pendingProposal);
  const classifying = useClassifyStore((s) => s.classifying);
  const approveNewProjectStore = useClassifyStore((s) => s.approveNewProject);
  const rejectClassification = useClassifyStore(
    (s) => s.rejectClassification,
  );
  const removeUnclassifiedMail = useMailStore((s) => s.removeUnclassifiedMail);
  const unclassifiedCount = useMailStore(selectUnclassifiedCount);
  const unclassifiedThreads = useMailStore((s) => s.unclassifiedThreads);
  const fetchUnclassified = useMailStore((s) => s.fetchUnclassified);
  const selectThread = useMailStore((s) => s.selectThread);
  const selectedThreadId = useMailStore((s) => s.selectedThread?.thread_id);
  const projects = useProjectStore((s) => s.projects);
  const clearSelection = useSelectionStore((s) => s.clear);
  const hasMoreUnclassified = useMailStore((s) => s.hasMoreUnclassified);
  const fetchMoreUnclassified = useMailStore((s) => s.fetchMoreUnclassified);
  const { hasMore, loading, loadMore } = useLoadMore(hasMoreUnclassified, () => {
    if (!selectedAccountId) return;
    return fetchMoreUnclassified(selectedAccountId);
  });

  const { handleBulkDelete, handleBulkArchive, handleBulkMove, selectedCount, busy } =
    useBulkActions({
      accountId: selectedAccountId,
      threads: unclassifiedThreads,
      reload: () => {
        if (selectedAccountId) void fetchUnclassified(selectedAccountId);
      },
    });

  const createFromSelection = useCreateProjectFromSelection({
    accountId: selectedAccountId,
    threads: unclassifiedThreads,
    reload: () => {
      if (selectedAccountId) void fetchUnclassified(selectedAccountId);
    },
  });

  useEffect(() => {
    if (selectedAccountId) {
      fetchUnclassified(selectedAccountId);
    }
    clearSelection();
  }, [selectedAccountId, fetchUnclassified, clearSelection]);

  // 分類完了エッジ（classifying: true → false）でのみ再取得する。
  // 初回マウントやアカウント切り替えの取得は上の effect が担うため、
  // ここで無条件に取得すると二重発火になる
  const prevClassifying = useRef(classifying);
  useEffect(() => {
    const wasClassifying = prevClassifying.current;
    prevClassifying.current = classifying;
    if (wasClassifying && !classifying && selectedAccountId) {
      fetchUnclassified(selectedAccountId);
    }
  }, [classifying, selectedAccountId, fetchUnclassified]);

  if (!selectedAccountId) return null;

  const handleApproveNewProject = async (
    mailId: string,
    projectName: string,
    description?: string,
    parentProjectId?: string,
  ) => {
    await approveNewProjectStore(mailId, projectName, description, parentProjectId);
    removeUnclassifiedMail(mailId);
  };

  return (
    <div className="flex h-full flex-col">
      {/* 上部の固定領域: 見出し・分類ボタン・新規案件提案・一括操作バー */}
      <div className="shrink-0 border-b">
        <div className="flex items-center justify-between px-4 py-2">
          <h3 className="text-sm font-medium text-gray-700">
            未分類メール ({unclassifiedCount})
          </h3>
          <button
            onClick={() => void openEmbeddingMapWindow()}
            className="shrink-0 rounded bg-gray-200 px-2 py-1 text-xs text-gray-600 hover:bg-gray-300"
          >
            マップで見る
          </button>
        </div>

        <ClassifyButton accountId={selectedAccountId} />

        {pendingProposal && pendingProposal.action === "create" && (
          <div className="space-y-2 px-4 pb-2">
            <NewProjectProposal
              key={pendingProposal.mail_id}
              mailId={pendingProposal.mail_id}
              suggestedName={pendingProposal.project_name ?? ""}
              suggestedDescription={pendingProposal.description}
              reason={pendingProposal.reason}
              parentProjectId={pendingProposal.parent_project_id}
              projects={projects}
              onApprove={handleApproveNewProject}
              onReject={rejectClassification}
            />
          </div>
        )}

        {unclassifiedThreads.length > 0 && (
          <div className="px-4 pb-2">
            <SelectAllCheckbox threads={unclassifiedThreads} />
          </div>
        )}

        {unclassifiedThreads.length > 0 && (
          <BulkActionBar
            selectedCount={selectedCount}
            projects={projects}
            onDelete={() => void handleBulkDelete()}
            onArchive={() => void handleBulkArchive()}
            onMove={(projectId) => void handleBulkMove(projectId)}
            onClear={clearSelection}
            onCreateProject={createFromSelection.open}
            busy={busy}
          />
        )}

        {createFromSelection.creating && (
          <NewProjectFromSelectionForm
            mailIds={createFromSelection.formMailIds}
            onCreate={(name, description) =>
              void createFromSelection.submit(name, description)
            }
            onCancel={createFromSelection.cancel}
          />
        )}
      </div>

      {/* スレッド一覧: ペインの残り高さを使ってスクロールする */}
      {unclassifiedThreads.length > 0 && (
        <div className="flex-1 overflow-y-auto">
          {unclassifiedThreads.map((thread) => (
            <ThreadItem
              compact
              key={thread.thread_id}
              thread={thread}
              selected={selectedThreadId === thread.thread_id}
              onClick={selectThread}
              onSelectRange={selectRangeTo}
            />
          ))}
          {hasMore && (
            <button
              onClick={() => void loadMore()}
              disabled={loading}
              className="w-full py-2 text-xs text-blue-600 hover:bg-gray-50 disabled:text-gray-400"
            >
              {loading ? "読み込み中…" : "もっと見る"}
            </button>
          )}
        </div>
      )}
    </div>
  );
}
