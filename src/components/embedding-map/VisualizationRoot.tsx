import { useEffect, useState } from "react";
import { emitEvent, listenTo } from "../../api/events";
import { MapView } from "./MapView";

/**
 * 埋め込みマップウィンドウのルート。メインウィンドウで選択中のアカウントに追従する。
 */
export function VisualizationRoot() {
  // undefined はメインからの応答待ち
  const [accountId, setAccountId] = useState<string | null | undefined>(undefined);

  useEffect(() => {
    const listening = listenTo("account-selected", (e) => setAccountId(e.payload.account_id));
    // 購読を張ってから問い合わせる（応答を取りこぼさないため）
    void listening.then(() => emitEvent("account-requested", null));
    return () => {
      void listening.then((unlisten) => unlisten());
    };
  }, []);

  if (!accountId) {
    return (
      <p className="p-4 text-sm text-gray-500">
        {accountId === null ? "アカウントが選択されていません" : "読み込み中…"}
      </p>
    );
  }
  // 切り替えたら作り直し、前のアカウントの表示と応答を持ち越さない
  return <MapView key={accountId} accountId={accountId} />;
}
