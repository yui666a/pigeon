import { useState, useEffect, useRef } from "react";
import { useAccountStore } from "../../stores/accountStore";
import { ManualAccountForm } from "./ManualAccountForm";
import { LoadingSpinner } from "../common/LoadingSpinner";
import type { CreateAccountRequest } from "../../types/account";

type FormStep = "select-provider" | "oauth" | "manual";

const OAUTH_TIMEOUT_MS = 10 * 60 * 1000; // 10 minutes

interface AccountFormProps {
  onSubmit: (req: CreateAccountRequest) => void | Promise<void>;
  onCancel: () => void;
}

export function AccountForm({ onSubmit, onCancel }: AccountFormProps) {
  const [step, setStep] = useState<FormStep>("select-provider");
  const { oauthStatus, oauthError, startOAuth, resetOAuth } =
    useAccountStore();
  const timeoutRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  // OAuth 完了時はフォームを閉じる（step ガードにより再認証など
  // このフォーム外で完了したフローには反応しない）
  useEffect(() => {
    if (step === "oauth" && oauthStatus === "success") {
      resetOAuth();
      onCancel();
    }
  }, [step, oauthStatus, resetOAuth, onCancel]);

  useEffect(() => {
    if (oauthStatus === "waiting") {
      timeoutRef.current = setTimeout(() => {
        resetOAuth();
        setStep("select-provider");
      }, OAUTH_TIMEOUT_MS);
    }
    return () => {
      if (timeoutRef.current) {
        clearTimeout(timeoutRef.current);
        timeoutRef.current = null;
      }
    };
  }, [oauthStatus, resetOAuth]);

  const handleGoogleClick = async () => {
    setStep("oauth");
    await startOAuth("google");
  };

  const handleOAuthCancel = () => {
    resetOAuth();
    setStep("select-provider");
  };

  const handleOAuthRetry = () => {
    resetOAuth();
    handleGoogleClick();
  };

  if (step === "manual") {
    return (
      <ManualAccountForm
        onSubmit={onSubmit}
        onBack={() => setStep("select-provider")}
      />
    );
  }

  if (step === "oauth") {
    return (
      <div className="flex flex-col gap-3 p-4">
        <h2 className="text-sm font-semibold">Google アカウント</h2>

        {oauthStatus === "waiting" && (
          <div className="flex flex-col items-center">
            <LoadingSpinner message="ブラウザで認証中です..." />
            <button
              type="button"
              onClick={handleOAuthCancel}
              className="text-sm text-blue-600 hover:underline"
            >
              キャンセル
            </button>
          </div>
        )}

        {oauthStatus === "exchanging" && (
          <LoadingSpinner message="アカウントを設定中..." />
        )}

        {oauthStatus === "error" && (
          <div className="flex flex-col gap-2 py-4">
            <p className="text-sm text-red-600">
              {oauthError ?? "認証に失敗しました。"}
            </p>
            <div className="flex gap-2">
              <button
                type="button"
                onClick={handleOAuthRetry}
                className="rounded bg-blue-600 px-4 py-1 text-sm text-white hover:bg-blue-700"
              >
                もう一度試す
              </button>
              <button
                type="button"
                onClick={handleOAuthCancel}
                className="rounded border px-4 py-1 text-sm hover:bg-gray-100"
              >
                戻る
              </button>
            </div>
          </div>
        )}

        {oauthStatus === "success" && (
          <div className="flex flex-col items-center gap-2 py-4">
            <p className="text-sm text-green-600">
              アカウントを追加しました。
            </p>
          </div>
        )}
      </div>
    );
  }

  // step === "select-provider"
  return (
    <div className="flex flex-col gap-3 p-4">
      <h2 className="text-sm font-semibold">アカウントを追加</h2>
      <button
        type="button"
        onClick={handleGoogleClick}
        className="flex items-center justify-center gap-2 rounded border px-4 py-2 text-sm font-medium hover:bg-gray-50"
      >
        <span className="text-base font-bold text-blue-600">G</span>
        Google でログイン
      </button>
      <button
        type="button"
        onClick={() => setStep("manual")}
        className="rounded border px-4 py-2 text-sm hover:bg-gray-50"
      >
        その他（手動設定）
      </button>
      <button
        type="button"
        onClick={onCancel}
        className="text-sm text-gray-500 hover:underline"
      >
        キャンセル
      </button>
    </div>
  );
}
