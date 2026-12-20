import { describe, it, expect, vi } from "vitest";
import { useMailStore } from "../stores/mailStore";
import { useProjectStore } from "../stores/projectStore";
import { useUiStore } from "../stores/uiStore";
import type { Mail } from "../types/mail";

function makeMail(id: string): Mail {
  return {
    id, account_id: "acc1", folder: "INBOX",
    message_id: `<${id}@example.com>`, in_reply_to: null, references: null,
    from_addr: "alice@example.com", to_addr: "bob@example.com",
    cc_addr: null, subject: `件名${id}`,
    body_text: "本文", body_html: null,
    date: "2026-07-24T10:00:00+09:00", has_attachments: false,
    raw_size: null, uid: 1, flags: null, is_read: false, is_flagged: false,
    fetched_at: "2026-07-24T00:00:00",
  };
}

describe("handleMailAssigned", () => {
  it("未分類リストから該当メールを除去する", () => {
    useMailStore.setState({
      unclassifiedThreads: [
        { thread_id: "t", mails: [makeMail("m1"), makeMail("m2")] } as never,
      ],
    });
    useProjectStore.setState({ selectedProjectId: null });

    useMailStore.getState().handleMailAssigned({ mail_id: "m1", project_id: "p1" });

    expect(useMailStore.getState().unclassifiedThreads.flatMap((t) => t.mails).map((m) => m.id)).toEqual(["m2"]);
  });

  it("割り当て先の案件を表示中ならスレッド一覧を取り直す", () => {
    const fetchThreadsByProject = vi.fn().mockResolvedValue(undefined);
    useMailStore.setState({
      unclassifiedThreads: [],
      fetchThreadsByProject,
    });
    useProjectStore.setState({ selectedProjectId: "p1" });
    useUiStore.setState({ viewMode: "project" });

    useMailStore.getState().handleMailAssigned({ mail_id: "m1", project_id: "p1" });

    expect(fetchThreadsByProject).toHaveBeenCalledWith("p1");
  });

  it("別の案件を表示中でも、関連案件として残りうるのでスレッド一覧を取り直す", () => {
    const fetchThreadsByProject = vi.fn().mockResolvedValue(undefined);
    useMailStore.setState({
      unclassifiedThreads: [],
      fetchThreadsByProject,
    });
    useProjectStore.setState({ selectedProjectId: "other" });
    useUiStore.setState({ viewMode: "project" });

    useMailStore.getState().handleMailAssigned({ mail_id: "m1", project_id: "p1" });

    expect(fetchThreadsByProject).toHaveBeenCalledWith("other");
  });

  it("案件ビュー以外では、直前に選んだ案件が割り当て先でも一覧を差し替えない", () => {
    const fetchThreadsByProject = vi.fn().mockResolvedValue(undefined);
    useMailStore.setState({ unclassifiedThreads: [], fetchThreadsByProject });
    useProjectStore.setState({ selectedProjectId: "p1" });
    useUiStore.setState({ viewMode: "threads" });

    useMailStore.getState().handleMailAssigned({ mail_id: "m1", project_id: "p1" });

    expect(fetchThreadsByProject).not.toHaveBeenCalled();
  });
});
