import type { KeyboardEvent } from "react";

/** div の行を Enter / Space で開く。行内のチェックボックスなどのキーは拾わない */
export function activateOnKey(action: () => void) {
  return (e: KeyboardEvent) => {
    if (e.target !== e.currentTarget || (e.key !== "Enter" && e.key !== " ")) return;
    e.preventDefault();
    action();
  };
}
