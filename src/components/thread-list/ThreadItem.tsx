import { memo } from "react";
import type { Thread } from "../../types/mail";
import { activateOnKey } from "../../utils/activateOnKey";
import { useMailDrag } from "../../hooks/useMailDrag";
import { formatShortDate } from "../../utils/date";
import { threadBackgroundClass } from "../../utils/threadStyle";
import { useSelectionStore } from "../../stores/selectionStore";
import { needsConfirmation } from "../../utils/classifyConfidence";

interface ThreadItemProps {
  thread: Thread;
  selected?: boolean;
  /** 未分類一覧の詰めた行（罫線は上側） */
  compact?: boolean;
  /** memo が効くよう、行ごとのクロージャではなく安定した関数を渡す */
  onClick: (thread: Thread) => void;
  /** Shift+クリック。範囲は一覧の並び順で決まるため、一覧側が選択する */
  onSelectRange?: (thread: Thread) => void;
}

export const ThreadItem = memo(function ThreadItem({
  thread,
  selected = false,
  compact = false,
  onClick,
  onSelectRange,
}: ThreadItemProps) {
  const toggleThread = useSelectionStore((s) => s.toggleThread);
  const setAnchor = useSelectionStore((s) => s.setAnchor);
  const open = () => onClick(thread);
  const dateStr = formatShortDate(thread.last_date);
  const mailIds = thread.mails.map((m) => m.id);
  const { onMouseDown } = useMailDrag(mailIds, thread.subject, (e) => {
    if (e.shiftKey) return onSelectRange?.(thread);
    if (e.metaKey || e.ctrlKey) return toggleThread(thread);
    setAnchor(thread.thread_id);
    open();
  });
  const hasUnread = thread.mails.some((m) => !m.is_read);
  const hasFlagged = thread.mails.some((m) => m.is_flagged);
  // 一覧では視認のみ。承認操作は本文側（MailHeader のバッジ）で行う
  const hasUncertain = thread.mails.some(needsConfirmation);
  const isChecked = useSelectionStore((s) => s.isSelected(thread.thread_id));

  const bgClass = threadBackgroundClass(thread, selected);

  return (
    <div
      role="button"
      tabIndex={0}
      onKeyDown={activateOnKey(open)}
      onMouseDown={onMouseDown}
      className={`flex w-full cursor-pointer items-start gap-2 px-4 text-left ${
        compact ? "border-t py-2" : "border-b py-3"
      } ${bgClass}`}
    >
      <input
        type="checkbox"
        aria-label="スレッドを選択"
        checked={isChecked}
        onClick={(e) => e.stopPropagation()}
        onMouseDown={(e) => e.stopPropagation()}
        onChange={(e) => {
          const { shiftKey } = e.nativeEvent as MouseEvent;
          if (shiftKey && onSelectRange) onSelectRange(thread);
          else toggleThread(thread);
        }}
        className="mt-1 shrink-0"
      />
      <div className="min-w-0 flex-1">
        <div className="flex items-center justify-between">
          <span className="flex min-w-0 items-center gap-1">
            {hasFlagged && (
              <span className="shrink-0 text-amber-500" aria-label="フラグ付き">
                ★
              </span>
            )}
            {hasUncertain && (
              <span
                className="shrink-0 text-yellow-600"
                aria-label="要確認のAI分類あり"
              >
                ⚠
              </span>
            )}
            <span
              className={`truncate text-sm ${hasUnread ? "font-bold text-gray-900" : "font-medium text-gray-600"}`}
            >
              {thread.subject}
            </span>
          </span>
          <span className="ml-2 shrink-0 text-xs text-gray-500">{dateStr}</span>
        </div>
        <div className="mt-1 flex items-center justify-between">
          <span className="truncate text-xs text-gray-600">
            {thread.from_addrs.join(", ")}
          </span>
          {thread.mail_count > 1 && (
            <span className="ml-2 shrink-0 rounded-full bg-gray-300 px-1.5 text-xs">
              {thread.mail_count}
            </span>
          )}
        </div>
        {thread.projects.length > 0 && (
          <div className="mt-1 flex flex-wrap gap-1">
            {thread.projects.map((ref) => (
              <span
                key={ref.project_id}
                className="truncate rounded bg-gray-100 px-1.5 py-0.5 text-xs text-gray-500"
              >
                {ref.display_path}
              </span>
            ))}
          </div>
        )}
      </div>
    </div>
  );
});
