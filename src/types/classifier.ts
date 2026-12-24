/** 新規案件の候補に載ったメール。uncertain は確信度が低いことを示す */
export interface CandidateMail {
  mail_id: string;
  subject: string;
  from_addr: string;
  date: string;
  uncertain: boolean;
}

/** 利用者の確認を待つ、新規案件の候補（Rust の ProjectCandidate） */
export interface ProjectCandidate {
  candidate_id: string;
  name: string;
  /** 説明と見分け方 */
  description: string;
  parent_project_id: string | null;
  mails: CandidateMail[];
}

/**
 * classify_batch の戻り値（Rust の ClassifyBatchOutcome）。
 * assigned と unclassified はメールの通数で、候補に載ったメールはどちらにも入らない。
 */
export type ClassifyBatchOutcome =
  | {
      status: "completed";
      assigned: number;
      unclassified: number;
      skipped_threads: number;
      remaining_threads: number;
      candidates: ProjectCandidate[];
    }
  | { status: "cancelled" }
  | { status: "already_running" };

/** 完了した一括分類の結果。candidates は確認が済んだものから消えていく */
export interface ClassifyResult {
  assigned: number;
  unclassified: number;
  skippedThreads: number;
  remainingThreads: number;
  candidates: ProjectCandidate[];
}

/** 一括分類の進捗。current と total はスレッド数 */
export interface ClassifyProgress {
  phase: "reading" | "surveying" | "placing";
  current: number;
  total: number;
}

/** classify-progress イベントの payload */
export interface ClassifyProgressEvent extends ClassifyProgress {
  account_id: string;
  /** 直前の 1 回分で既存の案件に割り当てたメール */
  assigned_mail_ids: string[];
}

/** 候補を承認するときの、利用者が直した内容 */
export interface CandidateApproval {
  name: string;
  description?: string;
  parentProjectId?: string;
  /** 案件に入れず、未分類に残すメール */
  excludedMailIds: string[];
}

/** suggest_project_from_mails の戻り値（Rust の ProjectSuggestion）。 */
export interface ProjectSuggestion {
  name: string;
  description: string;
}
