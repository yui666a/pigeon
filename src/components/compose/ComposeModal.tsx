import { useEffect } from "react";
import { ask } from "@tauri-apps/plugin-dialog";
import { attachmentApi } from "../../api/attachmentApi";
import { errorMessage } from "../../api/errors";
import { useComposeStore } from "../../stores/composeStore";
import { useAccountStore } from "../../stores/accountStore";
import { useErrorStore } from "../../stores/errorStore";
import { setDefaultComposeFormat } from "../../utils/composeFormat";
import { RichTextEditor } from "./RichTextEditor";

const MODE_TITLES = {
  new: "新規作成",
  reply: "返信",
  replyAll: "全員に返信",
  forward: "転送",
} as const;

/** 添付合計サイズの上限（Rust の MAX_TOTAL_ATTACHMENT_BYTES と一致・25MB） */
const MAX_TOTAL_ATTACHMENT_BYTES = 25 * 1024 * 1024;

function formatSize(size: number): string {
  if (size < 1024) return `${size} B`;
  if (size < 1024 * 1024) return `${(size / 1024).toFixed(1)} KB`;
  return `${(size / (1024 * 1024)).toFixed(1)} MB`;
}

export function ComposeModal() {
  const isOpen = useComposeStore((s) => s.isOpen);
  const mode = useComposeStore((s) => s.mode);
  const to = useComposeStore((s) => s.to);
  const cc = useComposeStore((s) => s.cc);
  const bcc = useComposeStore((s) => s.bcc);
  const subject = useComposeStore((s) => s.subject);
  const body = useComposeStore((s) => s.body);
  const format = useComposeStore((s) => s.format);
  const attachments = useComposeStore((s) => s.attachments);
  const sending = useComposeStore((s) => s.sending);
  const closing = useComposeStore((s) => s.closing);
  const outcomeUnknown = useComposeStore((s) => s.outcomeUnknown);
  // 前回の送信が届いたか分からないときは、同じボタンのワンクリックで再送させない
  const sendOrConfirmResend = async () => {
    if (outcomeUnknown) {
      const ok = await ask(
        "前回の送信は相手に届いている可能性があります。宛先に届いていないことを確かめましたか？再送すると二重に届くことがあります。",
        { title: "再送の確認", kind: "warning", okLabel: "再送する", cancelLabel: "やめる" },
      );
      if (!ok) return;
    }
    await send();
  };
  const accountId = useComposeStore((s) => s.accountId);
  const fromEmail = useAccountStore(
    (s) => s.accounts.find((a) => a.id === accountId)?.email,
  );
  const setField = useComposeStore((s) => s.setField);
  const setFormat = useComposeStore((s) => s.setFormat);
  const addAttachments = useComposeStore((s) => s.addAttachments);
  const removeAttachment = useComposeStore((s) => s.removeAttachment);
  const send = useComposeStore((s) => s.send);
  const closeCompose = useComposeStore((s) => s.closeCompose);
  const discardCompose = useComposeStore((s) => s.discardCompose);
  const hasAccount = fromEmail !== undefined;

  const totalSize = attachments.reduce((sum, a) => sum + a.size, 0);
  const overLimit = totalSize > MAX_TOTAL_ATTACHMENT_BYTES;
  const isRich = format === "rich";

  const pickAttachments = async () => {
    try {
      // 選択はRust側のネイティブダイアログで行う。選択されたパスだけが
      // 送信許可リストに登録される（フロントから生パスを渡さない）
      const files = await attachmentApi.pickAttachmentFiles();
      if (files.length === 0) return;
      addAttachments(files);
    } catch (e) {
      useErrorStore.getState().addError(errorMessage(e));
    }
  };

  useEffect(() => {
    if (!isOpen) return;
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      // IME の変換取り消しの Esc では閉じない（keyCode 229 は一部ブラウザの変換中）
      if (e.isComposing || e.keyCode === 229) return;
      // 送信中は閉じない（入力内容と送信状態を保護する）
      if (useComposeStore.getState().sending) return;
      void useComposeStore.getState().closeCompose();
    };
    document.addEventListener("keydown", handleKeyDown);
    return () => document.removeEventListener("keydown", handleKeyDown);
  }, [isOpen]);

  if (!isOpen) return null;

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/30">
      <div className="flex max-h-[85vh] w-[40rem] flex-col rounded-lg bg-white shadow-xl">
        <div className="flex items-center justify-between border-b px-4 py-3">
          <h2 className="text-sm font-semibold">{MODE_TITLES[mode]}</h2>
          <button
            onClick={() => void closeCompose()}
            disabled={sending || closing}
            className="text-gray-400 hover:text-gray-600 disabled:opacity-40"
            aria-label="閉じる"
            title="閉じる（下書きとして保存）"
          >
            ✕
          </button>
        </div>

        <div className="flex flex-1 flex-col gap-2 overflow-y-auto p-4">
          {fromEmail && (
            <div className="flex items-center gap-2 text-sm" data-testid="compose-from">
              <span className="w-10 shrink-0 text-gray-500">From</span>
              <span className="truncate">{fromEmail}</span>
            </div>
          )}
          <label className="flex items-center gap-2 text-sm">
            <span className="w-10 shrink-0 text-gray-500">To</span>
            <input
              type="text"
              value={to}
              readOnly={closing}
              onChange={(e) => setField("to", e.target.value)}
              placeholder="宛先（カンマ区切り）"
              className="flex-1 rounded border px-2 py-1"
            />
          </label>
          <label className="flex items-center gap-2 text-sm">
            <span className="w-10 shrink-0 text-gray-500">Cc</span>
            <input
              type="text"
              value={cc}
              readOnly={closing}
              onChange={(e) => setField("cc", e.target.value)}
              className="flex-1 rounded border px-2 py-1"
            />
          </label>
          <label className="flex items-center gap-2 text-sm">
            <span className="w-10 shrink-0 text-gray-500">Bcc</span>
            <input
              type="text"
              value={bcc}
              readOnly={closing}
              onChange={(e) => setField("bcc", e.target.value)}
              className="flex-1 rounded border px-2 py-1"
            />
          </label>
          <label className="flex items-center gap-2 text-sm">
            <span className="w-10 shrink-0 text-gray-500">件名</span>
            <input
              type="text"
              value={subject}
              readOnly={closing}
              onChange={(e) => setField("subject", e.target.value)}
              className="flex-1 rounded border px-2 py-1"
            />
          </label>

          {/* 本文形式の切替と既定化 */}
          <div className="flex items-center gap-3 text-sm">
            <div className="flex overflow-hidden rounded border" role="group" aria-label="本文形式">
              <button
                type="button"
                onClick={() => setFormat("plain")}
                aria-pressed={!isRich}
                className={`px-3 py-1 ${
                  !isRich ? "bg-blue-600 text-white" : "hover:bg-gray-100"
                }`}
              >
                プレーン
              </button>
              <button
                type="button"
                onClick={() => setFormat("rich")}
                aria-pressed={isRich}
                className={`px-3 py-1 ${
                  isRich ? "bg-blue-600 text-white" : "hover:bg-gray-100"
                }`}
              >
                リッチ
              </button>
            </div>
            <button
              type="button"
              onClick={() => setDefaultComposeFormat(format)}
              className="text-xs text-gray-500 underline hover:text-gray-700"
            >
              この形式を既定にする
            </button>
          </div>

          {/* 本文（リッチ⇔プレーンで入力コンポーネントを切替） */}
          {isRich ? (
            <RichTextEditor value={body} onChange={(html) => setField("body", html)} />
          ) : (
            <label className="flex flex-1 flex-col gap-1 text-sm">
              <span className="sr-only">本文</span>
              <textarea
                value={body}
                readOnly={closing}
                onChange={(e) => setField("body", e.target.value)}
                rows={12}
                className="w-full flex-1 resize-none rounded border px-2 py-1 font-mono text-sm"
              />
            </label>
          )}

          {/* 添付ファイル */}
          <div className="flex flex-col gap-1 text-sm">
            <div className="flex items-center gap-2">
              <button
                type="button"
                onClick={() => void pickAttachments()}
                className="rounded border px-2 py-1 text-xs hover:bg-gray-100"
              >
                📎 添付を追加
              </button>
              {attachments.length > 0 && (
                <span
                  className={`text-xs ${overLimit ? "font-semibold text-red-600" : "text-gray-500"}`}
                >
                  合計 {formatSize(totalSize)}
                  {overLimit && `（上限 ${formatSize(MAX_TOTAL_ATTACHMENT_BYTES)} 超過）`}
                </span>
              )}
            </div>
            {attachments.length > 0 && (
              <ul className="flex flex-col gap-1">
                {attachments.map((a) => (
                  <li
                    key={a.path}
                    className="flex items-center justify-between rounded border px-2 py-1 text-xs"
                  >
                    <span className="truncate" title={a.path}>
                      {a.name}{" "}
                      <span className="text-gray-400">({formatSize(a.size)})</span>
                    </span>
                    <button
                      type="button"
                      onClick={() => removeAttachment(a.path)}
                      className="ml-2 shrink-0 text-gray-400 hover:text-gray-600"
                      aria-label={`${a.name} を削除`}
                    >
                      ✕
                    </button>
                  </li>
                ))}
              </ul>
            )}
          </div>
        </div>

        {outcomeUnknown && (
          <p
            role="alert"
            className="border-t border-amber-200 bg-amber-50 px-4 py-2 text-xs text-amber-800"
          >
            前回の送信は完了を確認できないまま打ち切りました。相手に届いている可能性があります。
            Pigeon の送信済みには残らないため、宛先に届いたかを確かめてから再送してください。
          </p>
        )}
        <div className="flex items-center justify-end gap-2 border-t px-4 py-3">
          <button
            onClick={() => void discardCompose()}
            disabled={sending || closing}
            className="rounded border px-4 py-1.5 text-sm hover:bg-gray-100 disabled:opacity-40"
          >
            破棄
          </button>
          <button
            onClick={() => void sendOrConfirmResend()}
            disabled={sending || closing || !hasAccount || overLimit}
            className="flex items-center gap-2 rounded bg-blue-600 px-4 py-1.5 text-sm text-white hover:bg-blue-700 disabled:opacity-40"
          >
            {sending && (
              <span
                role="status"
                className="h-3.5 w-3.5 animate-spin rounded-full border-2 border-white border-t-transparent"
              />
            )}
            {sending ? "送信中" : outcomeUnknown ? "再送" : "送信"}
          </button>
        </div>
      </div>
    </div>
  );
}
