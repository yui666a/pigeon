import { useEffect, useRef, useState } from "react";
import type { ReactNode } from "react";

const FOCUSABLE =
  'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [contenteditable="true"], [tabindex]:not([tabindex="-1"])';

/** dir の向きに次の要素へフォーカスを移す。端は折り返し、focus できない要素（非表示など）は飛ばす */
function moveFocus(panel: HTMLElement, dir: 1 | -1) {
  const all = Array.from(panel.querySelectorAll<HTMLElement>(FOCUSABLE));
  // ラジオ群で Tab が止まるのは選択中の1個だけ
  const items = all.filter(
    (el) =>
      !(el instanceof HTMLInputElement && el.type === "radio" && !el.checked) ||
      !all.some((o) => o instanceof HTMLInputElement && o.name === el.name && o.checked),
  );
  let index = items.indexOf(document.activeElement as HTMLElement);
  if (index < 0 && dir < 0) index = 0;
  for (let step = 0; step < items.length; step++) {
    index = (index + dir + items.length) % items.length;
    items[index].focus();
    if (document.activeElement === items[index]) return;
  }
}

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
      // IME の変換中のキーは変換の操作（keyCode 229 は一部ブラウザの変換中）
      if (e.isComposing || e.keyCode === 229) return;
      if (e.key === "Escape") {
        // エディタは Esc を常に preventDefault するため、defaultPrevented では判定できない。
        // 前面が閉じて DOM から消えると背面が最前面になるので、後続のリスナーを止める
        e.stopImmediatePropagation();
        onClose();
      } else if (e.key === "Tab" && !e.defaultPrevented) {
        // defaultPrevented の Tab はエディタの箇条書きが使った
        e.preventDefault();
        moveFocus(panel, e.shiftKey ? -1 : 1);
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
