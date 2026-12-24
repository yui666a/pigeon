import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/react";
import { EmbeddingMapCanvas } from "./EmbeddingMapCanvas";

describe("EmbeddingMapCanvas の拡大縮小ボタン", () => {
  beforeEach(() => {
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
    render(<EmbeddingMapCanvas points={[]} onPointMouseDown={() => {}} />);
  });

  const zoomIn = () => screen.getByRole("button", { name: "拡大" });
  const zoomOut = () => screen.getByRole("button", { name: "縮小" });

  it("全体表示では縮小できず、拡大すると縮小できるようになる", () => {
    expect(zoomOut()).toBeDisabled();
    fireEvent.click(zoomIn());
    expect(zoomOut()).toBeEnabled();
    fireEvent.click(zoomOut());
    expect(zoomOut()).toBeDisabled();
  });

  it("上限まで拡大すると拡大できなくなる", () => {
    for (let i = 0; i < 20; i++) fireEvent.click(zoomIn());
    expect(zoomIn()).toBeDisabled();
  });
});
