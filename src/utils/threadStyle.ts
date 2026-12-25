import type { Thread } from "../types/mail";

/**
 * スレッド行の背景色クラス（マウスを重ねたときの色を含む）を返す。既読/未読の判別を一元化し、
 * 通常一覧と未分類一覧（ThreadItem の compact）で共通。
 *
 * 優先順位: 選択(青) > 既読(グレー) > 未読(デフォルト白)。
 * 未読を含むスレッドはデフォルト背景のまま目立たせ、全メール既読の
 * スレッドにグレー背景を付けて既読/未読を見分けやすくする。
 * hover の色を全行で共通にしない。重ねた行の既読・選択の色が消えるため。
 */
export function threadBackgroundClass(
  thread: Thread,
  selected = false,
): string {
  if (selected) return "bg-blue-100 hover:bg-blue-200";
  const hasUnread = thread.mails.some((m) => !m.is_read);
  return hasUnread ? "hover:bg-gray-50" : "bg-gray-200 hover:bg-gray-300";
}
