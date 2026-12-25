import { useState } from "react";
import { projectPathString } from "../../stores/projectTree";
import type { CandidateApproval, ProjectCandidate } from "../../types/classifier";
import type { Project } from "../../types/project";
import { formatShortDate } from "../../utils/date";

interface ProjectCandidateCardProps {
  candidate: ProjectCandidate;
  /** 親案件の選択肢 */
  projects: Project[];
  defaultOpen: boolean;
  onApprove: (input: CandidateApproval) => void;
  onReject: () => void;
}

const UNCERTAIN_LABEL = "確信度の低いメール";
const FIELD_CLASS =
  "mt-0.5 w-full rounded border border-gray-300 bg-white px-2 py-1 text-sm focus:border-blue-400 focus:outline-none";

const uncertainMark = (
  <span title={UNCERTAIN_LABEL}>
    <span aria-hidden="true">⚠</span>
    <span className="sr-only">{UNCERTAIN_LABEL} </span>
  </span>
);

/** 新規案件の候補 1 件。名前・説明・親案件と、入れるメールを直してから承認する */
export function ProjectCandidateCard({
  candidate,
  projects,
  defaultOpen,
  onApprove,
  onReject,
}: ProjectCandidateCardProps) {
  const [name, setName] = useState(candidate.name);
  const [description, setDescription] = useState(candidate.description);
  const [selectedParentId, setSelectedParentId] = useState(candidate.parent_project_id ?? "");
  const [excludedMailIds, setExcludedMailIds] = useState<string[]>([]);

  const parentId = projects.some((p) => p.id === selectedParentId) ? selectedParentId : "";
  const parentOptions = projects
    .map((p) => ({ id: p.id, path: projectPathString(projects, p.id) }))
    .sort((a, b) => a.path.localeCompare(b.path));
  // 外した後に候補から消えたメールを数えない
  const excluded = candidate.mails
    .map((m) => m.mail_id)
    .filter((id) => excludedMailIds.includes(id));
  const includedCount = candidate.mails.length - excluded.length;
  const uncertainCount = candidate.mails.filter((m) => m.uncertain).length;

  const toggleMail = (mailId: string) =>
    setExcludedMailIds((ids) =>
      ids.includes(mailId) ? ids.filter((id) => id !== mailId) : [...ids, mailId],
    );

  return (
    <details
      open={defaultOpen}
      aria-label={candidate.name}
      className="rounded border border-yellow-300 bg-yellow-50 p-3"
    >
      <summary className="cursor-pointer text-sm text-gray-800">
        <span className="break-words font-medium">{candidate.name}</span>
        <span className="ml-2 text-xs text-gray-600">
          {candidate.mails.length}通
          {uncertainCount > 0 && (
            <>
              （{uncertainMark}
              {uncertainCount}）
            </>
          )}
        </span>
      </summary>
      <div className="mt-2 space-y-2">
        <label className="block text-xs text-gray-600">
          名前
          <input
            type="text"
            value={name}
            onChange={(e) => setName(e.target.value)}
            className={FIELD_CLASS}
          />
        </label>
        <label className="block text-xs text-gray-600">
          説明
          <textarea
            rows={3}
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            className={FIELD_CLASS}
          />
        </label>
        <label className="block text-xs text-gray-600">
          親案件
          <select
            value={parentId}
            onChange={(e) => setSelectedParentId(e.target.value)}
            className={FIELD_CLASS}
          >
            <option value="">ルート（親なし）</option>
            {parentOptions.map(({ id, path }) => (
              <option key={id} value={id}>
                {path}
              </option>
            ))}
          </select>
        </label>
        <ul className="space-y-1">
          {candidate.mails.map((mail) => (
            <li key={mail.mail_id}>
              <label className="flex items-center gap-2 text-xs text-gray-700">
                <input
                  type="checkbox"
                  checked={!excludedMailIds.includes(mail.mail_id)}
                  onChange={() => toggleMail(mail.mail_id)}
                  className="shrink-0"
                />
                {mail.uncertain && uncertainMark}
                <span title={mail.subject} className="min-w-0 flex-1 truncate">
                  {mail.subject || "(件名なし)"}
                </span>
                <span
                  title={mail.from_addr}
                  className="min-w-0 max-w-[40%] truncate text-gray-500"
                >
                  {mail.from_addr}
                </span>
                <span className="shrink-0 text-gray-500">{formatShortDate(mail.date)}</span>
              </label>
            </li>
          ))}
        </ul>
        <div className="sticky bottom-0 flex gap-2 bg-yellow-50 py-2">
          <button
            onClick={() =>
              onApprove({
                name: name.trim(),
                description: description.trim() || undefined,
                parentProjectId: parentId || undefined,
                excludedMailIds: excluded,
              })
            }
            disabled={!name.trim() || includedCount === 0}
            className="rounded bg-blue-500 px-3 py-1 text-xs text-white hover:bg-blue-600 disabled:opacity-50"
          >
            {`案件を作成して${includedCount}通を入れる`}
          </button>
          <button
            onClick={onReject}
            className="rounded bg-gray-200 px-3 py-1 text-xs text-gray-600 hover:bg-gray-300 disabled:opacity-50"
          >
            却下
          </button>
        </div>
      </div>
    </details>
  );
}
