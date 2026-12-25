use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::cli::runtime::CliRuntime;
use crate::error::AppError;
use crate::mcp::egress;
use crate::mcp::protocol::{JsonRpcRequest, JsonRpcResponse, INTERNAL_ERROR, METHOD_NOT_FOUND};
use crate::models::classifier::BODY_PREVIEW_CHARS;
use crate::usecase::{cases, dispatch, Driver, Registry, UseCaseInfo};

/// UseCase 情報を MCP の tool 定義に変換する。
pub fn to_tool_definition(info: &UseCaseInfo) -> Value {
    serde_json::json!({
        "name": info.name,
        "description": format!("Pigeon use case: {}", info.name),
        "inputSchema": info.input_schema,
    })
}

/// 出力に無いものを「メールに無い」と誤解させないための、クライアントへの説明。
///
/// このサーバーが動いているあいだ GUI は排他ロックのため起動できず、候補は終了すると
/// 消える。そのため、候補をアプリで承認するよう案内しても利用者は実行できない。
fn instructions() -> String {
    format!(
        "Mail content is limited for privacy. body_text holds at most the first \
         {BODY_PREVIEW_CHARS} characters, and body_text_truncated is true when it was cut. \
         HTML bodies, recipients (To/Cc/Bcc), search snippets, classification reasons and \
         details of some errors are never returned. The Pigeon app cannot start while this \
         server is in use, so to read a full mail the user must quit this MCP client first \
         and then open the mail in the app.\n\
         classify_batch returns candidates: groups of unclassified mails (mail_ids) that \
         Pigeon suggests filing in one new project each. classify_mail returns action \
         \"create\" when it suggests a new project for that mail (mail_id); that suggestion is \
         not kept. The suggested names and descriptions are not returned. For each \
         suggestion, either ask the user for a project name, create it with create_project \
         and assign the mails with bulk_move_mails, or leave the mails unclassified; the user \
         can classify them again in the app after quitting this client. Calling classify_batch \
         again replaces the candidates and continues with other unclassified mails, so handle \
         the candidates first. remaining_threads is the number of threads not \
         tried yet; when it is 0, another call only retries threads left unclassified before."
    )
}

/// tools/call の結果を MCP の CallToolResult に変換する。
/// UseCase のエラーは JSON-RPC のエラーではなく `isError: true` の
/// 成功レスポンスで返す（プロトコルエラーと UseCase エラーは別物）。
///
/// 出力を ADR 0002 の境界に収めるのもここで行う。use case の結果をクライアントへ
/// 返す経路はこの関数だけなので、use case ごとに制限を呼び忘れることがない。
pub fn to_call_tool_result(outcome: Result<Value, AppError>) -> Value {
    match outcome {
        Ok(out) => {
            let out = egress::restrict(out);
            let text = serde_json::to_string_pretty(&out).unwrap_or_else(|_| out.to_string());
            serde_json::json!({ "content": [{ "type": "text", "text": text }] })
        }
        Err(e) => serde_json::json!({
            "content": [{ "type": "text", "text": egress::error_message(&e) }],
            "isError": true
        }),
    }
}

/// MCP サーバーの実行環境。
///
/// ランタイム（DB / SecureStore）は `tools/call` で初めて必要になるため
/// 遅延して開く。`initialize` と `tools/list` は Registry だけで応答でき、
/// これらのために OS キーチェーンへアクセスするのは筋が悪い。
struct ServerState {
    /// tool 一覧の導出専用。ランタイムを開かずに使える。
    registry: Registry,
    runtime: Option<CliRuntime>,
}

impl ServerState {
    fn new() -> Self {
        let mut registry = Registry::new();
        cases::register_all(&mut registry);
        Self {
            registry,
            runtime: None,
        }
    }

    /// 必要になった時点でランタイムを開く。以降は使い回す。
    fn runtime(&mut self) -> Result<&CliRuntime, AppError> {
        if self.runtime.is_none() {
            // MCP 経由であることを監査ログに残すため CliAutomated ではなく Mcp。
            self.runtime = Some(CliRuntime::open(Driver::Mcp)?);
        }
        self.runtime
            .as_ref()
            .ok_or_else(|| AppError::Validation("ランタイムの初期化に失敗しました".to_string()))
    }
}

/// stdio で MCP サーバーを走らせる。
///
/// stdout は JSON-RPC が占有するため、ログ・進捗は一切書かない。
/// 進捗は Ctx に sink を設定しないことで NoOpProgressSink に落ちる。
/// 診断は stderr へ。
pub async fn serve_stdio() -> Result<(), AppError> {
    let mut state = ServerState::new();
    let stdin = tokio::io::stdin();
    let mut lines = BufReader::new(stdin).lines();
    let mut stdout = tokio::io::stdout();

    while let Ok(Some(line)) = lines.next_line().await {
        if line.trim().is_empty() {
            continue;
        }
        let req: JsonRpcRequest = match serde_json::from_str(&line) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("mcp: 不正なリクエストを無視しました: {e}");
                continue;
            }
        };
        // 通知（id なし）には応答しない
        let Some(id) = req.id.clone() else { continue };

        let response = handle_request(&mut state, &req, id).await;
        let body = match serde_json::to_string(&response) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("mcp: 応答のシリアライズに失敗しました: {e}");
                continue;
            }
        };
        if stdout.write_all(body.as_bytes()).await.is_err()
            || stdout.write_all(b"\n").await.is_err()
            || stdout.flush().await.is_err()
        {
            // クライアントが切断した
            break;
        }
    }
    Ok(())
}

async fn handle_request(
    state: &mut ServerState,
    req: &JsonRpcRequest,
    id: Value,
) -> JsonRpcResponse {
    match req.method.as_str() {
        "initialize" => JsonRpcResponse::success(
            id,
            serde_json::json!({
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "pigeon", "version": env!("CARGO_PKG_VERSION") },
                "instructions": instructions()
            }),
        ),
        "tools/list" => {
            let tools: Vec<Value> = state
                .registry
                .describe()
                .iter()
                .map(to_tool_definition)
                .collect();
            JsonRpcResponse::success(id, serde_json::json!({ "tools": tools }))
        }
        "tools/call" => {
            let name = req
                .params
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let args = req
                .params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));

            // ランタイムを開けない（GUI 起動中など）のはプロトコル以前の
            // 環境エラーなので JSON-RPC エラーで返す。
            let runtime = match state.runtime() {
                Ok(r) => r,
                Err(e) => {
                    return JsonRpcResponse::failure(id, INTERNAL_ERROR, egress::error_message(&e));
                }
            };
            // progress は設定しない = NoOpProgressSink。stdout を汚さない。
            let ctx = runtime.ctx();
            let outcome = dispatch(runtime.registry(), &name, args, &ctx).await;
            JsonRpcResponse::success(id, to_call_tool_result(outcome))
        }
        other => JsonRpcResponse::failure(
            id,
            METHOD_NOT_FOUND,
            format!("未対応のメソッドです: {other}"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tool_definition_has_required_mcp_fields() {
        let info = UseCaseInfo {
            name: "search_mails",
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {"query": {"type": "string"}}
            }),
        };
        let tool = to_tool_definition(&info);
        assert_eq!(tool["name"], "search_mails");
        assert!(tool["description"].is_string());
        assert_eq!(tool["inputSchema"]["type"], "object");
    }

    #[test]
    fn test_call_tool_result_success_has_no_is_error() {
        let result = to_call_tool_result(Ok(serde_json::json!({"mail_count": 3})));
        assert_eq!(result["content"][0]["type"], "text");
        assert!(result["content"][0]["text"]
            .as_str()
            .is_some_and(|t| t.contains("mail_count")));
        assert!(result.get("isError").is_none());
    }

    #[test]
    fn test_call_tool_result_error_is_success_with_is_error_flag() {
        // UseCase のエラーは JSON-RPC エラーではなく isError で返す
        let result = to_call_tool_result(Err(AppError::Validation("approval required".into())));
        assert_eq!(result["isError"], true);
        assert!(result["content"][0]["text"]
            .as_str()
            .is_some_and(|t| t.contains("approval required")));
    }

    /// メールを返す tool は、どれも本文の続き・HTML・宛先を返さない（ADR 0002）。
    #[tokio::test]
    async fn test_mail_tools_return_only_what_adr_0002_allows() {
        use crate::classifier::service::{ClassifyBatches, PendingClassifications};
        use crate::context::Ctx;
        use crate::db::{assignments, mails, projects};
        use crate::state::{DbState, SyncLocks};
        use crate::test_helpers::{make_mail, setup_db};

        let conn = setup_db();
        projects::insert_project_with_id(&conn, "p1", "acc1", "案件", None, None, None)
            .expect("project");
        for id in ["assigned", "unassigned"] {
            let subject = format!("見積 {id}");
            let mut mail = make_mail(id, &format!("<{id}@x>"), &subject, "2026-04-13T10:00:00");
            mail.body_text = Some(format!("{}TAILSECRET", "あ".repeat(BODY_PREVIEW_CHARS)));
            mail.body_html = Some("<p>HTMLSECRET</p>".into());
            mail.to_addr = "to-secret@example.com".into();
            mail.cc_addr = Some("cc-secret@example.com".into());
            mails::insert_mail(&conn, &mail).expect("mail");
        }
        assignments::assign_mail(&conn, "assigned", "p1", "user", None).expect("assign");

        let db = DbState::new(conn);
        let (pending, batches, locks) = (
            PendingClassifications::new(),
            ClassifyBatches::new(),
            SyncLocks::new(),
        );
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks).with_driver(Driver::Mcp);
        let state = ServerState::new();

        for (name, args) in [
            (
                "get_threads",
                serde_json::json!({ "account_id": "acc1", "folder": "INBOX" }),
            ),
            (
                "get_threads_by_project",
                serde_json::json!({ "project_id": "p1" }),
            ),
            (
                "get_unclassified_threads",
                serde_json::json!({ "account_id": "acc1" }),
            ),
            (
                // 抜粋は一致した位置の前後なので、冒頭より後ろの本文を含みうる
                "search_mails",
                serde_json::json!({ "account_id": "acc1", "query": "TAILSECRET" }),
            ),
        ] {
            let result = to_call_tool_result(dispatch(&state.registry, name, args, &ctx).await);
            let text = result["content"][0]["text"].as_str().expect("text");
            assert!(result.get("isError").is_none(), "{name}: {text}");
            assert!(text.contains("見積"), "{name} はメールを返す: {text}");
            assert!(text.contains("sender@example.com"), "{name}: {text}");
            assert!(text.contains("\"body_text_truncated\": true"), "{name}");
            for secret in ["SECRET", "secret@"] {
                assert!(
                    !text.contains(secret),
                    "{name} が {secret} を返した: {text}"
                );
            }
        }
    }

    /// `instructions` で案内する手順が、承認を求められずに通る。
    #[tokio::test]
    async fn test_proposed_mail_can_be_filed_without_the_app() {
        use crate::classifier::service::{ClassifyBatches, PendingClassifications};
        use crate::context::Ctx;
        use crate::state::{DbState, SyncLocks};
        use crate::test_helpers::{insert_test_mail, setup_db};

        let conn = setup_db();
        insert_test_mail(&conn, "m1", "件名");
        let db = DbState::new(conn);
        let (pending, batches, locks) = (
            PendingClassifications::new(),
            ClassifyBatches::new(),
            SyncLocks::new(),
        );
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks).with_driver(Driver::Mcp);
        let registry = ServerState::new().registry;

        let project = dispatch(
            &registry,
            "create_project",
            serde_json::json!({ "account_id": "acc1", "name": "利用者が答えた名前" }),
            &ctx,
        )
        .await
        .expect("create_project");
        let project_id = egress::restrict(project)["id"].clone();
        dispatch(
            &registry,
            "bulk_move_mails",
            serde_json::json!({ "mail_ids": ["m1"], "project_id": project_id }),
            &ctx,
        )
        .await
        .expect("bulk_move_mails");

        let unclassified = db
            .with_conn(|conn| crate::db::assignments::get_unclassified_mail_ids(conn, "acc1"))
            .expect("unclassified");
        assert!(unclassified.is_empty(), "{unclassified:?}");
    }

    /// tool 一覧はランタイム（DB / SecureStore）に触らず導出できる。
    #[test]
    fn test_tools_are_derivable_without_runtime() {
        let state = ServerState::new();
        assert!(state.runtime.is_none());
        let tools: Vec<Value> = state
            .registry
            .describe()
            .iter()
            .map(to_tool_definition)
            .collect();
        assert!(!tools.is_empty());
        assert!(tools.iter().any(|t| t["name"] == "search_mails"));
    }
}
