import { useSelectionStore } from "../../stores/selectionStore";
import type { Thread } from "../../types/mail";

interface SelectAllCheckboxProps {
  /** 表示中（読み込み済み）のスレッド */
  threads: Thread[];
}

/** 一覧上部の「すべて選択」。全部選ばれていれば、押すと解除する */
export function SelectAllCheckbox({ threads }: SelectAllCheckboxProps) {
  const selectedIds = useSelectionStore((s) => s.selectedThreadIds);
  const selectAll = useSelectionStore((s) => s.selectAll);
  const clear = useSelectionStore((s) => s.clear);
  const all = threads.length > 0 && threads.every((t) => selectedIds.has(t.thread_id));
  const some = threads.some((t) => selectedIds.has(t.thread_id));

  return (
    <label className="flex shrink-0 items-center gap-2 text-xs text-gray-600">
      <input
        type="checkbox"
        checked={all}
        disabled={threads.length === 0}
        ref={(el) => {
          if (el) el.indeterminate = some && !all;
        }}
        onChange={() => (all ? clear() : selectAll(threads))}
      />
      すべて選択
    </label>
  );
}
