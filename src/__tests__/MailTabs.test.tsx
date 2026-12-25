import { render, screen, fireEvent } from "@testing-library/react";
import { describe, it, expect, vi } from "vitest";
import { MailTabs } from "../components/mail-view/MailTabs";
import type { Mail } from "../types/mail";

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
    subject: "件名",
    body_text: "本文",
    body_html: null,
    date: "2026-12-17T19:08:16+09:00",
    has_attachments: false,
    raw_size: null,
    uid: 1,
    flags: null,
    is_read: true,
    is_flagged: false,
    fetched_at: "2026-12-17T00:00:00",
    ...overrides,
  };
}

describe("MailTabs", () => {
  const mails = [
    makeMail("m1", { from_addr: '"山田 太郎" <yamada@example.com>', body_text: "資料を\n送ります", is_read: false }),
    makeMail("m2", { from_addr: "suzuki@example.com", body_text: null, subject: "Re: 資料" }),
  ];

  it("1通だけなら何も出さない", () => {
    const { container } = render(<MailTabs mails={[mails[0]]} activeMailId="m1" onSelect={vi.fn()} />);
    expect(container).toBeEmptyDOMElement();
  });

  it("送信者名と本文の冒頭で、どのメールかを示す", () => {
    render(<MailTabs mails={mails} activeMailId="m2" onSelect={vi.fn()} />);
    const [first, second] = screen.getAllByRole("button");
    expect(first).toHaveTextContent("山田 太郎");
    expect(first).not.toHaveTextContent("yamada@example.com");
    expect(first).toHaveTextContent("資料を 送ります");
    // 本文のテキストが無いメールは件名で代える
    expect(second).toHaveTextContent("suzuki@example.com");
    expect(second).toHaveTextContent("Re: 資料");
  });

  it("表示中のメールと未読のメールが分かる", () => {
    render(<MailTabs mails={mails} activeMailId="m2" onSelect={vi.fn()} />);
    const [first, second] = screen.getAllByRole("button");
    expect(second).toHaveAttribute("aria-current", "true");
    expect(first).not.toHaveAttribute("aria-current");
    expect(screen.getAllByLabelText("未読")).toHaveLength(1);
    expect(first).toContainElement(screen.getByLabelText("未読"));
  });

  it("クリックしたメールを選ぶ", () => {
    const onSelect = vi.fn();
    render(<MailTabs mails={mails} activeMailId="m2" onSelect={onSelect} />);
    fireEvent.click(screen.getAllByRole("button")[0]);
    expect(onSelect).toHaveBeenCalledWith(mails[0]);
  });
});
