import { describe, it, expect, vi } from "vitest";
import { act, renderHook } from "@testing-library/react";
import { useProjectRename } from "../hooks/useProjectRename";
import { useProjectStore } from "../stores/projectStore";
import type { Project } from "../types/project";

const projects = [{ id: "p1", name: "旧名" } as Project];

describe("useProjectRename", () => {
  it("送信中の二度目の確定（Enter のあとの blur）は送らず、完了後の改名はまた送る", async () => {
    const updateProject = vi.fn().mockResolvedValue(undefined);
    useProjectStore.setState({ updateProject });
    const { result } = renderHook(() => useProjectRename(projects));

    act(() => result.current.startRename("p1"));
    await act(async () => {
      await Promise.all([result.current.submitRename(), result.current.submitRename()]);
    });
    expect(updateProject).toHaveBeenCalledTimes(1);

    act(() => result.current.startRename("p1"));
    await act(() => result.current.submitRename());
    expect(updateProject).toHaveBeenCalledTimes(2);
  });
});
