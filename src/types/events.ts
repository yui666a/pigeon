/**
 * バックエンドが emit する Tauri イベントのペイロード型。
 * イベント名と対で使う（対応表は api/events.ts の AppEvents）。
 */

/** "sync-progress" / "backfill-progress" イベントのペイロード */
export interface SyncProgress {
  account_id: string;
  done: number;
  total: number;
}

/** "reauth-required" イベント（再認証が要るため IMAP IDLE の監視が止まった）のペイロード */
export interface ReauthRequiredEvent {
  account_id: string;
}

/** "new-mail-detected" イベント（IMAP IDLE の新着検知）のペイロード */
export interface NewMailEvent {
  account_id: string;
}

/** 新着通知を求めた同期が実際に取り込んだ件数（Rust: usecase/cases/sync.rs の new-mail-imported） */
export interface NewMailImportedEvent {
  account_id: string;
  count: number;
}

/** "account-selected" イベント。メインウィンドウが選択中アカウントを別ウィンドウへ知らせる */
export interface AccountSelectedEvent {
  account_id: string | null;
}

/** "mail-assigned" イベント（埋め込みマップでの手動割り当て）のペイロード。
 *  別ウィンドウが emit し、メインウィンドウが listen して表示へ反映する */
export interface MailAssignedEvent {
  mail_id: string;
  project_id: string;
}
