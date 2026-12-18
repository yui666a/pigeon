//! 登録済みの command が、dispatch バスに載っているか、載せない理由があるかのどちらかで
//! あることを確かめる（基準は ADR 0004 D13）。
//!
//! 判定は、command の本体に dispatch の呼び出しがあるかだけで行う。dispatch のほかに
//! 直接の書き込みや送信が残っていても検出できない。

use std::collections::BTreeSet;
use std::path::Path;

use crate::usecase::{cases, Registry};

/// バスに載せない command と、その理由。ADR 0004 D13 の表と同じ内容にする。
const OFF_BUS: &[(&str, &[&str])] = &[
    (
        "読み取りだけ",
        &[
            "get_recent_unread_subjects",
            "get_projects_with_directories",
            "get_effective_context",
            "get_project_delete_impact",
            "list_saved_searches",
            "get_drafts",
            "get_project_directory",
            "list_project_files",
            "get_cloud_rules",
            "get_project_context",
            "get_project_note",
            "list_project_note_ai_history",
            "get_llm_settings",
            "embedding_map_points",
            "mail_preview",
            "embedding_map_projects",
        ],
    ),
    (
        "ダイアログで人が選ぶ流れ",
        &[
            "pick_attachment_files",
            "pick_project_directory",
            "save_attachment",
        ],
    ),
    (
        "OAuth の画面の流れ。コールバック URL は認可コードを含む",
        &["start_oauth", "handle_oauth_callback"],
    ),
    (
        "保存前の API キーを試すことが目的で、入力から秘密を分けられない",
        &["test_llm_connection"],
    ),
    (
        "実行中の処理を止める合図で、プロセス内のメモリしか変えない",
        &["cancel_classification"],
    ),
];

/// 基準ではバスに載せるが、まだ載せていない command（#275）。減らすだけで、足さない。
const PENDING: &[&str] = &[
    "classify_mail",
    "approve_classification",
    "approve_new_project",
    "reject_classification",
    "suggest_project_from_mails",
    "set_cloud_rule",
    "set_allow_cloud_context",
    "link_project_directory",
    "unlink_project_directory",
    "rescan_project_directory",
    "save_project_note_user",
    "save_project_note_ai",
    "generate_project_note_ai",
    "restore_project_note_ai",
    "save_draft",
    "delete_draft",
    "create_saved_search",
    "rename_saved_search",
    "delete_saved_search",
    "backfill_account",
    "list_attachments",
    "get_inline_images",
    "fetch_external_images",
    "create_account",
    "remove_account",
    "set_llm_settings",
];

fn read_source(relative: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// lib.rs の `generate_handler!` に並ぶ command の（モジュール名, 関数名）。
fn registered_commands() -> Vec<(String, String)> {
    let source = read_source("lib.rs");
    let (_, rest) = source
        .split_once("generate_handler![")
        .expect("generate_handler!");
    let (list, _) = rest.split_once(']').expect("generate_handler! の終わり");
    list.split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let path: Vec<&str> = entry.split("::").collect();
            let ["commands", module, name] = path[..] else {
                panic!("commands::<module>::<name> の形で登録する: {entry}");
            };
            (module.to_string(), name.to_string())
        })
        .collect()
}

/// command の本体が dispatch に渡している use case の名前。dispatch を呼ばなければ None。
fn dispatched_use_case(module: &str, name: &str) -> Option<String> {
    let source = read_source(&format!("commands/{module}.rs"));
    let signature = format!("fn {name}(");
    let body = source
        .lines()
        .skip_while(|line| !line.contains(&signature))
        .take_while(|line| *line != "}")
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!body.is_empty(), "{module}::{name} の定義が見つからない");
    let (_, call) = body.split_once("dispatch(")?;
    let use_case = call.split('"').nth(1);
    Some(use_case.expect("use case 名は文字列で渡す").to_string())
}

/// ADR 0004 D13 の表のうち、見出しの 1 列目が `header` の表に並ぶ command。
fn commands_in_adr_table(header: &str) -> BTreeSet<String> {
    let adr = read_source("../../docs/adr/0004-ai-native-dispatch-architecture.md");
    let names: BTreeSet<String> = adr
        .lines()
        .skip_while(|line| !line.starts_with(&format!("| {header} |")))
        .skip(2)
        .take_while(|line| line.starts_with('|'))
        .filter_map(|line| line.split('|').nth(1))
        .flat_map(|cell| cell.split('`').skip(1).step_by(2))
        .map(str::to_string)
        .collect();
    assert!(!names.is_empty(), "ADR 0004 に「{header}」の表が無い");
    names
}

#[test]
fn test_every_command_is_on_the_bus_or_has_a_reason_not_to_be() {
    let not_dispatched: BTreeSet<String> = registered_commands()
        .into_iter()
        .filter(|(module, name)| dispatched_use_case(module, name).is_none())
        .map(|(_, name)| name)
        .collect();
    let explained: BTreeSet<String> = OFF_BUS
        .iter()
        .flat_map(|(_, names)| names.iter())
        .chain(PENDING)
        .map(|name| name.to_string())
        .collect();
    assert_eq!(
        not_dispatched, explained,
        "左: バスを通らない command / 右: 理由のある command"
    );
}

#[test]
fn test_reasons_match_the_table_in_the_adr() {
    let listed: BTreeSet<String> = OFF_BUS
        .iter()
        .flat_map(|(_, names)| names.iter())
        .map(|name| name.to_string())
        .collect();
    assert_eq!(listed, commands_in_adr_table("バスに載せない command"));
}

#[test]
fn test_ui_only_commands_match_the_table_in_the_adr() {
    let mut registry = Registry::new();
    cases::register_all(&mut registry);
    let documented = commands_in_adr_table("UI 専用の command");
    for (module, name) in registered_commands() {
        let Some(use_case) = dispatched_use_case(&module, &name) else {
            continue;
        };
        let use_case = registry
            .lookup(&use_case)
            .unwrap_or_else(|| panic!("{name} が未登録の use case {use_case} を呼んでいる"));
        assert_eq!(use_case.ui_only(), documented.contains(&name), "{name}");
    }
}
