import { render, screen, act, fireEvent } from "@testing-library/react";
import { describe, it, expect, vi, beforeEach } from "vitest";
import { ThreadList } from "../components/thread-list/ThreadList";
import { UnclassifiedList } from "../components/thread-list/UnclassifiedList";
import { useAccountStore } from "../stores/accountStore";
import { useMailStore } from "../stores/mailStore";
import { useSyncStore } from "../stores/syncStore";
import { useProjectStore } from "../stores/projectStore";
import { useSelectionStore } from "../stores/selectionStore";
import type { Mail, Thread } from "../types/mail";

const mockInvoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => mockInvoke(...args),
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(() => Promise.resolve(() => {})),
}));

function mail(id: string, subject: string): Mail {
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
    subject,
    body_text: "body",
    body_html: null,
    date: "2026-07-20T00:00:00Z",
    has_attachments: false,
    raw_size: null,
    uid: 1,
    flags: null,
    is_read: false,
    is_flagged: false,
    fetched_at: "2026-07-20T00:00:00Z",
  };
}

function thread(id: string, subject: string): Thread {
  return {
    thread_id: `t-${id}`,
    subject,
    last_date: "2026-07-20T00:00:00Z",
    mail_count: 1,
    from_addrs: ["sender@example.com"],
    mails: [mail(id, subject)],
    projects: [],
  };
}

describe.each([
  ["INBOX", () => <ThreadList viewMode="threads" />],
  ["未分類", () => <UnclassifiedList />],
])("%s の一覧での複数選択", (_name, view) => {
  beforeEach(() => {
    const threads = ["1", "2", "3"].map((id) => thread(id, `件名${id}`));
    mockInvoke.mockImplementation((command: string) =>
      Promise.resolve(
        command === "get_threads" || command === "get_unclassified_threads"
          ? { threads, has_more: false }
          : null,
      ),
    );
    useAccountStore.setState({ selectedAccountId: "acc1" });
    useProjectStore.setState({ selectedProjectId: null, projects: [] });
    useMailStore.setState({ threads, unclassifiedThreads: threads, selectedThread: null, selectedMail: null });
    useSyncStore.setState({ syncingAccounts: {}, reauthAccounts: {}, syncProgress: null });
    useSelectionStore.getState().clear();
  });

  const click = (name: string, init: MouseEventInit = {}) => {
    fireEvent.mouseDown(screen.getByText(name), init);
    fireEvent.mouseUp(window, init);
  };

  it("クリックの後の Shift+クリックで、間のスレッドまで選ぶ", async () => {
    await act(async () => void render(view()));
    click("件名1");
    click("件名3", { shiftKey: true });
    expect(screen.getByText("3 件選択中")).toBeInTheDocument();
  });

  it("上部の「すべて選択」で全部を選ぶ", async () => {
    await act(async () => void render(view()));
    fireEvent.click(screen.getByRole("checkbox", { name: "すべて選択" }));
    expect(screen.getByText("3 件選択中")).toBeInTheDocument();
  });

  it("ほかの一覧で選んだスレッドを引き継がない", async () => {
    useSelectionStore.getState().toggleThread(thread("1", "件名1"));
    await act(async () => void render(view()));
    expect(screen.queryByText(/件選択中/)).not.toBeInTheDocument();
  });

  it("開いているスレッドが強調される", async () => {
    await act(async () => void render(view()));
    click("件名2");
    expect(screen.getByRole("button", { name: /件名2/ }).className).toContain("bg-blue-100");
  });
});
