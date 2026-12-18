import { describe, it, expect, vi, beforeEach } from "vitest";
import { refreshAfterProjectStructureChange } from "../../stores/viewSync";
import { useAccountStore } from "../../stores/accountStore";
import { useMailStore, selectUnclassifiedCount } from "../../stores/mailStore";
import { useProjectStore } from "../../stores/projectStore";
import { useUiStore } from "../../stores/uiStore";

const mockInvoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => mockInvoke(...args),
}));

const thread = (id: string) => ({ thread_id: id, mails: [{ id }] }) as never;
const called = (cmd: string) => mockInvoke.mock.calls.filter((c) => c[0] === cmd);

describe("案件の構造変更後のメール側の表示（#364）", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockInvoke.mockImplementation((cmd: unknown) => {
      if (cmd === "get_unclassified_threads")
        return Promise.resolve({ threads: [thread("u1"), thread("u2")], has_more: false });
      if (cmd === "get_unread_counts") return Promise.resolve({ by_project: {}, unclassified: 2 });
      return Promise.resolve({ threads: [thread("new")], has_more: false });
    });
    useAccountStore.setState({ selectedAccountId: "acc1" });
    useUiStore.setState({ viewMode: "project" });
    useProjectStore.setState({ selectedProjectId: "p1" });
    useMailStore.setState({ threads: [thread("old")], unclassifiedThreads: [] });
  });

  it("未分類へ戻ったメールを、未分類一覧・件数・未読に反映する", async () => {
    useUiStore.setState({ viewMode: "threads" });
    refreshAfterProjectStructureChange();
    await vi.waitFor(() => {
      expect(selectUnclassifiedCount(useMailStore.getState())).toBe(2);
      expect(useMailStore.getState().unreadCounts.unclassified).toBe(2);
    });
    expect(called("get_threads_by_project")).toHaveLength(0);
  });

  // INBOX のメールも割り当て先の注釈を持つので、古いままだと消えた案件で承認してしまう
  it("INBOX 表示中は INBOX を取り直す", () => {
    useUiStore.setState({ viewMode: "threads" });
    refreshAfterProjectStructureChange();
    expect(called("get_threads")[0][1]).toMatchObject({ accountId: "acc1", folder: "INBOX" });
  });

  it.each([
    ["消えた案件を指していれば閉じる", "gone", true],
    ["残っている案件を指していれば開いたままにする", "p1", false],
  ])("開いているメールは、%s", (_name, assigned, closed) => {
    useProjectStore.setState({ projects: [{ id: "p1" } as never] });
    const mail = { id: "m1", assigned_project_id: assigned } as never;
    const open = { thread_id: "t", mails: [mail] } as never;

    useMailStore.setState({ selectedThread: open, selectedMail: null });
    refreshAfterProjectStructureChange();
    expect(useMailStore.getState().selectedThread === null).toBe(closed);

    useMailStore.setState({ selectedThread: null, selectedMail: mail });
    refreshAfterProjectStructureChange();
    expect(useMailStore.getState().selectedMail === null).toBe(closed);
  });

  it("表示中の案件が消えていれば INBOX へ戻る", () => {
    useProjectStore.setState({ selectedProjectId: null });
    refreshAfterProjectStructureChange();
    expect(useUiStore.getState().viewMode).toBe("threads");
    expect(called("get_threads_by_project")).toHaveLength(0);
  });

  it("表示中の案件が残っていれば一覧を取り直す（マージ先・親変更・配下が消えた親）", async () => {
    refreshAfterProjectStructureChange();
    expect(useUiStore.getState().viewMode).toBe("project");
    await vi.waitFor(() =>
      expect(useMailStore.getState().threads.map((t) => t.thread_id)).toEqual(["new"]),
    );
    expect(called("get_threads_by_project")[0][1]).toMatchObject({ projectId: "p1" });
  });

  it("取り直しの途中でアカウントが切り替わったら、前のアカウントの結果を反映しない", async () => {
    refreshAfterProjectStructureChange();
    useAccountStore.setState({ selectedAccountId: "acc2" });
    await new Promise((r) => setTimeout(r, 0));
    const s = useMailStore.getState();
    expect(s.threads).toEqual([]);
    expect(s.unclassifiedThreads).toEqual([]);
  });

  it("アカウント未選択なら何もしない", () => {
    useAccountStore.setState({ selectedAccountId: null });
    mockInvoke.mockClear();
    refreshAfterProjectStructureChange();
    expect(mockInvoke).not.toHaveBeenCalled();
  });
});
