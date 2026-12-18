import { describe, it, expect, vi, beforeEach } from "vitest";
import { act, render } from "@testing-library/react";
import { ThreadList } from "../components/thread-list/ThreadList";
import { ProjectTree } from "../components/sidebar/ProjectTree";
import { useAccountStore } from "../stores/accountStore";
import { useMailStore } from "../stores/mailStore";
import { useProjectStore } from "../stores/projectStore";
import type { Thread } from "../types/mail";
import type { Project } from "../types/project";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(() => new Promise(() => {})) }));

// memo した子に渡る props を描画のたびに記録し、参照が変わらないことを確かめる
const threadProps: Record<string, unknown>[] = [];
vi.mock("../components/thread-list/ThreadItem", () => ({
  ThreadItem: (props: Record<string, unknown>) => {
    threadProps.push(props);
    return null;
  },
}));
const projectProps: Record<string, unknown>[] = [];
vi.mock("../components/sidebar/ProjectListItem", () => ({
  ProjectListItem: (props: Record<string, unknown>) => {
    projectProps.push(props);
    return null;
  },
}));

const thread = { thread_id: "t1", subject: "s", mails: [] } as unknown as Thread;
const project = { id: "p1", name: "案件", parent_id: null } as Project;

describe("memo した子へ渡すハンドラ（#338）", () => {
  beforeEach(() => {
    useAccountStore.setState({ selectedAccountId: "acc1" });
    useMailStore.setState({ threads: [thread], selectedThread: null });
    useProjectStore.setState({ projects: [project], directories: {}, scanningProjects: {} });
    threadProps.length = 0;
    projectProps.length = 0;
  });

  it("ThreadList は再描画しても同じ onClick を渡す", () => {
    render(<ThreadList viewMode="threads" />);
    const first = threadProps[0].onClick;
    act(() => useMailStore.setState({ selectedThread: thread }));
    expect(threadProps.length).toBeGreaterThan(1);
    expect(threadProps[threadProps.length - 1].onClick).toBe(first);
  });

  it("ProjectTree は再描画しても同じハンドラを渡す", () => {
    const onSelect = () => {};
    render(<ProjectTree onSelectProject={onSelect} onSelectUnclassified={onSelect} />);
    const first = projectProps[0];
    act(() => useProjectStore.setState({ selectedProjectId: "p1" }));
    const last = projectProps[projectProps.length - 1];
    expect(last).not.toBe(first);
    for (const key of ["onSelect", "onOpenMenu", "onDrop"]) expect(last[key]).toBe(first[key]);
  });
});
