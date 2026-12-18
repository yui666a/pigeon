import { describe, it, expect, vi, beforeEach } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { ProjectEditDialog } from "../components/sidebar/ProjectEditDialog";
import { useProjectStore } from "../stores/projectStore";
import type { Project } from "../types/project";

const project = {
  id: "p1",
  name: "案件A",
  description: "元の説明",
  color: "#ff0000",
} as Project;

describe("ProjectEditDialog", () => {
  const updateProject = vi.fn();
  const onClose = vi.fn();

  beforeEach(() => {
    vi.clearAllMocks();
    updateProject.mockResolvedValue(true);
    useProjectStore.setState({ projects: [project], updateProject });
  });

  const open = () => render(<ProjectEditDialog projectId="p1" onClose={onClose} />);
  const save = () => fireEvent.click(screen.getByRole("button", { name: "保存" }));

  it("説明を空にして色を外すと、どちらも null で送る", async () => {
    open();
    fireEvent.change(screen.getByLabelText("説明"), { target: { value: "  " } });
    fireEvent.click(screen.getByRole("button", { name: "色を外す" }));
    save();
    await waitFor(() => expect(onClose).toHaveBeenCalled());
    expect(updateProject).toHaveBeenCalledWith("p1", { description: null, color: null });
  });

  it("変えたフィールドだけを送る", async () => {
    open();
    fireEvent.change(screen.getByLabelText("説明"), { target: { value: "新しい説明" } });
    save();
    await waitFor(() => expect(onClose).toHaveBeenCalled());
    expect(updateProject).toHaveBeenCalledWith("p1", { description: "新しい説明" });
  });

  it("改行を含む説明は、改行を保ったまま編集できる", () => {
    useProjectStore.setState({ projects: [{ ...project, description: "1行目\n2行目" }] });
    open();
    expect(screen.getByLabelText("説明")).toHaveValue("1行目\n2行目");
  });

  it("何も変えなければ送らずに閉じる", async () => {
    open();
    save();
    await waitFor(() => expect(onClose).toHaveBeenCalled());
    expect(updateProject).not.toHaveBeenCalled();
  });

  it("保存に失敗したら閉じない", async () => {
    updateProject.mockResolvedValue(false);
    open();
    fireEvent.change(screen.getByLabelText("説明"), { target: { value: "x" } });
    save();
    await waitFor(() => expect(updateProject).toHaveBeenCalled());
    expect(onClose).not.toHaveBeenCalled();
  });
});
