import { render, screen, fireEvent, act, waitFor } from "@testing-library/react";
import { describe, it, expect, vi, beforeEach } from "vitest";
import { AccountForm } from "../components/sidebar/AccountForm";
import { useAccountStore } from "../stores/accountStore";

// Mock Tauri APIs
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(() => Promise.resolve(() => {})),
}));

describe("AccountForm", () => {
  const mockOnSubmit = vi.fn();
  const mockOnCancel = vi.fn();

  beforeEach(() => {
    vi.clearAllMocks();
    useAccountStore.setState({
      oauthStatus: "idle",
      oauthError: null,
    });
  });

  describe("プロバイダ選択画面", () => {
    it("renders provider selection with Google, manual, and cancel options", () => {
      render(
        <AccountForm onSubmit={mockOnSubmit} onCancel={mockOnCancel} />,
      );
      expect(screen.getByText("アカウントを追加")).toBeInTheDocument();
      expect(
        screen.getByRole("button", { name: /Google でログイン/ }),
      ).toBeInTheDocument();
      expect(
        screen.getByRole("button", { name: "その他（手動設定）" }),
      ).toBeInTheDocument();
      expect(
        screen.getByRole("button", { name: "キャンセル" }),
      ).toBeInTheDocument();
    });

    it("calls onCancel when cancel button is clicked", () => {
      render(
        <AccountForm onSubmit={mockOnSubmit} onCancel={mockOnCancel} />,
      );
      fireEvent.click(screen.getByRole("button", { name: "キャンセル" }));
      expect(mockOnCancel).toHaveBeenCalledTimes(1);
    });

    it("shows manual form when 'その他' is clicked", () => {
      render(
        <AccountForm onSubmit={mockOnSubmit} onCancel={mockOnCancel} />,
      );
      fireEvent.click(
        screen.getByRole("button", { name: "その他（手動設定）" }),
      );
      expect(screen.getByLabelText("アカウント名")).toBeInTheDocument();
      expect(screen.getByLabelText("メールアドレス")).toBeInTheDocument();
      expect(screen.getByLabelText("IMAPサーバー")).toBeInTheDocument();
      expect(screen.getByLabelText("パスワード")).toBeInTheDocument();
    });
  });

  describe("OAuth フロー UI", () => {
    it("shows waiting state after clicking Google login", async () => {
      // Mock startOAuth to set the store to waiting (simulating the real behavior)
      useAccountStore.setState({
        startOAuth: vi.fn(async () => {
          useAccountStore.setState({ oauthStatus: "waiting" });
        }),
        resetOAuth: vi.fn(() => {
          useAccountStore.setState({ oauthStatus: "idle", oauthError: null });
        }),
      });

      render(
        <AccountForm onSubmit={mockOnSubmit} onCancel={mockOnCancel} />,
      );
      await act(async () => {
        fireEvent.click(
          screen.getByRole("button", { name: /Google でログイン/ }),
        );
      });
      expect(screen.getByText("ブラウザで認証中です...")).toBeInTheDocument();
      expect(
        screen.getByRole("button", { name: "キャンセル" }),
      ).toBeInTheDocument();
    });

    it("shows exchanging state", async () => {
      // Mock startOAuth to jump directly to exchanging
      useAccountStore.setState({
        startOAuth: vi.fn(async () => {
          useAccountStore.setState({ oauthStatus: "exchanging" });
        }),
        resetOAuth: vi.fn(() => {
          useAccountStore.setState({ oauthStatus: "idle", oauthError: null });
        }),
      });

      render(
        <AccountForm onSubmit={mockOnSubmit} onCancel={mockOnCancel} />,
      );
      await act(async () => {
        fireEvent.click(
          screen.getByRole("button", { name: /Google でログイン/ }),
        );
      });
      expect(screen.getByText("アカウントを設定中...")).toBeInTheDocument();
    });

    it("shows error state with retry and back buttons", async () => {
      useAccountStore.setState({
        startOAuth: vi.fn(async () => {
          useAccountStore.setState({
            oauthStatus: "error",
            oauthError: "トークン交換に失敗しました",
          });
        }),
        resetOAuth: vi.fn(() => {
          useAccountStore.setState({ oauthStatus: "idle", oauthError: null });
        }),
      });

      render(
        <AccountForm onSubmit={mockOnSubmit} onCancel={mockOnCancel} />,
      );
      await act(async () => {
        fireEvent.click(
          screen.getByRole("button", { name: /Google でログイン/ }),
        );
      });
      expect(
        screen.getByText("トークン交換に失敗しました"),
      ).toBeInTheDocument();
      expect(
        screen.getByRole("button", { name: "もう一度試す" }),
      ).toBeInTheDocument();
      expect(
        screen.getByRole("button", { name: "戻る" }),
      ).toBeInTheDocument();
    });

    it("closes the form when OAuth completes successfully", async () => {
      const mockResetOAuth = vi.fn(() => {
        useAccountStore.setState({ oauthStatus: "idle", oauthError: null });
      });
      useAccountStore.setState({
        startOAuth: vi.fn(async () => {
          useAccountStore.setState({ oauthStatus: "waiting" });
        }),
        resetOAuth: mockResetOAuth,
      });

      render(
        <AccountForm onSubmit={mockOnSubmit} onCancel={mockOnCancel} />,
      );
      await act(async () => {
        fireEvent.click(
          screen.getByRole("button", { name: /Google でログイン/ }),
        );
      });
      expect(screen.getByText("ブラウザで認証中です...")).toBeInTheDocument();

      // Simulate deep-link callback finishing: waiting -> exchanging -> success
      await act(async () => {
        useAccountStore.setState({ oauthStatus: "success", oauthError: null });
      });

      expect(mockOnCancel).toHaveBeenCalledTimes(1);
      expect(mockResetOAuth).toHaveBeenCalled();
    });

    it("does not treat initial 'idle' status as success", async () => {
      // startOAuth that has not transitioned the status yet (still idle)
      useAccountStore.setState({
        startOAuth: vi.fn(async () => {}),
        resetOAuth: vi.fn(),
      });

      render(
        <AccountForm onSubmit={mockOnSubmit} onCancel={mockOnCancel} />,
      );
      await act(async () => {
        fireEvent.click(
          screen.getByRole("button", { name: /Google でログイン/ }),
        );
      });

      expect(
        screen.queryByText("アカウントを追加しました。"),
      ).not.toBeInTheDocument();
      expect(mockOnCancel).not.toHaveBeenCalled();
    });

    it("returns to provider selection when cancel is clicked during OAuth", async () => {
      const mockResetOAuth = vi.fn(() => {
        useAccountStore.setState({ oauthStatus: "idle", oauthError: null });
      });
      useAccountStore.setState({
        startOAuth: vi.fn(async () => {
          useAccountStore.setState({ oauthStatus: "waiting" });
        }),
        resetOAuth: mockResetOAuth,
      });

      render(
        <AccountForm onSubmit={mockOnSubmit} onCancel={mockOnCancel} />,
      );
      await act(async () => {
        fireEvent.click(
          screen.getByRole("button", { name: /Google でログイン/ }),
        );
      });
      await act(async () => {
        fireEvent.click(
          screen.getByRole("button", { name: "キャンセル" }),
        );
      });
      expect(mockResetOAuth).toHaveBeenCalled();
      expect(screen.getByText("アカウントを追加")).toBeInTheDocument();
    });
  });

  describe("手動設定フォーム", () => {
    it("renders all required input fields in manual mode", () => {
      render(
        <AccountForm onSubmit={mockOnSubmit} onCancel={mockOnCancel} />,
      );
      fireEvent.click(
        screen.getByRole("button", { name: "その他（手動設定）" }),
      );
      expect(screen.getByLabelText("アカウント名")).toBeInTheDocument();
      expect(screen.getByLabelText("メールアドレス")).toBeInTheDocument();
      expect(screen.getByLabelText("IMAPサーバー")).toBeInTheDocument();
      expect(screen.getByLabelText("IMAPポート")).toBeInTheDocument();
      expect(screen.getByLabelText("SMTPサーバー")).toBeInTheDocument();
      expect(screen.getByLabelText("SMTPポート")).toBeInTheDocument();
      expect(screen.getByLabelText("パスワード")).toBeInTheDocument();
      expect(
        screen.getByRole("button", { name: "追加" }),
      ).toBeInTheDocument();
      expect(
        screen.getByRole("button", { name: "戻る" }),
      ).toBeInTheDocument();
    });

    const fillAndSubmit = () => {
      fireEvent.click(
        screen.getByRole("button", { name: "その他（手動設定）" }),
      );
      fireEvent.change(screen.getByLabelText("アカウント名"), { target: { value: "仕事" } });
      fireEvent.change(screen.getByLabelText("メールアドレス"), { target: { value: "a@example.com" } });
      fireEvent.change(screen.getByLabelText("IMAPサーバー"), { target: { value: "imap.example.com" } });
      fireEvent.change(screen.getByLabelText("SMTPサーバー"), { target: { value: "smtp.example.com" } });
      fireEvent.change(screen.getByLabelText("パスワード"), { target: { value: "pw" } });
      fireEvent.click(screen.getByRole("button", { name: "追加" }));
    };

    it("provider に other を付けて送信する（Rust 側で必須のため）", () => {
      render(<AccountForm onSubmit={mockOnSubmit} onCancel={mockOnCancel} />);
      fillAndSubmit();
      expect(mockOnSubmit).toHaveBeenCalledWith(
        expect.objectContaining({ provider: "other", auth_type: "plain" }),
      );
    });

    it("送信が終わるまで追加ボタンを無効化し、二重送信を防ぐ", async () => {
      let finish: () => void = () => {};
      mockOnSubmit.mockReturnValue(new Promise<void>((r) => (finish = r)));
      render(<AccountForm onSubmit={mockOnSubmit} onCancel={mockOnCancel} />);
      fillAndSubmit();
      expect(screen.getByRole("button", { name: "追加" })).toBeDisabled();
      fireEvent.submit(screen.getByRole("button", { name: "追加" }).closest("form")!);
      expect(mockOnSubmit).toHaveBeenCalledTimes(1);
      finish();
      await waitFor(() =>
        expect(screen.getByRole("button", { name: "追加" })).toBeEnabled(),
      );
    });

    it("returns to provider selection when back button is clicked", () => {
      render(
        <AccountForm onSubmit={mockOnSubmit} onCancel={mockOnCancel} />,
      );
      fireEvent.click(
        screen.getByRole("button", { name: "その他（手動設定）" }),
      );
      fireEvent.click(screen.getByRole("button", { name: "戻る" }));
      expect(screen.getByText("アカウントを追加")).toBeInTheDocument();
    });
  });
});
