use std::fs::OpenOptions;
use std::io::{self, BufRead, BufReader, Write};

use crate::error::AppError;
use crate::usecase::Confirmer;

/// 制御端末（/dev/tty）から確認を取る。stdin を使わないのは、
/// `yes | pigeon-cli ...` のようにパイプで答えを流し込めてしまうため。
///
/// 完全な防御ではない。同じユーザー権限で疑似端末を作り、そこへ答えを書き込む
/// 相手は防げない（docs/design/2026-07-20-cli-mcp-driver-design.md）。
pub struct TtyConfirmer;

impl Confirmer for TtyConfirmer {
    fn confirm(&self, summary: &str) -> Result<bool, AppError> {
        // /dev/tty が無い環境（Windows を含む）では開けず、実行しない側に倒れる
        let tty = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .map_err(|e| AppError::FileIo(format!("確認のための端末を開けません: {e}")))?;
        ask(BufReader::new(&tty), &tty, summary)
            .map_err(|e| AppError::FileIo(format!("端末から確認を取れません: {e}")))
    }
}

/// 確認を表示し、`y` / `yes` の行だけを承認とする。空行・EOF は拒否。
fn ask(mut input: impl BufRead, mut output: impl Write, summary: &str) -> io::Result<bool> {
    write!(
        output,
        "取り消せない、または外部に影響する操作です。\n{summary}実行しますか？ [y/N]: "
    )?;
    output.flush()?;
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    let answer = answer.trim();
    Ok(answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(text: &str) -> bool {
        ask(text.as_bytes(), Vec::new(), "操作: delete_mail\n").expect("ask")
    }

    #[test]
    fn test_only_explicit_yes_is_approval() {
        for text in ["y\n", "Y\n", "yes\n", " yes \r\n"] {
            assert!(answer(text), "{text:?} は承認");
        }
        for text in ["", "\n", "n\n", "no\n", "yep\n", "1\n", "\ny\n"] {
            assert!(!answer(text), "{text:?} は拒否");
        }
    }

    #[test]
    fn test_summary_is_shown_before_reading_the_answer() {
        let mut output = Vec::new();
        ask("y\n".as_bytes(), &mut output, "操作: delete_mail\n").expect("ask");
        let shown = String::from_utf8(output).expect("utf-8");
        assert!(shown.contains("操作: delete_mail"), "{shown}");
        assert!(shown.ends_with("[y/N]: "), "{shown}");
    }
}
