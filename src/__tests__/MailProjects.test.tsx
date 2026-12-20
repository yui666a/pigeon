import { describe, it, expect, beforeEach, vi } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import { MailProjects } from "../components/mail-view/MailProjects";
import { useProjectStore } from "../stores/projectStore";
import { useUiStore } from "../stores/uiStore";
import { useErrorStore } from "../stores/errorStore";
import type { Mail } from "../types/mail";
import type { Project } from "../types/project";

const mockInvoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => mockInvoke(...args),
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(() => Promise.resolve(() => {})),
}));

const mail: Mail = {
  id: "m1", account_id: "acc1", folder: "INBOX", message_id: "<m1@ex.com>",
  in_reply_to: null, references: null, from_addr: "a@ex.com", to_addr: "b@ex.com",
  cc_addr: null, subject: "件名", body_text: "本文", body_html: null,
  date: "2026-12-19T10:00:00Z", has_attachments: false, raw_size: null, uid: 1,
  flags: null, is_read: true, is_flagged: false, fetched_at: "",
};

function project(id: string, name: string, parentId: string | null = null): Project {
  return {
    id, account_id: "acc1", name, description: null, color: null,
    is_archived: false, parent_id: parentId, created_at: "", updated_at: "",
  };
}

/** command ごとの応答。値が Error なら失敗させる */
function respond(responses: Record<string, unknown>) {
  mockInvoke.mockImplementation((cmd: string) => {
    const response = responses[cmd];
    return response instanceof Error
      ? Promise.reject(response.message)
      : Promise.resolve(response ?? null);
  });
}

const options = () =>
  screen.getAllByRole("option").slice(1).map((o) => o.textContent);

describe("MailProjects", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useUiStore.setState({ viewMode: "threads" });
    useErrorStore.setState({ toasts: [] });
    useProjectStore.setState({
      projects: [
        project("tour", "ツアー"),
        project("sound", "音響", "tour"),
        project("office", "事務所移転"),
        project("hire", "採用"),
      ],
    });
  });

  it("主案件と関連案件をパスで示し、追加先の候補からは除く", async () => {
    respond({
      get_mail_projects: { main_project_id: "sound", related_project_ids: ["office"] },
    });
    render(<MailProjects mail={mail} />);

    expect(await screen.findByText("ツアー > 音響")).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "関連案件「事務所移転」を外す" }),
    ).toBeInTheDocument();
    expect(options()).toEqual(["ツアー", "採用"]);
  });

  it("選んだ案件を関連案件に加える", async () => {
    respond({
      get_mail_projects: { main_project_id: "sound", related_project_ids: [] },
      add_related_project: { main_project_id: "sound", related_project_ids: ["hire"] },
    });
    render(<MailProjects mail={mail} />);
    fireEvent.change(await screen.findByLabelText("関連案件に追加"), {
      target: { value: "hire" },
    });

    expect(
      await screen.findByRole("button", { name: "関連案件「採用」を外す" }),
    ).toBeInTheDocument();
    expect(mockInvoke).toHaveBeenCalledWith("add_related_project", {
      mailId: "m1",
      projectId: "hire",
    });
  });

  it("関連案件を外す", async () => {
    respond({
      get_mail_projects: { main_project_id: "sound", related_project_ids: ["hire"] },
      remove_related_project: { main_project_id: "sound", related_project_ids: [] },
    });
    render(<MailProjects mail={mail} />);
    const name = "関連案件「採用」を外す";
    fireEvent.click(await screen.findByRole("button", { name }));

    await waitFor(() =>
      expect(screen.queryByRole("button", { name })).not.toBeInTheDocument(),
    );
    expect(mockInvoke).toHaveBeenCalledWith("remove_related_project", {
      mailId: "m1",
      projectId: "hire",
    });
  });

  it("付け外しに失敗したら表示を変えずに知らせる", async () => {
    respond({
      get_mail_projects: { main_project_id: "sound", related_project_ids: ["hire"] },
      remove_related_project: new Error("失敗しました"),
    });
    render(<MailProjects mail={mail} />);
    const name = "関連案件「採用」を外す";
    fireEvent.click(await screen.findByRole("button", { name }));

    await waitFor(() => expect(useErrorStore.getState().toasts).toHaveLength(1));
    expect(screen.getByRole("button", { name })).toBeInTheDocument();
  });

  it("未分類のメールには追加の選択肢を出さない", async () => {
    respond({ get_mail_projects: { main_project_id: null, related_project_ids: ["hire"] } });
    render(<MailProjects mail={mail} />);

    expect(
      await screen.findByRole("button", { name: "関連案件「採用」を外す" }),
    ).toBeInTheDocument();
    expect(screen.queryByLabelText("関連案件に追加")).not.toBeInTheDocument();
  });

  it("一覧に無い案件（アーカイブ済み）は出さない", async () => {
    respond({ get_mail_projects: { main_project_id: "sound", related_project_ids: ["gone"] } });
    render(<MailProjects mail={mail} />);

    expect(await screen.findByText("ツアー > 音響")).toBeInTheDocument();
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
  });

  it("開いている間に主案件が移ったら取り直す", async () => {
    respond({ get_mail_projects: { main_project_id: "sound", related_project_ids: ["hire"] } });
    const { rerender } = render(
      <MailProjects mail={{ ...mail, assigned_project_id: "sound" }} />,
    );
    expect(await screen.findByText("ツアー > 音響")).toBeInTheDocument();

    respond({ get_mail_projects: { main_project_id: "hire", related_project_ids: [] } });
    rerender(<MailProjects mail={{ ...mail, assigned_project_id: "hire" }} />);
    await waitFor(() =>
      expect(screen.queryByText("ツアー > 音響", { selector: "span" })).not.toBeInTheDocument(),
    );
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
  });
});
