interface RowMenuButtonProps {
  label: string;
  onOpen: (x: number, y: number) => void;
}

/**
 * 行の右端に重ねる「⋯」。右クリックを使えない操作（キーボード、macOS には
 * メニューキーが無い）のための入口。親に `group relative` が必要。
 */
export function RowMenuButton({ label, onOpen }: RowMenuButtonProps) {
  return (
    <button
      type="button"
      // macOS の WebKit は tabindex を明示しないボタンに Tab で止まらない
      tabIndex={0}
      aria-label={label}
      aria-haspopup="menu"
      onClick={(e) => {
        const rect = e.currentTarget.getBoundingClientRect();
        onOpen(rect.left, rect.bottom);
      }}
      className="absolute right-0 top-1/2 -translate-y-1/2 rounded px-1 text-gray-500 opacity-0 hover:bg-gray-200 focus-visible:opacity-100 group-hover:opacity-100"
    >
      ⋯
    </button>
  );
}
