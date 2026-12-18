import { useSyncStore } from "../../stores/syncStore";

export function SyncIndicator() {
  const syncProgress = useSyncStore((s) => s.syncProgress);
  const backfillProgress = useSyncStore((s) => s.backfillProgress);

  if (!syncProgress && !backfillProgress) return null;

  return (
    <>
      {syncProgress && (
        <div className="border-t px-4 py-1.5 text-xs text-gray-500">
          メール同期中… {syncProgress.done.toLocaleString()} /{" "}
          {syncProgress.total.toLocaleString()}
        </div>
      )}
      {backfillProgress && (
        <div className="border-t px-4 py-1.5 text-xs text-gray-500">
          過去メール取得中… {backfillProgress.done.toLocaleString()} /{" "}
          {backfillProgress.total.toLocaleString()}
        </div>
      )}
    </>
  );
}
