import { render, screen, fireEvent } from "@testing-library/react";
import { describe, it, expect, vi, beforeEach } from "vitest";
import { ask } from "@tauri-apps/plugin-dialog";
import { ComposeModal } from "../components/compose/ComposeModal";
import { useComposeStore } from "../stores/composeStore";
import { useAccountStore } from "../stores/accountStore";
import type { Account } from "../types/account";

const mockInvoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => mockInvoke(...args),
}));

const mockOpen = vi.fn();
vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: (...args: unknown[]) => mockOpen(...args),
  ask: vi.fn(),
}));

function makeAccount(): Account {
  return {
    id: "acc1",
    name: "Hiroshi",
    email: "me@example.com",
    imap_host: "imap.example.com",
    imap_port: 993,
    smtp_host: "smtp.example.com",
    smtp_port: 587,
    auth_type: "plain",
    provider: "other",
    needs_reauth: false,
    created_at: "2026-07-12T00:00:00Z",
  };
}

describe("ComposeModal", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    useComposeStore.setState({
      isOpen: false,
      mode: "new",
      to: "",
      cc: "",
      bcc: "",
      subject: "",
      body: "",
      format: "plain",
      attachments: [],
      sending: false,
      outcomeUnknown: false,
      replyToMailId: null,
      accountId: "acc1",
    });
    useAccountStore.setState({
      accounts: [makeAccount()],
      selectedAccountId: "acc1",
    });
  });

  it("renders nothing when closed", () => {
    const { container } = render(<ComposeModal />);
    expect(container.firstChild).toBeNull();
  });

  it("renders all fields when open", () => {
    useComposeStore.setState({ isOpen: true });
    render(<ComposeModal />);
    expect(screen.getByLabelText("To")).toBeInTheDocument();
    expect(screen.getByLabelText("Cc")).toBeInTheDocument();
    expect(screen.getByLabelText("Bcc")).toBeInTheDocument();
    expect(screen.getByLabelText("件名")).toBeInTheDocument();
    expect(screen.getByLabelText("本文")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "送信" })).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "破棄" }),
    ).toBeInTheDocument();
  });

  it("送信結果が不明なら警告を出し続け、送信ボタンを再送と分かる文言にする", () => {
    useComposeStore.setState({ isOpen: true, outcomeUnknown: true });
    render(<ComposeModal />);
    expect(screen.getByRole("alert")).toHaveTextContent("届いている可能性があります");
    expect(screen.getByRole("button", { name: "再送" })).toBeInTheDocument();
  });

  it("送信結果が不明なときの再送は確認で取り消せる", async () => {
    vi.mocked(ask).mockResolvedValue(false);
    useComposeStore.setState({ isOpen: true, outcomeUnknown: true, to: "a@ex.com" });
    render(<ComposeModal />);

    fireEvent.click(screen.getByRole("button", { name: "再送" }));
    await vi.waitFor(() => expect(vi.mocked(ask)).toHaveBeenCalled());
    await Promise.resolve();

    expect(mockInvoke).not.toHaveBeenCalledWith("send_mail", expect.anything());
  });

  it("送信元アカウントのアドレスを From に表示する", () => {
    useComposeStore.setState({ isOpen: true });
    render(<ComposeModal />);
    expect(screen.getByTestId("compose-from")).toHaveTextContent("me@example.com");
  });

  it("shows prefilled values from the store", () => {
    useComposeStore.setState({
      isOpen: true,
      to: "tanaka@example.com",
      subject: "Re: 打ち合わせの件",
      body: "> こんにちは。",
    });
    render(<ComposeModal />);
    expect(screen.getByLabelText("To")).toHaveValue("tanaka@example.com");
    expect(screen.getByLabelText("件名")).toHaveValue("Re: 打ち合わせの件");
    expect(screen.getByLabelText("本文")).toHaveValue("> こんにちは。");
  });

  it("updates store fields on input", () => {
    useComposeStore.setState({ isOpen: true });
    render(<ComposeModal />);
    fireEvent.change(screen.getByLabelText("To"), {
      target: { value: "a@ex.com" },
    });
    fireEvent.change(screen.getByLabelText("件名"), {
      target: { value: "件名A" },
    });
    fireEvent.change(screen.getByLabelText("本文"), {
      target: { value: "本文A" },
    });
    const s = useComposeStore.getState();
    expect(s.to).toBe("a@ex.com");
    expect(s.subject).toBe("件名A");
    expect(s.body).toBe("本文A");
  });

  it("invokes send_mail when 送信 is clicked", async () => {
    mockInvoke.mockResolvedValue(undefined);
    useComposeStore.setState({
      isOpen: true,
      to: "a@ex.com",
      subject: "S",
      body: "B",
    });
    render(<ComposeModal />);

    fireEvent.click(screen.getByRole("button", { name: "送信" }));

    await vi.waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "send_mail",
        expect.objectContaining({
          req: expect.objectContaining({
            account_id: "acc1",
            to: ["a@ex.com"],
            subject: "S",
            body_text: "B",
          }),
        }),
      );
    });
    // 送信成功後のモーダルクローズは invoke 解決後のマイクロタスクで行われるため待つ
    await vi.waitFor(() => {
      expect(useComposeStore.getState().isOpen).toBe(false);
    });
  });

  it("disables 送信 and shows spinner while sending", () => {
    useComposeStore.setState({ isOpen: true, sending: true });
    render(<ComposeModal />);
    expect(screen.getByRole("button", { name: "送信中" })).toBeDisabled();
    expect(screen.getByRole("status")).toBeInTheDocument();
  });

  it("disables 送信 when no account is selected", () => {
    useComposeStore.setState({ isOpen: true, to: "a@ex.com", accountId: null });
    render(<ComposeModal />);
    expect(screen.getByRole("button", { name: "送信" })).toBeDisabled();
  });

  it("モーダルのダイアログとして開く", () => {
    useComposeStore.setState({ isOpen: true, mode: "new" });
    render(<ComposeModal />);
    expect(screen.getByRole("dialog", { name: "新規作成" })).toHaveAttribute("aria-modal", "true");
  });

  it("closes on Escape", () => {
    useComposeStore.setState({ isOpen: true });
    render(<ComposeModal />);
    fireEvent.keyDown(document, { key: "Escape" });
    expect(useComposeStore.getState().isOpen).toBe(false);
  });

  it("does not close on Escape while sending", () => {
    useComposeStore.setState({ isOpen: true, sending: true });
    render(<ComposeModal />);
    fireEvent.keyDown(document, { key: "Escape" });
    expect(useComposeStore.getState().isOpen).toBe(true);
  });

  it("switches to rich format and renders the rich editor toolbar", () => {
    useComposeStore.setState({ isOpen: true });
    render(<ComposeModal />);
    fireEvent.click(screen.getByRole("button", { name: "リッチ" }));
    expect(useComposeStore.getState().format).toBe("rich");
    // リッチのツールバー（太字ボタン）が出る
    expect(screen.getByRole("button", { name: "太字" })).toBeInTheDocument();
  });

  it("persists the current format as default via localStorage", () => {
    useComposeStore.setState({ isOpen: true, format: "rich" });
    render(<ComposeModal />);
    fireEvent.click(
      screen.getByRole("button", { name: "この形式を既定にする" }),
    );
    expect(localStorage.getItem("pigeon.composeFormat")).toBe("rich");
  });

  it("adds picked attachments and lists them with size", async () => {
    // 添付の選択は Rust 側のネイティブダイアログ（pick_attachment_files）で行い、
    // 選択済みパスだけが送信時に許可される
    mockInvoke.mockImplementation((cmd: string) => {
      if (cmd === "pick_attachment_files")
        return Promise.resolve([
          { path: "/tmp/report.pdf", name: "report.pdf", size: 2048 },
        ]);
      return Promise.resolve(undefined);
    });
    useComposeStore.setState({ isOpen: true });
    render(<ComposeModal />);

    fireEvent.click(screen.getByRole("button", { name: /添付を追加/ }));

    await vi.waitFor(() => {
      expect(useComposeStore.getState().attachments).toHaveLength(1);
    });
    const item = screen.getByRole("listitem");
    expect(item).toHaveTextContent("report.pdf");
    expect(item).toHaveTextContent("2.0 KB");
  });

  it("removes an attachment when its ✕ is clicked", () => {
    useComposeStore.setState({
      isOpen: true,
      attachments: [{ path: "/a.pdf", name: "a.pdf", size: 100 }],
    });
    render(<ComposeModal />);
    fireEvent.click(screen.getByRole("button", { name: "a.pdf を削除" }));
    expect(useComposeStore.getState().attachments).toHaveLength(0);
  });

  it("warns and disables 送信 when attachments exceed the limit", () => {
    useComposeStore.setState({
      isOpen: true,
      to: "a@ex.com",
      attachments: [
        { path: "/big.bin", name: "big.bin", size: 26 * 1024 * 1024 },
      ],
    });
    render(<ComposeModal />);
    expect(screen.getByText(/超過/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "送信" })).toBeDisabled();
  });

  it("破棄は確認のうえ下書きを保存せずに閉じる", async () => {
    vi.mocked(ask).mockResolvedValue(true);
    useComposeStore.setState({ isOpen: true, to: "a@ex.com" });
    render(<ComposeModal />);
    fireEvent.click(screen.getByRole("button", { name: "破棄" }));
    await vi.waitFor(() => {
      expect(useComposeStore.getState().isOpen).toBe(false);
    });
    expect(useComposeStore.getState().to).toBe("");
    expect(mockInvoke).not.toHaveBeenCalledWith("save_draft", expect.anything());
  });

  it("IME 変換中の Esc では閉じない", async () => {
    useComposeStore.setState({ isOpen: true, to: "a@ex.com" });
    render(<ComposeModal />);
    fireEvent.keyDown(document, { key: "Escape", isComposing: true });
    fireEvent.keyDown(document, { key: "Escape", keyCode: 229 });
    await new Promise((r) => setTimeout(r, 0));
    expect(mockInvoke).not.toHaveBeenCalled();
    expect(useComposeStore.getState().isOpen).toBe(true);
  });

  it("下書き保存に失敗したら ✕ で閉じても入力を残す", async () => {
    mockInvoke.mockRejectedValue("save failed");
    useComposeStore.setState({ isOpen: true, to: "a@ex.com" });
    render(<ComposeModal />);
    fireEvent.click(screen.getByRole("button", { name: "閉じる" }));
    await vi.waitFor(() => expect(mockInvoke).toHaveBeenCalled());
    await new Promise((r) => setTimeout(r, 0));
    expect(useComposeStore.getState().isOpen).toBe(true);
    expect(useComposeStore.getState().to).toBe("a@ex.com");
  });
});
