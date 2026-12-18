import type { Mail, Thread } from "../types/mail";

/** メールを保持する表示用の状態。1 通の更新・除去はこの全部へ反映する */
export interface MailViewState {
  threads: Thread[];
  selectedThread: Thread | null;
  selectedMail: Mail | null;
  unclassifiedThreads: Thread[];
}

/** 各スレッドからメールを除去し、空になったスレッドは一覧から落とす */
export function removeFromThreads(threads: Thread[], mailId: string): Thread[] {
  return threads
    .map((t) => removeMailFromThread(t, mailId))
    .filter((t): t is Thread => t !== null);
}

/** スレッドからメールを除去する。空になったら null（スレッドごと除去） */
function removeMailFromThread(thread: Thread, mailId: string): Thread | null {
  if (!thread.mails.some((m) => m.id === mailId)) return thread;
  const mails = thread.mails.filter((m) => m.id !== mailId);
  if (mails.length === 0) return null;
  return {
    ...thread,
    mails,
    mail_count: mails.length,
    last_date: mails[mails.length - 1].date,
  };
}

function patchThread(thread: Thread, mailId: string, patch: Partial<Mail>): Thread {
  if (!thread.mails.some((m) => m.id === mailId)) return thread;
  return { ...thread, mails: thread.mails.map((m) => (m.id === mailId ? { ...m, ...patch } : m)) };
}

/** メール 1 通の変更を、そのメールを持つ表示用の全状態へ反映する */
export function patchMail(state: MailViewState, mailId: string, patch: Partial<Mail>): Partial<MailViewState> {
  return {
    threads: state.threads.map((t) => patchThread(t, mailId, patch)),
    selectedThread: state.selectedThread
      ? patchThread(state.selectedThread, mailId, patch)
      : null,
    selectedMail:
      state.selectedMail?.id === mailId
        ? { ...state.selectedMail, ...patch }
        : state.selectedMail,
    unclassifiedThreads: state.unclassifiedThreads.map((t) => patchThread(t, mailId, patch)),
  };
}

/** 表示用の全状態からメール 1 通を取り除く */
export function removeMail(state: MailViewState, mailId: string): Partial<MailViewState> {
  return {
    threads: removeFromThreads(state.threads, mailId),
    selectedThread: state.selectedThread
      ? removeMailFromThread(state.selectedThread, mailId)
      : null,
    selectedMail: state.selectedMail?.id === mailId ? null : state.selectedMail,
    unclassifiedThreads: removeFromThreads(state.unclassifiedThreads, mailId),
  };
}
