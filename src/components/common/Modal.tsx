import { useEffect, useRef, useState } from "react";
import type { ReactNode } from "react";

const FOCUSABLE =
  'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [contenteditable="true"], [tabindex]:not([tabindex="-1"])';

interface ModalProps {
  /** ダイアログの読み上げ名（aria-label） */
  ariaLabel: string;
  /** Escape キー押下時に呼ばれる。オーバーレイクリックでは閉じない */
  onClose: () => void;
  /** パネルに追加する Tailwind クラス（幅・レイアウト等） */
  className?: string;
  children: ReactNode;
}

/**
 * ダイアログ共通のオーバーレイ + パネル。
 * Escape クローズ・aria-modal・フォーカス管理を一元化する（設計上、オーバーレイクリックでは閉じない）。
 */
export function Modal({ ariaLabel, onClose, className, children }: ModalProps) {
  const panelRef = useRef<HTMLDivElement>(null);
  // 子の autoFocus は effect より先に走るため、戻し先は描画時点で控える
  const [opener] = useState(() => document.activeElement);

  useEffect(() => {
    const panel = panelRef.current;
    if (panel && !panel.contains(document.activeElement)) panel.focus();
    return () => {
      if (opener instanceof HTMLElement && opener.isConnected) opener.focus();
    };
  }, [opener]);

  useEffect(() => {
    const handleKeyDown = (e: KeyboardEvent) => {
      const panel = panelRef.current;
      const dialogs = document.querySelectorAll('[role="dialog"][aria-modal="true"]');
      // 重なっているときは最前面（DOM の最後）だけがキーを扱う
      if (!panel || dialogs[dialogs.length - 1] !== panel) return;
      // IME の変換取り消しの Esc では閉じない（keyCode 229 は一部ブラウザの変換中）
      if (e.key === "Escape" && !e.isComposing && e.keyCode !== 229) {
        onClose();
      } else if (e.key === "Tab" && !e.defaultPrevented) {
        const items = panel.querySelectorAll<HTMLElement>(FOCUSABLE);
        const first = items[0];
        const last = items[items.length - 1];
        const active = document.activeElement;
        const outside = !panel.contains(active);
        const atEdge = e.shiftKey ? active === first || active === panel : active === last;
        if (outside || atEdge) {
          e.preventDefault();
          (e.shiftKey ? last : first)?.focus();
        }
      }
    };
    document.addEventListener("keydown", handleKeyDown);
    return () => document.removeEventListener("keydown", handleKeyDown);
  }, [onClose]);

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/40">
      <div
        ref={panelRef}
        tabIndex={-1}
        role="dialog"
        aria-modal="true"
        aria-label={ariaLabel}
        className={`rounded-lg bg-white shadow-xl outline-none ${className ?? ""}`}
      >
        {children}
      </div>
    </div>
  );
}
