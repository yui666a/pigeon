import { useCallback, useEffect, useRef } from "react";

/**
 * 連続する呼び出しを間引いて最後の値だけ保存する。
 * アンマウント時は未保存の値を即座に保存する（案件切替・パネルを閉じたときの入力消失を防ぐ）。
 */
export function useDebouncedSave<T>(save: (value: T) => void | Promise<void>, delayMs: number) {
  const saveRef = useRef(save);
  saveRef.current = save;
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const pending = useRef<{ value: T } | null>(null);

  /** 保存待ちがあれば今すぐ保存し、完了を待てる（終了時の確定用） */
  const flush = useCallback(async () => {
    if (timer.current) clearTimeout(timer.current);
    timer.current = null;
    const p = pending.current;
    pending.current = null;
    if (p) await saveRef.current(p.value);
  }, []);

  const schedule = useCallback(
    (value: T) => {
      pending.current = { value };
      if (timer.current) clearTimeout(timer.current);
      timer.current = setTimeout(flush, delayMs);
    },
    [delayMs, flush],
  );

  useEffect(() => () => void flush(), [flush]);

  return { schedule, flush };
}
