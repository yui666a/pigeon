import { render, screen, fireEvent } from "@testing-library/react";
import { describe, it, expect, vi, beforeEach } from "vitest";
import { ClassifyButton } from "../components/thread-list/ClassifyButton";
import { useClassifyStore } from "../stores/classifyStore";
import type { ClassifyResult } from "../types/classifier";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => {})) }));

const result = (candidateCount: number): ClassifyResult => ({
  assigned: 0,
  unclassified: 0,
  skippedThreads: 0,
  remainingThreads: 0,
  candidates: Array.from({ length: candidateCount }, (_, i) => ({
    candidate_id: `c${i}`,
    name: "案件",
    description: "",
    parent_project_id: null,
    mails: [],
  })),
});

const classifyAll = vi.fn();
const cancelClassification = vi.fn();
const classifyButton = () => screen.getByRole("button", { name: "分類する" });

describe("ClassifyButton", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useClassifyStore.setState({
      classifying: false,
      progress: null,
      results: {},
      _accountId: null,
      classifyAll,
      cancelClassification,
    });
  });

  it("押すと、そのアカウントの分類を始める", () => {
    render(<ClassifyButton accountId="acc1" />);
    fireEvent.click(classifyButton());
    expect(classifyAll).toHaveBeenCalledWith("acc1");
  });

  it.each([
    ["reading", "メールを読んでいます 40 / 200"],
    ["surveying", "全体を見渡しています"],
    ["placing", "振り分けています 40 / 200"],
  ] as const)("%s の段階を「%s」と表示する", (phase, text) => {
    useClassifyStore.setState({
      classifying: true,
      _accountId: "acc1",
      progress: { phase, current: 40, total: 200 },
    });
    render(<ClassifyButton accountId="acc1" />);
    expect(screen.getByText(text)).toBeInTheDocument();
  });

  it("進捗が届く前でもキャンセルできる", () => {
    useClassifyStore.setState({ classifying: true, _accountId: "acc1" });
    render(<ClassifyButton accountId="acc1" />);
    fireEvent.click(screen.getByText("キャンセル"));
    expect(cancelClassification).toHaveBeenCalledTimes(1);
  });

  it("候補が残っている間は押せず、理由を示す", () => {
    useClassifyStore.setState({ results: { acc1: result(1) } });
    render(<ClassifyButton accountId="acc1" />);
    expect(classifyButton()).toBeDisabled();
    expect(classifyButton()).toHaveAccessibleDescription(
      "新しい案件の候補を確認すると、続きを分類できます",
    );
  });

  it("候補が無い結果や、別のアカウントの候補では無効にしない", () => {
    useClassifyStore.setState({ results: { acc1: result(0), acc2: result(1) } });
    render(<ClassifyButton accountId="acc1" />);
    expect(classifyButton()).toBeEnabled();
  });

  it("別のアカウントの実行中は、その進捗とキャンセルを出さず、理由を示して無効にする", () => {
    useClassifyStore.setState({
      classifying: true,
      _accountId: "acc2",
      progress: { phase: "reading", current: 10, total: 20 },
    });
    render(<ClassifyButton accountId="acc1" />);
    expect(screen.queryByText("キャンセル")).not.toBeInTheDocument();
    expect(screen.queryByText(/メールを読んでいます/)).not.toBeInTheDocument();
    expect(classifyButton()).toBeDisabled();
    expect(classifyButton()).toHaveAccessibleDescription(/別のアカウントを分類しています/);
  });
});
