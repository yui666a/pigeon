import { useId } from "react";
import { useClassifyStore } from "../../stores/classifyStore";
import type { ClassifyProgress } from "../../types/classifier";

interface ClassifyButtonProps {
  accountId: string;
}

function progressText({ phase, current, total }: ClassifyProgress): string {
  switch (phase) {
    case "reading":
      return `メールを読んでいます ${current} / ${total}`;
    case "surveying":
      return "全体を見渡しています";
    case "placing":
      return `振り分けています ${current} / ${total}`;
  }
}

export function ClassifyButton({ accountId }: ClassifyButtonProps) {
  const classifying = useClassifyStore((s) => s.classifying);
  const runningHere = useClassifyStore((s) => s.classifying && s._accountId === accountId);
  const progress = useClassifyStore((s) => s.progress);
  const hasCandidates = useClassifyStore(
    (s) => (s.results[accountId]?.candidates.length ?? 0) > 0,
  );
  const classifyAll = useClassifyStore((s) => s.classifyAll);
  const cancelClassification = useClassifyStore(
    (s) => s.cancelClassification,
  );
  const reasonId = useId();

  if (runningHere) {
    return (
      <div className="flex items-center gap-2 px-4 py-2">
        <div className="flex-1">
          <div className="h-2 overflow-hidden rounded-full bg-gray-200">
            <div
              className="h-full rounded-full bg-blue-500 transition-all"
              style={{
                width: progress && progress.total > 0
                  ? `${(progress.current / progress.total) * 100}%`
                  : "0%",
              }}
            />
          </div>
          {progress && (
            <span className="mt-0.5 block text-xs text-gray-500">
              {progressText(progress)}
            </span>
          )}
        </div>
        <button
          onClick={() => cancelClassification()}
          className="shrink-0 rounded bg-gray-200 px-2 py-1 text-xs text-gray-600 hover:bg-gray-300"
        >
          キャンセル
        </button>
      </div>
    );
  }

  const disabledReason = hasCandidates
    ? "新しい案件の候補を確認すると、続きを分類できます"
    : classifying
      ? "別のアカウントを分類しています。終わると分類できます"
      : null;

  return (
    <div className="px-4 py-2">
      <button
        onClick={() => classifyAll(accountId)}
        disabled={disabledReason !== null}
        aria-describedby={disabledReason ? reasonId : undefined}
        className="w-full rounded bg-blue-500 px-3 py-1.5 text-sm text-white hover:bg-blue-600 disabled:opacity-50"
      >
        分類する
      </button>
      {disabledReason && (
        <p id={reasonId} className="mt-1 text-xs text-gray-500">
          {disabledReason}
        </p>
      )}
    </div>
  );
}
