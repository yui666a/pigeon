import { describe, it, expect, vi } from "vitest";
import { render, screen } from "@testing-library/react";
import { VisualizationRoot } from "../components/embedding-map/VisualizationRoot";

const mockInvoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => mockInvoke(...args),
}));
vi.mock("@tauri-apps/api/event", () => ({ emit: vi.fn() }));

function mockPoints(count: number) {
  const points = Array.from({ length: count }, (_, i) => ({
    x: 0,
    y: 0,
    mail_id: `m${i}`,
    subject: "件名",
    project_id: null,
    project_name: null,
    project_color: null,
  }));
  mockInvoke.mockImplementation((cmd: unknown) =>
    Promise.resolve(cmd === "embedding_map_points" ? points : []),
  );
}

describe("VisualizationRoot", () => {
  it.each([
    [0, "埋め込みが未生成です"],
    [1, "地図を描くには埋め込みのあるメールが 2 件以上必要です"],
  ])("点が %i 件ならエラーではなく案内を出す", async (count, message) => {
    mockPoints(count);
    render(<VisualizationRoot />);
    expect(await screen.findByText(message)).toBeInTheDocument();
    expect(screen.queryByText(/エラー/)).not.toBeInTheDocument();
  });
});
