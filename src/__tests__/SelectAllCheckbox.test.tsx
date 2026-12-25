import { render, screen, fireEvent } from "@testing-library/react";
import { describe, it, expect, beforeEach } from "vitest";
import { SelectAllCheckbox } from "../components/thread-list/SelectAllCheckbox";
import { useSelectionStore } from "../stores/selectionStore";
import type { Thread } from "../types/mail";

const threads: Thread[] = ["t1", "t2"].map((thread_id) => ({
  thread_id,
  subject: thread_id,
  last_date: "2026-12-17T00:00:00Z",
  mail_count: 1,
  from_addrs: [],
  mails: [],
  projects: [],
}));

describe("SelectAllCheckbox", () => {
  beforeEach(() => useSelectionStore.getState().clear());
  const box = () => screen.getByRole<HTMLInputElement>("checkbox", { name: "すべて選択" });

  it("押すと全スレッドを選び、もう一度押すと解除する", () => {
    render(<SelectAllCheckbox threads={threads} />);
    fireEvent.click(box());
    expect(useSelectionStore.getState().selectedThreadIds).toEqual(new Set(["t1", "t2"]));
    expect(box()).toBeChecked();
    fireEvent.click(box());
    expect(useSelectionStore.getState().selectedThreadIds.size).toBe(0);
  });

  it("一部だけ選ばれているときは中間の表示になり、押すと全部を選ぶ", () => {
    useSelectionStore.getState().toggleThread(threads[0]);
    render(<SelectAllCheckbox threads={threads} />);
    expect(box()).toBePartiallyChecked();
    fireEvent.click(box());
    expect(box()).toBeChecked();
  });

  it("スレッドが無ければ押せない", () => {
    render(<SelectAllCheckbox threads={[]} />);
    expect(box()).toBeDisabled();
    expect(box()).not.toBeChecked();
  });
});
