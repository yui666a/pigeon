import { render, act, screen } from "@testing-library/react";
import { describe, it, expect, vi, beforeEach } from "vitest";
import { UnclassifiedList } from "../components/thread-list/UnclassifiedList";
import { useAccountStore } from "../stores/accountStore";
import { useMailStore } from "../stores/mailStore";
import { useSyncStore } from "../stores/syncStore";
import { useClassifyStore } from "../stores/classifyStore";
import { useProjectStore } from "../stores/projectStore";

const mockInvoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => mockInvoke(...args),
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(() => Promise.resolve(() => {})),
}));

const fetchCalls = () =>
  mockInvoke.mock.calls.filter((c) => c[0] === "get_unclassified_threads");

describe("UnclassifiedList fetch triggers", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockInvoke.mockResolvedValue([]);
    useAccountStore.setState({ selectedAccountId: "acc1" });
    useMailStore.setState({
      unclassifiedThreads: [],
      threads: [],
      selectedThread: null,
      selectedMail: null,
    });
    useSyncStore.setState({
      syncingAccounts: {},
      reauthAccounts: {},
      syncProgress: null,
    });
    useClassifyStore.setState({
      results: {},
      classifying: false,
    });
    useProjectStore.setState({ projects: [] });
  });

  it("fetches unclassified mails exactly once on mount", () => {
    render(<UnclassifiedList />);
    expect(fetchCalls()).toHaveLength(1);
  });

  it("does not fetch when classification starts", () => {
    render(<UnclassifiedList />);
    mockInvoke.mockClear();

    act(() => {
      useClassifyStore.setState({ classifying: true });
    });

    expect(fetchCalls()).toHaveLength(0);
  });

  it("re-fetches once when classification completes (true -> false)", () => {
    render(<UnclassifiedList />);
    act(() => {
      useClassifyStore.setState({ classifying: true });
    });
    mockInvoke.mockClear();

    act(() => {
      useClassifyStore.setState({ classifying: false });
    });

    expect(fetchCalls()).toHaveLength(1);
  });

  it("fetches again when the selected account changes", () => {
    render(<UnclassifiedList />);
    mockInvoke.mockClear();

    act(() => {
      useAccountStore.setState({ selectedAccountId: "acc2" });
    });

    expect(fetchCalls()).toHaveLength(1);
    expect(fetchCalls()[0][1]).toEqual({ accountId: "acc2", limit: 200, offset: 0 });
  });

  it("選択中のアカウントの、新規案件の候補だけを出す", () => {
    const resultOf = (name: string) => ({
      assigned: 0,
      unclassified: 0,
      skippedThreads: 0,
      remainingThreads: 0,
      candidates: [
        { candidate_id: name, name, description: "", parent_project_id: null, mails: [] },
      ],
    });
    useClassifyStore.setState({
      results: { acc1: resultOf("候補 1"), acc2: resultOf("候補 2") },
    });

    render(<UnclassifiedList />);

    expect(screen.getByRole("group", { name: "候補 1" })).toBeInTheDocument();
    expect(screen.queryByRole("group", { name: "候補 2" })).not.toBeInTheDocument();
  });
});
