import { describe, it, expect, vi } from "vitest";
import { renderHook } from "@testing-library/react";
import { StrictMode } from "react";
import { useAppEvents } from "../hooks/useAppEvents";

const active: string[] = [];
vi.mock("@tauri-apps/api/event", () => ({
  listen: (name: string) => {
    active.push(name);
    return Promise.resolve(() => active.splice(active.indexOf(name), 1));
  },
  emit: vi.fn(),
}));

describe("useAppEvents", () => {
  it("全イベントを StrictMode でも1本ずつ購読し、外れたら解除する", async () => {
    const { unmount } = renderHook(() => useAppEvents(), { wrapper: StrictMode });
    await vi.waitFor(() =>
      expect([...active].sort()).toEqual([
        "account-requested",
        "backfill-progress",
        "classify-progress",
        "deep-link://new-url",
        "mail-assigned",
        "new-mail-detected",
        "new-mail-imported",
        "reauth-required",
        "sync-progress",
      ]),
    );
    unmount();
    await vi.waitFor(() => expect(active).toEqual([]));
  });
});
