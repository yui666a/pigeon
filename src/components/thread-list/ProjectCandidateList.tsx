import { useClassifyStore } from "../../stores/classifyStore";
import type { Project } from "../../types/project";
import { ProjectCandidateCard } from "./ProjectCandidateCard";

interface ProjectCandidateListProps {
  accountId: string;
  /** 親案件の選択肢 */
  projects: Project[];
}

/** 一括分類の結果と、確認を待つ新規案件の候補 */
export function ProjectCandidateList({ accountId, projects }: ProjectCandidateListProps) {
  const result = useClassifyStore((s) => s.results[accountId]);
  const reviewing = useClassifyStore((s) => s.reviewing);
  const approveCandidate = useClassifyStore((s) => s.approveCandidate);
  const rejectCandidate = useClassifyStore((s) => s.rejectCandidate);
  const rejectAllCandidates = useClassifyStore((s) => s.rejectAllCandidates);

  if (!result) return null;

  const candidates = [...result.candidates].sort((a, b) => b.mails.length - a.mails.length);
  const mailCount = candidates.reduce((n, c) => n + c.mails.length, 0);

  return (
    <div className="space-y-2 px-4 pb-2">
      <div className="text-xs text-gray-600">
        <p>
          {`既存の案件に入れた ${result.assigned}通 ・ 未分類に残した ${result.unclassified}通`}
        </p>
        {result.skippedThreads > 0 && (
          <p>{`${result.skippedThreads}スレッドは分類できませんでした`}</p>
        )}
        {result.remainingThreads > 0 && (
          <p>{`残り ${result.remainingThreads}スレッドは、もう一度実行すると続きを分類します`}</p>
        )}
      </div>

      {candidates.length > 0 && (
        <fieldset disabled={reviewing} className="min-w-0 space-y-2">
          <div className="flex items-center justify-between gap-2">
            <h4 className="text-sm font-medium text-gray-700">
              {`新しい案件の候補 ${candidates.length}件（${mailCount}通）`}
            </h4>
            <button
              onClick={() => void rejectAllCandidates(accountId)}
              className="shrink-0 rounded bg-gray-200 px-2 py-1 text-xs text-gray-600 hover:bg-gray-300 disabled:opacity-50"
            >
              すべて却下
            </button>
          </div>
          <div className="relative max-h-[50vh] space-y-2 overflow-y-auto">
            {candidates.map((candidate, i) => (
              <ProjectCandidateCard
                key={candidate.candidate_id}
                candidate={candidate}
                projects={projects}
                defaultOpen={i === 0}
                onApprove={(input) =>
                  void approveCandidate(accountId, candidate.candidate_id, input)
                }
                onReject={() => void rejectCandidate(accountId, candidate.candidate_id)}
              />
            ))}
          </div>
        </fieldset>
      )}
    </div>
  );
}
