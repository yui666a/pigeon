import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ProjectCandidateList } from "../components/thread-list/ProjectCandidateList";
import { useClassifyStore } from "../stores/classifyStore";
import type { ClassifyResult, ProjectCandidate } from "../types/classifier";
import type { Project } from "../types/project";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => {})) }));

const project = (id: string, name: string, parent_id: string | null = null): Project => ({
  id,
  account_id: "acc1",
  name,
  description: null,
  color: null,
  is_archived: false,
  parent_id,
  created_at: "",
  updated_at: "",
});
const projects = [project("p1", "ツアー"), project("p2", "埼玉", "p1")];

const candidate = (
  id: string,
  mailCount: number,
  overrides: Partial<ProjectCandidate> = {},
): ProjectCandidate => ({
  candidate_id: id,
  name: `候補 ${id}`,
  description: `説明 ${id}`,
  parent_project_id: null,
  mails: Array.from({ length: mailCount }, (_, i) => ({
    mail_id: `${id}-m${i}`,
    subject: `件名 ${id}-${i}`,
    from_addr: `送信者${i} <s${i}@example.com>`,
    date: "2026-12-20T10:00:00",
    uncertain: false,
  })),
  ...overrides,
});

const approveCandidate = vi.fn();
const rejectCandidate = vi.fn();
const rejectAllCandidates = vi.fn();

const showResult = (candidates: ProjectCandidate[], overrides: Partial<ClassifyResult> = {}) =>
  useClassifyStore.setState({
    results: {
      acc1: {
        assigned: 87,
        unclassified: 12,
        skippedThreads: 0,
        remainingThreads: 0,
        candidates,
        ...overrides,
      },
    },
  });
const renderList = (accountId = "acc1") =>
  render(<ProjectCandidateList accountId={accountId} projects={projects} />);
const card = (id: string) => screen.getByRole("group", { name: `候補 ${id}` });

describe("ProjectCandidateList", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useClassifyStore.setState({
      results: {},
      reviewing: false,
      approveCandidate,
      rejectCandidate,
      rejectAllCandidates,
    });
  });

  it("候補が 0 件なら結果だけを出し、候補の欄を出さない", () => {
    showResult([]);
    renderList();
    expect(
      screen.getByText("既存の案件に入れた 87通 ・ 未分類に残した 12通"),
    ).toBeInTheDocument();
    expect(screen.queryByText(/新しい案件の候補/)).not.toBeInTheDocument();
    expect(screen.queryByText("すべて却下")).not.toBeInTheDocument();
    expect(screen.queryByText(/分類できませんでした/)).not.toBeInTheDocument();
    expect(screen.queryByText(/残り/)).not.toBeInTheDocument();
  });

  it("飛ばしたスレッドと残りのスレッドの数を知らせる", () => {
    showResult([], { skippedThreads: 4, remainingThreads: 30 });
    renderList();
    expect(screen.getByText("4スレッドは分類できませんでした")).toBeInTheDocument();
    expect(
      screen.getByText("残り 30スレッドは、もう一度実行すると続きを分類します"),
    ).toBeInTheDocument();
  });

  it("別のアカウントの結果は出さない", () => {
    showResult([candidate("a", 1)]);
    const { container } = renderList("acc2");
    expect(container).toBeEmptyDOMElement();
  });

  it("通数の多い順に並べ、先頭だけ開く", () => {
    showResult([candidate("a", 1), candidate("b", 3), candidate("c", 2)]);
    renderList();
    expect(screen.getByText("新しい案件の候補 3件（6通）")).toBeInTheDocument();
    const cards = screen.getAllByRole("group", { name: /^候補/ });
    expect(cards.map((c) => c.getAttribute("aria-label"))).toEqual(["候補 b", "候補 c", "候補 a"]);
    expect(cards.map((c) => c.hasAttribute("open"))).toEqual([true, false, false]);
  });

  it("名前・説明・親を直して承認すると、その値を渡す", () => {
    showResult([candidate("a", 2)]);
    renderList();
    fireEvent.change(screen.getByLabelText("名前"), { target: { value: " 春ツアー " } });
    fireEvent.change(screen.getByLabelText("説明"), { target: { value: "日程で判断する" } });
    fireEvent.change(screen.getByLabelText("親案件"), { target: { value: "p2" } });
    expect(screen.getByRole("option", { name: "ツアー > 埼玉" })).toBeInTheDocument();
    fireEvent.click(screen.getByText("案件を作成して2通を入れる"));
    expect(approveCandidate).toHaveBeenCalledWith("acc1", "a", {
      name: "春ツアー",
      description: "日程で判断する",
      parentProjectId: "p2",
      excludedMailIds: [],
    });
  });

  it("提案された親がもう無ければ、ルートに作る", () => {
    showResult([candidate("a", 1, { parent_project_id: "gone" })]);
    renderList();
    expect(screen.getByLabelText("親案件")).toHaveDisplayValue("ルート（親なし）");
    fireEvent.click(screen.getByText("案件を作成して1通を入れる"));
    expect(approveCandidate.mock.calls[0][2].parentProjectId).toBeUndefined();
  });

  it("外したメールの分だけ通数が減り、除外として渡す", () => {
    showResult([candidate("a", 3)]);
    renderList();
    fireEvent.click(screen.getByRole("checkbox", { name: /件名 a-1/ }));
    fireEvent.click(screen.getByText("案件を作成して2通を入れる"));
    expect(approveCandidate.mock.calls[0][2].excludedMailIds).toEqual(["a-m1"]);
  });

  it("すべてのメールを外すか、名前が空なら承認できない", () => {
    showResult([candidate("a", 1)]);
    renderList();
    const checkbox = screen.getByRole("checkbox");
    fireEvent.click(checkbox);
    expect(screen.getByText("案件を作成して0通を入れる")).toBeDisabled();
    fireEvent.click(checkbox);
    expect(screen.getByText("案件を作成して1通を入れる")).toBeEnabled();
    fireEvent.change(screen.getByLabelText("名前"), { target: { value: "　" } });
    expect(screen.getByText("案件を作成して1通を入れる")).toBeDisabled();
  });

  it("確信度の低いメールの数と印を、読み上げられる形で出す", () => {
    const base = candidate("a", 3);
    showResult([{ ...base, mails: base.mails.map((m, i) => ({ ...m, uncertain: i > 0 })) }]);
    renderList();
    expect(card("a").querySelector("summary")).toHaveTextContent(
      /3通（⚠確信度の低いメール\s*2）/,
    );
    expect(screen.getAllByRole("checkbox", { name: /確信度の低いメール/ })).toHaveLength(2);
  });

  it("送信者の文字列をマークアップとして扱わない", () => {
    const base = candidate("a", 1);
    showResult([
      { ...base, mails: [{ ...base.mails[0], from_addr: "<img src=x> <x@example.com>" }] },
    ]);
    const { container } = renderList();
    expect(container.querySelector("img")).toBeNull();
    expect(screen.getByText("<img src=x> <x@example.com>")).toBeInTheDocument();
  });

  it("候補が消えても、直した内容はその候補に残る", () => {
    showResult([candidate("a", 2), candidate("b", 1)]);
    renderList();
    fireEvent.change(within(card("b")).getByLabelText("名前"), { target: { value: "直した b" } });

    act(() => showResult([candidate("b", 1), candidate("c", 1)]));

    expect(within(card("b")).getByLabelText("名前")).toHaveValue("直した b");
    expect(within(card("c")).getByLabelText("名前")).toHaveValue("候補 c");
    expect(card("b")).toHaveAttribute("open");
  });

  it("却下とすべて却下を呼ぶ", () => {
    showResult([candidate("a", 1)]);
    renderList();
    fireEvent.click(screen.getByText("却下"));
    expect(rejectCandidate).toHaveBeenCalledWith("acc1", "a");
    fireEvent.click(screen.getByText("すべて却下"));
    expect(rejectAllCandidates).toHaveBeenCalledWith("acc1");
  });

  it("承認や却下の処理中は操作できない", () => {
    useClassifyStore.setState({ reviewing: true });
    showResult([candidate("a", 1)]);
    renderList();
    for (const name of ["案件を作成して1通を入れる", "却下", "すべて却下"]) {
      expect(screen.getByRole("button", { name })).toBeDisabled();
    }
    expect(screen.getByLabelText("名前")).toBeDisabled();
  });
});
