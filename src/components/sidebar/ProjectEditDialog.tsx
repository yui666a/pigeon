import { useState } from "react";
import { useProjectStore } from "../../stores/projectStore";
import type { ProjectChanges } from "../../types/project";
import { Modal } from "../common/Modal";

interface ProjectEditDialogProps {
  projectId: string;
  onClose: () => void;
}

/** 案件の説明と色を編集する。名前はツリー上のインライン編集で変える */
export function ProjectEditDialog({ projectId, onClose }: ProjectEditDialogProps) {
  const project = useProjectStore((s) => s.projects.find((p) => p.id === projectId));
  const updateProject = useProjectStore((s) => s.updateProject);
  const [description, setDescription] = useState(project?.description ?? "");
  const [color, setColor] = useState(project?.color ?? null);
  const [submitting, setSubmitting] = useState(false);

  if (!project) return null;

  const handleSubmit = async () => {
    // 変えたフィールドだけを送る（監査ログに、何を変えて何を消したかが残る）
    const changes: ProjectChanges = {};
    const nextDescription = description.trim() || null;
    if (nextDescription !== (project.description || null)) changes.description = nextDescription;
    if (color !== (project.color ?? null)) changes.color = color;
    if (Object.keys(changes).length === 0) {
      onClose();
      return;
    }
    setSubmitting(true);
    const ok = await updateProject(projectId, changes);
    setSubmitting(false);
    if (ok) onClose();
  };

  return (
    <Modal ariaLabel={`「${project.name}」の説明と色`} onClose={onClose} className="w-80 p-4">
      <h3 className="text-sm font-semibold">「{project.name}」の説明と色</h3>
      <label className="mt-3 block text-xs font-medium text-gray-600">
        説明
        <textarea
          rows={3}
          value={description}
          onChange={(e) => setDescription(e.target.value)}
          className="mt-1 w-full rounded border border-gray-300 px-2 py-1 text-sm focus:border-blue-400 focus:outline-none"
          placeholder="説明（任意）"
        />
      </label>
      <div className="mt-3 flex items-center gap-2 text-xs text-gray-600">
        <label className="flex items-center gap-2 font-medium">
          色
          <input
            type="color"
            value={color ?? "#6b7280"}
            onChange={(e) => setColor(e.target.value)}
            className="h-7 w-10 cursor-pointer rounded border border-gray-300"
          />
        </label>
        {color === null ? (
          <span>指定なし</span>
        ) : (
          <button
            type="button"
            onClick={() => setColor(null)}
            className="rounded border px-2 py-1 hover:bg-gray-100"
          >
            色を外す
          </button>
        )}
      </div>
      <div className="mt-3 flex justify-end gap-2">
        <button
          onClick={onClose}
          className="rounded border px-3 py-1 text-sm hover:bg-gray-100"
        >
          キャンセル
        </button>
        <button
          onClick={() => void handleSubmit()}
          disabled={submitting}
          className="rounded bg-blue-600 px-3 py-1 text-sm text-white hover:bg-blue-700 disabled:opacity-40"
        >
          保存
        </button>
      </div>
    </Modal>
  );
}
