import { describe, it, expect, vi, beforeEach } from "vitest";
import { isSyncing, useMailStore, selectUnclassifiedCount } from "../../stores/mailStore";
import { useAccountStore } from "../../stores/accountStore";
import { useProjectStore } from "../../stores/projectStore";
import { useUiStore } from "../../stores/uiStore";
import { useErrorStore } from "../../stores/errorStore";
import type { Mail, Thread } from "../../types/mail";

function makeMail(id: string, overrides: Partial<Mail> = {}): Mail {
  return {
    id,
    account_id: "acc1",
    folder: "INBOX",
    message_id: `<${id}@example.com>`,
    in_reply_to: null,
    references: null,
    from_addr: "sender@example.com",
    to_addr: "me@example.com",
    cc_addr: null,
    subject: "Subject",
    body_text: "body",
    body_html: null,
    date: "2026-07-12T10:00:00",
    has_attachments: false,
    raw_size: null,
    uid: 1,
    flags: null,
    is_read: false,
    is_flagged: false,
    fetched_at: "2026-07-12T00:00:00",
    ...overrides,
  };
}

function makeThread(mails: Mail[]): Thread {
  return {
    thread_id: mails[0]?.message_id ?? "t1",
    subject: mails[0]?.subject ?? "Subject",
    last_date: mails[mails.length - 1]?.date ?? "",
    mail_count: mails.length,
    from_addrs: [],
    mails,
    projects: [],
  };
}

const mockInvoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => mockInvoke(...args),
}));

const mockNotifyNewMail = vi.fn();
vi.mock("../../utils/notifyNewMail", () => ({
  notifyNewMail: (...args: unknown[]) => mockNotifyNewMail(...args),
}));

let syncProgressHandler: ((event: { payload: unknown }) => void) | null = null;
let newMailHandler: ((event: { payload: unknown }) => void) | null = null;
let newMailImportedHandler: ((event: { payload: unknown }) => void) | null = null;
let backfillProgressHandler: ((event: { payload: unknown }) => void) | null = null;
const mockUnlisten = vi.fn();
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn((name: string, handler: (event: { payload: unknown }) => void) => {
    if (name === "sync-progress") syncProgressHandler = handler;
    if (name === "new-mail-detected") newMailHandler = handler;
    if (name === "new-mail-imported") newMailImportedHandler = handler;
    if (name === "backfill-progress") backfillProgressHandler = handler;
    return Promise.resolve(mockUnlisten);
  }),
}));

describe("mailStore", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useMailStore.setState({
      threads: [],
      selectedThread: null,
      selectedMail: null,
      syncingAccounts: {},
      reauthAccounts: {},
      unclassifiedThreads: [],
      syncProgress: null,
      unreadCounts: { by_project: {}, unclassified: 0 },
      backfilling: false,
      backfillProgress: null,
      backfillExhausted: {},
    });
    useAccountStore.setState({ selectedAccountId: "acc1" });
    useProjectStore.setState({ selectedProjectId: null });
    useUiStore.setState({ viewMode: "threads" });
    useErrorStore.setState({ toasts: [] });
  });

  describe("fetchThreadsByProject", () => {
    it("sets threads on success", async () => {
      useProjectStore.setState({ selectedProjectId: "p1" });
      const threads = [makeThread([makeMail("m1")])];
      mockInvoke.mockResolvedValue({ threads, has_more: false });

      await useMailStore.getState().fetchThreadsByProject("p1");

      expect(mockInvoke).toHaveBeenCalledWith("get_threads_by_project", {
        projectId: "p1",
        limit: 200,
        offset: 0,
      });
      expect(useMailStore.getState().threads).toEqual(threads);
      expect(useMailStore.getState().hasMoreThreads).toBe(false);
    });

    it("clears threads and reports an error toast on failure", async () => {
      useProjectStore.setState({ selectedProjectId: "p1" });
      useMailStore.setState({ threads: [makeThread([makeMail("m1")])] });
      mockInvoke.mockRejectedValue("project fetch error");

      await useMailStore.getState().fetchThreadsByProject("p1");

      expect(useMailStore.getState().threads).toEqual([]);
      const toasts = useErrorStore.getState().toasts;
      expect(toasts).toHaveLength(1);
      expect(toasts[0]).toMatchObject({
        kind: "error",
        message: "project fetch error",
      });
    });

    it("does not overwrite threads when the selected project changed during fetch", async () => {
      useProjectStore.setState({ selectedProjectId: "p1" });
      let resolveFetch!: (page: { threads: Thread[]; has_more: boolean }) => void;
      mockInvoke.mockReturnValue(
        new Promise<{ threads: Thread[]; has_more: boolean }>((resolve) => {
          resolveFetch = resolve;
        }),
      );

      const pending = useMailStore.getState().fetchThreadsByProject("p1");
      // 取得中に別案件へ切り替わった（高速切替の競合）
      useProjectStore.setState({ selectedProjectId: "p2" });
      resolveFetch({ threads: [makeThread([makeMail("stale")])], has_more: false });
      await pending;

      expect(useMailStore.getState().threads).toEqual([]);
    });
  });

  describe("案件ビュー以外では最後に選んだ案件を参照しない", () => {
    beforeEach(() => {
      // 案件ビューを離れても selectedProjectId は残る
      useProjectStore.setState({ selectedProjectId: "p1" });
      useUiStore.setState({ viewMode: "threads" });
      useAccountStore.setState({ selectedAccountId: "acc1" });
    });

    it("fetchMoreThreads は INBOX の続きを取得する", async () => {
      useMailStore.setState({ threads: [makeThread([makeMail("m1")])], hasMoreThreads: true });
      mockInvoke.mockResolvedValue({ threads: [], has_more: false });
      await useMailStore.getState().fetchMoreThreads();
      expect(mockInvoke).toHaveBeenCalledWith("get_threads", expect.anything());
      expect(mockInvoke).not.toHaveBeenCalledWith("get_threads_by_project", expect.anything());
    });

    it("集約表示で子案件への確定は一覧に残し、サブツリー外への修正だけ取り除く", () => {
      const proj = (id: string, parent: string | null) => ({
        id, account_id: "acc1", name: id, description: null, color: null,
        is_archived: false, parent_id: parent, created_at: "", updated_at: "",
      });
      useProjectStore.setState({
        selectedProjectId: "parent",
        projects: [proj("parent", null), proj("c1", "parent"), proj("c2", "parent"), proj("other", null)],
      });
      useUiStore.setState({ viewMode: "project" });
      useMailStore.setState({ threads: [makeThread([makeMail("m1")])] });

      useMailStore.getState().applyAssignmentApproved("m1", "c1");
      expect(useMailStore.getState().threads).toHaveLength(1);
      useMailStore.getState().applyAssignmentApproved("m1", "c2");
      expect(useMailStore.getState().threads).toHaveLength(1);
      useMailStore.getState().applyAssignmentApproved("m1", "other");
      expect(useMailStore.getState().threads).toHaveLength(0);
    });

    it("applyAssignmentApproved は INBOX の一覧からメールを取り除かない", () => {
      useMailStore.setState({ threads: [makeThread([makeMail("m1")])] });
      useMailStore.getState().applyAssignmentApproved("m1", "p2");
      expect(useMailStore.getState().threads).toHaveLength(1);
    });
  });

  describe("メールの案件移動の反映（#363）", () => {
    const unreadCalls = () => mockInvoke.mock.calls.filter((c) => c[0] === "get_unread_counts");

    beforeEach(() => {
      useAccountStore.setState({ selectedAccountId: "acc1" });
      mockInvoke.mockImplementation((cmd: unknown) => {
        if (cmd === "bulk_move_mails") return Promise.resolve({ succeeded: ["m1"], failed: [] });
        if (cmd === "get_unread_counts") return Promise.resolve({ by_project: {}, unclassified: 0 });
        return Promise.resolve(null);
      });
    });

    it("一括移動は未読バッジを取り直す", async () => {
      await useMailStore.getState().bulkMoveMails(["m1"], "p2");
      expect(unreadCalls()).toHaveLength(1);
    });

    it.each(["threads", "search", "unclassified", "project"] as const)(
      "%s ビューでの割り当ては、表示に残るべきメールを除かない",
      (viewMode) => {
        const m1 = makeMail("m1");
        useProjectStore.setState({ selectedProjectId: "p1" });
        useUiStore.setState({ viewMode });
        useMailStore.setState({
          threads: [makeThread([m1])],
          selectedThread: makeThread([m1]),
          selectedMail: m1,
          unclassifiedThreads: [makeThread([m1])],
        });
        useMailStore.getState().handleMailAssigned({ mail_id: "m1", project_id: "p2" });
        const s = useMailStore.getState();
        // 未分類側はどのビューでも除く。INBOX と検索は案件に関係なくメールを出し続ける
        expect(s.unclassifiedThreads).toHaveLength(0);
        const keepsOpen = viewMode === "threads" || viewMode === "search";
        expect(s.selectedMail?.id ?? null).toBe(keepsOpen ? "m1" : null);
        expect(s.selectedThread === null).toBe(!keepsOpen);
        expect(s.threads).toHaveLength(viewMode === "project" ? 0 : 1);
        expect(unreadCalls()).toHaveLength(1);
      },
    );

    it("移動先が表示中の案件なら一覧から消さず、右ペインのメールも保つ（再取得で最新化）", () => {
      const m1 = makeMail("m1");
      useProjectStore.setState({ selectedProjectId: "p2" });
      useUiStore.setState({ viewMode: "project" });
      useMailStore.setState({ threads: [makeThread([m1])], selectedMail: m1 });
      useMailStore.getState().onMailsMoved(["m1"], "p2");
      expect(useMailStore.getState().threads).toHaveLength(1);
      expect(useMailStore.getState().selectedMail?.id).toBe("m1");
      expect(mockInvoke.mock.calls.some((c) => c[0] === "get_threads_by_project")).toBe(true);
    });

    it("表示中の案件の外へ移したら一覧から除く", () => {
      useProjectStore.setState({ selectedProjectId: "p1" });
      useUiStore.setState({ viewMode: "project" });
      useMailStore.setState({ threads: [makeThread([makeMail("m1")])] });
      useMailStore.getState().onMailsMoved(["m1"], "p2");
      expect(useMailStore.getState().threads).toHaveLength(0);
    });

    it("成功が 0 件なら何もしない（未読も取り直さない）", async () => {
      mockInvoke.mockImplementation((cmd: unknown) =>
        cmd === "bulk_move_mails" ? Promise.resolve({ succeeded: [], failed: [{ id: "m1", error: "x" }] }) : Promise.resolve(null),
      );
      await useMailStore.getState().bulkMoveMails(["m1"], "p2");
      expect(unreadCalls()).toHaveLength(0);
    });

    it("分類の承認で別案件へ修正したときも未読を取り直す", () => {
      useMailStore.getState().applyAssignmentApproved("m1", "p2");
      expect(unreadCalls()).toHaveLength(1);
    });
  });

  describe("fetchThreads", () => {
    it("sets threads on success", async () => {
      const threads = [
        { thread_id: "t1", subject: "Thread A", last_date: "2026-04-13", mail_count: 2, from_addrs: ["a@b.com"], mails: [], projects: [] },
      ];
      mockInvoke.mockResolvedValue({ threads, has_more: false });

      await useMailStore.getState().fetchThreads("acc1", "INBOX");

      expect(mockInvoke).toHaveBeenCalledWith("get_threads", {
        accountId: "acc1",
        folder: "INBOX",
        limit: 200,
        offset: 0,
      });
      expect(useMailStore.getState().threads).toEqual(threads);
    });

    it("reports an error toast on failure", async () => {
      mockInvoke.mockRejectedValue("fetch error");

      await useMailStore.getState().fetchThreads("acc1", "INBOX");

      const toasts = useErrorStore.getState().toasts;
      expect(toasts).toHaveLength(1);
      expect(toasts[0]).toMatchObject({ kind: "error", message: "fetch error" });
    });
  });

  describe("syncAccount", () => {
    it("sets syncing state and returns count", async () => {
      mockInvoke.mockResolvedValue(5);

      const count = await useMailStore.getState().syncAccount("acc1");

      expect(count).toBe(5);
      expect(isSyncing(useMailStore.getState(), "acc1")).toBe(false);
    });

    it("returns 0 and reports an error toast on failure", async () => {
      mockInvoke.mockRejectedValue("sync error");

      const count = await useMailStore.getState().syncAccount("acc1");

      expect(count).toBe(0);
      expect(isSyncing(useMailStore.getState(), "acc1")).toBe(false);
      expect(
        useErrorStore.getState().toasts.some((t) => t.kind === "error" && t.message === "sync error"),
      ).toBe(true);
    });

    it("sets needsReauth on reauth error", async () => {
      mockInvoke.mockRejectedValue("Reauth required: acc1");

      const count = await useMailStore.getState().syncAccount("acc1");

      expect(count).toBe(0);
      expect(useMailStore.getState().reauthAccounts).toEqual({ acc1: true });
      expect(isSyncing(useMailStore.getState(), "acc1")).toBe(false);
    });

    it("refreshes unread counts after successful sync", async () => {
      mockInvoke.mockImplementation((cmd: unknown) =>
        cmd === "sync_account"
          ? Promise.resolve(5)
          : Promise.resolve({ by_project: {}, unclassified: 0 }),
      );

      await useMailStore.getState().syncAccount("acc1");

      expect(mockInvoke).toHaveBeenCalledWith("get_unread_counts", {
        accountId: "acc1",
      });
    });

    it("does not set needsReauth on other errors", async () => {
      mockInvoke.mockRejectedValue("IMAP connection failed");

      await useMailStore.getState().syncAccount("acc1");

      expect(useMailStore.getState().reauthAccounts.acc1).toBeFalsy();
    });

    it("tracks syncing per account", async () => {
      let resolve!: (n: number) => void;
      mockInvoke.mockImplementation((cmd: unknown) =>
        cmd === "sync_account"
          ? new Promise<number>((r) => {
              resolve = r;
            })
          : Promise.resolve({ by_project: {}, unclassified: 0 }),
      );

      const pending = useMailStore.getState().syncAccount("acc1");

      expect(isSyncing(useMailStore.getState(), "acc1")).toBe(true);
      expect(isSyncing(useMailStore.getState(), "acc2")).toBe(false);
      resolve(0);
      await pending;
      expect(isSyncing(useMailStore.getState(), "acc1")).toBe(false);
    });

    it("keeps the reauth prompt until the account syncs successfully", async () => {
      // 同期の開始で下ろすと、失敗が続くたびに再ログイン表示がちらつく
      useMailStore.setState({ reauthAccounts: { acc1: true } });
      let resolve!: (n: number) => void;
      mockInvoke.mockImplementation((cmd: unknown) =>
        cmd === "sync_account"
          ? new Promise<number>((r) => {
              resolve = r;
            })
          : Promise.resolve({ by_project: {}, unclassified: 0 }),
      );

      const pending = useMailStore.getState().syncAccount("acc1");
      expect(useMailStore.getState().reauthAccounts.acc1).toBe(true);
      resolve(0);
      await pending;
      expect(useMailStore.getState().reauthAccounts.acc1).toBeUndefined();
    });

    it("keeps another account's reauth flag when this account syncs", async () => {
      useMailStore.setState({ reauthAccounts: { acc2: true } });
      mockInvoke.mockImplementation((cmd: unknown) =>
        cmd === "sync_account"
          ? Promise.resolve(1)
          : Promise.resolve({ by_project: {}, unclassified: 0 }),
      );

      await useMailStore.getState().syncAccount("acc1");

      expect(useMailStore.getState().reauthAccounts).toEqual({ acc2: true });
    });

    it("resyncs the reauthenticated account after a successful reauth", async () => {
      mockInvoke.mockImplementation((cmd: unknown) => {
        if (cmd === "handle_oauth_callback") return Promise.resolve("acc2");
        if (cmd === "get_accounts") return Promise.resolve([]);
        if (cmd === "sync_account") return Promise.resolve(0);
        return Promise.resolve({ by_project: {}, unclassified: 0 });
      });
      useAccountStore.setState({ oauthStatus: "waiting", reauthAccountId: "acc2" });

      await useAccountStore
        .getState()
        .handleOAuthCallback("pigeon://oauth/callback?code=abc");

      expect(mockInvoke).toHaveBeenCalledWith("sync_account", { accountId: "acc2" });
    });

    it("does not sync when a new account is added by OAuth", async () => {
      mockInvoke.mockResolvedValue([]);
      useAccountStore.setState({ oauthStatus: "waiting", reauthAccountId: null });

      await useAccountStore
        .getState()
        .handleOAuthCallback("pigeon://oauth/callback?code=abc");

      expect(useAccountStore.getState().oauthStatus).toBe("success");
      expect(mockInvoke).not.toHaveBeenCalledWith("sync_account", expect.anything());
    });
  });

  describe("selectThread", () => {
    it("sets selectedThread and clears selectedMail", () => {
      const thread = { thread_id: "t1", subject: "A", last_date: "", mail_count: 1, from_addrs: [], mails: [], projects: [] };
      useMailStore.setState({ selectedMail: { id: "m1" } as never });

      useMailStore.getState().selectThread(thread);

      expect(useMailStore.getState().selectedThread).toEqual(thread);
      expect(useMailStore.getState().selectedMail).toBeNull();
    });

    it("clears selectedThread with null", () => {
      useMailStore.getState().selectThread(null);
      expect(useMailStore.getState().selectedThread).toBeNull();
    });
  });

  describe("selectMail", () => {
    it("sets selectedMail without marking when already read", () => {
      const mail = makeMail("m1", { is_read: true });
      useMailStore.getState().selectMail(mail);
      expect(useMailStore.getState().selectedMail).toEqual(mail);
      expect(mockInvoke).not.toHaveBeenCalledWith("mark_read", expect.anything());
    });

    it("marks unread mail as read and invokes mark_read", () => {
      mockInvoke.mockResolvedValue(undefined);
      const mail = makeMail("m1");
      useMailStore.setState({ unclassifiedThreads: [makeThread([mail])] });

      useMailStore.getState().selectMail(mail);

      expect(mockInvoke).toHaveBeenCalledWith("mark_read", {
        accountId: "acc1",
        mailId: "m1",
      });
      expect(useMailStore.getState().selectedMail?.is_read).toBe(true);
      expect(useMailStore.getState().unclassifiedThreads.flatMap((t) => t.mails)[0].is_read).toBe(true);
    });

    it("updates is_read inside threads too", () => {
      mockInvoke.mockResolvedValue(undefined);
      const mail = makeMail("m1");
      const thread = makeThread([mail]);
      useMailStore.setState({ threads: [thread], selectedThread: thread });

      useMailStore.getState().selectMail(mail);

      expect(useMailStore.getState().threads[0].mails[0].is_read).toBe(true);
      expect(useMailStore.getState().selectedThread?.mails[0].is_read).toBe(true);
    });

    it("keeps local read state even when mark_read fails", async () => {
      mockInvoke.mockRejectedValue("imap down");
      const mail = makeMail("m1");

      useMailStore.getState().selectMail(mail);
      await Promise.resolve();

      expect(useMailStore.getState().selectedMail?.is_read).toBe(true);
    });
  });

  describe("selectThread marks displayed mail as read", () => {
    it("marks the last mail of the thread (the displayed one)", () => {
      mockInvoke.mockResolvedValue(undefined);
      const m1 = makeMail("m1", { is_read: true });
      const m2 = makeMail("m2");
      const thread = makeThread([m1, m2]);
      useMailStore.setState({ threads: [thread] });

      useMailStore.getState().selectThread(thread);

      expect(mockInvoke).toHaveBeenCalledWith("mark_read", {
        accountId: "acc1",
        mailId: "m2",
      });
      expect(useMailStore.getState().selectedThread?.mails[1].is_read).toBe(true);
      expect(useMailStore.getState().threads[0].mails[1].is_read).toBe(true);
    });

    it("does not invoke mark_read when displayed mail is already read", () => {
      const thread = makeThread([makeMail("m1", { is_read: true })]);
      useMailStore.getState().selectThread(thread);
      expect(mockInvoke).not.toHaveBeenCalledWith("mark_read", expect.anything());
    });

    it("handles empty thread and null safely", () => {
      useMailStore.getState().selectThread(makeThread([]));
      useMailStore.getState().selectThread(null);
      expect(mockInvoke).not.toHaveBeenCalledWith("mark_read", expect.anything());
    });
  });

  describe("アカウント・ビューの世代照合（#412）", () => {
    type Page = { threads: Thread[]; has_more: boolean };
    const deferred = () => {
      let resolve!: (p: Page) => void;
      const promise = new Promise<Page>((r) => (resolve = r));
      return { promise, resolve };
    };

    it("表示中でないアカウントの未読数では表示中のバッジを置き換えない", async () => {
      useAccountStore.setState({ selectedAccountId: "acc1" });
      useMailStore.setState({ unreadCounts: { by_project: { p1: 3 }, unclassified: 2 } });
      mockInvoke.mockResolvedValue({ by_project: {}, unclassified: 0 });

      await useMailStore.getState().fetchUnreadCounts("accB");

      expect(useMailStore.getState().unreadCounts).toEqual({ by_project: { p1: 3 }, unclassified: 2 });
    });

    it("アカウントを切り替えた時点で前アカウントの一覧を空にする（応答待ち・取得失敗でも残さない）", () => {
      useMailStore.setState({
        threads: [makeThread([makeMail("a0")])],
        unclassifiedThreads: [makeThread([makeMail("u0")])],
        hasMoreThreads: true,
        hasMoreUnclassified: true,
      });

      useAccountStore.setState({ selectedAccountId: "accB" });

      const st = useMailStore.getState();
      expect(st.threads).toEqual([]);
      expect(st.unclassifiedThreads).toEqual([]);
      expect(st.hasMoreThreads).toBe(false);
      expect(st.hasMoreUnclassified).toBe(false);
    });

    it("切替前に出した取得の応答は、切替後に返っても一覧へ入れない", async () => {
      const slow = deferred();
      mockInvoke.mockReturnValueOnce(slow.promise);
      const pending = useMailStore.getState().fetchThreads("acc1", "INBOX");
      useAccountStore.setState({ selectedAccountId: "accB" });
      slow.resolve({ threads: [makeThread([makeMail("a-late")])], has_more: false });
      await pending;
      expect(useMailStore.getState().threads).toEqual([]);
    });

    it("古い fetchThreads の応答は新しい取得の結果を上書きしない", async () => {
      const first = deferred();
      const second = deferred();
      mockInvoke.mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise);

      const a = useMailStore.getState().fetchThreads("acc1", "INBOX");
      const b = useMailStore.getState().fetchThreads("acc1", "INBOX");
      second.resolve({ threads: [makeThread([makeMail("new")])], has_more: false });
      await b;
      first.resolve({ threads: [makeThread([makeMail("old")])], has_more: true });
      await a;

      const ids = useMailStore.getState().threads.flatMap((t) => t.mails.map((m) => m.id));
      expect(ids).toEqual(["new"]);
    });

    it("続きの読み込み中に一覧が取り直されたら、件数が同じでも追記しない", async () => {
      const full = Array.from({ length: 2 }, (_, i) => makeThread([makeMail(`a${i}`)]));
      useMailStore.setState({ threads: full, hasMoreThreads: true });
      const more = deferred();
      mockInvoke.mockReturnValueOnce(more.promise);
      const pending = useMailStore.getState().fetchMoreThreads();
      // 別アカウントへ切替わり、同じ件数の先頭ページで置き換わる
      mockInvoke.mockResolvedValueOnce({
        threads: [makeThread([makeMail("b0")]), makeThread([makeMail("b1")])],
        has_more: true,
      });
      await useMailStore.getState().fetchThreads("accB", "INBOX");
      more.resolve({ threads: [makeThread([makeMail("a-more")])], has_more: false });
      await pending;

      const ids = useMailStore.getState().threads.flatMap((t) => t.mails.map((m) => m.id));
      expect(ids).toEqual(["b0", "b1"]);
    });

    it("続きの未分類の応答は、取り直し後なら追記しない", async () => {
      useMailStore.setState({
        unclassifiedThreads: [makeThread([makeMail("u0")])],
        hasMoreUnclassified: true,
      });
      const more = deferred();
      mockInvoke.mockReturnValueOnce(more.promise);
      const pending = useMailStore.getState().fetchMoreUnclassified("acc1");
      mockInvoke.mockResolvedValueOnce({ threads: [makeThread([makeMail("v0")])], has_more: true });
      await useMailStore.getState().fetchUnclassified("accB");
      more.resolve({ threads: [makeThread([makeMail("u-more")])], has_more: false });
      await pending;

      const ids = useMailStore.getState().unclassifiedThreads.flatMap((t) => t.mails.map((m) => m.id));
      expect(ids).toEqual(["v0"]);
    });
  });

  describe("markMailRead の未読数の再取得（#339）", () => {
    it("続けて既読にしても、未読数の取り直しは落ち着いてから1回", async () => {
      vi.useFakeTimers();
      try {
        useAccountStore.setState({ selectedAccountId: "acc1" });
        mockInvoke.mockResolvedValue(null);
        for (const id of ["m1", "m2", "m3"]) {
          useMailStore.getState().markMailRead(makeMail(id));
          await vi.advanceTimersByTimeAsync(50);
        }
        await vi.advanceTimersByTimeAsync(1000);
        const calls = mockInvoke.mock.calls.map((c) => c[0]);
        expect(calls.filter((c) => c === "mark_read")).toHaveLength(3);
        expect(calls.filter((c) => c === "get_unread_counts")).toHaveLength(1);
      } finally {
        vi.useRealTimers();
      }
    });
  });

  describe("fetchUnreadCounts", () => {
    it("stores unread counts on success", async () => {
      const counts = { by_project: { p1: 3 }, unclassified: 2 };
      mockInvoke.mockResolvedValue(counts);

      await useMailStore.getState().fetchUnreadCounts("acc1");

      expect(mockInvoke).toHaveBeenCalledWith("get_unread_counts", {
        accountId: "acc1",
      });
      expect(useMailStore.getState().unreadCounts).toEqual(counts);
    });

    it("keeps previous counts on failure", async () => {
      useMailStore.setState({ unreadCounts: { by_project: { p1: 1 }, unclassified: 0 } });
      mockInvoke.mockRejectedValue("boom");

      await useMailStore.getState().fetchUnreadCounts("acc1");

      expect(useMailStore.getState().unreadCounts).toEqual({
        by_project: { p1: 1 },
        unclassified: 0,
      });
    });
  });

  describe("fetchUnclassified", () => {
    it("sets unclassifiedThreads and derives the mail count on success", async () => {
      const m1 = { id: "m1", subject: "Re: Test" };
      const m2 = { id: "m2", subject: "Re: Test" };
      const threads = [
        { thread_id: "t1", subject: "Re: Test", last_date: "", mail_count: 2, from_addrs: [], mails: [m1, m2], projects: [] },
      ];
      mockInvoke.mockResolvedValue({ threads, has_more: false });

      await useMailStore.getState().fetchUnclassified("acc1");

      expect(mockInvoke).toHaveBeenCalledWith("get_unclassified_threads", {
        accountId: "acc1",
        limit: 200,
        offset: 0,
      });
      expect(useMailStore.getState().unclassifiedThreads).toEqual(threads);
      // 件数はスレッド数ではなくメール数
      expect(selectUnclassifiedCount(useMailStore.getState())).toBe(2);
    });

    it("reports an error toast on failure", async () => {
      mockInvoke.mockRejectedValue("fetch error");

      await useMailStore.getState().fetchUnclassified("acc1");

      const toasts = useErrorStore.getState().toasts;
      expect(toasts).toHaveLength(1);
      expect(toasts[0]).toMatchObject({ kind: "error", message: "fetch error" });
    });
  });

  describe("removeUnclassifiedMail", () => {
    it("removes a specific mail from unclassified threads", () => {
      useMailStore.setState({
        unclassifiedThreads: [
          { thread_id: "t", mails: [{ id: "m1" }, { id: "m2" }] } as never,
        ],
      });

      useMailStore.getState().removeUnclassifiedMail("m1");

      expect(useMailStore.getState().unclassifiedThreads.flatMap((t) => t.mails)).toHaveLength(1);
      expect(useMailStore.getState().unclassifiedThreads.flatMap((t) => t.mails)[0].id).toBe("m2");
    });
  });

  describe("bulkMoveMails", () => {
    beforeEach(() => {
      useProjectStore.setState({ selectedProjectId: "src" });
      useUiStore.setState({ viewMode: "project" });
    });

    it("removes succeeded mails from threads (案件ビューから移動元メールを消す)", async () => {
      const m1 = makeMail("m1");
      const m2 = makeMail("m2");
      useMailStore.setState({ threads: [makeThread([m1, m2])] });
      mockInvoke.mockResolvedValue({ succeeded: ["m1"], failed: [] });

      await useMailStore.getState().bulkMoveMails(["m1"], "proj1");

      const remaining = useMailStore.getState().threads.flatMap((t) => t.mails);
      expect(remaining.map((m) => m.id)).toEqual(["m2"]);
    });

    it("removes succeeded mails from unclassifiedThreads too", async () => {
      const m1 = makeMail("m1");
      const m2 = makeMail("m2");
      useMailStore.setState({
        unclassifiedThreads: [makeThread([m1, m2])],
      });
      mockInvoke.mockResolvedValue({ succeeded: ["m1"], failed: [] });

      await useMailStore.getState().bulkMoveMails(["m1"], "proj1");

      expect(
        useMailStore.getState().unclassifiedThreads.flatMap((t) => t.mails).map((m) => m.id),
      ).toEqual(["m2"]);
      const remaining = useMailStore
        .getState()
        .unclassifiedThreads.flatMap((t) => t.mails);
      expect(remaining.map((m) => m.id)).toEqual(["m2"]);
    });

    it("keeps failed mails in place (部分失敗は残す)", async () => {
      const m1 = makeMail("m1");
      const m2 = makeMail("m2");
      useMailStore.setState({ threads: [makeThread([m1, m2])] });
      mockInvoke.mockResolvedValue({
        succeeded: ["m1"],
        failed: [["m2", "権限エラー"]],
      });

      await useMailStore.getState().bulkMoveMails(["m1", "m2"], "proj1");

      const remaining = useMailStore.getState().threads.flatMap((t) => t.mails);
      expect(remaining.map((m) => m.id)).toEqual(["m2"]);
    });

    it("drops a thread entirely when all its mails are moved", async () => {
      const m1 = makeMail("m1");
      useMailStore.setState({ threads: [makeThread([m1])] });
      mockInvoke.mockResolvedValue({ succeeded: ["m1"], failed: [] });

      await useMailStore.getState().bulkMoveMails(["m1"], "proj1");

      expect(useMailStore.getState().threads).toHaveLength(0);
    });
  });

  describe("deleteMail", () => {
    it("invokes delete_mail and removes the mail from all state on success", async () => {
      const m1 = makeMail("m1");
      const m2 = makeMail("m2");
      const thread = makeThread([m1, m2]);
      useMailStore.setState({
        threads: [thread],
        selectedThread: thread,
        selectedMail: m1,
        unclassifiedThreads: [makeThread([m1])],
      });
      mockInvoke.mockResolvedValue(undefined);

      await useMailStore.getState().deleteMail(m1);

      expect(mockInvoke).toHaveBeenCalledWith("delete_mail", {
        accountId: "acc1",
        mailId: "m1",
      });
      const s = useMailStore.getState();
      expect(s.threads[0].mails.map((m) => m.id)).toEqual(["m2"]);
      expect(s.threads[0].mail_count).toBe(1);
      expect(s.selectedThread?.mails.map((m) => m.id)).toEqual(["m2"]);
      expect(s.selectedMail).toBeNull();
      expect(s.unclassifiedThreads).toHaveLength(0);
    });

    it("shows a success toast on successful delete", async () => {
      const m1 = makeMail("m1");
      useMailStore.setState({ threads: [makeThread([m1])] });
      mockInvoke.mockResolvedValue(undefined);

      await useMailStore.getState().deleteMail(m1);

      const toasts = useErrorStore.getState().toasts;
      expect(toasts).toHaveLength(1);
      expect(toasts[0]).toMatchObject({ kind: "success", message: "削除しました" });
    });

    it("removes the whole thread when it becomes empty", async () => {
      const m1 = makeMail("m1");
      const thread = makeThread([m1]);
      useMailStore.setState({ threads: [thread], selectedThread: thread });
      mockInvoke.mockResolvedValue(undefined);

      await useMailStore.getState().deleteMail(m1);

      const s = useMailStore.getState();
      expect(s.threads).toHaveLength(0);
      expect(s.selectedThread).toBeNull();
    });

    it("refreshes unread counts after success", async () => {
      mockInvoke.mockResolvedValue(undefined);
      const m1 = makeMail("m1");
      useMailStore.setState({ threads: [makeThread([m1])] });

      await useMailStore.getState().deleteMail(m1);

      expect(mockInvoke).toHaveBeenCalledWith("get_unread_counts", {
        accountId: "acc1",
      });
    });

    it("keeps local state unchanged when the server delete fails", async () => {
      const m1 = makeMail("m1");
      const thread = makeThread([m1]);
      useMailStore.setState({ threads: [thread], selectedMail: m1 });
      mockInvoke.mockRejectedValue("IMAP error: EXPUNGE failed");

      await useMailStore.getState().deleteMail(m1);

      const s = useMailStore.getState();
      expect(s.threads).toHaveLength(1);
      expect(s.threads[0].mails).toHaveLength(1);
      expect(s.selectedMail?.id).toBe("m1");
      expect(mockInvoke).not.toHaveBeenCalledWith(
        "get_unread_counts",
        expect.anything(),
      );
      // 失敗時は成功トーストを出さない（エラートーストのみ）
      const toasts = useErrorStore.getState().toasts;
      expect(toasts).toHaveLength(1);
      expect(toasts[0].kind).toBe("error");
    });
  });

  describe("同じメールへの操作の二重実行ガード（#413）", () => {
    it("アーカイブの連打は 1 回しかバックエンドを呼ばない", async () => {
      const m1 = makeMail("m1");
      let release: () => void = () => {};
      mockInvoke.mockImplementation((cmd: unknown) =>
        cmd === "archive_mail" ? new Promise<void>((r) => (release = r)) : Promise.resolve(undefined),
      );

      const a = useMailStore.getState().archiveMail(m1);
      const b = useMailStore.getState().archiveMail(m1);
      release();
      await Promise.all([a, b]);

      expect(mockInvoke.mock.calls.filter((c) => c[0] === "archive_mail")).toHaveLength(1);
    });

    it("完了後は同じメールを再び操作できる（ガードを解放する）", async () => {
      const m1 = makeMail("m1");
      mockInvoke.mockResolvedValue(undefined);
      await useMailStore.getState().archiveMail(m1);
      await useMailStore.getState().archiveMail(m1);
      expect(mockInvoke.mock.calls.filter((c) => c[0] === "archive_mail")).toHaveLength(2);
    });

    it("失敗してもガードを解放する", async () => {
      const m1 = makeMail("m1");
      mockInvoke.mockRejectedValueOnce("boom").mockResolvedValue(undefined);
      await useMailStore.getState().archiveMail(m1);
      await useMailStore.getState().archiveMail(m1);
      expect(mockInvoke.mock.calls.filter((c) => c[0] === "archive_mail")).toHaveLength(2);
    });

    it("一括アーカイブは処理中のメールを除いて送る", async () => {
      const m1 = makeMail("m1");
      let release: () => void = () => {};
      mockInvoke.mockImplementation((cmd: unknown) =>
        cmd === "archive_mail"
          ? new Promise<void>((r) => (release = r))
          : Promise.resolve({ succeeded: ["m2"], failed: [] }),
      );

      const single = useMailStore.getState().archiveMail(m1);
      await useMailStore.getState().bulkArchiveMails("acc1", ["m1", "m2"]);
      release();
      await single;

      const bulk = mockInvoke.mock.calls.find((c) => c[0] === "bulk_archive_mails");
      expect(bulk?.[1]).toMatchObject({ mailIds: ["m2"] });
      expect(useErrorStore.getState().toasts.some((t) => t.message.includes("1 件は処理中"))).toBe(true);
    });
  });

  describe("archiveMail", () => {
    it("invokes archive_mail and removes the mail from view state on success", async () => {
      const m1 = makeMail("m1");
      const m2 = makeMail("m2");
      const thread = makeThread([m1, m2]);
      useMailStore.setState({
        threads: [thread],
        selectedThread: thread,
        selectedMail: m1,
        unclassifiedThreads: [makeThread([m1])],
      });
      mockInvoke.mockResolvedValue(undefined);

      await useMailStore.getState().archiveMail(m1);

      expect(mockInvoke).toHaveBeenCalledWith("archive_mail", {
        accountId: "acc1",
        mailId: "m1",
      });
      const s = useMailStore.getState();
      expect(s.threads[0].mails.map((m) => m.id)).toEqual(["m2"]);
      expect(s.selectedMail).toBeNull();
      expect(s.unclassifiedThreads).toHaveLength(0);
    });

    it("shows a success toast on successful archive", async () => {
      const m1 = makeMail("m1");
      useMailStore.setState({ threads: [makeThread([m1])] });
      mockInvoke.mockResolvedValue(undefined);

      await useMailStore.getState().archiveMail(m1);

      const toasts = useErrorStore.getState().toasts;
      expect(toasts).toHaveLength(1);
      expect(toasts[0]).toMatchObject({
        kind: "success",
        message: "アーカイブしました",
      });
    });

    it("removes the whole thread when it becomes empty and refreshes unread counts", async () => {
      const m1 = makeMail("m1");
      const thread = makeThread([m1]);
      useMailStore.setState({ threads: [thread], selectedThread: thread });
      mockInvoke.mockResolvedValue(undefined);

      await useMailStore.getState().archiveMail(m1);

      expect(useMailStore.getState().threads).toHaveLength(0);
      expect(useMailStore.getState().selectedThread).toBeNull();
      expect(mockInvoke).toHaveBeenCalledWith("get_unread_counts", {
        accountId: "acc1",
      });
    });

    it("keeps local state unchanged when the server archive fails", async () => {
      const m1 = makeMail("m1");
      const thread = makeThread([m1]);
      useMailStore.setState({ threads: [thread], selectedThread: thread });
      mockInvoke.mockRejectedValue("IMAP error: UID COPY failed");

      await useMailStore.getState().archiveMail(m1);

      const s = useMailStore.getState();
      expect(s.threads).toHaveLength(1);
      expect(s.selectedThread?.mails).toHaveLength(1);
      // 失敗時は成功トーストを出さない（エラートーストのみ）
      const toasts = useErrorStore.getState().toasts;
      expect(toasts).toHaveLength(1);
      expect(toasts[0].kind).toBe("error");
    });
  });

  describe("toggleFlagged", () => {
    it("optimistically flips is_flagged and invokes set_flagged", async () => {
      const m1 = makeMail("m1", { is_flagged: false });
      const thread = makeThread([m1]);
      useMailStore.setState({
        threads: [thread],
        selectedThread: thread,
        selectedMail: m1,
        unclassifiedThreads: [makeThread([m1])],
      });
      mockInvoke.mockResolvedValue(undefined);

      await useMailStore.getState().toggleFlagged(m1);

      expect(mockInvoke).toHaveBeenCalledWith("set_flagged", {
        accountId: "acc1",
        mailId: "m1",
        flagged: true,
      });
      const s = useMailStore.getState();
      expect(s.threads[0].mails[0].is_flagged).toBe(true);
      expect(s.selectedThread?.mails[0].is_flagged).toBe(true);
      expect(s.selectedMail?.is_flagged).toBe(true);
      expect(s.unclassifiedThreads.flatMap((t) => t.mails)[0].is_flagged).toBe(true);
    });

    it("toggles back to false when already flagged", async () => {
      const m1 = makeMail("m1", { is_flagged: true });
      useMailStore.setState({ selectedMail: m1 });
      mockInvoke.mockResolvedValue(undefined);

      await useMailStore.getState().toggleFlagged(m1);

      expect(mockInvoke).toHaveBeenCalledWith("set_flagged", {
        accountId: "acc1",
        mailId: "m1",
        flagged: false,
      });
      expect(useMailStore.getState().selectedMail?.is_flagged).toBe(false);
    });

    it("reverts local state when the server call fails", async () => {
      const m1 = makeMail("m1", { is_flagged: false });
      useMailStore.setState({ selectedMail: m1 });
      mockInvoke.mockRejectedValue("IMAP error: STORE failed");

      await useMailStore.getState().toggleFlagged(m1);

      expect(useMailStore.getState().selectedMail?.is_flagged).toBe(false);
      const toasts = useErrorStore.getState().toasts;
      expect(toasts).toHaveLength(1);
      expect(toasts[0].kind).toBe("error");
    });
  });

  describe("markMailUnread", () => {
    it("sets is_read=false, invokes mark_unread, and clears selection", async () => {
      const m1 = makeMail("m1", { is_read: true });
      const thread = makeThread([m1]);
      useMailStore.setState({
        threads: [thread],
        selectedThread: thread,
        selectedMail: m1,
        unclassifiedThreads: [makeThread([m1])],
      });
      mockInvoke.mockResolvedValue(undefined);

      await useMailStore.getState().markMailUnread(m1);

      expect(mockInvoke).toHaveBeenCalledWith("mark_unread", {
        accountId: "acc1",
        mailId: "m1",
      });
      const s = useMailStore.getState();
      expect(s.threads[0].mails[0].is_read).toBe(false);
      expect(s.unclassifiedThreads.flatMap((t) => t.mails)[0].is_read).toBe(false);
      // 選択解除: 未読化した本文を表示したまま自動既読化が再度走るのを防ぐ
      expect(s.selectedMail).toBeNull();
    });

    it("反映を待つ間は開いているメールも未読になる", () => {
      const m1 = makeMail("m1", { is_read: true });
      useMailStore.setState({ threads: [makeThread([m1])], selectedMail: m1 });
      mockInvoke.mockReturnValue(new Promise(() => {}));

      void useMailStore.getState().markMailUnread(m1);

      expect(useMailStore.getState().selectedMail?.is_read).toBe(false);
    });

    it("refreshes unread counts after success", async () => {
      const m1 = makeMail("m1", { is_read: true });
      useMailStore.setState({ threads: [makeThread([m1])] });
      mockInvoke.mockResolvedValue(undefined);

      await useMailStore.getState().markMailUnread(m1);

      expect(mockInvoke).toHaveBeenCalledWith("get_unread_counts", {
        accountId: "acc1",
      });
    });

    it("keeps local state unchanged when the server call fails", async () => {
      const m1 = makeMail("m1", { is_read: true });
      const thread = makeThread([m1]);
      useMailStore.setState({ threads: [thread], selectedMail: m1 });
      mockInvoke.mockRejectedValue("IMAP error: STORE failed");

      await useMailStore.getState().markMailUnread(m1);

      const s = useMailStore.getState();
      expect(s.threads[0].mails[0].is_read).toBe(true);
      expect(s.selectedMail?.id).toBe("m1");
      expect(s.selectedMail?.is_read).toBe(true);
    });
  });

  describe("unarchiveMail", () => {
    it("invokes unarchive_mail and updates folder to INBOX in all state on success", async () => {
      const m1 = makeMail("m1", { folder: "Archive" });
      const m2 = makeMail("m2", { folder: "Archive" });
      const thread = makeThread([m1, m2]);
      useMailStore.setState({
        threads: [thread],
        selectedThread: thread,
        selectedMail: m1,
        unclassifiedThreads: [makeThread([m1])],
      });
      mockInvoke.mockResolvedValue(undefined);

      await useMailStore.getState().unarchiveMail(m1);

      expect(mockInvoke).toHaveBeenCalledWith("unarchive_mail", {
        accountId: "acc1",
        mailId: "m1",
      });
      const s = useMailStore.getState();
      // 除去ではなく folder のローカル更新（案件ビュー・検索に表示され続ける）
      expect(s.threads[0].mails.map((m) => m.folder)).toEqual([
        "INBOX",
        "Archive",
      ]);
      expect(s.selectedThread?.mails[0].folder).toBe("INBOX");
      expect(s.selectedMail?.folder).toBe("INBOX");
      expect(s.unclassifiedThreads.flatMap((t) => t.mails)[0].folder).toBe("INBOX");
    });

    it("refreshes unread counts after success", async () => {
      mockInvoke.mockResolvedValue(undefined);
      const m1 = makeMail("m1", { folder: "Archive" });
      useMailStore.setState({ threads: [makeThread([m1])] });

      await useMailStore.getState().unarchiveMail(m1);

      expect(mockInvoke).toHaveBeenCalledWith("get_unread_counts", {
        accountId: "acc1",
      });
    });

    it("keeps local state unchanged when the backend fails", async () => {
      const m1 = makeMail("m1", { folder: "Archive" });
      const thread = makeThread([m1]);
      useMailStore.setState({ threads: [thread], selectedMail: m1 });
      mockInvoke.mockRejectedValue("Validation error: not archived");

      await useMailStore.getState().unarchiveMail(m1);

      const s = useMailStore.getState();
      expect(s.threads[0].mails[0].folder).toBe("Archive");
      expect(s.selectedMail?.folder).toBe("Archive");
      expect(mockInvoke).not.toHaveBeenCalledWith(
        "get_unread_counts",
        expect.anything(),
      );
    });
  });

  describe("sync progress", () => {
    it("updates syncProgress on sync-progress events", async () => {
      await useMailStore.getState().initSyncListener();
      syncProgressHandler!({
        payload: { account_id: "acc1", done: 100, total: 5000 },
      });
      expect(useMailStore.getState().syncProgress).toEqual({
        account_id: "acc1",
        done: 100,
        total: 5000,
      });
    });

    it("refreshes lists every 500 mails and at completion, not on every batch", async () => {
      mockInvoke.mockResolvedValue([]);
      await useMailStore.getState().initSyncListener();

      syncProgressHandler!({ payload: { account_id: "acc1", done: 100, total: 1200 } });
      expect(mockInvoke).not.toHaveBeenCalledWith("get_threads", expect.anything());

      syncProgressHandler!({ payload: { account_id: "acc1", done: 500, total: 1200 } });
      expect(mockInvoke).toHaveBeenCalledWith("get_threads", {
        accountId: "acc1",
        folder: "INBOX",
        limit: 200,
        offset: 0,
      });
      expect(mockInvoke).toHaveBeenCalledWith("get_unclassified_threads", {
        accountId: "acc1",
        limit: 200,
        offset: 0,
      });

      mockInvoke.mockClear();
      mockInvoke.mockResolvedValue([]);
      syncProgressHandler!({ payload: { account_id: "acc1", done: 1200, total: 1200 } });
      expect(mockInvoke).toHaveBeenCalledWith("get_threads", {
        accountId: "acc1",
        folder: "INBOX",
        limit: 200,
        offset: 0,
      });
    });

    it("refreshes threads and unclassified when viewMode is 'threads' and the synced account is selected", async () => {
      useAccountStore.setState({ selectedAccountId: "acc1" });
      useUiStore.setState({ viewMode: "threads" });
      mockInvoke.mockResolvedValue([]);
      await useMailStore.getState().initSyncListener();

      syncProgressHandler!({ payload: { account_id: "acc1", done: 500, total: 1200 } });

      expect(mockInvoke).toHaveBeenCalledWith("get_threads", {
        accountId: "acc1",
        folder: "INBOX",
        limit: 200,
        offset: 0,
      });
      expect(mockInvoke).toHaveBeenCalledWith("get_unclassified_threads", {
        accountId: "acc1",
        limit: 200,
        offset: 0,
      });
    });

    it("does not call get_threads when viewMode is 'project' (but still refreshes unclassified)", async () => {
      useAccountStore.setState({ selectedAccountId: "acc1" });
      useUiStore.setState({ viewMode: "project" });
      mockInvoke.mockResolvedValue([]);
      await useMailStore.getState().initSyncListener();

      syncProgressHandler!({ payload: { account_id: "acc1", done: 500, total: 1200 } });

      expect(mockInvoke).not.toHaveBeenCalledWith("get_threads", expect.anything());
      expect(mockInvoke).toHaveBeenCalledWith("get_unclassified_threads", {
        accountId: "acc1",
        limit: 200,
        offset: 0,
      });
    });

    it("does not refresh anything when a different account is selected", async () => {
      useAccountStore.setState({ selectedAccountId: "acc2" });
      useUiStore.setState({ viewMode: "threads" });
      mockInvoke.mockResolvedValue([]);
      await useMailStore.getState().initSyncListener();

      syncProgressHandler!({ payload: { account_id: "acc1", done: 500, total: 1200 } });

      expect(mockInvoke).not.toHaveBeenCalledWith("get_threads", expect.anything());
      expect(mockInvoke).not.toHaveBeenCalledWith("get_unclassified_threads", expect.anything());
    });

    it("clears syncProgress when syncAccount finishes", async () => {
      mockInvoke.mockResolvedValue(3);
      useMailStore.setState({
        syncProgress: { account_id: "acc1", done: 100, total: 200 },
      });
      await useMailStore.getState().syncAccount("acc1");
      expect(useMailStore.getState().syncProgress).toBeNull();
    });

    it("still syncs when another sync of the same account is in flight", async () => {
      // バックエンドが進行中の同期の後に実行する。捨てると同期中の新着を取りこぼす
      let resolveFirst!: (n: number) => void;
      mockInvoke.mockImplementation((cmd: unknown) => {
        if (cmd === "sync_account") {
          if (!resolveFirst) {
            return new Promise<number>((r) => {
              resolveFirst = r;
            });
          }
          return Promise.resolve(2);
        }
        return Promise.resolve({ by_project: {}, unclassified: 0 });
      });

      const first = useMailStore.getState().syncAccount("acc1");
      const second = useMailStore.getState().syncAccount("acc1");
      expect(await second).toBe(2);
      expect(isSyncing(useMailStore.getState(), "acc1")).toBe(true);
      resolveFirst(0);
      await first;
      expect(isSyncing(useMailStore.getState(), "acc1")).toBe(false);
    });
  });

  describe("new mail detection (IMAP IDLE)", () => {
    it("syncs the detected account asking for a new-mail notification", async () => {
      mockInvoke.mockResolvedValue(0);
      await useMailStore.getState().initNewMailListener();

      newMailHandler!({ payload: { account_id: "acc2" } });

      // 表示中アカウント（acc1）と無関係に、検知されたアカウントを同期する
      expect(mockInvoke).toHaveBeenCalledWith("sync_account", {
        accountId: "acc2",
        notifyNewMail: true,
      });
    });

    it("requests a sync even while another sync of the account is in flight", async () => {
      // バックエンドが進行中の同期への再実行要求にまとめる
      useMailStore.setState({ syncingAccounts: { acc1: 1 } });
      mockInvoke.mockResolvedValue(0);
      await useMailStore.getState().initNewMailListener();

      newMailHandler!({ payload: { account_id: "acc1" } });

      expect(mockInvoke).toHaveBeenCalledWith("sync_account", {
        accountId: "acc1",
        notifyNewMail: true,
      });
    });

    it("notifies with the count the backend reports as newly imported", async () => {
      // 合流した再実行で取り込まれても通知できるよう、件数は呼び出しの戻り値ではなく
      // バックエンドの new-mail-imported で受け取る
      await useMailStore.getState().initNewMailListener();

      newMailImportedHandler!({ payload: { account_id: "acc1", count: 4 } });

      expect(mockNotifyNewMail).toHaveBeenCalledWith(4, "acc1");
    });

    it("does not notify from the sync result itself", async () => {
      mockInvoke.mockImplementation((cmd: unknown) =>
        cmd === "sync_account"
          ? Promise.resolve(5)
          : Promise.resolve({ by_project: {}, unclassified: 0 }),
      );
      await useMailStore.getState().initNewMailListener();

      newMailHandler!({ payload: { account_id: "acc1" } });
      await vi.waitFor(() => {
        expect(mockInvoke).toHaveBeenCalledWith("sync_account", {
          accountId: "acc1",
          notifyNewMail: true,
        });
      });
      await Promise.resolve();
      expect(mockNotifyNewMail).not.toHaveBeenCalled();
    });

    it("stops both listeners on unlisten", async () => {
      const unlisten = await useMailStore.getState().initNewMailListener();
      unlisten();
      expect(mockUnlisten).toHaveBeenCalledTimes(2);
    });
  });

  describe("bulkDeleteMails", () => {
    it("invokes bulk_delete_mails and shows a success toast on full success", async () => {
      mockInvoke.mockImplementation((cmd: unknown) =>
        cmd === "bulk_delete_mails"
          ? Promise.resolve({ succeeded: ["m1", "m2"], failed: [] })
          : Promise.resolve({ by_project: {}, unclassified: 0 }),
      );

      const result = await useMailStore.getState().bulkDeleteMails("acc1", ["m1", "m2"]);

      expect(mockInvoke).toHaveBeenCalledWith("bulk_delete_mails", {
        accountId: "acc1",
        mailIds: ["m1", "m2"],
      });
      expect(result).toEqual({ succeeded: ["m1", "m2"], failed: [] });
      expect(useErrorStore.getState().toasts.some((t) => t.kind === "success")).toBe(true);
    });

    it("shows an error toast when every mail fails", async () => {
      mockInvoke.mockResolvedValue({
        succeeded: [],
        failed: [["m1", "boom"]],
      });

      await useMailStore.getState().bulkDeleteMails("acc1", ["m1"]);

      expect(useErrorStore.getState().toasts.some((t) => t.kind === "error")).toBe(true);
    });

    it("shows an error toast (not success) on partial failure", async () => {
      mockInvoke.mockResolvedValue({
        succeeded: ["m1"],
        failed: [["m2", "boom"]],
      });

      await useMailStore.getState().bulkDeleteMails("acc1", ["m1", "m2"]);

      const toasts = useErrorStore.getState().toasts;
      expect(toasts.some((t) => t.kind === "error")).toBe(true);
      expect(toasts.some((t) => t.kind === "success")).toBe(false);
    });

    it("returns null and shows error toast when invoke rejects", async () => {
      mockInvoke.mockRejectedValue("bulk delete error");

      const result = await useMailStore.getState().bulkDeleteMails("acc1", ["m1"]);

      expect(result).toBeNull();
      expect(useErrorStore.getState().toasts.some((t) => t.kind === "error")).toBe(true);
    });
  });

  describe("bulkArchiveMails", () => {
    it("invokes bulk_archive_mails with the given ids", async () => {
      mockInvoke.mockResolvedValue({ succeeded: ["m1"], failed: [] });

      await useMailStore.getState().bulkArchiveMails("acc1", ["m1"]);

      expect(mockInvoke).toHaveBeenCalledWith("bulk_archive_mails", {
        accountId: "acc1",
        mailIds: ["m1"],
      });
    });
  });

  describe("bulkMoveMails", () => {
    it("invokes bulk_move_mails with mailIds and projectId", async () => {
      mockInvoke.mockResolvedValue({ succeeded: ["m1", "m2"], failed: [] });

      const result = await useMailStore.getState().bulkMoveMails(["m1", "m2"], "p1");

      expect(mockInvoke).toHaveBeenCalledWith("bulk_move_mails", {
        mailIds: ["m1", "m2"],
        projectId: "p1",
      });
      expect(result).toEqual({ succeeded: ["m1", "m2"], failed: [] });
    });
  });

  describe("backfillAccount", () => {
    it("sets backfilling state, invokes backfill_account with the given limit, and refetches lists", async () => {
      mockInvoke.mockImplementation((cmd: unknown) => {
        if (cmd === "backfill_account") {
          return Promise.resolve({ fetched: 42, exhausted: false });
        }
        return Promise.resolve([]);
      });
      useAccountStore.setState({ selectedAccountId: "acc1" });
      useUiStore.setState({ viewMode: "threads" });

      await useMailStore.getState().backfillAccount("acc1", 5000);

      expect(mockInvoke).toHaveBeenCalledWith("backfill_account", {
        accountId: "acc1",
        limit: 5000,
      });
      expect(useMailStore.getState().backfilling).toBe(false);
      expect(mockInvoke).toHaveBeenCalledWith("get_threads", {
        accountId: "acc1",
        folder: "INBOX",
        limit: 200,
        offset: 0,
      });
      expect(mockInvoke).toHaveBeenCalledWith("get_unclassified_threads", {
        accountId: "acc1",
        limit: 200,
        offset: 0,
      });
    });

    it("records exhausted=true so the caller can disable the button", async () => {
      mockInvoke.mockImplementation((cmd: unknown) =>
        cmd === "backfill_account"
          ? Promise.resolve({ fetched: 0, exhausted: true })
          : Promise.resolve([]),
      );

      await useMailStore.getState().backfillAccount("acc1", 5000);

      expect(useMailStore.getState().backfillExhausted["acc1"]).toBe(true);
    });

    it("does not refetch the thread list when a different account is selected", async () => {
      mockInvoke.mockImplementation((cmd: unknown) =>
        cmd === "backfill_account"
          ? Promise.resolve({ fetched: 10, exhausted: false })
          : Promise.resolve([]),
      );
      useAccountStore.setState({ selectedAccountId: "acc2" });
      useUiStore.setState({ viewMode: "threads" });

      await useMailStore.getState().backfillAccount("acc1", 5000);

      expect(mockInvoke).not.toHaveBeenCalledWith("get_threads", expect.anything());
    });

    it("does not start another backfill while one is in flight", async () => {
      useMailStore.setState({ backfilling: true });

      await useMailStore.getState().backfillAccount("acc1", 5000);

      expect(mockInvoke).not.toHaveBeenCalledWith("backfill_account", expect.anything());
    });

    it("reports an error toast and clears backfilling on failure", async () => {
      mockInvoke.mockRejectedValue("backfill error");

      await useMailStore.getState().backfillAccount("acc1", 5000);

      expect(useMailStore.getState().backfilling).toBe(false);
      expect(
        useErrorStore.getState().toasts.some((t) => t.kind === "error" && t.message === "backfill error"),
      ).toBe(true);
    });
  });

  describe("backfill progress", () => {
    it("updates backfillProgress on backfill-progress events", async () => {
      await useMailStore.getState().initBackfillListener();
      backfillProgressHandler!({
        payload: { account_id: "acc1", done: 100, total: 5000 },
      });
      expect(useMailStore.getState().backfillProgress).toEqual({
        account_id: "acc1",
        done: 100,
        total: 5000,
      });
    });

    it("clears backfillProgress when backfillAccount finishes", async () => {
      mockInvoke.mockImplementation((cmd: unknown) =>
        cmd === "backfill_account"
          ? Promise.resolve({ fetched: 1, exhausted: false })
          : Promise.resolve([]),
      );
      useMailStore.setState({
        backfillProgress: { account_id: "acc1", done: 100, total: 200 },
      });

      await useMailStore.getState().backfillAccount("acc1", 5000);

      expect(useMailStore.getState().backfillProgress).toBeNull();
    });

    it("returns an unlisten function", async () => {
      const unlisten = await useMailStore.getState().initBackfillListener();
      expect(unlisten).toBe(mockUnlisten);
    });
  });
});
