import { useEffect, useRef } from "react";
import type { Mail } from "../../types/mail";
import { formatShortDateTime } from "../../utils/date";

interface MailTabsProps {
  mails: Mail[];
  activeMailId: string;
  onSelect: (mail: Mail) => void;
}

const PREVIEW_CHARS = 100;

/** `"山田 太郎" <yamada@example.com>` → `山田 太郎`。名前が無ければアドレスのまま */
function senderName(fromAddr: string): string {
  const name = fromAddr.replace(/<[^>]*>\s*$/, "").trim().replace(/^"(.*)"$/, "$1");
  return name || fromAddr;
}

/** スレッド内のメール一覧。1通1行で、表示中のメールを強調する */
export function MailTabs({ mails, activeMailId, onSelect }: MailTabsProps) {
  const activeRef = useRef<HTMLButtonElement>(null);
  // 開いた直後に表示されるのは末尾のメールで、通数が多いと一覧の枠の外にある
  useEffect(() => {
    activeRef.current?.scrollIntoView?.({ block: "nearest" });
  }, [activeMailId]);

  if (mails.length <= 1) return null;

  return (
    <div className="max-h-40 shrink-0 overflow-y-auto border-b">
      {mails.map((m, i) => {
        const active = m.id === activeMailId;
        return (
          <button
            key={m.id}
            ref={active ? activeRef : undefined}
            aria-current={active ? "true" : undefined}
            onClick={() => onSelect(m)}
            className={`flex w-full items-center gap-2 border-l-4 px-3 py-1.5 text-left text-xs ${
              active
                ? "border-blue-600 bg-blue-100 text-blue-900"
                : "border-transparent hover:bg-gray-100"
            }`}
          >
            <span className="w-5 shrink-0 text-right text-gray-500">{i + 1}</span>
            <span className="w-2 shrink-0 text-blue-600">
              {!m.is_read && <span role="img" aria-label="未読">●</span>}
            </span>
            <span className={`max-w-[35%] shrink-0 truncate ${m.is_read ? "" : "font-bold"}`}>
              {senderName(m.from_addr)}
            </span>
            <span className="min-w-0 flex-1 truncate text-gray-500">
              {m.body_text?.trim().slice(0, PREVIEW_CHARS) || m.subject}
            </span>
            <span className="shrink-0 text-gray-500">{formatShortDateTime(m.date)}</span>
          </button>
        );
      })}
    </div>
  );
}
