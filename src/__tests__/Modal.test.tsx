import { describe, it, expect, vi } from "vitest";
import { render, screen, fireEvent } from "@testing-library/react";
import { Modal } from "../components/common/Modal";

describe("Modal", () => {
  it("children をダイアログとして描画する", () => {
    render(
      <Modal ariaLabel="テスト" onClose={() => {}}>
        <p>本文です</p>
      </Modal>,
    );
    expect(screen.getByText("本文です")).toBeInTheDocument();
  });

  it("role=dialog と aria-modal / aria-label が付く", () => {
    render(
      <Modal ariaLabel="テスト設定" onClose={() => {}}>
        <p>本文</p>
      </Modal>,
    );
    const dialog = screen.getByRole("dialog");
    expect(dialog).toHaveAttribute("aria-modal", "true");
    expect(dialog).toHaveAttribute("aria-label", "テスト設定");
  });

  it("Escape キーで onClose が呼ばれる", () => {
    const onClose = vi.fn();
    render(
      <Modal ariaLabel="テスト" onClose={onClose}>
        <p>本文</p>
      </Modal>,
    );
    fireEvent.keyDown(document, { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("Escape 以外のキーでは onClose は呼ばれない", () => {
    const onClose = vi.fn();
    render(
      <Modal ariaLabel="テスト" onClose={onClose}>
        <p>本文</p>
      </Modal>,
    );
    fireEvent.keyDown(document, { key: "Enter" });
    expect(onClose).not.toHaveBeenCalled();
  });

  it("アンマウント後は Escape キーで onClose が呼ばれない", () => {
    const onClose = vi.fn();
    const { unmount } = render(
      <Modal ariaLabel="テスト" onClose={onClose}>
        <p>本文</p>
      </Modal>,
    );
    unmount();
    fireEvent.keyDown(document, { key: "Escape" });
    expect(onClose).not.toHaveBeenCalled();
  });

  it("オーバーレイやパネルのクリックでは閉じない（既存3ダイアログの挙動に統一）", () => {
    const onClose = vi.fn();
    render(
      <Modal ariaLabel="テスト" onClose={onClose}>
        <p>本文</p>
      </Modal>,
    );
    fireEvent.click(screen.getByRole("dialog").parentElement as HTMLElement);
    fireEvent.click(screen.getByText("本文"));
    expect(onClose).not.toHaveBeenCalled();
  });

  it("className でパネルの幅などを拡張できる", () => {
    render(
      <Modal ariaLabel="テスト" onClose={() => {}} className="w-80 p-4">
        <p>本文</p>
      </Modal>,
    );
    const dialog = screen.getByRole("dialog");
    expect(dialog.className).toContain("w-80");
    expect(dialog.className).toContain("p-4");
  });

  it("開くとフォーカスを中へ移し、閉じると元の要素へ戻す", () => {
    const opener = document.body.appendChild(document.createElement("button"));
    opener.focus();
    const { unmount } = render(
      <Modal ariaLabel="テスト" onClose={() => {}}>
        <button>中</button>
      </Modal>,
    );
    expect(screen.getByRole("dialog")).toHaveFocus();
    unmount();
    expect(opener).toHaveFocus();
    opener.remove();
  });

  it("Tab は端で折り返して背面へ出ない", () => {
    render(
      <Modal ariaLabel="テスト" onClose={() => {}}>
        <button>最初</button>
        <button>最後</button>
      </Modal>,
    );
    const first = screen.getByRole("button", { name: "最初" });
    const last = screen.getByRole("button", { name: "最後" });
    last.focus();
    fireEvent.keyDown(last, { key: "Tab" });
    expect(first).toHaveFocus();
    fireEvent.keyDown(first, { key: "Tab", shiftKey: true });
    expect(last).toHaveFocus();
  });

  it("重なっているときの Escape は最前面だけを閉じる", () => {
    const back = vi.fn();
    const front = vi.fn();
    render(
      <>
        <Modal ariaLabel="背面" onClose={back}>a</Modal>
        <Modal ariaLabel="前面" onClose={front}>b</Modal>
      </>,
    );
    fireEvent.keyDown(document, { key: "Escape" });
    expect(front).toHaveBeenCalledTimes(1);
    expect(back).not.toHaveBeenCalled();
  });

  // Tab の行き先はブラウザ任せにしない（WebKit はボタンを飛ばすことがあり、端の判定では背面へ出る）
  it("端でなくても Tab は自分で次へ移し、ラジオ群は選択中の1個だけに止まる", () => {
    render(
      <Modal ariaLabel="テスト" onClose={() => {}}>
        <input aria-label="入力" />
        <input type="radio" name="g" aria-label="未選択" />
        <input type="radio" name="g" aria-label="選択中" defaultChecked />
        <button>次</button>
      </Modal>,
    );
    const input = screen.getByLabelText("入力");
    input.focus();
    fireEvent.keyDown(input, { key: "Tab" });
    const radio = screen.getByLabelText("選択中");
    expect(radio).toHaveFocus();
    fireEvent.keyDown(radio, { key: "Tab" });
    expect(screen.getByRole("button", { name: "次" })).toHaveFocus();
    fireEvent.keyDown(screen.getByRole("button", { name: "次" }), { key: "Tab", shiftKey: true });
    expect(radio).toHaveFocus();
  });

  // ProseMirror は Esc を常に preventDefault する
  it("子が Esc を preventDefault しても閉じる", () => {
    const onClose = vi.fn();
    render(
      <Modal ariaLabel="テスト" onClose={onClose}>
        <input aria-label="本文" onKeyDown={(e) => e.preventDefault()} />
      </Modal>,
    );
    fireEvent.keyDown(screen.getByLabelText("本文"), { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("IME 変換中の Tab は横取りしない", () => {
    render(
      <Modal ariaLabel="テスト" onClose={() => {}}>
        <input aria-label="件名" />
        <button>次</button>
      </Modal>,
    );
    const input = screen.getByLabelText("件名");
    input.focus();
    // fireEvent の戻り値は preventDefault されなければ true
    expect(fireEvent.keyDown(input, { key: "Tab", isComposing: true })).toBe(true);
    expect(input).toHaveFocus();
  });
});
