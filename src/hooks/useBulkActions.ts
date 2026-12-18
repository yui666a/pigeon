import { useRef, useState } from "react";
import { ask } from "@tauri-apps/plugin-dialog";
import { useMailStore } from "../stores/mailStore";
import { useSelectionStore } from "../stores/selectionStore";
import type { Thread } from "../types/mail";

interface UseBulkActionsOptions {
  /** 削除・アーカイブの対象アカウント。null の間は両操作とも何もしない */
  accountId: string | null;
  /** 選択スレッドIDとの突き合わせに使う、表示中の最新スレッド一覧 */
  threads: Thread[];
  /** 操作成功後の一覧再読み込み（呼び出し元のビューに依存するため注入する） */
  reload: () => void;
}

/**
 * 一覧（INBOX・案件別・未分類）共通の一括操作ハンドラ。
 * 確認ダイアログ文言・selectionStore の選択解除・リロードの流れを一元化する
 * （設計書 2026-07-13-bulk-actions-design.md）
 */
export function useBulkActions({ accountId, threads, reload }: UseBulkActionsOptions) {
  const bulkDeleteMails = useMailStore((s) => s.bulkDeleteMails);
  const bulkArchiveMails = useMailStore((s) => s.bulkArchiveMails);
  const bulkMoveMails = useMailStore((s) => s.bulkMoveMails);
  const selectedThreadIds = useSelectionStore((s) => s.selectedThreadIds);
  const selectedMailIds = useSelectionStore((s) => s.selectedMailIds);
  const clearSelection = useSelectionStore((s) => s.clear);
  // 一括操作の実行中。BulkActionBar を無効にして二重実行を防ぎ、進行を示す
  const [busy, setBusy] = useState(false);
  // state の更新は次の描画まで反映されないため、同一 tick の二重クリックは ref で弾く
  const inFlight = useRef(false);

  const run = async (op: () => Promise<unknown>) => {
    if (inFlight.current) return;
    inFlight.current = true;
    setBusy(true);
    try {
      const result = await op();
      // 全件が処理中でスキップされた場合（null）は何も起きていないため、
      // 選択を残して再操作できるようにする
      if (result === null) return;
      clearSelection();
      reload();
    } finally {
      inFlight.current = false;
      setBusy(false);
    }
  };

  const handleBulkDelete = async () => {
    if (!accountId) return;
    const mailIds = selectedMailIds(threads);
    if (mailIds.length === 0) return;
    const ok = await ask(
      `選択した ${selectedThreadIds.size} スレッドを削除しますか？サーバーにゴミ箱があればゴミ箱へ移動し、無い場合は完全に削除されます。`,
      { kind: "warning" },
    );
    if (!ok) return;
    await run(() => bulkDeleteMails(accountId, mailIds));
  };

  const handleBulkArchive = async () => {
    if (!accountId) return;
    const mailIds = selectedMailIds(threads);
    if (mailIds.length === 0) return;
    await run(() => bulkArchiveMails(accountId, mailIds));
  };

  const handleBulkMove = async (projectId: string) => {
    const mailIds = selectedMailIds(threads);
    if (mailIds.length === 0) return;
    await run(() => bulkMoveMails(mailIds, projectId));
  };

  return {
    handleBulkDelete,
    handleBulkArchive,
    handleBulkMove,
    /** 一括操作の実行中 */
    busy,
    /** BulkActionBar 表示用の選択スレッド数 */
    selectedCount: selectedThreadIds.size,
    clearSelection,
  };
}
