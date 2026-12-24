import { useEffect, useRef, useState } from "react";
import { emitEvent } from "../../api/events";
import { embeddingMapApi } from "../../api/embeddingMapApi";
import { mailApi } from "../../api/mailApi";
import { errorMessage } from "../../api/errors";
import { EmbeddingMapCanvas } from "./EmbeddingMapCanvas";
import { PreviewPane } from "./PreviewPane";
import { ProjectPanel } from "./ProjectPanel";
import { usePointDrag } from "./usePointDrag";
import { assignAndNotify } from "./assignMail";
import { applyAssignment } from "./mapAssignment";
import type { MapPoint, MapProject, MailPreview } from "../../types/embeddingMap";

interface MapViewProps {
  accountId: string;
}

/**
 * 1 アカウント分の埋め込みマップ。散布図での発見（Phase A）に加え、
 * 点を案件パネルへ D&D して片付ける（Phase B, 設計書 §4.4・§4.5）。
 */
export function MapView({ accountId }: MapViewProps) {
  // null は読み込み中（0 件の案内を一瞬出さないため）
  const [points, setPoints] = useState<MapPoint[] | null>(null);
  const [projects, setProjects] = useState<MapProject[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [assignError, setAssignError] = useState<string | null>(null);
  const [preview, setPreview] = useState<MailPreview | null>(null);
  const [previewLoading, setPreviewLoading] = useState(false);

  // 最新の要求の応答だけを反映する世代番号（応答の到着順は保証されない）
  const previewSeq = useRef(0);
  const projectsSeq = useRef(0);

  useEffect(() => {
    const seq = ++projectsSeq.current;
    embeddingMapApi.points(accountId).then(setPoints).catch((e) => setError(errorMessage(e)));
    embeddingMapApi
      .projects(accountId)
      .then((p) => {
        if (seq === projectsSeq.current) setProjects(p);
      })
      .catch((e) => {
        if (seq === projectsSeq.current) setError(errorMessage(e));
      });
  }, [accountId]);

  const handlePointClick = (point: MapPoint) => {
    const seq = ++previewSeq.current;
    setPreviewLoading(true);
    embeddingMapApi
      .preview(point.mail_id)
      .then((p) => {
        if (seq === previewSeq.current) setPreview(p);
      })
      .catch((e) => {
        if (seq === previewSeq.current) setError(errorMessage(e));
      })
      .finally(() => {
        if (seq === previewSeq.current) setPreviewLoading(false);
      });
  };

  const { drag, startPress } = usePointDrag(handlePointClick);

  const handleDrop = async (project: MapProject) => {
    if (!drag) return;
    const mailId = drag.point.mail_id;
    setAssignError(null);
    const outcome = await assignAndNotify(mailId, project, {
      bulkMove: mailApi.bulkMoveMails,
      emit: emitEvent,
    });
    if (outcome === "assigned") {
      setPoints((prev) => prev && applyAssignment(prev, mailId, project));
    } else {
      setAssignError("割り当てに失敗しました");
    }
  };

  if (error) return <div className="p-4 text-red-600">エラー: {error}</div>;

  return (
    <div className="flex h-screen">
      {/* 拡大縮小ボタンの基準。地図が表示域より大きくてもボタンが切れない */}
      <div className="relative flex-1 flex items-center justify-center overflow-hidden">
        {points === null ? (
          <p className="text-sm text-gray-500">読み込み中…</p>
        ) : points.length < 2 ? (
          <p className="px-4 text-sm text-gray-500">
            {points.length === 0
              ? "埋め込みが未生成です"
              : "地図を描くには埋め込みのあるメールが 2 件以上必要です"}
          </p>
        ) : (
          <EmbeddingMapCanvas points={points} onPointMouseDown={startPress} />
        )}
      </div>
      <div className="w-80 border-l overflow-y-auto">
        <ProjectPanel projects={projects} dropActive={!!drag} onDrop={handleDrop} />
        {assignError && (
          <div className="px-3 py-2 text-xs text-red-600">{assignError}</div>
        )}
        <PreviewPane preview={preview} loading={previewLoading} />
      </div>
      {drag && (
        <div
          className="pointer-events-none fixed z-50 rounded bg-gray-800 px-2 py-1 text-xs text-white opacity-80"
          style={{ left: drag.x + 12, top: drag.y + 12 }}
        >
          {drag.point.subject}
        </div>
      )}
    </div>
  );
}
