import { useState } from "react";
import { useMailStore } from "../../stores/mailStore";
import { useClassifyStore } from "../../stores/classifyStore";
import { useProjectStore } from "../../stores/projectStore";
import { MailHeader } from "./MailHeader";
import { MailTabs } from "./MailTabs";
import { MailBody } from "./MailBody";
import { MailActions } from "./MailActions";
import { MailProjects } from "./MailProjects";
import { ClassifyApprovalBar } from "./ClassifyApprovalBar";
import { EmptyState } from "../common/EmptyState";
import { needsConfirmation } from "../../utils/classifyConfidence";
import type { Mail } from "../../types/mail";

export function MailView() {
  const selectedThread = useMailStore((s) => s.selectedThread);
  const selectedMail = useMailStore((s) => s.selectedMail);
  const selectMail = useMailStore((s) => s.selectMail);
  const projects = useProjectStore((s) => s.projects);
  const approveClassification = useClassifyStore((s) => s.approveClassification);
  const [confirmingMailId, setConfirmingMailId] = useState<string | null>(null);

  if (!selectedThread && !selectedMail) {
    return <EmptyState message="スレッドを選択してください" />;
  }

  const mail: Mail =
    selectedMail ?? selectedThread!.mails[selectedThread!.mails.length - 1];

  /** 要確認のメールだけ、バッジのクリックで確認バーを開けるようにする */
  const canConfirm = needsConfirmation(mail);
  const showApprovalBar = canConfirm && confirmingMailId === mail.id;
  // 確定先はメール自身の割り当て先。集約表示の選択ノード（親）を使うと、
  // 子案件のメールが親へ付け替えられ correction_log が汚れる。
  // 割り当て先が分からないときは「修正する」で明示的に選ばせる
  const currentProjectId = mail.assigned_project_id ?? "";

  const approvalBar = showApprovalBar ? (
    <ClassifyApprovalBar
      projects={projects}
      currentProjectId={currentProjectId}
      onApprove={(projectId) => {
        void approveClassification(mail.id, projectId);
        setConfirmingMailId(null);
      }}
      onDismiss={() => setConfirmingMailId(null)}
    />
  ) : null;

  const header = (
    <MailHeader
      mail={mail}
      onBadgeClick={canConfirm ? () => setConfirmingMailId(mail.id) : undefined}
    />
  );

  // Search result mode: selectedMail without a thread — skip MailTabs
  if (!selectedThread) {
    return (
      <div className="flex h-full flex-col">
        {header}
        {approvalBar}
        <MailProjects key={mail.id} mail={mail} />
        <MailActions mail={mail} />
        <MailBody mail={mail} />
      </div>
    );
  }

  return (
    <div className="flex h-full flex-col">
      <MailTabs
        mails={selectedThread.mails}
        activeMailId={mail.id}
        onSelect={selectMail}
      />
      {header}
      {approvalBar}
      <MailProjects key={mail.id} mail={mail} />
      <MailActions mail={mail} />
      <MailBody mail={mail} />
    </div>
  );
}
