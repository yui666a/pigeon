import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import { describe, it, expect, vi } from "vitest";
import { ask } from "@tauri-apps/plugin-dialog";
import { AccountList } from "../components/sidebar/AccountList";
import type { Account } from "../types/account";

vi.mock("@tauri-apps/plugin-dialog", () => ({ ask: vi.fn() }));

const baseAccount: Account = {
  id: "1",
  name: "Test Account",
  email: "test@example.com",
  imap_host: "imap.example.com",
  imap_port: 993,
  smtp_host: "smtp.example.com",
  smtp_port: 587,
  auth_type: "plain",
  provider: "other",
  needs_reauth: false,
  created_at: "2026-01-01T00:00:00Z",
};

describe("AccountList", () => {
  it("shows Google icon for google provider accounts", () => {
    const googleAccount: Account = {
      ...baseAccount,
      id: "2",
      name: "Gmail Account",
      email: "user@gmail.com",
      provider: "google",
      auth_type: "oauth2",
    };
    render(
      <AccountList
        accounts={[googleAccount]}
        selectedId={null}
        onSelect={() => {}} onRemove={() => {}}
      />,
    );
    expect(screen.getByTitle("Google")).toBeInTheDocument();
    expect(screen.getByText("G")).toBeInTheDocument();
  });

  it("does not show Google icon for non-google accounts", () => {
    render(
      <AccountList
        accounts={[baseAccount]}
        selectedId={null}
        onSelect={() => {}} onRemove={() => {}}
      />,
    );
    expect(screen.queryByTitle("Google")).not.toBeInTheDocument();
  });

  it("shows reauth warning when needs_reauth is true", () => {
    const reauthAccount: Account = {
      ...baseAccount,
      id: "3",
      provider: "google",
      auth_type: "oauth2",
      needs_reauth: true,
    };
    render(
      <AccountList
        accounts={[reauthAccount]}
        selectedId={null}
        onSelect={() => {}} onRemove={() => {}}
      />,
    );
    expect(screen.getByTitle("再認証が必要です")).toBeInTheDocument();
  });

  it("does not show reauth warning when needs_reauth is false", () => {
    render(
      <AccountList
        accounts={[baseAccount]}
        selectedId={null}
        onSelect={() => {}} onRemove={() => {}}
      />,
    );
    expect(screen.queryByTitle("再認証が必要です")).not.toBeInTheDocument();
  });

  it("shows empty message when no accounts", () => {
    render(
      <AccountList accounts={[]} selectedId={null} onSelect={() => {}} onRemove={() => {}} />,
    );
    expect(screen.getByText("アカウントなし")).toBeInTheDocument();
  });

  it("calls onReauth when reauth button is clicked", () => {
    const onReauth = vi.fn();
    const reauthAccount: Account = {
      ...baseAccount,
      id: "4",
      provider: "google",
      auth_type: "oauth2",
      needs_reauth: true,
    };
    render(
      <AccountList
        accounts={[reauthAccount]}
        selectedId={null}
        onSelect={() => {}}
        onRemove={() => {}}
        onReauth={onReauth}
      />,
    );
    fireEvent.click(screen.getByTitle("再認証"));
    expect(onReauth).toHaveBeenCalledWith("4");
  });

  describe("backfill button", () => {
    it("calls onBackfill with the account id when clicked", () => {
      const onBackfill = vi.fn();
      render(
        <AccountList
          accounts={[baseAccount]}
          selectedId={null}
          onSelect={() => {}}
          onRemove={() => {}}
          onBackfill={onBackfill}
        />,
      );
      fireEvent.click(screen.getByTitle("過去のメールを取得"));
      expect(onBackfill).toHaveBeenCalledWith("1");
    });

    it("is not shown when the account needs reauth", () => {
      const onBackfill = vi.fn();
      const reauthAccount: Account = { ...baseAccount, needs_reauth: true };
      render(
        <AccountList
          accounts={[reauthAccount]}
          selectedId={null}
          onSelect={() => {}}
          onRemove={() => {}}
          onBackfill={onBackfill}
        />,
      );
      expect(screen.queryByTitle("過去のメールを取得")).not.toBeInTheDocument();
    });

    it("shows '取得中…' and disables the button while backfilling this account", () => {
      const onBackfill = vi.fn();
      render(
        <AccountList
          accounts={[baseAccount]}
          selectedId={null}
          onSelect={() => {}}
          onRemove={() => {}}
          onBackfill={onBackfill}
          backfillingAccountId="1"
        />,
      );
      const button = screen.getByRole("button", { name: "取得中…" });
      expect(button).toBeDisabled();
    });

    it("shows '全件取得済み' and disables the button when exhausted", () => {
      const onBackfill = vi.fn();
      render(
        <AccountList
          accounts={[baseAccount]}
          selectedId={null}
          onSelect={() => {}}
          onRemove={() => {}}
          onBackfill={onBackfill}
          backfillExhausted={{ "1": true }}
        />,
      );
      const button = screen.getByRole("button", { name: "全件取得済み" });
      expect(button).toBeDisabled();
    });

    it("does not render the button at all when onBackfill is not given", () => {
      render(
        <AccountList
          accounts={[baseAccount]}
          selectedId={null}
          onSelect={() => {}}
          onRemove={() => {}}
        />,
      );
      expect(screen.queryByTitle("過去のメールを取得")).not.toBeInTheDocument();
    });
  });
});

describe("AccountList remove confirmation", () => {
  const renderList = (onRemove: (id: string) => void) =>
    render(
      <AccountList
        accounts={[baseAccount]}
        selectedId={null}
        onSelect={() => {}}
        onRemove={onRemove}
      />,
    );

  it("確認で承認したときだけアカウントを削除する", async () => {
    vi.mocked(ask).mockResolvedValue(true);
    const onRemove = vi.fn();
    renderList(onRemove);
    fireEvent.click(screen.getByTitle("アカウントを削除"));
    await waitFor(() => expect(onRemove).toHaveBeenCalledWith("1"));
  });

  it("確認でキャンセルすると削除しない", async () => {
    vi.mocked(ask).mockResolvedValue(false);
    const onRemove = vi.fn();
    renderList(onRemove);
    fireEvent.click(screen.getByTitle("アカウントを削除"));
    await waitFor(() => expect(ask).toHaveBeenCalled());
    await new Promise((r) => setTimeout(r, 0));
    expect(onRemove).not.toHaveBeenCalled();
  });
});
