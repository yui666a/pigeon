import { useEffect } from "react";
import { useAccountStore } from "../../stores/accountStore";
import { useMailStore } from "../../stores/mailStore";
import { isSyncing, useSyncStore } from "../../stores/syncStore";
import { useProjectStore } from "../../stores/projectStore";
import { useSelectionStore } from "../../stores/selectionStore";
import { projectPathString } from "../../stores/projectTree";
import { ThreadItem } from "./ThreadItem";
import { SelectAllCheckbox } from "./SelectAllCheckbox";
import { BulkActionBar } from "./BulkActionBar";
import { NewProjectFromSelectionForm } from "./NewProjectFromSelectionForm";
import { EmptyState } from "../common/EmptyState";
import { useLoadMore } from "../../hooks/useLoadMore";
import { useBulkActions } from "../../hooks/useBulkActions";
import { useCreateProjectFromSelection } from "../../hooks/useCreateProjectFromSelection";
import { INBOX_FOLDER } from "../../constants/folders";
import type { Thread } from "../../types/mail";

// memo した ThreadItem に渡すため、描画ごとに作り直さない
const selectRangeTo = (thread: Thread) =>
  useSelectionStore.getState().selectRange(useMailStore.getState().threads, thread);

interface ThreadListProps {
  viewMode: "threads" | "project";
}

export function ThreadList({ viewMode }: ThreadListProps) {
  const selectedAccountId = useAccountStore((s) => s.selectedAccountId);
  const startReauth = useAccountStore((s) => s.startReauth);
  const selectedProjectId = useProjectStore((s) => s.selectedProjectId);
  const projects = useProjectStore((s) => s.projects);
  const threads = useMailStore((s) => s.threads);
  const syncing = useSyncStore((s) => selectedAccountId !== null && isSyncing(s, selectedAccountId));
  const needsReauth = useSyncStore(
    (s) => selectedAccountId !== null && s.reauthAccounts[selectedAccountId] === true,
  );
  const selectedThread = useMailStore((s) => s.selectedThread);
  const fetchThreads = useMailStore((s) => s.fetchThreads);
  const fetchThreadsByProject = useMailStore((s) => s.fetchThreadsByProject);
  const syncAccount = useSyncStore((s) => s.syncAccount);
  const selectThread = useMailStore((s) => s.selectThread);
  const clearSelection = useSelectionStore((s) => s.clear);
  const hasMoreThreads = useMailStore((s) => s.hasMoreThreads);
  const fetchMoreThreads = useMailStore((s) => s.fetchMoreThreads);
  const unreadOnly = useMailStore((s) => s.unreadOnly);
  const setUnreadOnly = useMailStore((s) => s.setUnreadOnly);
  const { hasMore, loading, loadMore } = useLoadMore(hasMoreThreads, fetchMoreThreads);

  useEffect(() => {
    let cancelled = false;
    if (viewMode === "project" && selectedProjectId) {
      void fetchThreadsByProject(selectedProjectId);
    } else if (viewMode === "threads" && selectedAccountId) {
      // ローカルキャッシュを先に描画し、ネットワーク同期の完了を待たせない
      // （ADR「ローカルキャッシュの描画をネットワーク同期の完了に依存させない」）。
      // 同期は裏で走らせ、完了後に差分を反映する
      void fetchThreads(selectedAccountId, INBOX_FOLDER);
      void syncAccount(selectedAccountId).then(() => {
        // 高速切替で古いアカウントの結果が新しい一覧を上書きしないよう、
        // クリーンアップ済みなら取得しない。再認証が必要なときも取得は
        // 無意味なためスキップする（再ログイン導線を表示する）
        if (cancelled || useSyncStore.getState().reauthAccounts[selectedAccountId]) return;
        void fetchThreads(selectedAccountId, INBOX_FOLDER);
      });
    }
    clearSelection();
    return () => {
      cancelled = true;
    };
  }, [viewMode, selectedAccountId, selectedProjectId, unreadOnly, fetchThreads, fetchThreadsByProject, syncAccount, clearSelection]);

  const reloadThreads = () => {
    if (viewMode === "project" && selectedProjectId) {
      void fetchThreadsByProject(selectedProjectId);
    } else if (selectedAccountId) {
      void fetchThreads(selectedAccountId, INBOX_FOLDER);
    }
  };

  const { handleBulkDelete, handleBulkArchive, handleBulkMove, selectedCount, busy } =
    useBulkActions({
      accountId: selectedAccountId,
      threads,
      reload: reloadThreads,
    });

  const createFromSelection = useCreateProjectFromSelection({
    accountId: selectedAccountId,
    threads,
    reload: reloadThreads,
  });

  if (!selectedAccountId) {
    return <EmptyState message="アカウントを選択してください" />;
  }
  if (needsReauth && selectedAccountId) {
    return (
      <div className="flex h-full flex-col items-center justify-center gap-3 px-4">
        <p className="text-sm text-amber-600">
          認証の有効期限が切れました。再ログインしてください。
        </p>
        <button
          onClick={() => startReauth(selectedAccountId)}
          className="rounded bg-blue-600 px-4 py-2 text-sm text-white hover:bg-blue-700"
        >
          再ログイン
        </button>
      </div>
    );
  }
  if (syncing && threads.length === 0) {
    return <EmptyState message="メールを同期中..." />;
  }
  const inProject = viewMode === "project" && selectedProjectId !== null;
  if (threads.length === 0 && !inProject) {
    return <EmptyState message="メールがありません" />;
  }

  return (
    <div className="flex h-full flex-col">
      <div className="flex items-center gap-2 border-b bg-gray-50 px-4 py-1.5 text-xs text-gray-500">
        <SelectAllCheckbox threads={threads} />
        {inProject && (
          <>
            <nav aria-label="案件のパンくずリスト" className="min-w-0 flex-1 truncate">
              {projectPathString(projects, selectedProjectId)}
            </nav>
            <button
              type="button"
              aria-pressed={unreadOnly}
              onClick={() => setUnreadOnly(!unreadOnly)}
              className={`shrink-0 rounded border px-2 py-0.5 ${
                unreadOnly
                  ? "border-blue-600 bg-blue-600 text-white"
                  : "border-gray-300 bg-white text-gray-600 hover:bg-gray-100"
              }`}
            >
              未読のみ
            </button>
          </>
        )}
      </div>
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
      {createFromSelection.creating && (
        <NewProjectFromSelectionForm
          mailIds={createFromSelection.formMailIds}
          onCreate={(name, description) =>
            void createFromSelection.submit(name, description)
          }
          onCancel={createFromSelection.cancel}
        />
      )}
      <div className="flex-1 overflow-y-auto">
        {threads.length === 0 && (
          <EmptyState message={unreadOnly ? "未読メールはありません" : "メールがありません"} />
        )}
        {threads.map((thread) => (
          <ThreadItem
            key={thread.thread_id}
            thread={thread}
            selected={selectedThread?.thread_id === thread.thread_id}
            onClick={selectThread}
            onSelectRange={selectRangeTo}
          />
        ))}
        {hasMore && (
          <button
            onClick={() => void loadMore()}
            disabled={loading}
            className="w-full py-2 text-sm text-blue-600 hover:bg-gray-50 disabled:text-gray-400"
          >
            {loading ? "読み込み中…" : "もっと見る"}
          </button>
        )}
      </div>
    </div>
  );
}
