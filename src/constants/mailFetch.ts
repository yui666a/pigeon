/**
 * 同期で本文を全量取得する 1 通の上限（Rust の imap_client::MAX_MAIL_FETCH_BYTES と一致・25MB）。
 * これを超えるメールはヘッダだけを保存し、raw_size に実サイズが入る。
 */
export const MAX_MAIL_FETCH_BYTES = 25 * 1024 * 1024;
