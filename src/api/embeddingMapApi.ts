import { invokeCommand } from "./client";
import type { MapPoint, MailPreview, MapProject } from "../types/embeddingMap";

/**
 * 埋め込みマップ系 Tauri commands の型付きラッパ。
 */
export const embeddingMapApi = {
  /** そのアカウントの全メール（未分類を含む）の埋め込み座標を取得する */
  points: (accountId: string) =>
    invokeCommand<MapPoint[]>("embedding_map_points", { accountId }),

  /** 点クリック時の軽量プレビュー（件名・送信者・本文冒頭）を取得する */
  preview: (mailId: string) =>
    invokeCommand<MailPreview>("mail_preview", { mailId }),

  /** 案件パネル用の案件一覧（そのアカウント・未アーカイブ・名前順） */
  projects: (accountId: string) =>
    invokeCommand<MapProject[]>("embedding_map_projects", { accountId }),
};
