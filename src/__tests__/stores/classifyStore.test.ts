import { describe, it, expect, vi, beforeEach } from "vitest";
import type {
  ClassifyBatchOutcome,
  ClassifyProgressEvent,
  ProjectCandidate,
} from "../../types/classifier";

const invokeMock = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

// classify-progress イベントの購読ハンドラを捕まえて、テストから発火できるようにする
type ProgressHandler = (event: { payload: ClassifyProgressEvent }) => void;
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

beforeEach(() => {
  // resetAllMocks は listen のモックの実装まで消すので使わない
  invokeMock.mockReset();
  progressHandler = null;
  useAccountStore.setState({ selectedAccountId: "acc1" });
  useClassifyStore.setState({
    classifying: false,
    progress: null,
    results: {},
    reviewing: false,
    _accountId: null,
  });
  useProjectStore.setState({ projects: [] });
  useErrorStore.setState({ toasts: [] });
});

const candidate = (id: string, mailIds: string[] = [`${id}-m1`]): ProjectCandidate => ({
  candidate_id: id,
  name: `案件 ${id}`,
  description: "説明",
  parent_project_id: null,
  mails: mailIds.map((mail_id) => ({
    mail_id,
    subject: `件名 ${mail_id}`,
    from_addr: "a@example.com",
    date: "2026-12-20T10:00:00",
    uncertain: false,
  })),
});

const completed = (candidates: ProjectCandidate[] = []): ClassifyBatchOutcome => ({
  status: "completed",
  assigned: 5,
  unclassified: 2,
  skipped_threads: 1,
  remaining_threads: 3,
  candidates,
});

const resultWith = (candidates: ProjectCandidate[]) => ({
  assigned: 5,
  unclassified: 2,
  skippedThreads: 1,
  remainingThreads: 3,
  candidates,
});

const newProject = {
  id: "np",
  account_id: "acc1",
  name: "New",
  description: null,
  color: null,
  is_archived: false,
  parent_id: null,
  created_at: "",
  updated_at: "",
};

/** コマンド名ごとの応答を決める。決めていないコマンドは空の一覧を返す */
const respond = (handlers: Record<string, (args: Record<string, unknown>) => unknown>) =>
  invokeMock.mockImplementation(async (cmd: string, args: Record<string, unknown>) =>
    cmd in handlers ? handlers[cmd](args) : { threads: [], has_more: false },
  );

/** 応答をテストから返す classify_batch。呼び出し順に settle が並ぶ */
const holdBatches = () => {
  const settle: ((outcome: ClassifyBatchOutcome) => void)[] = [];
  respond({
    classify_batch: () =>
      new Promise((resolve) => {
        settle.push(resolve);
      }),
  });
  return settle;
};

const callsOf = (cmd: string) => invokeMock.mock.calls.filter((c) => c[0] === cmd);
const store = () => useClassifyStore.getState();
const candidateIds = (accountId: string) =>
  store().results[accountId]?.candidates.map((c) => c.candidate_id);
const errors = () => useErrorStore.getState().toasts.map((t) => t.message);

describe("一括分類の実行", () => {
  it("完了した結果を、そのアカウントの結果として持つ", async () => {
    respond({ classify_batch: () => completed([candidate("c1")]) });

    await store().classifyAll("acc1");

    expect(callsOf("classify_batch")).toEqual([["classify_batch", { accountId: "acc1" }]]);
    expect(store().results).toEqual({ acc1: resultWith([candidate("c1")]) });
    expect(store().classifying).toBe(false);
    expect(store().progress).toBeNull();
  });

  it("終わったら、表示中のアカウントの未読数を取り直す", async () => {
    respond({ classify_batch: () => completed() });
    await store().classifyAll("acc1");
    expect(callsOf("get_unread_counts")).toEqual([["get_unread_counts", { accountId: "acc1" }]]);

    invokeMock.mockClear();
    useAccountStore.setState({ selectedAccountId: "acc2" });
    await store().classifyAll("acc1");
    expect(callsOf("get_unread_counts")).toHaveLength(0);
  });

  it("候補を通数の多い順に並べる", async () => {
    respond({
      classify_batch: () =>
        completed([candidate("c1"), candidate("c2", ["a", "b", "c"]), candidate("c3", ["d", "e"])]),
    });

    await store().classifyAll("acc1");

    expect(candidateIds("acc1")).toEqual(["c2", "c3", "c1"]);
  });

  it("実行中に別のアカウントへ移っても、結果は実行したアカウントに入る", async () => {
    const settle = holdBatches();

    const running = store().classifyAll("acc1");
    useAccountStore.setState({ selectedAccountId: "acc2" });
    settle[0](completed([candidate("c1")]));
    await running;

    expect(candidateIds("acc1")).toEqual(["c1"]);
    expect(store().results.acc2).toBeUndefined();
  });

  it("分類を始めると、そのアカウントの前の結果だけが消える", async () => {
    useClassifyStore.setState({ results: { acc1: resultWith([]), acc2: resultWith([]) } });
    const settle = holdBatches();

    const running = store().classifyAll("acc1");

    expect(store().classifying).toBe(true);
    expect(Object.keys(store().results)).toEqual(["acc2"]);
    settle[0](completed());
    await running;
  });

  it("実行中は、別のアカウントの分類を始めない", async () => {
    const settle = holdBatches();

    const running = store().classifyAll("acc1");
    await store().classifyAll("acc2");

    expect(callsOf("classify_batch")).toHaveLength(1);
    expect(store()._accountId).toBe("acc1");
    settle[0](completed());
    await running;
    expect(Object.keys(store().results)).toEqual(["acc1"]);
  });

  it("失敗したら実行中の表示を畳み、エラーを出す", async () => {
    respond({ classify_batch: () => Promise.reject(new Error("Ollama down")) });

    await store().classifyAll("acc1");

    expect(store().classifying).toBe(false);
    expect(store().results.acc1).toBeUndefined();
    expect(errors()).toEqual([expect.stringContaining("Ollama down")]);
  });

  it("already_running なら、進行中の分類に任せて実行中のままにする", async () => {
    respond({ classify_batch: () => ({ status: "already_running" }) });

    await store().classifyAll("acc1");

    expect(store().classifying).toBe(true);
  });
});

describe("一括分類のキャンセル", () => {
  it("実行中のアカウントが削除されたら中止し、他のアカウントで始められるようにする", async () => {
    const settle = holdBatches();
    const accounts = [{ id: "acc1" }, { id: "acc2" }] as never[];
    useAccountStore.setState({ accounts });

    const running = store().classifyAll("acc1");
    useAccountStore.setState({ accounts: [accounts[0]] });
    expect(store().classifying).toBe(true);
    useAccountStore.setState({ accounts: [accounts[1]] });

    expect(store().classifying).toBe(false);
    expect(callsOf("cancel_classification")).toEqual([
      ["cancel_classification", { accountId: "acc1" }],
    ]);
    settle[0]({ status: "cancelled" });
    await running;
  });

  it("応答を待たずに表示を畳み、遅れて届いた結果を出さない", async () => {
    const settle = holdBatches();

    const running = store().classifyAll("acc1");
    const cancelling = store().cancelClassification();
    expect(store().classifying).toBe(false);
    await cancelling;
    expect(callsOf("cancel_classification")).toEqual([
      ["cancel_classification", { accountId: "acc1" }],
    ]);

    settle[0](completed([candidate("c1")]));
    await running;

    expect(store().results.acc1).toBeUndefined();
    expect(store().classifying).toBe(false);
  });

  it("分類の終了後に未分類一覧を取り直す", async () => {
    // 表示を先に畳むので、classifying の立ち下がりでの取り直しは分類の終了より前に済んでいる
    for (const outcome of [{ status: "cancelled" } as const, completed()]) {
      const settle = holdBatches();
      invokeMock.mockClear();
      const running = store().classifyAll("acc1");
      await store().cancelClassification();
      expect(callsOf("get_unclassified_threads")).toHaveLength(0);

      settle[0](outcome);
      await running;

      expect(callsOf("get_unclassified_threads"), outcome.status).toEqual([
        ["get_unclassified_threads", { accountId: "acc1", limit: 200, offset: 0 }],
      ]);
    }
  });

  it("別のアカウントを表示していれば、その一覧を取り直さない", async () => {
    const settle = holdBatches();
    useAccountStore.setState({ selectedAccountId: "acc2" });

    const running = store().classifyAll("acc1");
    await store().cancelClassification();
    settle[0]({ status: "cancelled" });
    await running;

    expect(callsOf("get_unclassified_threads")).toHaveLength(0);
  });

  it("直後に始め直すと、前の分類の終了を待ってから始める", async () => {
    const settle = holdBatches();

    const first = store().classifyAll("acc1");
    await store().cancelClassification();
    const second = store().classifyAll("acc1");
    expect(callsOf("classify_batch")).toHaveLength(1);
    expect(store().classifying).toBe(true);

    settle[0]({ status: "cancelled" });
    await first;
    await vi.waitFor(() => expect(settle).toHaveLength(2));
    expect(store().classifying).toBe(true);

    settle[1](completed([candidate("c2")]));
    await second;
    expect(candidateIds("acc1")).toEqual(["c2"]);
    expect(store().classifying).toBe(false);
  });

  it("前の分類の終了を待つ間にキャンセルしたら、始めない", async () => {
    const settle = holdBatches();

    const first = store().classifyAll("acc1");
    await store().cancelClassification();
    const second = store().classifyAll("acc1");
    await store().cancelClassification();
    settle[0]({ status: "cancelled" });
    await Promise.all([first, second]);

    expect(callsOf("classify_batch")).toHaveLength(1);
    expect(store().classifying).toBe(false);
  });
});

describe("進捗", () => {
  const emit = (payload: Partial<ClassifyProgressEvent>) =>
    progressHandler?.({
      payload: {
        account_id: "acc1",
        phase: "placing",
        current: 40,
        total: 200,
        assigned_mail_ids: [],
        ...payload,
      },
    });

  const remainingUnclassifiedIds = () =>
    useMailStore
      .getState()
      .unclassifiedThreads.flatMap((t) => t.mails)
      .map((m) => m.id);

  beforeEach(async () => {
    useMailStore.setState({
      unclassifiedThreads: [
        { thread_id: "t", mails: [{ id: "m1" }, { id: "m2" }, { id: "m3" }] } as never,
      ],
    });
    useClassifyStore.setState({ classifying: true, _accountId: "acc1" });
    await store().initProgressListener();
  });

  it("段階と件数を反映し、割り当てたメールを未分類一覧から消す", () => {
    emit({ assigned_mail_ids: ["m1", "m3"] });

    expect(store().progress).toEqual({ phase: "placing", current: 40, total: 200 });
    expect(remainingUnclassifiedIds()).toEqual(["m2"]);
  });

  it("実行中でないアカウントの進捗は無視する", () => {
    emit({ account_id: "other", assigned_mail_ids: ["m1"] });

    expect(store().progress).toBeNull();
    expect(remainingUnclassifiedIds()).toEqual(["m1", "m2", "m3"]);
  });
});

describe("候補の承認", () => {
  const input = {
    name: "直した名前",
    description: "直した説明",
    parentProjectId: "p1",
    excludedMailIds: ["c1-m1"],
  };

  beforeEach(() => {
    useClassifyStore.setState({
      results: { acc1: resultWith([candidate("c1"), candidate("c2")]) },
    });
  });

  it("案件を加え、候補を消し、未分類一覧と未読数を取り直す", async () => {
    respond({ approve_project_candidate: () => newProject });

    await store().approveCandidate("acc1", "c1", input);

    expect(callsOf("approve_project_candidate")).toEqual([
      ["approve_project_candidate", { candidateId: "c1", ...input }],
    ]);
    expect(useProjectStore.getState().projects).toEqual([newProject]);
    expect(store().results.acc1).toEqual(resultWith([candidate("c2")]));
    expect(callsOf("get_unclassified_threads")).toHaveLength(1);
    expect(callsOf("get_unread_counts")).not.toHaveLength(0);
  });

  it("INBOX で開いたままのメールの割り当て先を、作った案件に揃える", async () => {
    const mail = { id: "c1-m2", assigned_project_id: null } as never;
    const excluded = { id: "c1-m1", assigned_project_id: null } as never;
    useClassifyStore.setState({
      results: { acc1: resultWith([candidate("c1", ["c1-m1", "c1-m2"])]) },
    });
    useUiStore.setState({ viewMode: "threads" });
    useMailStore.setState({
      selectedMail: mail,
      selectedThread: { thread_id: "t", mails: [excluded, mail] } as never,
    });
    respond({ approve_project_candidate: () => newProject });

    await store().approveCandidate("acc1", "c1", input);

    const { selectedMail, selectedThread } = useMailStore.getState();
    expect(selectedMail?.assigned_project_id).toBe("np");
    expect(selectedThread?.mails.map((m) => m.assigned_project_id)).toEqual([null, "np"]);
  });

  it("失敗したら候補を残し、エラーを出す", async () => {
    respond({
      approve_project_candidate: () => Promise.reject("案件に入れるメールがありません"),
    });

    await store().approveCandidate("acc1", "c1", input);

    expect(candidateIds("acc1")).toEqual(["c1", "c2"]);
    expect(useProjectStore.getState().projects).toEqual([]);
    expect(errors()).toEqual(["案件に入れるメールがありません"]);
    expect(store().reviewing).toBe(false);
  });

  it("応答を待つ間の承認と却下は受け付けない", async () => {
    let approve: (project: typeof newProject) => void = () => {};
    respond({
      approve_project_candidate: () =>
        new Promise((resolve) => {
          approve = resolve;
        }),
    });

    const approving = store().approveCandidate("acc1", "c1", input);
    await store().approveCandidate("acc1", "c1", input);
    await store().rejectCandidate("acc1", "c1");
    await store().rejectAllCandidates("acc1");
    approve(newProject);
    await approving;

    expect(callsOf("approve_project_candidate")).toHaveLength(1);
    expect(callsOf("reject_project_candidate")).toHaveLength(0);
    expect(candidateIds("acc1")).toEqual(["c2"]);
  });

  it("待つ間に別のアカウントへ移ったら、表示中の案件と一覧には触れない", async () => {
    let approve: (project: typeof newProject) => void = () => {};
    respond({
      approve_project_candidate: () =>
        new Promise((resolve) => {
          approve = resolve;
        }),
    });

    const approving = store().approveCandidate("acc1", "c1", input);
    useAccountStore.setState({ selectedAccountId: "acc2" });
    approve(newProject);
    await approving;

    expect(candidateIds("acc1")).toEqual(["c2"]);
    expect(useProjectStore.getState().projects).toEqual([]);
    expect(callsOf("get_unclassified_threads")).toHaveLength(0);
  });
});

describe("候補の却下", () => {
  beforeEach(() => {
    useClassifyStore.setState({
      results: { acc1: resultWith([candidate("c1"), candidate("c2"), candidate("c3")]) },
    });
  });

  it("却下した候補だけが消える", async () => {
    respond({ reject_project_candidate: () => null });

    await store().rejectCandidate("acc1", "c2");

    expect(callsOf("reject_project_candidate")).toEqual([
      ["reject_project_candidate", { candidateId: "c2" }],
    ]);
    expect(candidateIds("acc1")).toEqual(["c1", "c3"]);
  });

  it("すべて却下は 1 件ずつ却下し、失敗した候補だけ残す", async () => {
    respond({
      reject_project_candidate: ({ candidateId }) =>
        candidateId === "c2" ? Promise.reject("boom") : null,
    });

    await store().rejectAllCandidates("acc1");

    expect(callsOf("reject_project_candidate").map((c) => c[1].candidateId)).toEqual([
      "c1",
      "c2",
      "c3",
    ]);
    expect(candidateIds("acc1")).toEqual(["c2"]);
    expect(errors()).toEqual(["boom"]);
    expect(store().reviewing).toBe(false);
  });
});

describe("候補のメールを一覧で動かしたとき", () => {
  const mail = (id: string) => ({ id, account_id: "acc1" }) as never;
  const mailIds = () => store().results.acc1.candidates.map((c) => c.mails.map((m) => m.mail_id));

  beforeEach(() => {
    useClassifyStore.setState({
      results: { acc1: resultWith([candidate("c1", ["m1", "m2", "m3"]), candidate("c2", ["m4"])]) },
    });
  });

  // m2 は失敗する。m1 と m4 が成功し、c2 は空になる
  const partial = () => ({ succeeded: ["m1", "m4"], failed: [["m2", "boom"]] });

  it.each([
    ["bulk_move_mails", () => useMailStore.getState().bulkMoveMails(["m1", "m2", "m4"], "p1")],
    ["bulk_delete_mails", () => useMailStore.getState().bulkDeleteMails("acc1", ["m1", "m2", "m4"])],
    ["bulk_archive_mails", () => useMailStore.getState().bulkArchiveMails("acc1", ["m1", "m2", "m4"])],
  ])("%s は成功したメールだけを外し、空になった候補を消す", async (cmd, run) => {
    respond({ [cmd]: partial });
    await run();
    expect(mailIds()).toEqual([["m2", "m3"]]);
  });

  it.each([
    ["delete_mail", () => useMailStore.getState().deleteMail(mail("m4"))],
    ["archive_mail", () => useMailStore.getState().archiveMail(mail("m4"))],
  ])("%s は成功したときだけメールを外す", async (cmd, run) => {
    respond({ [cmd]: () => Promise.reject("boom") });
    await run();
    expect(mailIds()).toEqual([["m1", "m2", "m3"], ["m4"]]);

    respond({ [cmd]: () => null });
    await run();
    expect(mailIds()).toEqual([["m1", "m2", "m3"]]);
  });

  it("埋め込みマップでの割り当てでも外す", () => {
    respond({});
    useMailStore.getState().handleMailAssigned({ mail_id: "m2", project_id: "p1" });
    expect(mailIds()).toEqual([["m1", "m3"], ["m4"]]);
  });
});

describe("アカウントの切り替え", () => {
  it("確認する候補が無い結果は消し、候補が残る結果は残す", () => {
    useClassifyStore.setState({
      results: { acc1: resultWith([]), acc2: resultWith([candidate("c1")]) },
    });

    useAccountStore.setState({ selectedAccountId: "acc2" });
    useAccountStore.setState({ selectedAccountId: "acc1" });

    expect(Object.keys(store().results)).toEqual(["acc2"]);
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
