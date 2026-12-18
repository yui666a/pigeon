import { describe, it, expect, vi, beforeEach } from "vitest";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { ask } from "@tauri-apps/plugin-dialog";
import { ProjectTree } from "../components/sidebar/ProjectTree";
import { useAccountStore } from "../stores/accountStore";
import { useProjectStore } from "../stores/projectStore";
import { refreshAfterProjectStructureChange } from "../stores/viewSync";
import type { Project } from "../types/project";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn((cmd: string) =>
    cmd === "get_project_delete_impact"
      ? Promise.resolve({ projects: 1, mails: 0 })
      : new Promise(() => {}),
  ),
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({ ask: vi.fn() }));
vi.mock("../stores/viewSync", () => ({ refreshAfterProjectStructureChange: vi.fn() }));

const project = (id: string, name: string) =>
  ({ id, name, account_id: "acc1", parent_id: null }) as Project;

const openMenu = async (item: string) => {
  render(<ProjectTree onSelectProject={() => {}} onSelectUnclassified={() => {}} />);
  fireEvent.contextMenu(screen.getByText("案件A"));
  fireEvent.click(await screen.findByText(item));
};

describe("案件の構造変更はメール側の表示を取り直す（#364）", () => {
  const actions = {
    archiveProject: vi.fn(),
    mergeProject: vi.fn(),
    setProjectParent: vi.fn(),
    deleteProject: vi.fn(),
  };

  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(ask).mockResolvedValue(true);
    useAccountStore.setState({ selectedAccountId: "acc1" });
    useProjectStore.setState({
      projects: [project("a", "案件A"), project("b", "案件B")],
      directories: {},
      scanningProjects: {},
      fetchProjects: vi.fn().mockResolvedValue(undefined),
      ...actions,
    });
  });

  it("アーカイブのあと", async () => {
    await openMenu("アーカイブ");
    await waitFor(() => expect(refreshAfterProjectStructureChange).toHaveBeenCalledTimes(1));
    expect(actions.archiveProject).toHaveBeenCalledWith("a");
  });

  it("削除のあと", async () => {
    await openMenu("削除");
    fireEvent.click(
      within(await screen.findByRole("dialog")).getByRole("button", { name: "削除" }),
    );
    await waitFor(() => expect(refreshAfterProjectStructureChange).toHaveBeenCalledTimes(1));
    expect(actions.deleteProject).toHaveBeenCalledWith("a");
  });

  it("マージのあと", async () => {
    await openMenu("マージ");
    fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "案件B" }));
    fireEvent.click(screen.getByRole("button", { name: "マージ" }));
    await waitFor(() => expect(refreshAfterProjectStructureChange).toHaveBeenCalledTimes(1));
  });

  it("親を変更したあと", async () => {
    await openMenu("親を変更...");
    fireEvent.click(screen.getByRole("radio", { name: "案件B" }));
    fireEvent.click(screen.getByRole("button", { name: "変更" }));
    await waitFor(() => expect(refreshAfterProjectStructureChange).toHaveBeenCalledTimes(1));
  });

  it("マージに失敗したらダイアログを開いたままにし、取り直さない", async () => {
    actions.mergeProject.mockRejectedValueOnce("db error");
    await openMenu("マージ");
    fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "案件B" }));
    fireEvent.click(screen.getByRole("button", { name: "マージ" }));
    await waitFor(() => expect(actions.mergeProject).toHaveBeenCalled());
    expect(screen.getByRole("dialog")).toBeInTheDocument();
    expect(refreshAfterProjectStructureChange).not.toHaveBeenCalled();
  });
});
