import { useEffect } from "react";
import { emitEvent, listenTo } from "../api/events";
import { useAccountStore } from "../stores/accountStore";
import { useClassifyStore } from "../stores/classifyStore";
import { useMailStore } from "../stores/mailStore";
import { useSyncStore } from "../stores/syncStore";

function announceAccount() {
  void emitEvent("account-selected", {
    account_id: useAccountStore.getState().selectedAccountId,
  });
}

/**
 * Tauri イベントの購読はここ（App 直下で1回）に集める。
 * 表示中のビューに依存する部品で購読すると、画面を移った間のイベントを取りこぼす。
 */
export function useAppEvents() {
  useEffect(() => {
    const mail = useMailStore.getState();
    const sync = useSyncStore.getState();
    const subscriptions = [
      sync.initSyncListener(),
      sync.initBackfillListener(),
      sync.initNewMailListener(),
      sync.initReauthListener(),
      mail.initMailAssignedListener(),
      useClassifyStore.getState().initProgressListener(),
      useAccountStore.getState().initDeepLinkListener(),
      // 埋め込みマップ（別ウィンドウ）は選択中アカウントに追従する
      listenTo("account-requested", () => announceAccount()),
    ];
    const unsubscribeAccount = useAccountStore.subscribe((state, prev) => {
      if (state.selectedAccountId !== prev.selectedAccountId) announceAccount();
    });
    return () => {
      unsubscribeAccount();
      for (const s of subscriptions) void s.then((unlisten) => unlisten());
    };
  }, []);
}
