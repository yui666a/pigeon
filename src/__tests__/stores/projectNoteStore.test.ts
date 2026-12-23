import { describe, it, expect, beforeEach, vi } from "vitest";
import { useProjectNoteStore } from "../../stores/projectNoteStore";
import { useErrorStore } from "../../stores/errorStore";

vi.mock("../../api/projectNoteApi", () => ({
  projectNoteApi: {
    fetchNote: vi.fn(),
    saveUserNote: vi.fn(),
    saveAiNote: vi.fn(),
    generateAiNote: vi.fn(),
    fetchAiHistory: vi.fn(),
    restoreAiNote: vi.fn(),
  },
}));

import { projectNoteApi } from "../../api/projectNoteApi";

const emptyNote = {
  project_id: "p1",
  user_md: "",
  ai_md: null,
  ai_edited: false,
  ai_generated_at: null,
  updated_at: null,
};

describe("projectNoteStore", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useProjectNoteStore.setState({
      note: null,
      history: [],
      loading: false,
      generating: false,
    });
    useErrorStore.setState({ toasts: [] });
  });

  it("load はノートをストアへ入れる", async () => {
    vi.mocked(projectNoteApi.fetchNote).mockResolvedValue({
      ...emptyNote,
      user_md: "会場メモ",
    });
    await useProjectNoteStore.getState().load("p1");
    expect(useProjectNoteStore.getState().note?.user_md).toBe("会場メモ");
    expect(useProjectNoteStore.getState().loading).toBe(false);
  });

  it("ノート未作成なら空ノートとして扱う", async () => {
    vi.mocked(projectNoteApi.fetchNote).mockResolvedValue(null);
    await useProjectNoteStore.getState().load("p1");
    const note = useProjectNoteStore.getState().note;
    expect(note).not.toBeNull();
    expect(note?.user_md).toBe("");
    expect(note?.project_id).toBe("p1");
  });

  it("editUser は同期でローカルの user_md を更新する", async () => {
    vi.mocked(projectNoteApi.fetchNote).mockResolvedValue(emptyNote);
    await useProjectNoteStore.getState().load("p1");
    useProjectNoteStore.getState().editUser("p1", "新しいノート");
    expect(useProjectNoteStore.getState().note?.user_md).toBe("新しいノート");
  });

  it("editUser は表示中でない案件のノートを書き換えない", async () => {
    vi.mocked(projectNoteApi.fetchNote).mockResolvedValue({ ...emptyNote, user_md: "P1" });
    await useProjectNoteStore.getState().load("p1");
    useProjectNoteStore.getState().editUser("p2", "別案件の本文");
    expect(useProjectNoteStore.getState().note?.user_md).toBe("P1");
  });

  it("saveUser は永続化のみで、応答をローカルの本文へ書き戻さない", async () => {
    vi.mocked(projectNoteApi.fetchNote).mockResolvedValue(emptyNote);
    await useProjectNoteStore.getState().load("p1");
    useProjectNoteStore.getState().editUser("p1", "最新の入力");
    vi.mocked(projectNoteApi.saveUserNote).mockResolvedValue(undefined);

    await useProjectNoteStore.getState().saveUser("p1", "古い入力");

    expect(projectNoteApi.saveUserNote).toHaveBeenCalledWith("p1", "古い入力");
    expect(useProjectNoteStore.getState().note?.user_md).toBe("最新の入力");
  });

  it("案件 A の保存応答が B のロード後に返っても B のノートは A の本文にならない", async () => {
    vi.mocked(projectNoteApi.fetchNote).mockResolvedValueOnce(emptyNote);
    await useProjectNoteStore.getState().load("p1");
    let finishSave: () => void = () => {};
    vi.mocked(projectNoteApi.saveUserNote).mockReturnValue(
      new Promise<void>((r) => (finishSave = r)),
    );
    const saving = useProjectNoteStore.getState().saveUser("p1", "A の本文");
    vi.mocked(projectNoteApi.fetchNote).mockResolvedValueOnce({
      ...emptyNote, project_id: "p2", user_md: "B の本文",
    });
    await useProjectNoteStore.getState().load("p2");
    finishSave();
    await saving;
    const note = useProjectNoteStore.getState().note;
    expect(note?.project_id).toBe("p2");
    expect(note?.user_md).toBe("B の本文");
  });

  it("古い load の応答は新しい load の結果を上書きしない", async () => {
    let resolveA: (n: typeof emptyNote) => void = () => {};
    vi.mocked(projectNoteApi.fetchNote)
      .mockReturnValueOnce(new Promise((r) => (resolveA = r)))
      .mockResolvedValueOnce({ ...emptyNote, project_id: "p2", user_md: "B" });
    const first = useProjectNoteStore.getState().load("p1");
    await useProjectNoteStore.getState().load("p2");
    resolveA({ ...emptyNote, user_md: "A" });
    await first;
    expect(useProjectNoteStore.getState().note?.project_id).toBe("p2");
    expect(useProjectNoteStore.getState().loading).toBe(false);
  });

  it("generate の応答は別案件を表示中なら反映しない", async () => {
    vi.mocked(projectNoteApi.fetchNote).mockResolvedValueOnce(emptyNote);
    await useProjectNoteStore.getState().load("p1");
    let finish: (v: { ai_md: string; dropped_mails: number }) => void = () => {};
    vi.mocked(projectNoteApi.generateAiNote).mockReturnValue(new Promise((r) => (finish = r)));
    const gen = useProjectNoteStore.getState().generate("p1");
    vi.mocked(projectNoteApi.fetchNote).mockResolvedValueOnce({ ...emptyNote, project_id: "p2" });
    await useProjectNoteStore.getState().load("p2");
    finish({ ai_md: "A の要約", dropped_mails: 0 });
    await gen;
    expect(useProjectNoteStore.getState().note?.ai_md).toBeNull();
    expect(useProjectNoteStore.getState().generating).toBe(false);
  });

  it("別案件を load すると前案件の履歴を捨てる", async () => {
    useProjectNoteStore.setState({
      note: { ...emptyNote },
      history: [{ id: "h1", project_id: "p1", ai_md: "x", replaced_at: "" }],
    });
    vi.mocked(projectNoteApi.fetchNote).mockResolvedValue({ ...emptyNote, project_id: "p2" });
    await useProjectNoteStore.getState().load("p2");
    expect(useProjectNoteStore.getState().history).toEqual([]);
  });

  it("editAi は ai_md を更新し ai_edited を true にする", async () => {
    vi.mocked(projectNoteApi.fetchNote).mockResolvedValue(emptyNote);
    await useProjectNoteStore.getState().load("p1");
    useProjectNoteStore.getState().editAi("p1", "手で直した");
    expect(useProjectNoteStore.getState().note?.ai_edited).toBe(true);
    expect(useProjectNoteStore.getState().note?.ai_md).toBe("手で直した");
  });

  it("saveAi は永続化のみ行う", async () => {
    vi.mocked(projectNoteApi.saveAiNote).mockResolvedValue(undefined);
    await useProjectNoteStore.getState().saveAi("p1", "x");
    expect(projectNoteApi.saveAiNote).toHaveBeenCalledWith("p1", "x");
  });

  it("generate は結果を反映し ai_edited をリセットする", async () => {
    vi.mocked(projectNoteApi.fetchNote).mockResolvedValue({
      ...emptyNote,
      ai_md: "旧",
      ai_edited: true,
    });
    await useProjectNoteStore.getState().load("p1");
    vi.mocked(projectNoteApi.generateAiNote).mockResolvedValue({
      ai_md: "新しい要約",
      dropped_mails: 0,
    });

    await useProjectNoteStore.getState().generate("p1");

    expect(projectNoteApi.generateAiNote).toHaveBeenCalledWith("p1");
    const s = useProjectNoteStore.getState();
    expect(s.note?.ai_md).toBe("新しい要約");
    expect(s.note?.ai_edited).toBe(false);
    expect(s.generating).toBe(false);
  });

  it("generate 失敗時はトースト通知を出し既存 ai_md を保持する", async () => {
    vi.mocked(projectNoteApi.fetchNote).mockResolvedValue({
      ...emptyNote,
      ai_md: "既存の要約",
    });
    await useProjectNoteStore.getState().load("p1");
    vi.mocked(projectNoteApi.generateAiNote).mockRejectedValue(new Error("LLM失敗"));

    await useProjectNoteStore.getState().generate("p1");

    const s = useProjectNoteStore.getState();
    expect(s.note?.ai_md).toBe("既存の要約");
    expect(s.generating).toBe(false);
    const toasts = useErrorStore.getState().toasts;
    expect(toasts).toHaveLength(1);
    expect(toasts[0]).toMatchObject({ kind: "error", message: "LLM失敗" });
  });

  it("loadHistory は履歴一覧をストアへ入れる", async () => {
    vi.mocked(projectNoteApi.fetchAiHistory).mockResolvedValue([
      {
        id: "h1",
        project_id: "p1",
        ai_md: "過去の要約",
        replaced_at: "2026-07-19T00:00:00Z",
      },
    ]);

    await useProjectNoteStore.getState().loadHistory("p1");

    const s = useProjectNoteStore.getState();
    expect(s.history).toHaveLength(1);
    expect(s.history[0].ai_md).toBe("過去の要約");
  });

  it("restore は復元後にノートと履歴を再読み込みする", async () => {
    vi.mocked(projectNoteApi.fetchNote)
      .mockResolvedValueOnce(emptyNote)
      .mockResolvedValueOnce({ ...emptyNote, ai_md: "復元された要約" });
    await useProjectNoteStore.getState().load("p1");

    vi.mocked(projectNoteApi.restoreAiNote).mockResolvedValue(undefined);
    vi.mocked(projectNoteApi.fetchAiHistory).mockResolvedValue([]);

    await useProjectNoteStore.getState().restore("p1", "h1");

    expect(projectNoteApi.restoreAiNote).toHaveBeenCalledWith("h1");
    expect(projectNoteApi.fetchNote).toHaveBeenCalledTimes(2);
    expect(useProjectNoteStore.getState().note?.ai_md).toBe("復元された要約");
  });

  describe("処理の順序", () => {
    const deferred = () => {
      let resolve!: () => void;
      const promise = new Promise<void>((r) => (resolve = r));
      return { promise, resolve };
    };

    it("後から出した load は、先に出した保存の完了を待つ", async () => {
      const gate = deferred();
      const order: string[] = [];
      vi.mocked(projectNoteApi.saveUserNote).mockImplementation(async () => {
        await gate.promise;
        order.push("save");
      });
      vi.mocked(projectNoteApi.fetchNote).mockImplementation(async () => {
        order.push("load");
        return { ...emptyNote };
      });
      const save = useProjectNoteStore.getState().saveUser("p1", "x");
      const load = useProjectNoteStore.getState().load("p1");
      await Promise.resolve();
      expect(order).toEqual([]);
      gate.resolve();
      await Promise.all([save, load]);
      expect(order).toEqual(["save", "load"]);
    });

    it("保存どうしは出した順に終わる", async () => {
      const gate = deferred();
      const order: string[] = [];
      vi.mocked(projectNoteApi.saveUserNote).mockImplementation(async (_p, md) => {
        if (md === "a") await gate.promise;
        order.push(md);
      });
      const a = useProjectNoteStore.getState().saveUser("p1", "a");
      const b = useProjectNoteStore.getState().saveUser("p1", "b");
      gate.resolve();
      await Promise.all([a, b]);
      expect(order).toEqual(["a", "b"]);
    });

    it("生成中でも、後から出した load と保存は待たされない", async () => {
      const gate = deferred();
      vi.mocked(projectNoteApi.generateAiNote).mockImplementation(async () => {
        await gate.promise;
        return { ai_md: "gen" } as never;
      });
      vi.mocked(projectNoteApi.fetchNote).mockResolvedValue({ ...emptyNote });
      vi.mocked(projectNoteApi.saveUserNote).mockResolvedValue(undefined);
      const gen = useProjectNoteStore.getState().generate("p1");
      await useProjectNoteStore.getState().load("p1");
      await useProjectNoteStore.getState().saveUser("p1", "x");
      expect(projectNoteApi.saveUserNote).toHaveBeenCalled();
      gate.resolve();
      await gen;
    });

    it("保存が失敗しても後続の処理は実行される", async () => {
      vi.mocked(projectNoteApi.saveUserNote).mockRejectedValue(new Error("x"));
      vi.mocked(projectNoteApi.fetchNote).mockResolvedValue({ ...emptyNote });
      await useProjectNoteStore.getState().saveUser("p1", "a");
      await useProjectNoteStore.getState().load("p1");
      expect(projectNoteApi.fetchNote).toHaveBeenCalled();
    });
  });
});
