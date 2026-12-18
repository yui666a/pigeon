import { create } from "zustand";
import { ask } from "@tauri-apps/plugin-dialog";
import type { Draft, Mail, SendMailRequest } from "../types/mail";
import type { ComposeAttachment, ComposeMode } from "../types/compose";
import { mailApi } from "../api/mailApi";
import { errorMessage, toApiError } from "../api/errors";
import { buildPrefill, splitRecipients } from "../utils/composePrefill";
import type { ComposeFormat } from "../utils/composeFormat";
import { getDefaultComposeFormat } from "../utils/composeFormat";
import { htmlToPlain } from "../utils/htmlToPlain";
import { useAccountStore } from "./accountStore";
import { useDraftStore } from "./draftStore";
import { useErrorStore } from "./errorStore";

type ComposeField = "to" | "cc" | "bcc" | "subject" | "body";

interface ComposeState {
  isOpen: boolean;
  mode: ComposeMode;
  /** 宛先はカンマ区切り文字列で保持し、送信時に配列へ分割する */
  to: string;
  cc: string;
  bcc: string;
  subject: string;
  body: string;
  sending: boolean;
  /** 閉じる処理（確認・下書き保存）の実行中。送信・破棄・再度の閉じるを受け付けない */
  closing: boolean;
  /** 本文形式。rich のとき body は HTML、plain のときプレーンテキスト */
  format: ComposeFormat;
  /** 添付ファイル（送信時にパスを Rust へ渡す） */
  attachments: ComposeAttachment[];
  /** reply / replyAll の返信元メールID（スレッディングヘッダー導出用） */
  replyToMailId: string | null;
  /** 送信元アカウントID。開いた時点で確定し、サイドバーの選択切替では変わらない */
  accountId: string | null;
  /** 対応する下書きのID。自動保存または下書きから復元した場合にセットされる */
  draftId: string | null;
  openCompose: (mode: ComposeMode, sourceMail?: Mail | null) => void;
  openComposeFromDraft: (draft: Draft) => void;
  /** 下書きとして保存して閉じる。保存に失敗したら閉じず入力を保持する */
  closeCompose: () => Promise<void>;
  /** 下書きを保存せずに閉じる。入力があれば確認する */
  discardCompose: () => Promise<void>;
  setField: (field: ComposeField, value: string) => void;
  /** 本文形式を切り替える（rich⇔plain で body の表現を相互変換する） */
  setFormat: (format: ComposeFormat) => void;
  addAttachments: (files: ComposeAttachment[]) => void;
  removeAttachment: (path: string) => void;
  send: () => Promise<void>;
  /** 送信を打ち切ったことがあり、相手に届いたかが分からない（再送は二重送信になりうる） */
  outcomeUnknown: boolean;
}

const EMPTY_FIELDS = {
  outcomeUnknown: false,
  to: "",
  cc: "",
  bcc: "",
  subject: "",
  body: "",
  attachments: [] as ComposeAttachment[],
  replyToMailId: null as string | null,
  draftId: null as string | null,
  accountId: null as string | null,
};

function findAccount(id: string | null) {
  const { accounts } = useAccountStore.getState();
  return accounts.find((a) => a.id === id) ?? null;
}

function selectedAccount() {
  return findAccount(useAccountStore.getState().selectedAccountId);
}

export const useComposeStore = create<ComposeState>((set, get) => ({
  isOpen: false,
  mode: "new",
  ...EMPTY_FIELDS,
  format: getDefaultComposeFormat(),
  sending: false,
  closing: false,

  openCompose: (mode, sourceMail = null) => {
    // 返信・転送は元メールのアカウントから送る。見つからないときに選択中へ
    // 落とすと取り違えが再発するため、null のまま開いて送信を無効にする
    const account = sourceMail ? findAccount(sourceMail.account_id) : selectedAccount();
    const prefill = buildPrefill(mode, sourceMail, account?.email ?? null);
    const isReply = mode === "reply" || mode === "replyAll";
    set({
      isOpen: true,
      mode,
      ...EMPTY_FIELDS,
      ...prefill,
      accountId: account?.id ?? null,
      // 引用プリフィルはプレーンテキスト。既定がリッチでも、返信/転送は
      // 引用をプレーンで持ったまま開き、ユーザーが必要ならリッチへ切り替える
      format: isReply || mode === "forward" ? "plain" : getDefaultComposeFormat(),
      sending: false,
      replyToMailId: isReply && sourceMail ? sourceMail.id : null,
      draftId: null,
    });
  },

  openComposeFromDraft: (draft) => {
    set({
      isOpen: true,
      mode: "new",
      ...EMPTY_FIELDS,
      accountId: draft.account_id,
      to: draft.to_addr,
      cc: draft.cc_addr,
      bcc: draft.bcc_addr,
      subject: draft.subject,
      body: draft.body_text,
      // 下書きはプレーンで保存されるため、復元は常にプレーンで開く
      format: "plain",
      sending: false,
      replyToMailId: draft.in_reply_to,
      draftId: draft.id,
    });
  },

  closeCompose: async () => {
    // Esc 連打などで下書き保存が並走すると、draftId 確定前に二重保存されて下書きが重複する
    if (get().closing || get().sending) return;
    set({ closing: true });
    try {
      const account = findAccount(get().accountId);
      const { to, cc, bcc, subject, body, format, replyToMailId, draftId, attachments } = get();
      const hasInput = [to, cc, bcc, subject, body].some((v) => v.trim().length > 0);

      // 送信元が解決できないと下書きを保存できない。黙って閉じると入力が消えるため、
      // 閉じずに知らせる（出口は確認つきの「破棄」）
      if (!account && hasInput) {
        useErrorStore
          .getState()
          .addError(
            "送信元アカウントがないため下書きを保存できません。破棄して閉じるか、内容をコピーしてください",
          );
        return;
      }

      // 下書きには添付が保存されないため、添付があるまま閉じるときは明示的に確認する
      if (attachments.length > 0) {
        const ok = await ask(
          "添付ファイルは下書きに保存されず、閉じると失われます。閉じますか？",
          { kind: "warning" },
        );
        if (!ok) return;
      }

      if (account && hasInput) {
        // v1: 下書きはプレーンで保存する（drafts テーブルは body_text のみ）。
        // リッチ本文は plain に落として保存する
        const bodyForDraft = format === "rich" ? htmlToPlain(body) : body;
        const saved = await useDraftStore.getState().saveDraft({
          id: draftId,
          account_id: account.id,
          to_addr: to,
          cc_addr: cc,
          bcc_addr: bcc,
          subject,
          body_text: bodyForDraft,
          in_reply_to: replyToMailId,
        });
        // 保存失敗時（saved === null）は閉じない。閉じると入力が失われる（トーストは通知済み）
        if (!saved) return;
      }

      set({ isOpen: false, sending: false, ...EMPTY_FIELDS });
    } finally {
      set({ closing: false });
    }
  },

  discardCompose: async () => {
    if (get().closing || get().sending) return;
    set({ closing: true });
    try {
      const { to, cc, bcc, subject, body, attachments } = get();
      const hasInput =
        attachments.length > 0 ||
        [to, cc, bcc, subject, body].some((v) => v.trim().length > 0);
      if (hasInput) {
        const ok = await ask("入力内容を破棄しますか？", { kind: "warning" });
        if (!ok) return;
      }
      set({ isOpen: false, sending: false, ...EMPTY_FIELDS });
    } finally {
      set({ closing: false });
    }
  },

  setField: (field, value) => set({ [field]: value }),

  setFormat: (format) => {
    const { format: current, body } = get();
    if (format === current) return;
    // rich → plain: HTML をプレーンに変換して textarea に載せる。
    // plain → rich: プレーンを段落 HTML にエスケープして載せる（改行を維持）
    const nextBody =
      format === "plain" ? htmlToPlain(body) : plainToHtml(body);
    set({ format, body: nextBody });
  },

  addAttachments: (files) => {
    const existing = get().attachments;
    const seen = new Set(existing.map((a) => a.path));
    const merged = [...existing, ...files.filter((f) => !seen.has(f.path))];
    set({ attachments: merged });
  },

  removeAttachment: (path) => {
    set({ attachments: get().attachments.filter((a) => a.path !== path) });
  },

  send: async () => {
    const account = findAccount(get().accountId);
    if (!account || get().sending || get().closing) return;

    const { to, cc, bcc, subject, body, format, attachments, replyToMailId, draftId } =
      get();
    const isRich = format === "rich";
    const req: SendMailRequest = {
      account_id: account.id,
      to: splitRecipients(to),
      cc: splitRecipients(cc),
      bcc: splitRecipients(bcc),
      subject,
      // リッチ時 plain は Rust が HTML から生成するため body_text は空でよい
      body_text: isRich ? "" : body,
      reply_to_mail_id: replyToMailId,
      body_html: isRich ? body : null,
      attachments: attachments.map((a) => a.path),
    };

    set({ sending: true });
    try {
      await mailApi.sendMail(req);
      if (draftId) {
        await useDraftStore.getState().deleteDraft(draftId);
      }
      set({ isOpen: false, sending: false, ...EMPTY_FIELDS });
      useErrorStore.getState().addSuccess("メールを送信しました");
    } catch (e) {
      // 失敗時はモーダルを開いたまま入力内容を保持する
      // 一度「届いたか不明」になったら、次の試みが通常の失敗でも下ろさない
      // （前の送信が届いている可能性は残ったまま）
      set((s) => ({
        sending: false,
        outcomeUnknown: s.outcomeUnknown || toApiError(e).kind === "outcome_unknown",
      }));
      useErrorStore.getState().addError(errorMessage(e));
    }
  },
}));

/** プレーンテキストを段落 HTML に変換する（plain→rich 切替時。HTML特殊文字をエスケープ） */
function plainToHtml(text: string): string {
  if (text.trim() === "") return "";
  const escape = (s: string) =>
    s
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;");
  return text
    .split(/\n/)
    .map((line) => `<p>${line.trim() === "" ? "<br>" : escape(line)}</p>`)
    .join("");
}
