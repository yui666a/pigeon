import { describe, it, expect, vi, beforeEach } from "vitest";
import { act, render, screen } from "@testing-library/react";
import { VisualizationRoot } from "../components/embedding-map/VisualizationRoot";

const mockInvoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => mockInvoke(...args),
}));

// メインウィンドウ側の応答を模す: account-requested に現在のアカウントを返す
let selected: string | null = "acc1";
let notify: (accountId: string | null) => void = () => {};
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn((_name: string, handler: (e: { payload: unknown }) => void) => {
    notify = (account_id) => handler({ payload: { account_id } });
    return Promise.resolve(() => {});
  }),
  emit: vi.fn((name: string) => {
    if (name === "account-requested") notify(selected);
    return Promise.resolve();
  }),
}));

function mockPoints(countByAccount: Record<string, number>) {
  mockInvoke.mockImplementation((cmd: unknown, args: unknown) => {
    if (cmd !== "embedding_map_points") return Promise.resolve([]);
    const { accountId } = args as { accountId: string };
    return Promise.resolve(
      Array.from({ length: countByAccount[accountId] }, (_, i) => ({
        x: i,
        y: i,
        mail_id: `${accountId}-${i}`,
        subject: "件名",
        project_id: null,
        project_name: null,
        project_color: null,
      })),
    );
  });
}

describe("VisualizationRoot", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    selected = "acc1";
  });

  it.each([
    [0, "埋め込みが未生成です"],
    [1, "地図を描くには埋め込みのあるメールが 2 件以上必要です"],
  ])("点が %i 件ならエラーではなく案内を出す", async (count, message) => {
    mockPoints({ acc1: count });
    render(<VisualizationRoot />);
    expect(await screen.findByText(message)).toBeInTheDocument();
    expect(screen.queryByText(/エラー/)).not.toBeInTheDocument();
  });

  it("選択中アカウントの点と案件を取り、切り替えに追従して取り直す", async () => {
    mockPoints({ acc1: 0, acc2: 1 });
    render(<VisualizationRoot />);
    await screen.findByText("埋め込みが未生成です");
    expect(mockInvoke).toHaveBeenCalledWith("embedding_map_points", { accountId: "acc1" });
    expect(mockInvoke).toHaveBeenCalledWith("embedding_map_projects", { accountId: "acc1" });

    act(() => notify("acc2"));

    expect(await screen.findByText(/2 件以上必要です/)).toBeInTheDocument();
    expect(mockInvoke).toHaveBeenCalledWith("embedding_map_points", { accountId: "acc2" });
  });

  it("切り替えたあとに届いた前のアカウントの応答は反映しない", async () => {
    let resolveOld: (points: unknown[]) => void = () => {};
    mockInvoke.mockImplementation((cmd: unknown, args: unknown) => {
      if (cmd !== "embedding_map_points") return Promise.resolve([]);
      return (args as { accountId: string }).accountId === "acc1"
        ? new Promise((resolve) => (resolveOld = resolve))
        : Promise.resolve([]);
    });
    render(<VisualizationRoot />);
    await vi.waitFor(() => expect(mockInvoke).toHaveBeenCalled());

    act(() => notify("acc2"));
    await screen.findByText("埋め込みが未生成です");
    await act(async () => resolveOld([{ mail_id: "a", x: 0, y: 0 }]));

    expect(screen.getByText("埋め込みが未生成です")).toBeInTheDocument();
  });

  it("アカウントが無ければ取得せず案内を出す", async () => {
    selected = null;
    render(<VisualizationRoot />);
    expect(await screen.findByText("アカウントが選択されていません")).toBeInTheDocument();
    expect(mockInvoke).not.toHaveBeenCalled();
  });
});
