//! 埋め込みマップ用に vec_chunks から生ベクトルとラベルを全件読み出す。
//! 既存の vec_search は距離しか読まないため、生ベクトルの復元はここが唯一。

use crate::error::AppError;
use rusqlite::Connection;

/// bge-m3 の次元数。vec_chunks の float[1024] に対応（migrations v18）。
const EMBEDDING_DIM: usize = 1024;

pub struct MapChunkRow {
    pub mail_id: String,
    pub subject: String,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub project_color: Option<String>,
    pub vector: Vec<f32>,
}

/// vec_chunks.embedding の生バイト列を f32 配列へ復元する。
/// 書き込みは zerocopy::IntoBytes（chunks.rs）でリトルエンディアン。
pub fn decode_embedding(blob: &[u8]) -> Result<Vec<f32>, AppError> {
    if !blob.len().is_multiple_of(4) {
        return Err(AppError::Validation(format!(
            "f32 境界に揃っていません: {} バイト",
            blob.len()
        )));
    }
    Ok(blob
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect())
}

/// 指定アカウントの全チャンクの生ベクトルとラベルを読む。JOIN 構造は vec_search を踏襲。
/// 次元が EMBEDDING_DIM でない行はスキップする（再埋め込み途中など）。
pub fn load_map_chunks(conn: &Connection, account_id: &str) -> Result<Vec<MapChunkRow>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT v.embedding, c.mail_id, m.subject, mpa.project_id, p.name, p.color
         FROM vec_chunks v
         JOIN mail_chunks c ON c.id = v.chunk_id
         JOIN mails m ON m.id = c.mail_id
         LEFT JOIN mail_project_assignments mpa ON mpa.mail_id = m.id
         LEFT JOIN projects p ON p.id = mpa.project_id
         WHERE m.account_id = ?1
         ORDER BY c.mail_id, c.chunk_index",
    )?;
    let rows = stmt.query_map([account_id], |row| {
        let blob: Vec<u8> = row.get(0)?;
        Ok((
            blob,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, Option<String>>(4)?,
            row.get::<_, Option<String>>(5)?,
        ))
    })?;

    let mut result = Vec::new();
    let mut skipped = 0usize;
    for row in rows {
        let (blob, mail_id, subject, project_id, project_name, project_color) = row?;
        let vector = decode_embedding(&blob)?;
        if vector.len() != EMBEDDING_DIM {
            skipped += 1;
            continue;
        }
        result.push(MapChunkRow {
            mail_id,
            subject: subject.unwrap_or_else(|| "(件名なし)".to_string()),
            project_id,
            project_name,
            project_color,
            vector,
        });
    }
    if skipped > 0 {
        eprintln!("警告: 次元が {EMBEDDING_DIM} でない行を {skipped} 件スキップ");
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::chunks::{insert_chunks, store_embedding};
    use crate::db::mails::insert_mail;
    use crate::test_helpers::{make_mail, setup_db};

    #[test]
    fn decode_embedding_roundtrips_le_f32() {
        let original: Vec<f32> = vec![0.5, -1.25, 3.0, 0.0];
        let mut blob = Vec::new();
        for f in &original {
            blob.extend_from_slice(&f.to_le_bytes());
        }
        assert_eq!(decode_embedding(&blob).unwrap(), original);
    }

    #[test]
    fn load_map_chunks_reads_only_the_given_account() {
        let conn = setup_db();
        conn.execute(
            "INSERT INTO accounts (id, name, email, imap_host, smtp_host, auth_type, provider)
             VALUES ('acc2', 'B', 'b@example.com', 'i', 's', 'plain', 'other')",
            [],
        )
        .unwrap();
        for (mail_id, account_id) in [("m1", "acc1"), ("m2", "acc2")] {
            let mut mail = make_mail(
                mail_id,
                &format!("<{mail_id}@x>"),
                "s",
                "2026-04-13T10:00:00",
            );
            mail.account_id = account_id.into();
            insert_mail(&conn, &mail).unwrap();
            insert_chunks(&conn, mail_id, &["本文".to_string()]).unwrap();
        }
        let ids: Vec<i64> = conn
            .prepare("SELECT id FROM mail_chunks")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        for id in ids {
            store_embedding(&conn, id, &vec![1.0; EMBEDDING_DIM]).unwrap();
        }

        let rows = load_map_chunks(&conn, "acc2").unwrap();

        assert_eq!(
            rows.iter().map(|r| r.mail_id.as_str()).collect::<Vec<_>>(),
            vec!["m2"]
        );
    }

    #[test]
    fn decode_embedding_rejects_misaligned_length() {
        // f32 は 4 バイト境界。5 バイトは壊れたデータ。
        assert!(decode_embedding(&[0u8; 5]).is_err());
    }
}
