import { useEffect } from "react";
import { useAccountStore } from "../stores/accountStore";
import { useClassifyStore } from "../stores/classifyStore";
import { useMailStore } from "../stores/mailStore";

/**
 * Tauri イベントの購読はここ（App 直下で1回）に集める。
 * 表示中のビューに依存する部品で購読すると、画面を移った間のイベントを取りこぼす。
 */
export function useAppEvents() {
  useEffect(() => {
    const mail = useMailStore.getState();
    const subscriptions = [
      mail.initSyncListener(),
      mail.initBackfillListener(),
      mail.initNewMailListener(),
      mail.initMailAssignedListener(),
      useClassifyStore.getState().initProgressListener(),
      useAccountStore.getState().initDeepLinkListener(),
    ];
    return () => {
      for (const s of subscriptions) void s.then((unlisten) => unlisten());
    };
  }, []);
}
