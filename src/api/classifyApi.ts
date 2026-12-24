import { invokeCommand } from "./client";
import type {
  CandidateApproval,
  ClassifyBatchOutcome,
  ProjectSuggestion,
} from "../types/classifier";
import type { Project } from "../types/project";

/** AI 分類系 Tauri commands の型付きラッパ */
export const classifyApi = {
  /**
   * 未分類メールを一括分類する。最後まで進み、新規案件の候補をまとめて返す。
   * 進捗は classify-progress イベントで届く。
   */
  classifyBatch: (accountId: string) =>
    invokeCommand<ClassifyBatchOutcome>("classify_batch", { accountId }),

  /** 実行中の一括分類を中止する */
  cancelClassification: (accountId: string) =>
    invokeCommand<void>("cancel_classification", { accountId }),

  /** 新規案件の候補を承認し、作成された案件を返す。parentProjectId 省略時はルートに作成 */
  approveProjectCandidate: (candidateId: string, input: CandidateApproval) =>
    invokeCommand<Project>("approve_project_candidate", {
      candidateId,
      name: input.name,
      description: input.description ?? null,
      parentProjectId: input.parentProjectId ?? null,
      excludedMailIds: input.excludedMailIds,
    }),

  /** 新規案件の候補を却下する。メールは未分類に残る */
  rejectProjectCandidate: (candidateId: string) =>
    invokeCommand<void>("reject_project_candidate", { candidateId }),

  /**
   * AI 分類をユーザーが確定する。`projectId` が現在の割り当てと同じなら
   * 「正しい」の承認、違えば「修正」になり、Rust 側が corrected_from と
   * correction_log に訂正を記録する（学習のフィードバックに使われる）。
   */
  approveClassification: (mailId: string, projectId: string) =>
    invokeCommand<void>("approve_classification", { mailId, projectId }),

  /** 選択メール群から新規案件名・説明を LLM に提案させる */
  suggestProjectFromMails: (mailIds: string[]) =>
    invokeCommand<ProjectSuggestion>("suggest_project_from_mails", { mailIds }),
};
