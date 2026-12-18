use serde::{Deserialize, Serialize};

/// メールの添付ファイル。実体はローカルキャッシュ（file_path）に保存される。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Attachment {
    pub id: String,
    pub mail_id: String,
    pub filename: String,
    pub mime_type: String,
    pub size: Option<i64>,
    /// キャッシュファイルの絶対パス。ファイルが消えている場合はキャッシュミス扱い
    pub file_path: Option<String>,
    /// Content-ID ヘッダの値（`<` `>` を除去済み）。
    /// 本文中の `<img src="cid:...">` から参照される場合にセットされる
    pub content_id: Option<String>,
}

/// ファイル名から、見えないのに表示を変える文字（制御文字・双方向制御・ゼロ幅文字など）を除く。
/// 例えば U+202E を含む `invoice\u{202E}fdp.exe` は `invoiceexe.pdf` に見え、
/// 実行ファイルを PDF と思わせて保存させられる。
pub fn strip_invisible_chars(name: &str) -> String {
    name.chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c,
                    '\u{00AD}'
                    | '\u{061C}'
                    | '\u{180E}'
                    | '\u{200B}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2060}'..='\u{206F}'
                    | '\u{FEFF}'
                    | '\u{FFF9}'..='\u{FFFB}'
                    | '\u{E0000}'..='\u{E007F}'
                )
        })
        .collect()
}
