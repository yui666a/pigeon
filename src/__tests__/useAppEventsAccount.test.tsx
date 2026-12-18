import { describe, it, expect, vi, beforeEach } from "vitest";
import { renderHook } from "@testing-library/react";
import { useAppEvents } from "../hooks/useAppEvents";
import { useAccountStore } from "../stores/accountStore";

const handlers: Record<string, () => void> = {};
const emit = vi.fn((_name: string, _payload: unknown) => Promise.resolve());
vi.mock("@tauri-apps/api/event", () => ({
  listen: (name: string, handler: () => void) => {
    handlers[name] = handler;
    return Promise.resolve(() => {});
  },
  emit: (name: string, payload: unknown) => emit(name, payload),
}));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(() => new Promise(() => {})) }));

describe("埋め込みマップへの選択中アカウントの通知", () => {
  beforeEach(() => {
    emit.mockClear();
    useAccountStore.setState({ selectedAccountId: "acc1" });
  });

  it("問い合わせに答え、切り替えのたびに知らせる", async () => {
    renderHook(() => useAppEvents());
    await vi.waitFor(() => expect(handlers["account-requested"]).toBeDefined());

    handlers["account-requested"]();
    expect(emit).toHaveBeenCalledWith("account-selected", { account_id: "acc1" });

    useAccountStore.setState({ selectedAccountId: "acc2" });
    expect(emit).toHaveBeenCalledWith("account-selected", { account_id: "acc2" });
  });
});
