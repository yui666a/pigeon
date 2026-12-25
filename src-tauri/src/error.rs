use serde::Serialize;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("Database error: {0}")]
    Database(#[from] rusqlite::Error),

    #[error("IMAP error: {0}")]
    Imap(String),

    #[error("MIME parse error: {0}")]
    MimeParse(String),

    #[error("Account not found: {0}")]
    AccountNotFound(String),

    #[error("Mail not found: {0}")]
    MailNotFound(String),

    #[error("Draft not found: {0}")]
    DraftNotFound(String),

    #[error("Attachment not found: {0}")]
    AttachmentNotFound(String),

    #[error("Attachment cache missing: {0}")]
    AttachmentCacheMissing(String),

    #[error("File IO error: {0}")]
    FileIo(String),

    #[error("OAuth error: {0}")]
    OAuth(String),

    #[error("Token refresh failed: {0}")]
    TokenRefreshFailed(String),

    #[error("Invalid OAuth state")]
    InvalidOAuthState,

    #[error("OAuth timeout: authorization code not received within time limit")]
    OAuthTimeout,

    #[error("Project not found: {0}")]
    ProjectNotFound(String),

    #[error("Note history not found: {0}")]
    NoteHistoryNotFound(String),

    #[error("Saved search not found: {0}")]
    SavedSearchNotFound(String),

    #[error("Directory not found: {0}")]
    DirectoryNotFound(String),

    #[error("Directory scan error: {0}")]
    DirectoryScan(String),

    #[error("Duplicate account: {0}")]
    DuplicateAccount(String),

    #[error("Stronghold error: {0}")]
    Stronghold(String),

    #[error("Reauth required: {0}")]
    ReauthRequired(String),

    #[error("HTTP request error: {0}")]
    HttpRequest(String),

    #[error("Classifier error: {0}")]
    Classifier(String),

    #[error("Ollama connection failed: {0}")]
    OllamaConnection(String),

    #[error("Invalid LLM response: {0}")]
    InvalidLlmResponse(String),

    /// 混雑・レート制限など、時間をおけば通りうる LLM の失敗。
    #[error("LLM temporarily unavailable: {0}")]
    LlmTransient(String),

    /// 生成の時間切れ。混雑のほか、入力が多すぎて何度送っても間に合わない場合がある。
    #[error("LLM timed out: {0}")]
    LlmTimeout(String),

    /// 一括分類が続けて失敗したための中断。件数はスレッド数。画面にはこの文がそのまま出る。
    #[error("{processed}スレッドを振り分け、{skipped}スレッドは分類できませんでした。連続して失敗したため中断しました: {reason}")]
    ClassificationAborted {
        processed: usize,
        skipped: usize,
        reason: String,
    },

    #[error("API key not configured for provider: {0}")]
    MissingApiKey(String),

    #[error("Unsupported LLM provider: {0}")]
    UnsupportedProvider(String),

    #[error("SMTP error: {0}")]
    Smtp(String),

    /// ブロッキング用スレッドの処理が panic などで結果を返さずに終わった
    #[error("Background task failed: {0}")]
    BackgroundTask(String),

    /// 送信を打ち切ったが、相手に届いたかが分からない。フロントはこの表示文の
    /// 先頭（"Send outcome unknown"）で見分け、ワンクリックの再送を止める
    #[error("Send outcome unknown: {0}")]
    SmtpOutcomeUnknown(String),

    #[error("Validation error: {0}")]
    Validation(String),

    #[error("Internal lock error: {0}")]
    LockError(String),
}

impl Serialize for AppError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

impl AppError {
    pub fn lock_err<T>(e: std::sync::PoisonError<T>) -> Self {
        AppError::LockError(e.to_string())
    }
}
