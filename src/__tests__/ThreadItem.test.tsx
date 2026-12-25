import { render, screen, fireEvent } from "@testing-library/react";
import { describe, it, expect, vi, beforeEach } from "vitest";
import { useSelectionStore } from "../stores/selectionStore";
import { ThreadItem } from "../components/thread-list/ThreadItem";
import type { Mail, Thread } from "../types/mail";

function makeMail(id: string, overrides: Partial<Mail> = {}): Mail {
  return {
    id,
    account_id: "acc1",
    folder: "INBOX",
    message_id: `<${id}@example.com>`,
    in_reply_to: null,
    references: null,
    from_addr: "alice@example.com",
    to_addr: "me@example.com",
    cc_addr: null,
    subject: "テストスレッド",
    body_text: "body",
    body_html: null,
    date: "2026-04-13T10:00:00+09:00",
    has_attachments: false,
    raw_size: null,
    uid: 1,
    flags: null,
    is_read: true,
    is_flagged: false,
    fetched_at: "2026-04-13T00:00:00",
    ...overrides,
  };
}

function makeThread(overrides: Partial<Thread> = {}): Thread {
  return {
    thread_id: "<thread-1@example.com>",
    subject: "テストスレッド",
    last_date: "2026-04-13T10:00:00+09:00",
    mail_count: 1,
    from_addrs: ["alice@example.com"],
    mails: [],
    projects: [],
    ...overrides,
  };
}

describe("ThreadItem", () => {
  it("renders subject and date", () => {
    render(<ThreadItem thread={makeThread()} selected={false} onClick={vi.fn()} />);
    expect(screen.getByText("テストスレッド")).toBeInTheDocument();
    expect(screen.getByText("4/13")).toBeInTheDocument();
  });

  it("renders from addresses", () => {
    render(<ThreadItem thread={makeThread({ from_addrs: ["alice@example.com", "bob@example.com"] })} selected={false} onClick={vi.fn()} />);
    expect(screen.getByText("alice@example.com, bob@example.com")).toBeInTheDocument();
  });

  it("shows mail count badge when > 1", () => {
    render(<ThreadItem thread={makeThread({ mail_count: 5 })} selected={false} onClick={vi.fn()} />);
    expect(screen.getByText("5")).toBeInTheDocument();
  });

  it("hides mail count badge for single mail", () => {
    render(<ThreadItem thread={makeThread({ mail_count: 1 })} selected={false} onClick={vi.fn()} />);
    expect(screen.queryByText("1")).not.toBeInTheDocument();
  });

  it("applies selected style", () => {
    const { container } = render(<ThreadItem thread={makeThread()} selected={true} onClick={vi.fn()} />);
    const item = container.firstElementChild!;
    expect(item.className).toContain("bg-blue-100");
  });

  it("renders subject in bold when thread has unread mail", () => {
    const thread = makeThread({
      mails: [makeMail("m1"), makeMail("m2", { is_read: false })],
    });
    render(<ThreadItem thread={thread} selected={false} onClick={vi.fn()} />);
    expect(screen.getByText("テストスレッド").className).toContain("font-bold");
  });

  it("renders subject with normal weight when all mails are read", () => {
    const thread = makeThread({ mails: [makeMail("m1"), makeMail("m2")] });
    render(<ThreadItem thread={thread} selected={false} onClick={vi.fn()} />);
    const subject = screen.getByText("テストスレッド");
    expect(subject.className).not.toContain("font-bold");
    expect(subject.className).toContain("font-medium");
  });

  it("applies a grey background when all mails are read", () => {
    const thread = makeThread({ mails: [makeMail("m1"), makeMail("m2")] });
    const { container } = render(
      <ThreadItem thread={thread} selected={false} onClick={vi.fn()} />,
    );
    expect(container.firstElementChild!.className).toContain("bg-gray-200");
  });

  it("does not apply the grey background when the thread has unread mail", () => {
    const thread = makeThread({
      mails: [makeMail("m1"), makeMail("m2", { is_read: false })],
    });
    const { container } = render(
      <ThreadItem thread={thread} selected={false} onClick={vi.fn()} />,
    );
    expect(container.firstElementChild!.className).not.toContain("bg-gray-200");
  });

  it("prioritizes the selected background over the read-state background", () => {
    const thread = makeThread({ mails: [makeMail("m1"), makeMail("m2")] });
    const { container } = render(
      <ThreadItem thread={thread} selected={true} onClick={vi.fn()} />,
    );
    expect(container.firstElementChild!.className).toContain("bg-blue-100");
    expect(container.firstElementChild!.className).not.toContain("bg-gray-200");
  });

  it("shows a star when the thread contains a flagged mail", () => {
    const thread = makeThread({
      mails: [makeMail("m1"), makeMail("m2", { is_flagged: true })],
    });
    render(<ThreadItem thread={thread} selected={false} onClick={vi.fn()} />);
    expect(screen.getByText("★")).toBeInTheDocument();
  });

  it("hides the star when no mail in the thread is flagged", () => {
    const thread = makeThread({ mails: [makeMail("m1"), makeMail("m2")] });
    render(<ThreadItem thread={thread} selected={false} onClick={vi.fn()} />);
    expect(screen.queryByText("★")).not.toBeInTheDocument();
  });

  it("calls onClick when clicked", () => {
    const onClick = vi.fn();
    render(<ThreadItem thread={makeThread()} selected={false} onClick={onClick} />);
    // mousedown + mouseup without move triggers onClick
    const item = screen.getByText("テストスレッド").closest("div[class]")!;
    fireEvent.mouseDown(item);
    fireEvent.mouseUp(window);
    expect(onClick).toHaveBeenCalledTimes(1);
  });
});

describe("ThreadItem の要確認マーク", () => {
  it("要確認のメールが1件でもあれば ⚠ を出す", () => {
    const thread = makeThread({
      mails: [
        makeMail("m1", { assigned_by: "user", confidence: null }),
        makeMail("m2", { assigned_by: "ai", confidence: 0.55 }),
      ],
    });
    render(<ThreadItem thread={thread} selected={false} onClick={vi.fn()} />);
    expect(screen.getByLabelText("要確認のAI分類あり")).toBeInTheDocument();
  });

  it("確信度が高い分類だけなら ⚠ を出さない", () => {
    const thread = makeThread({
      mails: [makeMail("m1", { assigned_by: "ai", confidence: 0.92 })],
    });
    render(<ThreadItem thread={thread} selected={false} onClick={vi.fn()} />);
    expect(
      screen.queryByLabelText("要確認のAI分類あり"),
    ).not.toBeInTheDocument();
  });

  it("キーボードでフォーカスでき、Enter と Space で開く", () => {
    const onClick = vi.fn();
    render(<ThreadItem thread={makeThread()} selected={false} onClick={onClick} />);
    const row = screen.getByRole("button", { name: /テストスレッド/ });
    expect(row).toHaveAttribute("tabindex", "0");
    fireEvent.keyDown(row, { key: "Enter" });
    fireEvent.keyDown(row, { key: " " });
    expect(onClick).toHaveBeenCalledTimes(2);
    // チェックボックス上のキーは行を開かない
    fireEvent.keyDown(screen.getByRole("checkbox"), { key: " " });
    expect(onClick).toHaveBeenCalledTimes(2);
  });
});

describe("ThreadItem の複数選択", () => {
  const thread = makeThread();
  const row = () => screen.getByRole("button", { name: /テストスレッド/ });
  const click = (init: MouseEventInit) => {
    fireEvent.mouseDown(row(), init);
    fireEvent.mouseUp(window, init);
  };

  beforeEach(() => useSelectionStore.getState().clear());

  it.each([{ metaKey: true }, { ctrlKey: true }])(
    "%o のクリックは、開かずに選択を切り替える",
    (init) => {
      const onClick = vi.fn();
      render(<ThreadItem thread={thread} onClick={onClick} />);
      click(init);
      expect(screen.getByRole("checkbox")).toBeChecked();
      click(init);
      expect(screen.getByRole("checkbox")).not.toBeChecked();
      expect(onClick).not.toHaveBeenCalled();
    },
  );

  it("Shift+クリックは、開かずに範囲選択を頼む", () => {
    const onClick = vi.fn();
    const onSelectRange = vi.fn();
    render(<ThreadItem thread={thread} onClick={onClick} onSelectRange={onSelectRange} />);
    click({ shiftKey: true });
    expect(onSelectRange).toHaveBeenCalledWith(thread);
    expect(onClick).not.toHaveBeenCalled();
  });

  it("チェックボックスの Shift+クリックも範囲選択を頼む", () => {
    const onSelectRange = vi.fn();
    render(<ThreadItem thread={thread} onClick={vi.fn()} onSelectRange={onSelectRange} />);
    fireEvent.click(screen.getByRole("checkbox"), { shiftKey: true });
    expect(onSelectRange).toHaveBeenCalledWith(thread);
  });

  it("ふつうのクリックは選択を変えず、範囲選択の起点になる", () => {
    render(<ThreadItem thread={thread} onClick={vi.fn()} />);
    click({});
    expect(screen.getByRole("checkbox")).not.toBeChecked();
    expect(useSelectionStore.getState().anchorThreadId).toBe(thread.thread_id);
  });
});
