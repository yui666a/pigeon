use crate::error::AppError;

/// 一括操作の結果。1件の失敗で残りを止めないため、成功/失敗を積み上げて返す
/// （設計書 2026-07-13-bulk-actions-design.md「部分失敗の扱い」）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BulkResult {
    pub succeeded: Vec<String>,
    /// (mail_id, エラーメッセージ) の組
    pub failed: Vec<(String, String)>,
}

impl BulkResult {
    pub(crate) fn new() -> Self {
        Self {
            succeeded: Vec::new(),
            failed: Vec::new(),
        }
    }

    pub(crate) fn push(&mut self, mail_id: String, result: Result<(), AppError>) {
        match result {
            Ok(()) => self.succeeded.push(mail_id),
            Err(e) => self.failed.push((mail_id, e.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bulk_result_collects_success_and_failure() {
        let mut result = BulkResult::new();
        result.push("m1".into(), Ok(()));
        result.push("m2".into(), Err(AppError::MailNotFound("m2".into())));

        assert_eq!(result.succeeded, vec!["m1".to_string()]);
        assert_eq!(result.failed.len(), 1);
        assert_eq!(result.failed[0].0, "m2");
    }
}
