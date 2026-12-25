import { describe, it, expect } from "vitest";
import { threadBackgroundClass } from "../utils/threadStyle";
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
    subject: "テスト",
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

function makeThread(mails: Mail[]): Thread {
  return {
    thread_id: "<thread-1@example.com>",
    subject: "テスト",
    last_date: "2026-04-13T10:00:00+09:00",
    mail_count: mails.length,
    from_addrs: ["alice@example.com"],
    mails,
    projects: [],
  };
}

describe("threadBackgroundClass", () => {
  const read = makeThread([makeMail("m1"), makeMail("m2")]);
  const unread = makeThread([makeMail("m1"), makeMail("m2", { is_read: false })]);

  it("全メール既読なら濃いグレーにする", () => {
    expect(threadBackgroundClass(read).split(" ")).toContain("bg-gray-200");
  });

  it("未読を含むなら背景を付けない", () => {
    expect(threadBackgroundClass(unread)).not.toMatch(/(^| )bg-/);
  });

  it("開いているスレッドは既読・未読によらず青にする", () => {
    expect(threadBackgroundClass(read, true).split(" ")).toContain("bg-blue-100");
    expect(threadBackgroundClass(unread, true)).toBe(threadBackgroundClass(read, true));
  });

  it("マウスを重ねても、既読・未読・開いている行の色が互いに同じにならない", () => {
    const hover = (c: string) => c.split(" ").find((x) => x.startsWith("hover:"));
    const colors = [
      hover(threadBackgroundClass(read)),
      hover(threadBackgroundClass(unread)),
      hover(threadBackgroundClass(read, true)),
    ];
    expect(new Set(colors).size).toBe(3);
  });
});
