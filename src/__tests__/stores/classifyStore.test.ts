import { describe, it, expect, vi, beforeEach } from "vitest";

const invokeMock = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

// classify-progress イベントの購読ハンドラを捕まえて、テストから発火できるようにする
type ProgressHandler = (event: {
  payload: {
    account_id: string;
    current: number;
    total: number;
    assigned_mail_id?: string | null;
  };
}) => void;
let progressHandler: ProgressHandler | null = null;
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn((_event: string, handler: ProgressHandler) => {
    progressHandler = handler;
    return Promise.resolve(() => {});
  }),
}));

import { useClassifyStore } from "../../stores/classifyStore";
import { useProjectStore } from "../../stores/projectStore";
import { useMailStore } from "../../stores/mailStore";
import { useUiStore } from "../../stores/uiStore";
import { useErrorStore } from "../../stores/errorStore";
import { useAccountStore } from "../../stores/accountStore";

const resetStore = () =>
  useClassifyStore.setState({
    classifying: false,
    progress: null,
    pendingProposal: null,
    _accountId: null,
  });

beforeEach(() => {
  invokeMock.mockReset();
  progressHandler = null;
  resetStore();
  useProjectStore.setState({ projects: [] });
  // spyOn（removeUnclassifiedMail 等）の履歴・実装をテスト間で持ち越さない
  vi.restoreAllMocks();
});

// classify_batch の戻り値（Rust の ClassifyBatchOutcome。status で判別する）
const completed = (done: number, total: number, skipped = 0) => ({
  status: "completed",
  done,
  total,
  skipped,
});
const paused = (mailId: string, done: number, total: number) => ({
  status: "paused",
  proposal: {
    mail_id: mailId,
    action: "create",
    project_name: "New",
    description: "d",
    confidence: 0.8,
    reason: "r",
  },
  done,
  total,
});

const batchCalls = () =>
  invokeMock.mock.calls.filter((c) => c[0] === "classify_batch");
const fetchCalls = () =>
  invokeMock.mock.calls.filter((c) => c[0] === "get_unclassified_threads");

describe("classifyStore batch flow", () => {
  it("classifyAll は classify_batch を1回だけ invoke し、completed で状態をリセットする", async () => {
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === "classify_batch") return Promise.resolve(completed(2, 2));
      return Promise.resolve();
    });

    await useClassifyStore.getState().classifyAll("acc1");

    expect(batchCalls()).toHaveLength(1);
    expect(batchCalls()[0][1]).toEqual({ accountId: "acc1" });
    expect(useClassifyStore.getState().classifying).toBe(false);
    expect(useClassifyStore.getState().pendingProposal).toBeNull();
    expect(useClassifyStore.getState().progress).toBeNull();
  });

  it("分類できずに飛ばしたメールがあれば完了時に件数を知らせる", async () => {
    const addError = vi.spyOn(useErrorStore.getState(), "addError");
    invokeMock.mockResolvedValueOnce(completed(3, 3, 2));

    await useClassifyStore.getState().classifyAll("acc1");

    expect(addError).toHaveBeenCalledTimes(1);
    expect(addError.mock.calls[0][0]).toContain("2通は分類できませんでした");
    expect(useClassifyStore.getState().classifying).toBe(false);
  });

  it("paused で pendingProposal に提案をセットし、実行中のまま停止する", async () => {
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === "classify_batch") return Promise.resolve(paused("m1", 1, 3));
      return Promise.resolve();
    });

    await useClassifyStore.getState().classifyAll("acc1");

    expect(useClassifyStore.getState().pendingProposal?.mail_id).toBe("m1");
    expect(useClassifyStore.getState().classifying).toBe(true);
    expect(useClassifyStore.getState().progress).toEqual({
      current: 1,
      total: 3,
    });
  });

  it("approveNewProject でプロジェクトを一覧追加し、classify_batch を再invokeして再開する", async () => {
    let batchStep = 0;
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === "classify_batch") {
        batchStep++;
        return Promise.resolve(
          batchStep === 1 ? paused("m1", 1, 2) : completed(2, 2),
        );
      }
      if (cmd === "approve_new_project")
        return Promise.resolve({
          id: "np",
          name: "New",
          account_id: "acc1",
          description: null,
          color: null,
        });
      return Promise.resolve();
    });

    await useClassifyStore.getState().classifyAll("acc1");
    expect(useClassifyStore.getState().pendingProposal?.mail_id).toBe("m1");

    await useClassifyStore.getState().approveNewProject("m1", "New");

    expect(useProjectStore.getState().projects.map((p) => p.id)).toContain(
      "np",
    );
    expect(batchCalls()).toHaveLength(2);
    expect(useClassifyStore.getState().pendingProposal).toBeNull();
    expect(useClassifyStore.getState().classifying).toBe(false);
  });

  it("rejectClassification で reject 後に classify_batch を再invokeして再開する", async () => {
    let batchStep = 0;
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === "classify_batch") {
        batchStep++;
        return Promise.resolve(
          batchStep === 1 ? paused("m1", 1, 2) : completed(2, 2),
        );
      }
      return Promise.resolve();
    });

    await useClassifyStore.getState().classifyAll("acc1");
    await useClassifyStore.getState().rejectClassification("m1");

    expect(
      invokeMock.mock.calls.some((c) => c[0] === "reject_classification"),
    ).toBe(true);
    expect(batchCalls()).toHaveLength(2);
    expect(useClassifyStore.getState().pendingProposal).toBeNull();
    expect(useClassifyStore.getState().classifying).toBe(false);
  });

  it("cancelClassification は cancel_classification を invoke し、以降は再開しない", async () => {
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === "classify_batch") return Promise.resolve(paused("m1", 1, 3));
      return Promise.resolve();
    });

    await useClassifyStore.getState().classifyAll("acc1");
    await useClassifyStore.getState().cancelClassification();

    expect(
      invokeMock.mock.calls.filter((c) => c[0] === "cancel_classification"),
    ).toHaveLength(1);
    expect(useClassifyStore.getState().classifying).toBe(false);
    expect(useClassifyStore.getState().pendingProposal).toBeNull();

    // キャンセル済みなので reject しても classify_batch を再invokeしない
    const before = batchCalls().length;
    await useClassifyStore.getState().rejectClassification("m1");
    expect(batchCalls()).toHaveLength(before);
  });

  it("classify_batch の応答待ちにキャンセルしたら、遅れて届いた paused の提案を出さない", async () => {
    let resolveBatch: (v: unknown) => void = () => {};
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === "classify_batch")
        return new Promise((resolve) => {
          resolveBatch = resolve;
        });
      return Promise.resolve();
    });

    const running = useClassifyStore.getState().classifyAll("acc1");
    await useClassifyStore.getState().cancelClassification();
    resolveBatch(paused("m1", 1, 3));
    await running;

    expect(useClassifyStore.getState().pendingProposal).toBeNull();
    expect(useClassifyStore.getState().classifying).toBe(false);
    expect(useClassifyStore.getState().progress).toBeNull();
  });

  it("実行中のバッチをキャンセルしたら、バッチの終了後に未分類一覧を取り直す", async () => {
    // 表示を先に畳むので、classifying の立ち下がりでの取り直しはバッチの終了より前に済んでいる。
    // バッチの後のスレッド追従を一覧へ映す
    let resolveBatch: (v: unknown) => void = () => {};
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === "classify_batch")
        return new Promise((resolve) => {
          resolveBatch = resolve;
        });
      return Promise.resolve({ threads: [], has_more: false });
    });
    useAccountStore.setState({ selectedAccountId: "acc1" });

    for (const outcome of [
      { status: "cancelled", done: 1, total: 3 },
      // キャンセルと競合して、バッチが最後まで進んでいることもある
      { status: "completed", done: 3, total: 3, skipped: 0 },
    ]) {
      invokeMock.mockClear();
      const running = useClassifyStore.getState().classifyAll("acc1");
      await useClassifyStore.getState().cancelClassification();
      expect(fetchCalls()).toHaveLength(0);
      resolveBatch(outcome);
      await running;

      expect(fetchCalls(), outcome.status).toEqual([
        ["get_unclassified_threads", { accountId: "acc1", limit: 200, offset: 0 }],
      ]);
    }
  });

  it("キャンセルしたバッチが別アカウントのものなら、表示中の一覧を上書きしない", async () => {
    let resolveBatch: (v: unknown) => void = () => {};
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === "classify_batch")
        return new Promise((resolve) => {
          resolveBatch = resolve;
        });
      return Promise.resolve({ threads: [], has_more: false });
    });
    useAccountStore.setState({ selectedAccountId: "acc2" });

    const running = useClassifyStore.getState().classifyAll("acc1");
    await useClassifyStore.getState().cancelClassification();
    resolveBatch({ status: "cancelled", done: 1, total: 3 });
    await running;

    expect(fetchCalls()).toHaveLength(0);
  });

  it("already_running は何もしない（進行中のバッチに任せる）", async () => {
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === "classify_batch")
        return Promise.resolve({ status: "already_running" });
      return Promise.resolve();
    });

    await useClassifyStore.getState().classifyAll("acc1");

    // 実行中のバッチが進行しているので classifying は立てたままにする
    expect(useClassifyStore.getState().classifying).toBe(true);
  });

  it("classify_batch のエラーで状態をリセットする", async () => {
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === "classify_batch")
        return Promise.reject(new Error("Ollama down"));
      return Promise.resolve();
    });

    await useClassifyStore.getState().classifyAll("acc1");

    expect(useClassifyStore.getState().classifying).toBe(false);
    expect(useClassifyStore.getState().progress).toBeNull();
  });

  it("classify-progress イベントで対象アカウントの進捗のみ反映する", async () => {
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === "classify_batch") return Promise.resolve(paused("m1", 1, 5));
      return Promise.resolve();
    });
    await useClassifyStore.getState().initProgressListener();
    await useClassifyStore.getState().classifyAll("acc1");

    progressHandler?.({
      payload: { account_id: "acc1", current: 2, total: 5 },
    });
    expect(useClassifyStore.getState().progress).toEqual({
      current: 2,
      total: 5,
    });

    // 別アカウントのイベントは無視する
    progressHandler?.({
      payload: { account_id: "other", current: 9, total: 9 },
    });
    expect(useClassifyStore.getState().progress).toEqual({
      current: 2,
      total: 5,
    });
  });

  // 未分類一覧に2件セットして分類バッチを開始する共通セットアップ。
  // 進捗イベント発火後に未分類一覧に残る ID を返す。
  const setupWithUnclassified = async () => {
    useMailStore.setState({
      unclassifiedThreads: [
        { thread_id: "t", mails: [{ id: "mail-42" }, { id: "mail-99" }] } as never,
      ],
    });
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === "classify_batch") return Promise.resolve(paused("m1", 1, 5));
      return Promise.resolve();
    });
    await useClassifyStore.getState().initProgressListener();
    await useClassifyStore.getState().classifyAll("acc1");
  };

  const remainingUnclassifiedIds = () =>
    useMailStore.getState().unclassifiedThreads.flatMap((t) => t.mails).map((m) => m.id);

  it("assigned_mail_id を含む進捗で該当メールを未分類一覧から消す", async () => {
    await setupWithUnclassified();

    progressHandler?.({
      payload: {
        account_id: "acc1",
        current: 2,
        total: 5,
        assigned_mail_id: "mail-42",
      },
    });

    expect(remainingUnclassifiedIds()).toEqual(["mail-99"]);
  });

  it("assigned_mail_id が null の進捗ではメールを消さない", async () => {
    await setupWithUnclassified();

    progressHandler?.({
      payload: {
        account_id: "acc1",
        current: 2,
        total: 5,
        assigned_mail_id: null,
      },
    });

    expect(remainingUnclassifiedIds()).toEqual(["mail-42", "mail-99"]);
  });

  it("別アカウントの assigned_mail_id では消さない", async () => {
    await setupWithUnclassified();

    progressHandler?.({
      payload: {
        account_id: "other",
        current: 2,
        total: 5,
        assigned_mail_id: "mail-42",
      },
    });

    expect(remainingUnclassifiedIds()).toEqual(["mail-42", "mail-99"]);
  });
});

describe("approveClassification", () => {
  function makeMail(id: string, overrides: Record<string, unknown> = {}) {
    return {
      id,
      account_id: "acc1",
      folder: "INBOX",
      message_id: `<${id}@example.com>`,
      in_reply_to: null,
      references: null,
      from_addr: "a@example.com",
      to_addr: "b@example.com",
      cc_addr: null,
      subject: "Subject",
      body_text: null,
      body_html: null,
      date: "2026-07-19T10:00:00",
      has_attachments: false,
      raw_size: null,
      uid: 1,
      flags: null,
      is_read: true,
      is_flagged: false,
      fetched_at: "2026-07-19T10:00:00",
      assigned_by: "ai",
      confidence: 0.55,
      ...overrides,
    };
  }

  function makeThread(mails: ReturnType<typeof makeMail>[]) {
    return {
      thread_id: "t1",
      subject: "Subject",
      last_date: "2026-07-19T10:00:00",
      mail_count: mails.length,
      from_addrs: ["a@example.com"],
      mails,
      projects: [],
    };
  }

  it("承認すると assigned_by が user になり ⚠ が消える", async () => {
    invokeMock.mockResolvedValue(undefined);
    const thread = makeThread([makeMail("m1")]);
    useMailStore.setState({
      threads: [thread],
      selectedThread: thread,
      selectedMail: thread.mails[0],
    });

    await useClassifyStore.getState().approveClassification("m1", "p1");

    expect(invokeMock).toHaveBeenCalledWith("approve_classification", {
      mailId: "m1",
      projectId: "p1",
    });
    const updated = useMailStore.getState().selectedThread!.mails[0];
    expect(updated.assigned_by).toBe("user");
    expect(useMailStore.getState().selectedMail!.assigned_by).toBe("user");
  });

  it("別案件へ修正した場合は案件ビューの一覧から取り除く", async () => {
    invokeMock.mockResolvedValue(undefined);
    const thread = makeThread([makeMail("m1")]);
    useMailStore.setState({
      threads: [thread],
      selectedThread: thread,
      selectedMail: thread.mails[0],
    });
    useProjectStore.setState({ selectedProjectId: "p1" });
    useUiStore.setState({ viewMode: "project" });

    await useClassifyStore.getState().approveClassification("m1", "p2");

    expect(useMailStore.getState().threads).toHaveLength(0);
  });

  it("失敗しても楽観更新を残さない", async () => {
    invokeMock.mockRejectedValue("boom");
    const thread = makeThread([makeMail("m1")]);
    useMailStore.setState({
      threads: [thread],
      selectedThread: thread,
      selectedMail: thread.mails[0],
    });

    await useClassifyStore.getState().approveClassification("m1", "p1");

    expect(useMailStore.getState().selectedThread!.mails[0].assigned_by).toBe(
      "ai",
    );
  });
});
