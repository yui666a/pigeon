import { invokeCommand } from "./client";
import type {
  BackfillOutcome,
  BulkResult,
  MailProjects,
  SendMailRequest,
  ThreadPage,
  UnreadCounts,
} from "../types/mail";

/**
 * メール系 Tauri commands の型付きラッパ。
 * コマンド名・引数の組み立て・戻り型をここに固定する。
 */
export const mailApi = {
  /** スレッド一覧を1ページ分取得する（切り出しはスレッド単位・ADR 0006 決定5） */
  fetchThreads: (accountId: string, folder: string, limit: number, offset: number) =>
    invokeCommand<ThreadPage>("get_threads", { accountId, folder, limit, offset }),

  fetchThreadsByProject: (
    projectId: string,
    limit: number,
    offset: number,
    unreadOnly: boolean,
  ) =>
    invokeCommand<ThreadPage>("get_threads_by_project", {
      projectId,
      limit,
      offset,
      unreadOnly,
    }),

  /**
   * 取り込んだ件数を返す（同期中だった場合は 0。取り込みは進行中の同期のもう 1 周が担う）。
   * notifyNewMail を付けると、取り込んだ新着をバックエンドが new-mail-imported で知らせる
   */
  syncAccount: (accountId: string, notifyNewMail = false) =>
    invokeCommand<number>(
      "sync_account",
      notifyNewMail ? { accountId, notifyNewMail } : { accountId },
    ),

  /** ローカル最古より古いメールを limit 件まで遡って取得する */
  backfillAccount: (accountId: string, limit: number) =>
    invokeCommand<BackfillOutcome>("backfill_account", { accountId, limit }),

  markRead: (mailId: string) =>
    invokeCommand<void>("mark_read", { mailId }),

  markUnread: (mailId: string) =>
    invokeCommand<void>("mark_unread", { mailId }),

  setFlagged: (mailId: string, flagged: boolean) =>
    invokeCommand<void>("set_flagged", { mailId, flagged }),

  deleteMail: (mailId: string) =>
    invokeCommand<void>("delete_mail", { mailId }),

  archiveMail: (mailId: string) =>
    invokeCommand<void>("archive_mail", { mailId }),

  unarchiveMail: (mailId: string) =>
    invokeCommand<void>("unarchive_mail", { mailId }),

  fetchUnreadCounts: (accountId: string) =>
    invokeCommand<UnreadCounts>("get_unread_counts", { accountId }),

  fetchUnclassifiedThreads: (accountId: string, limit: number, offset: number) =>
    invokeCommand<ThreadPage>("get_unclassified_threads", { accountId, limit, offset }),

  bulkDeleteMails: (mailIds: string[]) =>
    invokeCommand<BulkResult>("bulk_delete_mails", { mailIds }),

  bulkArchiveMails: (mailIds: string[]) =>
    invokeCommand<BulkResult>("bulk_archive_mails", { mailIds }),

  bulkMoveMails: (mailIds: string[], projectId: string) =>
    invokeCommand<BulkResult>("bulk_move_mails", { mailIds, projectId }),

  getMailProjects: (mailId: string) =>
    invokeCommand<MailProjects>("get_mail_projects", { mailId }),

  addRelatedProject: (mailId: string, projectId: string) =>
    invokeCommand<MailProjects>("add_related_project", { mailId, projectId }),

  removeRelatedProject: (mailId: string, projectId: string) =>
    invokeCommand<MailProjects>("remove_related_project", { mailId, projectId }),

  sendMail: (req: SendMailRequest) =>
    invokeCommand<void>("send_mail", { req }),

  /** デスクトップ通知の件名プレビュー用。直近の未読件名を新しい順に返す */
  fetchRecentUnreadSubjects: (accountId: string, limit: number) =>
    invokeCommand<string[]>("get_recent_unread_subjects", { accountId, limit }),
};
