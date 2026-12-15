import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import { render, screen, fireEvent, act } from "@testing-library/react";
import { ProjectNotePanel } from "../components/project-note/ProjectNotePanel";
import { useProjectNoteStore } from "../stores/projectNoteStore";

// TipTap を介さず onChange を直接叩く
vi.mock("../components/project-note/ProjectNoteEditor", () => ({
  ProjectNoteEditor: ({
    onChange,
    ariaLabel,
  }: {
    onChange: (md: string) => void;
    ariaLabel: string;
  }) => (
    <input aria-label={ariaLabel} onChange={(e) => onChange(e.target.value)} />
  ),
}));

const saveUser = vi.fn();
const editUser = vi.fn();
const saveAi = vi.fn();
const editAi = vi.fn();
const generate = vi.fn();

describe("ProjectNotePanel 保存", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.clearAllMocks();
    useProjectNoteStore.setState({
      note: {
        project_id: "p1", user_md: "", ai_md: null, ai_edited: false,
        ai_generated_at: null, updated_at: null,
      },
      load: vi.fn(),
      saveUser,
      editUser,
      saveAi,
      editAi,
      generate,
    });
  });
  afterEach(() => vi.useRealTimers());

  it("打鍵ごとにローカルへ反映し、保存はデバウンスして最後の値を 1 回だけ送る", () => {
    render(<ProjectNotePanel projectId="p1" />);
    const input = screen.getByLabelText("案件ノート");
    fireEvent.change(input, { target: { value: "a" } });
    fireEvent.change(input, { target: { value: "ab" } });
    expect(editUser).toHaveBeenCalledTimes(2);
    expect(saveUser).not.toHaveBeenCalled();
    act(() => void vi.advanceTimersByTime(1000));
    expect(saveUser).toHaveBeenCalledTimes(1);
    expect(saveUser).toHaveBeenCalledWith("p1", "ab");
  });

  it("未保存のままアンマウントされたら即保存する", () => {
    const { unmount } = render(<ProjectNotePanel projectId="p1" />);
    fireEvent.change(screen.getByLabelText("案件ノート"), { target: { value: "x" } });
    unmount();
    expect(saveUser).toHaveBeenCalledWith("p1", "x");
  });

  it("再生成の前に保存待ちの AI 要約の手修正を確定させる", () => {
    render(<ProjectNotePanel projectId="p1" />);
    fireEvent.click(screen.getByRole("tab", { name: "AI要約" }));
    fireEvent.change(screen.getByLabelText("AI要約"), { target: { value: "手修正" } });
    expect(saveAi).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "生成" }));
    expect(saveAi).toHaveBeenCalledWith("p1", "手修正");
  });

  it("表示中のノートが別案件の間はエディタを出さない（編集が保存だけ走るのを防ぐ）", () => {
    render(<ProjectNotePanel projectId="p2" />);
    expect(screen.queryByLabelText("案件ノート")).not.toBeInTheDocument();
  });
});
