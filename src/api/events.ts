import { emit, listen, type EventCallback } from "@tauri-apps/api/event";
import type { ClassifyProgressEvent } from "../types/classifier";
import type {
  AccountSelectedEvent,
  MailAssignedEvent,
  NewMailEvent,
  NewMailImportedEvent,
  ReauthRequiredEvent,
  SyncProgress,
} from "../types/events";

/** フロントが扱う Tauri イベントの名前とペイロードの対応 */
export interface AppEvents {
  "sync-progress": SyncProgress;
  "backfill-progress": SyncProgress;
  "new-mail-detected": NewMailEvent;
  "reauth-required": ReauthRequiredEvent;
  "new-mail-imported": NewMailImportedEvent;
  "mail-assigned": MailAssignedEvent;
  "classify-progress": ClassifyProgressEvent;
  "deep-link://new-url": string[];
  /** 別ウィンドウが開いたときに、選択中アカウントを問い合わせる */
  "account-requested": null;
  "account-selected": AccountSelectedEvent;
}

export function listenTo<K extends keyof AppEvents>(
  name: K,
  handler: EventCallback<AppEvents[K]>,
) {
  return listen<AppEvents[K]>(name, handler);
}

export function emitEvent<K extends keyof AppEvents>(name: K, payload: AppEvents[K]) {
  return emit(name, payload);
}
