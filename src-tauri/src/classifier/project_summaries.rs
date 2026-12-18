//! 分類プロンプトに載せる案件の要約を、DB の案件・割り当て・コンテキストから組み立てる。

use rusqlite::Connection;

use crate::db::{assignments, projects};
use crate::error::AppError;
use crate::models::classifier::ProjectSummary;

/// Build ProjectSummary list for LLM classification context.
///
/// `for_cloud=true` のときは allow_cloud_context が付いた案件のみ context を注入する
/// （スペック§5不変条件2）。ダイジェストがクラウドで作られていない（未許可ファイルを
/// 含みうる）案件は、ユーザーのノート（user_md）だけを注入する（ADR 0002 §3）。Ollama（ローカル）は false で全案件注入。
pub fn build_project_summaries(
    conn: &Connection,
    account_id: &str,
    for_cloud: bool,
) -> Result<Vec<ProjectSummary>, AppError> {
    let projs = projects::list_projects(conn, account_id)?;
    // 全ノードのパスを1回のメモリ合成で作る（ノード数ぶんの再帰CTEを打たない）。
    // projects::list_projects はアーカイブ除外だが、パス合成の親参照は全件必要なため別途取得
    let names = projects::get_names_with_parents(conn, account_id)?;
    let path_of = |id: &str| -> String {
        let mut parts: Vec<String> = Vec::new();
        let mut cur = Some(id.to_string());
        while let Some(c) = cur {
            match names.get(&c) {
                Some((name, parent)) => {
                    parts.push(name.clone());
                    cur = parent.clone();
                }
                None => break,
            }
        }
        parts.reverse();
        parts.join(" > ")
    };
    let mut summaries = Vec::with_capacity(projs.len());
    for p in projs {
        let recent_subjects = assignments::get_recent_subjects(conn, &p.id, 10)?;
        let top_senders = assignments::get_top_senders(conn, &p.id, 5)?;
        let context = match crate::db::project_contexts::get_context(conn, &p.id)? {
            None => None,
            Some(c) if !for_cloud => c.cached_context,
            Some(c) if !c.allow_cloud_context => None,
            Some(c)
                if crate::db::project_contexts::digest_is_cloud_safe(
                    c.digest_policy.as_deref(),
                ) =>
            {
                c.cached_context
            }
            // ダイジェストがクラウド向けでないときは、ユーザーが書いたノートだけを送る
            Some(_) => crate::db::project_notes::get_note(conn, &p.id)?
                .map(|n| n.user_md)
                .filter(|u| !u.trim().is_empty())
                .map(|u| {
                    crate::project_context::context_file::build_cached_context(
                        &u,
                        crate::project_context::context_file::MAX_CACHED_CONTEXT_CHARS,
                    )
                }),
        }
        .map(|c| c.chars().take(800).collect::<String>());
        summaries.push(ProjectSummary {
            path: path_of(&p.id),
            id: p.id,
            name: p.name,
            description: p.description,
            recent_subjects,
            top_senders,
            context,
        });
    }
    Ok(summaries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::projects::{insert_project, insert_project_with_id};
    use crate::models::project::{CreateProjectRequest, Project};
    use crate::test_helpers::setup_db;

    fn sample_create_req(account_id: &str) -> CreateProjectRequest {
        CreateProjectRequest {
            account_id: account_id.to_string(),
            name: "Test Project".into(),
            description: Some("A test project".into()),
            color: Some("#FF5733".into()),
            parent_id: None,
        }
    }

    fn insert_child(conn: &Connection, id: &str, name: &str, parent: Option<&str>) -> Project {
        insert_project_with_id(conn, id, "acc1", name, None, None, parent).unwrap()
    }

    #[test]
    fn test_build_project_summaries_includes_cached_context() {
        let conn = setup_db();
        let p = insert_project(&conn, &sample_create_req("acc1")).unwrap();
        crate::db::project_contexts::upsert_generated(&conn, &p.id, "会場: 〇〇ホール", "i")
            .unwrap();

        let summaries = build_project_summaries(&conn, "acc1", false).unwrap();
        assert_eq!(summaries[0].context.as_deref(), Some("会場: 〇〇ホール"));
    }

    #[test]
    fn test_build_project_summaries_cloud_excludes_unallowed_context() {
        let conn = setup_db();
        let p = insert_project(&conn, &sample_create_req("acc1")).unwrap();
        crate::db::project_contexts::upsert_generated(&conn, &p.id, "秘密のコンテキスト", "i")
            .unwrap();
        // allow_cloud_context はデフォルト false のまま

        let summaries = build_project_summaries(&conn, "acc1", true).unwrap();
        assert!(
            summaries[0].context.is_none(),
            "スペック§5不変条件2: 未許可案件のコンテキストはクラウドに注入しない"
        );

        // 許可すると注入される
        crate::db::project_contexts::set_allow_cloud_context(&conn, &p.id, true).unwrap();
        let summaries = build_project_summaries(&conn, "acc1", true).unwrap();
        assert!(summaries[0].context.is_some());
    }

    #[test]
    fn test_build_project_summaries_cloud_injects_only_cloud_generated_digest() {
        // ローカル LLM で作ったダイジェストは未許可ファイルの内容を含みうるので、
        // 案件を許可していてもクラウドには注入しない
        use crate::db::project_contexts::{
            set_digest_policy, DIGEST_CLOUD, DIGEST_LOCAL, DIGEST_STALE,
        };
        let conn = setup_db();
        let p = insert_project(&conn, &sample_create_req("acc1")).unwrap();
        crate::db::project_contexts::upsert_generated(&conn, &p.id, "コンテキスト", "i").unwrap();
        crate::db::project_contexts::set_allow_cloud_context(&conn, &p.id, true).unwrap();

        // ユーザーが書いたノートは許可した案件なら常に注入し、止めるのはダイジェストだけ
        crate::db::project_notes::upsert_user_md(&conn, &p.id, "手書きメモ").unwrap();

        for (policy, expected) in [
            (Some(DIGEST_LOCAL), "手書きメモ"),
            (Some(DIGEST_STALE), "手書きメモ"),
            (Some(DIGEST_CLOUD), "コンテキスト"),
            (None, "コンテキスト"),
        ] {
            set_digest_policy(&conn, &p.id, policy).unwrap();
            let cloud = build_project_summaries(&conn, "acc1", true).unwrap();
            assert_eq!(cloud[0].context.as_deref(), Some(expected), "{policy:?}");
            let local = build_project_summaries(&conn, "acc1", false).unwrap();
            assert!(
                local[0].context.is_some(),
                "ローカルは常に注入する: {policy:?}"
            );
        }
    }

    #[test]
    fn test_build_project_summaries_includes_paths() {
        let conn = setup_db();
        insert_child(&conn, "root", "ツアー", None);
        insert_child(&conn, "leaf", "音響", Some("root"));

        let summaries = build_project_summaries(&conn, "acc1", false).unwrap();
        let leaf = summaries.iter().find(|s| s.id == "leaf").unwrap();
        assert_eq!(leaf.path, "ツアー > 音響");
        let root = summaries.iter().find(|s| s.id == "root").unwrap();
        assert_eq!(root.path, "ツアー");
    }

    #[test]
    fn test_build_project_summaries_includes_top_senders() {
        let conn = setup_db();
        let p = insert_project(&conn, &sample_create_req("acc1")).unwrap();

        let m1 = crate::test_helpers::make_mail("m1", "<m1@ex>", "Mail 1", "2026-04-13T10:00:00");
        crate::db::mails::insert_mail(&conn, &m1).unwrap();
        assignments::assign_mail(&conn, "m1", &p.id, "ai", Some(0.9)).unwrap();

        let summaries = build_project_summaries(&conn, "acc1", false).unwrap();
        assert!(
            !summaries[0].top_senders.is_empty(),
            "割り当て済みメールの送信者がtop_sendersに含まれるはず"
        );
        assert_eq!(summaries[0].top_senders[0], "sender@example.com");
    }
}
