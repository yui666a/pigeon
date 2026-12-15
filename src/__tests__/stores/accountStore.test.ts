import { describe, it, expect, vi, beforeEach } from "vitest";
import { useAccountStore } from "../../stores/accountStore";

const mockInvoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => mockInvoke(...args),
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(() => Promise.resolve(() => {})),
}));
vi.mock("@tauri-apps/plugin-opener", () => ({
  openUrl: vi.fn(() => Promise.resolve()),
}));

describe("accountStore", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useAccountStore.setState({
      accounts: [],
      selectedAccountId: null,
      loading: false,
      oauthStatus: "idle",
      oauthError: null,
      reauthAccountId: null,
    });
  });

  describe("createAccount", () => {
    const req = {
      name: "n", email: "e@example.com", imap_host: "i", imap_port: 993,
      smtp_host: "s", smtp_port: 587, auth_type: "plain" as const,
      provider: "other" as const, password: "pw",
    };

    it("成功すると true を返す", async () => {
      mockInvoke.mockImplementation((cmd: unknown) =>
        Promise.resolve(cmd === "get_accounts" ? [] : null),
      );
      expect(await useAccountStore.getState().createAccount(req)).toBe(true);
    });

    it("作成後の再取得だけ失敗しても true を返す（二重作成を防ぐ）", async () => {
      mockInvoke.mockImplementation((cmd: unknown) =>
        cmd === "get_accounts" ? Promise.reject("fetch failed") : Promise.resolve(null),
      );
      expect(await useAccountStore.getState().createAccount(req)).toBe(true);
    });

    it("失敗すると false を返し、呼び出し側がフォームを閉じずに済む", async () => {
      mockInvoke.mockRejectedValue("boom");
      expect(await useAccountStore.getState().createAccount(req)).toBe(false);
    });
  });

  describe("removeAccount", () => {
    beforeEach(() => {
      mockInvoke.mockImplementation((cmd: unknown) =>
        Promise.resolve(cmd === "get_accounts" ? [] : null),
      );
    });

    it("選択中でないアカウントを削除しても選択は維持する", async () => {
      useAccountStore.setState({ selectedAccountId: "keep" });
      await useAccountStore.getState().removeAccount("other");
      expect(useAccountStore.getState().selectedAccountId).toBe("keep");
    });

    it("選択中のアカウントを削除すると選択を外す", async () => {
      useAccountStore.setState({ selectedAccountId: "gone" });
      await useAccountStore.getState().removeAccount("gone");
      expect(useAccountStore.getState().selectedAccountId).toBeNull();
    });
  });

  describe("handleOAuthCallback", () => {
    it("sets oauthStatus to 'success' when the callback succeeds", async () => {
      mockInvoke.mockImplementation((cmd: unknown) => {
        if (cmd === "handle_oauth_callback") return Promise.resolve(null);
        if (cmd === "get_accounts") return Promise.resolve([]);
        return Promise.resolve(null);
      });
      useAccountStore.setState({ oauthStatus: "waiting" });

      await useAccountStore
        .getState()
        .handleOAuthCallback("pigeon://oauth/callback?code=abc");

      expect(useAccountStore.getState().oauthStatus).toBe("success");
      expect(useAccountStore.getState().oauthError).toBeNull();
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

    it("sets oauthStatus to 'error' when the callback fails", async () => {
      mockInvoke.mockImplementation((cmd: unknown) => {
        if (cmd === "handle_oauth_callback") {
          return Promise.reject("token exchange failed");
        }
        return Promise.resolve([]);
      });
      useAccountStore.setState({ oauthStatus: "waiting" });

      await useAccountStore
        .getState()
        .handleOAuthCallback("pigeon://oauth/callback?code=abc");

      expect(useAccountStore.getState().oauthStatus).toBe("error");
      expect(useAccountStore.getState().oauthError).toContain(
        "token exchange failed",
      );
    });
  });

  describe("resetOAuth", () => {
    it("returns oauthStatus to 'idle' from 'success'", () => {
      useAccountStore.setState({ oauthStatus: "success" });

      useAccountStore.getState().resetOAuth();

      expect(useAccountStore.getState().oauthStatus).toBe("idle");
    });
  });
});
