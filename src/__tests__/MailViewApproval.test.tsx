import { describe, it, expect, beforeEach, vi } from "vitest";
import { render, screen, fireEvent } from "@testing-library/react";
import { MailView } from "../components/mail-view/MailView";
import { useMailStore } from "../stores/mailStore";
import { useProjectStore } from "../stores/projectStore";
import { useClassifyStore } from "../stores/classifyStore";
import type { Mail } from "../types/mail";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(() => Promise.resolve(() => {})),
}));
vi.mock("../components/mail-view/MailBody", () => ({ MailBody: () => null }));
vi.mock("../components/mail-view/MailActions", () => ({ MailActions: () => null }));

function makeMail(overrides: Partial<Mail> = {}): Mail {
  return {
    id: "m1", account_id: "acc1", folder: "INBOX", message_id: "<m1@ex.com>",
    in_reply_to: null, references: null, from_addr: "a@ex.com", to_addr: "b@ex.com",
    cc_addr: null, subject: "件名", body_text: "本文", body_html: null,
    date: "2026-07-10T10:00:00Z", has_attachments: false, raw_size: null, uid: 1,
    flags: null, is_read: true, is_flagged: false, fetched_at: "",
    assigned_by: "ai", confidence: 0.55, ...overrides,
  };
}

describe("MailView 承認バー", () => {
  const approve = vi.fn();
  beforeEach(() => {
    vi.clearAllMocks();
    useProjectStore.setState({ projects: [], selectedProjectId: "parent" });
    useClassifyStore.setState({ approveClassification: approve });
  });

  it("集約表示でも「正しい」はメール自身の割り当て先（子案件）で確定する", () => {
    useMailStore.setState({
      selectedThread: null,
      selectedMail: makeMail({ assigned_project_id: "child" }),
    });
    render(<MailView />);
    fireEvent.click(screen.getByRole("button", { name: /確信度|%|⚠|AI/ }));
    fireEvent.click(screen.getByRole("button", { name: "正しい" }));
    expect(approve).toHaveBeenCalledWith("m1", "child");
  });

  it("割り当て先が分からないメールには「正しい」を出さず移動先を選ばせる", () => {
    useMailStore.setState({ selectedThread: null, selectedMail: makeMail() });
    render(<MailView />);
    fireEvent.click(screen.getByRole("button", { name: /確信度|%|⚠|AI/ }));
    expect(screen.queryByRole("button", { name: "正しい" })).not.toBeInTheDocument();
  });
});
