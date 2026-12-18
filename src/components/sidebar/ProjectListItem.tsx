import { memo, useState } from "react";
import type { Project } from "../../types/project";
import type { ProjectDirectory } from "../../types/directory";
import { useDragStore } from "../../stores/dragStore";
import { RowMenuButton } from "../common/RowMenuButton";
import { useProjectRenameContext } from "./ProjectRenameContext";

interface ProjectListItemProps {
  project: Project;
  selected: boolean;
  onSelect: (projectId: string) => void;
  /** 操作メニューを指定の画面座標に開く（右クリックと「⋯」で共通） */
  onOpenMenu: (projectId: string, x: number, y: number) => void;
  onDrop: (projectId: string) => void;
  directory?: ProjectDirectory | null;
  scanning?: boolean;
  unreadCount?: number;
}

export const ProjectListItem = memo(function ProjectListItem({
  project,
  selected,
  onSelect,
  onOpenMenu,
  onDrop,
  directory,
  scanning,
  unreadCount,
}: ProjectListItemProps) {
  const {
    renamingProjectId,
    renameValue,
    setRenameValue,
    renameInputRef,
    submitRename,
    cancelRename,
  } = useProjectRenameContext();

  const isDragging = useDragStore((s) => !!s.draggingMailIds);
  const [isHovered, setIsHovered] = useState(false);

  const isRenaming = renamingProjectId === project.id;

  if (isRenaming) {
    return (
      <li>
        <form
          onSubmit={(e) => { e.preventDefault(); submitRename(); }}
          className="px-4 py-1.5"
        >
          <input
            ref={renameInputRef}
            type="text"
            value={renameValue}
            onChange={(e) => setRenameValue(e.target.value)}
            onBlur={submitRename}
            onKeyDown={(e) => { if (e.key === "Escape") cancelRename(); }}
            className="w-full rounded border border-blue-400 px-2 py-1 text-sm focus:outline-none"
          />
        </form>
      </li>
    );
  }

  return (
    <li className="group relative">
      <button
        tabIndex={0}
        onClick={() => {
          if (!isDragging) onSelect(project.id);
        }}
        onMouseEnter={() => {
          if (isDragging) setIsHovered(true);
        }}
        onMouseLeave={() => {
          if (isDragging) setIsHovered(false);
        }}
        onMouseUp={() => {
          if (isDragging) {
            setIsHovered(false);
            onDrop(project.id);
          }
        }}
        onContextMenu={(e) => {
          e.preventDefault();
          onOpenMenu(project.id, e.clientX, e.clientY);
        }}
        className={`w-full py-2 pl-4 pr-6 text-left text-sm hover:bg-gray-100 ${
          selected ? "bg-blue-50 font-semibold text-blue-700" : ""
        } ${isHovered ? "bg-blue-100 ring-2 ring-blue-400 ring-inset" : ""}`}
      >
        <div className="flex items-center gap-2">
          <span
            className="h-2.5 w-2.5 flex-shrink-0 rounded-full"
            style={{ backgroundColor: project.color ?? "#6b7280" }}
          />
          <span className="truncate">{project.name}</span>
          <span className="ml-auto flex flex-shrink-0 items-center gap-1">
            {typeof unreadCount === "number" && unreadCount > 0 && (
              <span
                className="rounded-full bg-blue-100 px-1.5 py-0.5 text-xs font-semibold text-blue-600"
                title={`未読 ${unreadCount} 件`}
              >
                {unreadCount}
              </span>
            )}
            {scanning ? (
              <span className="animate-pulse text-xs" title="スキャン中">
                ⏳
              </span>
            ) : directory ? (
              directory.status === "ok" ? (
                <span className="text-xs" title={directory.path}>
                  📁
                </span>
              ) : (
                <span
                  className="text-xs text-amber-500"
                  title={`フォルダにアクセスできません（${directory.status}）: ${directory.path}`}
                >
                  ⚠📁
                </span>
              )
            ) : null}
          </span>
        </div>
      </button>
      <RowMenuButton label={`${project.name}のメニュー`} onOpen={(x, y) => onOpenMenu(project.id, x, y)} />
    </li>
  );
});
