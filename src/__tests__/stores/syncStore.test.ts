import { describe, it, expect, vi, beforeEach } from "vitest";
import { useMailStore } from "../../stores/mailStore";
import { isSyncing, useSyncStore } from "../../stores/syncStore";
import { useAccountStore } from "../../stores/accountStore";
import { useProjectStore } from "../../stores/projectStore";
import { useUiStore } from "../../stores/uiStore";
import { useErrorStore } from "../../stores/errorStore";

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
let reauthHandler: ((event: { payload: unknown }) => void) | null = null;
let backfillProgressHandler: ((event: { payload: unknown }) => void) | null = null;
const mockUnlisten = vi.fn();
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn((name: string, handler: (event: { payload: unknown }) => void) => {
    if (name === "sync-progress") syncProgressHandler = handler;
    if (name === "new-mail-detected") newMailHandler = handler;
    if (name === "new-mail-imported") newMailImportedHandler = handler;
    if (name === "reauth-required") reauthHandler = handler;
    if (name === "backfill-progress") backfillProgressHandler = handler;
    return Promise.resolve(mockUnlisten);
  }),
}));

describe("syncStore", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useMailStore.setState({
      threads: [],
      selectedThread: null,
      selectedMail: null,
      unclassifiedThreads: [],
      unreadCounts: { by_project: {}, unclassified: 0 },
    });
    useSyncStore.setState({
      syncingAccounts: {},
      reauthAccounts: {},
      syncProgress: null,
      backfilling: false,
      backfillProgress: null,
      backfillExhausted: {},
    });
    useAccountStore.setState({ selectedAccountId: "acc1" });
    useProjectStore.setState({ selectedProjectId: null });
    useUiStore.setState({ viewMode: "threads" });
    useErrorStore.setState({ toasts: [] });
  });

  describe("syncAccount", () => {
    it("sets syncing state and returns count", async () => {
      mockInvoke.mockResolvedValue(5);

      const count = await useSyncStore.getState().syncAccount("acc1");

      expect(count).toBe(5);
      expect(isSyncing(useSyncStore.getState(), "acc1")).toBe(false);
    });

    it("returns 0 and reports an error toast on failure", async () => {
      mockInvoke.mockRejectedValue("sync error");

      const count = await useSyncStore.getState().syncAccount("acc1");

      expect(count).toBe(0);
      expect(isSyncing(useSyncStore.getState(), "acc1")).toBe(false);
      expect(
        useErrorStore.getState().toasts.some((t) => t.kind === "error" && t.message === "sync error"),
      ).toBe(true);
    });

    it("sets needsReauth on reauth error", async () => {
      mockInvoke.mockRejectedValue("Reauth required: acc1");

      const count = await useSyncStore.getState().syncAccount("acc1");

      expect(count).toBe(0);
      expect(useSyncStore.getState().reauthAccounts).toEqual({ acc1: true });
      expect(isSyncing(useSyncStore.getState(), "acc1")).toBe(false);
    });

    it("refreshes unread counts after successful sync", async () => {
      mockInvoke.mockImplementation((cmd: unknown) =>
        cmd === "sync_account"
          ? Promise.resolve(5)
          : Promise.resolve({ by_project: {}, unclassified: 0 }),
      );

      await useSyncStore.getState().syncAccount("acc1");

      expect(mockInvoke).toHaveBeenCalledWith("get_unread_counts", {
        accountId: "acc1",
      });
    });

    it("refreshes the unclassified list after a sync that imported mails", async () => {
      // スレッド追従は同期の最後に走り、進捗での取り直しより後に終わる
      mockInvoke.mockImplementation((cmd: unknown) =>
        cmd === "sync_account" ? Promise.resolve(3) : Promise.resolve([]),
      );

      await useSyncStore.getState().syncAccount("acc1");

      expect(mockInvoke).toHaveBeenCalledWith("get_unclassified_threads", {
        accountId: "acc1",
        limit: 200,
        offset: 0,
      });
    });

    it("refreshes the unclassified list after a failed sync", async () => {
      // 失敗の前に取り込んだ分も追従している
      mockInvoke.mockImplementation((cmd: unknown) =>
        cmd === "sync_account" ? Promise.reject("IMAP connection failed") : Promise.resolve([]),
      );

      await useSyncStore.getState().syncAccount("acc1");

      expect(mockInvoke).toHaveBeenCalledWith("get_unclassified_threads", {
        accountId: "acc1",
        limit: 200,
        offset: 0,
      });
    });

    it("does not refresh the unclassified list when the sync requires reauth", async () => {
      // 接続の前に失敗していて、取り込んだメールが無い
      mockInvoke.mockImplementation((cmd: unknown) =>
        cmd === "sync_account" ? Promise.reject("Reauth required: acc1") : Promise.resolve([]),
      );

      await useSyncStore.getState().syncAccount("acc1");

      expect(mockInvoke).not.toHaveBeenCalledWith("get_unclassified_threads", expect.anything());
    });

    it("does not refresh the unclassified list after a sync that imported nothing", async () => {
      mockInvoke.mockImplementation((cmd: unknown) =>
        cmd === "sync_account" ? Promise.resolve(0) : Promise.resolve([]),
      );

      await useSyncStore.getState().syncAccount("acc1");

      expect(mockInvoke).not.toHaveBeenCalledWith("get_unclassified_threads", expect.anything());
    });

    it("does not set needsReauth on other errors", async () => {
      mockInvoke.mockRejectedValue("IMAP connection failed");

      await useSyncStore.getState().syncAccount("acc1");

      expect(useSyncStore.getState().reauthAccounts.acc1).toBeFalsy();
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

      const pending = useSyncStore.getState().syncAccount("acc1");

      expect(isSyncing(useSyncStore.getState(), "acc1")).toBe(true);
      expect(isSyncing(useSyncStore.getState(), "acc2")).toBe(false);
      resolve(0);
      await pending;
      expect(isSyncing(useSyncStore.getState(), "acc1")).toBe(false);
    });

    it("keeps the reauth prompt until the account syncs successfully", async () => {
      // 同期の開始で下ろすと、失敗が続くたびに再ログイン表示がちらつく
      useSyncStore.setState({ reauthAccounts: { acc1: true } });
      let resolve!: (n: number) => void;
      mockInvoke.mockImplementation((cmd: unknown) =>
        cmd === "sync_account"
          ? new Promise<number>((r) => {
              resolve = r;
            })
          : Promise.resolve({ by_project: {}, unclassified: 0 }),
      );

      const pending = useSyncStore.getState().syncAccount("acc1");
      expect(useSyncStore.getState().reauthAccounts.acc1).toBe(true);
      resolve(0);
      await pending;
      expect(useSyncStore.getState().reauthAccounts.acc1).toBeUndefined();
    });

    it("keeps another account's reauth flag when this account syncs", async () => {
      useSyncStore.setState({ reauthAccounts: { acc2: true } });
      mockInvoke.mockImplementation((cmd: unknown) =>
        cmd === "sync_account"
          ? Promise.resolve(1)
          : Promise.resolve({ by_project: {}, unclassified: 0 }),
      );

      await useSyncStore.getState().syncAccount("acc1");

      expect(useSyncStore.getState().reauthAccounts).toEqual({ acc2: true });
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

    it("takes down the re-login guidance on login, without waiting for the sync", async () => {
      mockInvoke.mockImplementation((cmd: unknown) =>
        cmd === "sync_account" ? new Promise(() => {}) : Promise.resolve([]),
      );
      useSyncStore.setState({ reauthAccounts: { acc1: true, acc2: true } });
      useAccountStore.setState({ oauthStatus: "waiting", reauthAccountId: "acc2" });

      await useAccountStore
        .getState()
        .handleOAuthCallback("pigeon://oauth/callback?code=abc");

      expect(isSyncing(useSyncStore.getState(), "acc2")).toBe(true);
      expect(useSyncStore.getState().reauthAccounts).toEqual({ acc1: true });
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

  describe("sync progress", () => {
    it("updates syncProgress on sync-progress events", async () => {
      await useSyncStore.getState().initSyncListener();
      syncProgressHandler!({
        payload: { account_id: "acc1", done: 100, total: 5000 },
      });
      expect(useSyncStore.getState().syncProgress).toEqual({
        account_id: "acc1",
        done: 100,
        total: 5000,
      });
    });

    it("refreshes lists every 500 mails and at completion, not on every batch", async () => {
      mockInvoke.mockResolvedValue([]);
      await useSyncStore.getState().initSyncListener();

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
      await useSyncStore.getState().initSyncListener();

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
      await useSyncStore.getState().initSyncListener();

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
      await useSyncStore.getState().initSyncListener();

      syncProgressHandler!({ payload: { account_id: "acc1", done: 500, total: 1200 } });

      expect(mockInvoke).not.toHaveBeenCalledWith("get_threads", expect.anything());
      expect(mockInvoke).not.toHaveBeenCalledWith("get_unclassified_threads", expect.anything());
    });

    it("clears syncProgress when syncAccount finishes", async () => {
      mockInvoke.mockResolvedValue(3);
      useSyncStore.setState({
        syncProgress: { account_id: "acc1", done: 100, total: 200 },
      });
      await useSyncStore.getState().syncAccount("acc1");
      expect(useSyncStore.getState().syncProgress).toBeNull();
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

      const first = useSyncStore.getState().syncAccount("acc1");
      const second = useSyncStore.getState().syncAccount("acc1");
      expect(await second).toBe(2);
      expect(isSyncing(useSyncStore.getState(), "acc1")).toBe(true);
      resolveFirst(0);
      await first;
      expect(isSyncing(useSyncStore.getState(), "acc1")).toBe(false);
    });
  });

  describe("new mail detection (IMAP IDLE)", () => {
    it("syncs the detected account asking for a new-mail notification", async () => {
      mockInvoke.mockResolvedValue(0);
      await useSyncStore.getState().initNewMailListener();

      newMailHandler!({ payload: { account_id: "acc2" } });

      // 表示中アカウント（acc1）と無関係に、検知されたアカウントを同期する
      expect(mockInvoke).toHaveBeenCalledWith("sync_account", {
        accountId: "acc2",
        notifyNewMail: true,
      });
    });

    it("requests a sync even while another sync of the account is in flight", async () => {
      // バックエンドが進行中の同期への再実行要求にまとめる
      useSyncStore.setState({ syncingAccounts: { acc1: 1 } });
      mockInvoke.mockResolvedValue(0);
      await useSyncStore.getState().initNewMailListener();

      newMailHandler!({ payload: { account_id: "acc1" } });

      expect(mockInvoke).toHaveBeenCalledWith("sync_account", {
        accountId: "acc1",
        notifyNewMail: true,
      });
    });

    it("notifies with the count the backend reports as newly imported", async () => {
      // 合流した再実行で取り込まれても通知できるよう、件数は呼び出しの戻り値ではなく
      // バックエンドの new-mail-imported で受け取る
      await useSyncStore.getState().initNewMailListener();

      newMailImportedHandler!({ payload: { account_id: "acc1", count: 4 } });

      expect(mockNotifyNewMail).toHaveBeenCalledWith(4, "acc1");
    });

    it("does not notify from the sync result itself", async () => {
      mockInvoke.mockImplementation((cmd: unknown) =>
        cmd === "sync_account"
          ? Promise.resolve(5)
          : Promise.resolve({ by_project: {}, unclassified: 0 }),
      );
      await useSyncStore.getState().initNewMailListener();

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
      const unlisten = await useSyncStore.getState().initNewMailListener();
      unlisten();
      expect(mockUnlisten).toHaveBeenCalledTimes(2);
    });
  });

  it("guides to re-login when the new mail watch stops for it", async () => {
    await useSyncStore.getState().initReauthListener();

    reauthHandler?.({ payload: { account_id: "acc2" } });

    expect(useSyncStore.getState().reauthAccounts).toEqual({ acc2: true });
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

      await useSyncStore.getState().backfillAccount("acc1", 5000);

      expect(mockInvoke).toHaveBeenCalledWith("backfill_account", {
        accountId: "acc1",
        limit: 5000,
      });
      expect(useSyncStore.getState().backfilling).toBe(false);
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

      await useSyncStore.getState().backfillAccount("acc1", 5000);

      expect(useSyncStore.getState().backfillExhausted["acc1"]).toBe(true);
    });

    it("does not refetch the thread list when a different account is selected", async () => {
      mockInvoke.mockImplementation((cmd: unknown) =>
        cmd === "backfill_account"
          ? Promise.resolve({ fetched: 10, exhausted: false })
          : Promise.resolve([]),
      );
      useAccountStore.setState({ selectedAccountId: "acc2" });
      useUiStore.setState({ viewMode: "threads" });

      await useSyncStore.getState().backfillAccount("acc1", 5000);

      expect(mockInvoke).not.toHaveBeenCalledWith("get_threads", expect.anything());
    });

    it.each([
      { error: "Reauth required: acc1", guides: true },
      { error: "IMAP error: connection lost", guides: false },
    ])("guides to re-login only when the failure needs it ($error)", async ({ error, guides }) => {
      mockInvoke.mockImplementation((cmd: unknown) =>
        cmd === "backfill_account" ? Promise.reject(error) : Promise.resolve([]),
      );

      await useSyncStore.getState().backfillAccount("acc1", 5000);

      expect(useSyncStore.getState().reauthAccounts["acc1"] === true).toBe(guides);
      expect(useErrorStore.getState().toasts.length > 0).toBe(!guides);
    });

    it("does not start another backfill while one is in flight", async () => {
      useSyncStore.setState({ backfilling: true });

      await useSyncStore.getState().backfillAccount("acc1", 5000);

      expect(mockInvoke).not.toHaveBeenCalledWith("backfill_account", expect.anything());
    });

    it("reports an error toast and clears backfilling on failure", async () => {
      mockInvoke.mockRejectedValue("backfill error");

      await useSyncStore.getState().backfillAccount("acc1", 5000);

      expect(useSyncStore.getState().backfilling).toBe(false);
      expect(
        useErrorStore.getState().toasts.some((t) => t.kind === "error" && t.message === "backfill error"),
      ).toBe(true);
    });
  });

  describe("backfill progress", () => {
    it("updates backfillProgress on backfill-progress events", async () => {
      await useSyncStore.getState().initBackfillListener();
      backfillProgressHandler!({
        payload: { account_id: "acc1", done: 100, total: 5000 },
      });
      expect(useSyncStore.getState().backfillProgress).toEqual({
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
      useSyncStore.setState({
        backfillProgress: { account_id: "acc1", done: 100, total: 200 },
      });

      await useSyncStore.getState().backfillAccount("acc1", 5000);

      expect(useSyncStore.getState().backfillProgress).toBeNull();
    });

    it("returns an unlisten function", async () => {
      const unlisten = await useSyncStore.getState().initBackfillListener();
      expect(unlisten).toBe(mockUnlisten);
    });
  });
});
