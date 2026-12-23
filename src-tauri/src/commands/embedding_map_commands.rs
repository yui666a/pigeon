//! 埋め込みマップの座標算出 command。
//! 生ベクトル読み出し（db::embedding_map）→ メール単位 centroid 集約 →
//! べき乗法 PCA（pca::project_2d）を束ね、2D 座標 + ラベルを返す。

use crate::commands::blocking::run_blocking;
use crate::db::embedding_map::{load_map_chunks, MapChunkRow};
use crate::db::mails::get_mail_by_id;
use crate::error::AppError;
use crate::pca::project_2d;
use crate::state::DbState;
use tauri::{AppHandle, Manager};

#[derive(serde::Serialize)]
pub struct MapPoint {
    pub x: f32,
    pub y: f32,
    pub mail_id: String,
    pub subject: String,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub project_color: Option<String>,
}

/// メール単位に集約した中間表現（ラベル + centroid ベクトル）。
struct MailAgg {
    mail_id: String,
    subject: String,
    project_id: Option<String>,
    project_name: Option<String>,
    project_color: Option<String>,
    vector: Vec<f32>,
}

/// 同一メールのチャンクを centroid（要素ごとの平均）へ集約する。
/// ラベルは最初のチャンクのものを採用（同一メール内で同じ）。
/// 入力の並び順（mail_id, chunk_index）を保つため、初出順を維持する。
///
/// `order` に積んだ mail_id は必ず `groups` に存在する（同じループで同時に
/// 詰めているため）が、`unwrap`/`expect` 禁止規約に従い `ok_or_else` で
/// エラーへ変換し `collect::<Result<Vec<_>, _>>()` で束ねる（理論上到達不能
/// でも、パニックで落とすのではなくエラー値として扱えるようにしておく）。
fn aggregate_by_mail(rows: Vec<MapChunkRow>) -> Result<Vec<MailAgg>, AppError> {
    use std::collections::HashMap;
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Vec<MapChunkRow>> = HashMap::new();
    for r in rows {
        if !groups.contains_key(&r.mail_id) {
            order.push(r.mail_id.clone());
        }
        groups.entry(r.mail_id.clone()).or_default().push(r);
    }

    order
        .into_iter()
        .map(|mail_id| {
            let group = groups
                .remove(&mail_id)
                .ok_or_else(|| AppError::Validation("集約の不変条件違反".to_string()))?;
            let dim = group[0].vector.len();
            let mut centroid = vec![0.0f32; dim];
            for r in &group {
                for (c, &x) in centroid.iter_mut().zip(r.vector.iter()) {
                    *c += x;
                }
            }
            let count = group.len() as f32;
            for c in centroid.iter_mut() {
                *c /= count;
            }
            let head = &group[0];
            Ok(MailAgg {
                mail_id,
                subject: head.subject.clone(),
                project_id: head.project_id.clone(),
                project_name: head.project_name.clone(),
                project_color: head.project_color.clone(),
                vector: centroid,
            })
        })
        .collect::<Result<Vec<_>, AppError>>()
}

/// PCA は 2 点未満では定義できない。エラーにせず原点を返し、案内は画面が件数で出し分ける。
fn map_coords(vectors: &[Vec<f32>]) -> Result<Vec<(f32, f32)>, AppError> {
    if vectors.len() < 2 {
        return Ok(vec![(0.0, 0.0); vectors.len()]);
    }
    project_2d(vectors)
}

#[tauri::command]
pub async fn embedding_map_points(
    app: AppHandle,
    account_id: String,
) -> Result<Vec<MapPoint>, AppError> {
    // 全チャンクの読み込みと PCA
    run_blocking(app, move |app| {
        map_points(&app.state::<DbState>(), &account_id)
    })
    .await
}

fn map_points(db: &DbState, account_id: &str) -> Result<Vec<MapPoint>, AppError> {
    let rows = db.with_conn(|conn| load_map_chunks(conn, account_id))?;
    let mails = aggregate_by_mail(rows)?;
    let vectors: Vec<Vec<f32>> = mails.iter().map(|m| m.vector.clone()).collect();
    let coords = map_coords(&vectors)?;

    let points = mails
        .into_iter()
        .zip(coords)
        .map(|(m, (x, y))| MapPoint {
            x,
            y,
            mail_id: m.mail_id,
            subject: m.subject,
            project_id: m.project_id,
            project_name: m.project_name,
            project_color: m.project_color,
        })
        .collect();
    Ok(points)
}

/// 点クリック時に表示する軽量なメールプレビュー。
/// フル本文（HTML/添付/cid 画像）ではなく、案件を判断できる最小限に留める。
#[derive(serde::Serialize)]
pub struct MailPreview {
    pub mail_id: String,
    pub subject: String,
    pub from_addr: String,
    pub date: String,
    pub body_excerpt: String,
}

/// 本文テキストの先頭を最大 max_chars 文字で切り出す（文字境界を尊重）。
fn body_excerpt(body: Option<&str>, max_chars: usize) -> String {
    match body {
        None => String::new(),
        Some(text) => text.chars().take(max_chars).collect(),
    }
}

#[tauri::command]
pub async fn mail_preview(app: AppHandle, mail_id: String) -> Result<MailPreview, AppError> {
    let mail = run_blocking(app, move |app| {
        app.state::<DbState>()
            .with_conn(|conn| get_mail_by_id(conn, &mail_id))
    })
    .await?;
    Ok(MailPreview {
        mail_id: mail.id,
        subject: mail.subject,
        from_addr: mail.from_addr,
        date: mail.date,
        body_excerpt: body_excerpt(mail.body_text.as_deref(), 300),
    })
}

/// 案件パネル（D&D ドロップ先）用の軽量な案件情報。
#[derive(serde::Serialize)]
pub struct MapProject {
    pub id: String,
    pub name: String,
    pub color: Option<String>,
}

#[tauri::command]
pub async fn embedding_map_projects(
    app: AppHandle,
    account_id: String,
) -> Result<Vec<MapProject>, AppError> {
    run_blocking(app, move |app| {
        map_projects(&app.state::<DbState>(), &account_id)
    })
    .await
}

fn map_projects(db: &DbState, account_id: &str) -> Result<Vec<MapProject>, AppError> {
    let mut projects = db.with_conn(|conn| crate::db::projects::list_projects(conn, account_id))?;
    projects.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(projects
        .into_iter()
        .map(|p| MapProject {
            id: p.id,
            name: p.name,
            color: p.color,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::embedding_map::MapChunkRow;

    fn row(mail_id: &str, vector: Vec<f32>) -> MapChunkRow {
        MapChunkRow {
            mail_id: mail_id.to_string(),
            subject: format!("件名{mail_id}"),
            project_id: Some("p1".to_string()),
            project_name: Some("案件A".to_string()),
            project_color: Some("#ff0000".to_string()),
            vector,
        }
    }

    #[test]
    fn aggregates_chunks_of_same_mail_by_centroid() {
        let rows = vec![row("m1", vec![1.0, 0.0]), row("m1", vec![0.0, 2.0])];
        let mails = aggregate_by_mail(rows).unwrap();
        assert_eq!(mails.len(), 1);
        // centroid は要素ごとの平均 [0.5, 1.0]
        assert_eq!(mails[0].vector, vec![0.5, 1.0]);
        assert_eq!(mails[0].mail_id, "m1");
    }

    #[test]
    fn keeps_distinct_mails_separate() {
        let rows = vec![row("m1", vec![1.0, 0.0]), row("m2", vec![0.0, 1.0])];
        let mails = aggregate_by_mail(rows).unwrap();
        assert_eq!(mails.len(), 2);
    }

    #[test]
    fn preserves_label_from_first_chunk() {
        let rows = vec![row("m1", vec![1.0, 0.0]), row("m1", vec![0.0, 2.0])];
        let mails = aggregate_by_mail(rows).unwrap();
        assert_eq!(mails[0].project_color.as_deref(), Some("#ff0000"));
    }

    #[test]
    fn map_projects_lists_only_the_account_in_name_order() {
        let conn = crate::test_helpers::setup_db();
        conn.execute_batch(
            "INSERT INTO accounts (id, name, email, imap_host, smtp_host, auth_type, provider)
             VALUES ('acc2', 'B', 'b@example.com', 'i', 's', 'plain', 'other');
             INSERT INTO projects (id, account_id, name, created_at) VALUES
               ('b', 'acc1', 'Bravo', '2026-01-01'),
               ('a', 'acc1', 'Alpha', '2026-01-02'),
               ('x', 'acc2', 'Xray', '2026-01-03');",
        )
        .unwrap();
        let db = DbState(std::sync::Mutex::new(conn));

        let projects = map_projects(&db, "acc1").unwrap();

        assert_eq!(
            projects.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            vec!["a", "b"]
        );
    }

    #[test]
    fn fewer_than_two_mails_returns_points_without_error() {
        assert!(map_coords(&[]).unwrap().is_empty());
        assert_eq!(map_coords(&[vec![1.0, 0.0]]).unwrap(), vec![(0.0, 0.0)]);
    }

    #[test]
    fn excerpt_truncates_long_body() {
        let body = "あ".repeat(1000);
        let out = body_excerpt(Some(&body), 300);
        assert_eq!(out.chars().count(), 300);
    }

    #[test]
    fn excerpt_handles_none_body() {
        assert_eq!(body_excerpt(None, 300), "");
    }

    #[test]
    fn excerpt_keeps_short_body() {
        assert_eq!(body_excerpt(Some("短い本文"), 300), "短い本文");
    }
}
