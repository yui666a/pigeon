import { useEffect, useRef, useState } from "react";
import { mailApi } from "../../api/mailApi";
import { errorMessage } from "../../api/errors";
import { useErrorStore } from "../../stores/errorStore";
import { useMailStore } from "../../stores/mailStore";
import { useProjectStore } from "../../stores/projectStore";
import { projectPathString } from "../../stores/projectTree";
import { ProjectSelect } from "../common/ProjectSelect";
import type { Mail, MailProjects as MailProjectsData } from "../../types/mail";

interface MailProjectsProps {
  mail: Mail;
}

/**
 * メールの主案件と関連案件を示し、関連案件を付け外しする行。
 * 呼び出し側は key にメール ID を渡すこと（前のメールの所属を一瞬でも見せない）
 */
export function MailProjects({ mail }: MailProjectsProps) {
  const projects = useProjectStore((s) => s.projects);
  const setRelatedProject = useMailStore((s) => s.setRelatedProject);
  const [links, setLinks] = useState<MailProjectsData | null>(null);
  // 取得と付け外しの応答が前後したとき、最後に出した要求の結果だけを映す
  const lastRequest = useRef(0);

  // 主案件の移動と、案件の削除・マージ（projects の更新）で所属が変わる
  useEffect(() => {
    const request = ++lastRequest.current;
    mailApi
      .getMailProjects(mail.id)
      .then((result) => {
        if (request === lastRequest.current) setLinks(result);
      })
      .catch((e) => useErrorStore.getState().addError(errorMessage(e)));
  }, [mail.id, mail.assigned_project_id, projects]);

  if (!links) return null;

  const change = async (projectId: string, related: boolean) => {
    const request = ++lastRequest.current;
    const result = await setRelatedProject(mail, projectId, related);
    if (result && request === lastRequest.current) setLinks(result);
  };

  // アーカイブ済みの案件は projects に無い
  const isListed = (id: string) => projects.some((p) => p.id === id);
  const { main_project_id: mainId } = links;
  const relatedIds = links.related_project_ids.filter(isListed);
  if (!mainId && relatedIds.length === 0) return null;

  return (
    <div className="flex flex-wrap items-center gap-2 border-b px-6 py-2 text-sm text-gray-600">
      {mainId && isListed(mainId) && (
        <>
          <span className="font-medium">案件:</span>
          <span>{projectPathString(projects, mainId)}</span>
        </>
      )}
      {relatedIds.length > 0 && <span className="font-medium">関連:</span>}
      {relatedIds.map((id) => {
        const path = projectPathString(projects, id);
        return (
          <span key={id} className="flex items-center gap-1 rounded bg-gray-100 px-2 py-0.5">
            {path}
            <button
              type="button"
              aria-label={`関連案件「${path}」を外す`}
              onClick={() => void change(id, false)}
              className="text-gray-500 hover:text-gray-800"
            >
              ✕
            </button>
          </span>
        );
      })}
      {mainId && (
        <ProjectSelect
          projects={projects}
          excludeIds={[mainId, ...links.related_project_ids]}
          ariaLabel="関連案件に追加"
          placeholder="関連案件に追加..."
          onSelect={(id) => void change(id, true)}
          className="max-w-48 rounded border px-2 py-0.5 text-sm"
        />
      )}
    </div>
  );
}
