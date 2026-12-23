import { create } from "zustand";
import { projectNoteApi } from "../api/projectNoteApi";
import { errorMessage } from "../api/errors";
import { useErrorStore } from "./errorStore";
import type { AiHistoryEntry, ProjectNote } from "../types/projectNote";

function emptyNote(projectId: string): ProjectNote {
  return {
    project_id: projectId,
    user_md: "",
    ai_md: null,
    ai_edited: false,
    ai_generated_at: null,
    updated_at: null,
  };
}

interface ProjectNoteState {
  note: ProjectNote | null;
  history: AiHistoryEntry[];
  loading: boolean;
  generating: boolean;
  load: (projectId: string) => Promise<void>;
  /** 入力をローカルの本文へ即時反映する（保存とは分離。表示中の案件のみ） */
  editUser: (projectId: string, userMd: string) => void;
  editAi: (projectId: string, aiMd: string) => void;
  /** 永続化のみ。応答でエディタの本文を巻き戻さない（エディタが正本） */
  saveUser: (projectId: string, userMd: string) => Promise<void>;
  saveAi: (projectId: string, aiMd: string) => Promise<void>;
  generate: (projectId: string) => Promise<void>;
  loadHistory: (projectId: string) => Promise<void>;
  restore: (projectId: string, historyId: string) => Promise<void>;
}

/**
 * 案件ごとの実行中の処理の鎖。保存・読み込み・戻し・生成を出した順に 1 本ずつ実行する。
 * バックエンドの command は async で、DB ロック待ちが並ぶと後から出した処理が先に通りうる。
 * その結果、保存前の本文を読み込んで画面を上書きする、保存どうしが入れ替わって古い本文が残る、
 * といったことが起きる。Rust 側で順序を保証する案は、command 単位の直列化が全案件に及ぶため採らない。
 */
const chains = new Map<string, Promise<unknown>>();

function enqueue<T>(projectId: string, task: () => Promise<T>): Promise<T> {
  const run = (chains.get(projectId) ?? Promise.resolve()).then(task, task);
  chains.set(projectId, run.catch(() => undefined));
  return run;
}

/** 生成中にユーザーが AI 欄を編集したかを判定する（編集が正本なので生成結果で巻き戻さない） */
let aiEditSeq = 0;

/** 最新の load だけが結果を反映できるようにする世代番号 */
let loadSeq = 0;

export const useProjectNoteStore = create<ProjectNoteState>((set, get) => ({
  note: null,
  history: [],
  loading: false,
  generating: false,

  load: async (projectId) => {
    const seq = ++loadSeq;
    // 前の案件のノートを残すと、新案件の読込中に編集が前案件へ書き込まれうる
    const keep = get().note?.project_id === projectId ? get().note : null;
    set({ loading: true, note: keep, ...(keep ? {} : { history: [] }) });
    try {
      const note = await enqueue(projectId, () => projectNoteApi.fetchNote(projectId));
      if (seq !== loadSeq) return;
      set({ note: note ?? emptyNote(projectId), loading: false });
    } catch (e) {
      if (seq !== loadSeq) return;
      set({ loading: false });
      useErrorStore.getState().addError(errorMessage(e));
    }
  },

  editUser: (projectId, userMd) => {
    const cur = get().note;
    if (cur?.project_id !== projectId) return;
    set({ note: { ...cur, user_md: userMd } });
  },

  editAi: (projectId, aiMd) => {
    const cur = get().note;
    if (cur?.project_id !== projectId) return;
    aiEditSeq++;
    set({ note: { ...cur, ai_md: aiMd, ai_edited: true } });
  },

  saveUser: async (projectId, userMd) => {
    try {
      await enqueue(projectId, () => projectNoteApi.saveUserNote(projectId, userMd));
    } catch (e) {
      useErrorStore.getState().addError(errorMessage(e));
    }
  },

  saveAi: async (projectId, aiMd) => {
    try {
      await enqueue(projectId, () => projectNoteApi.saveAiNote(projectId, aiMd));
    } catch (e) {
      useErrorStore.getState().addError(errorMessage(e));
    }
  },

  generate: async (projectId) => {
    set({ generating: true });
    const editSeq = aiEditSeq;
    try {
      // 先行の保存の完了だけ待つ。生成（LLM 呼び出し）を鎖に入れると、完了までの数十秒間
      // 同じ案件の load と保存が止まり、ノート欄が空のまま・入力が保存されない状態になる。
      await enqueue(projectId, async () => {});
      const out = await projectNoteApi.generateAiNote(projectId);
      const cur = get().note;
      // 別案件へ切り替えた場合、結果はバックエンドに保存済みなので反映しない。
      // 生成中に編集した場合も反映しない（編集中の本文を生成結果で巻き戻さない）
      if (cur?.project_id === projectId && editSeq === aiEditSeq) {
        set({ note: { ...cur, ai_md: out.ai_md, ai_edited: false } });
      }
      set({ generating: false });
    } catch (e) {
      // 生成失敗時は既存の ai_md を保持する（LLM呼び出し失敗でユーザーの要約を消さない）
      set({ generating: false });
      useErrorStore.getState().addError(errorMessage(e));
    }
  },

  loadHistory: async (projectId) => {
    try {
      const history = await projectNoteApi.fetchAiHistory(projectId);
      const cur = get().note;
      if (cur && cur.project_id !== projectId) return;
      set({ history });
    } catch (e) {
      useErrorStore.getState().addError(errorMessage(e));
    }
  },

  restore: async (projectId, historyId) => {
    try {
      await enqueue(projectId, () => projectNoteApi.restoreAiNote(historyId));
      await get().load(projectId);
      await get().loadHistory(projectId);
    } catch (e) {
      useErrorStore.getState().addError(errorMessage(e));
    }
  },
}));
