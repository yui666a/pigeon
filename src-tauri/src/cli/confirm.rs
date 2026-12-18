use std::fs::OpenOptions;
use std::io::{self, BufRead, BufReader, IsTerminal, Write};

use crate::error::AppError;
use crate::usecase::Confirmer;

/// 制御端末（/dev/tty）から確認を取る。stdin を使わないのは、
/// 起動した側が別の端末に差し替えられ、答えを流し込めてしまうため。
///
/// 完全な防御ではない。同じユーザー権限で疑似端末を作る、または人の端末へ
/// キー入力を送る相手は防げない（docs/design/2026-07-20-cli-mcp-driver-design.md）。
pub struct TtyConfirmer;

impl Confirmer for TtyConfirmer {
    fn confirm(&self, summary: &str) -> Result<bool, AppError> {
        let tty = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .map_err(|e| AppError::FileIo(format!("確認のための端末を開けません: {e}")))?;
        // Windows では C:\dev\tty のような通常のファイルを開きうる
        if !tty.is_terminal() {
            return Err(AppError::FileIo("確認のための端末がありません".into()));
        }
        ask(BufReader::new(&tty), &tty, summary)
            .map_err(|e| AppError::FileIo(format!("端末から確認を取れません: {e}")))
    }
}

/// 確認を表示し、`y` / `yes` の行だけを承認とする。空行と、改行の前に終わった入力は拒否。
fn ask(mut input: impl BufRead, mut output: impl Write, summary: &str) -> io::Result<bool> {
    write!(
        output,
        "取り消せない、または外部に影響する操作です。\n{summary} [y/N]: "
    )?;
    output.flush()?;
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    if !answer.ends_with('\n') {
        return Ok(false);
    }
    let answer = answer.trim();
    Ok(answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(text: &str) -> bool {
        ask(text.as_bytes(), Vec::new(), "操作: delete_mail").expect("ask")
    }

    #[test]
    fn test_only_explicit_yes_is_approval() {
        for text in ["y\n", "Y\n", "yes\n", " yes \r\n"] {
            assert!(answer(text), "{text:?} は承認");
        }
        for text in ["", "y", "\n", "n\n", "no\n", "yep\n", "1\n", "\ny\n"] {
            assert!(!answer(text), "{text:?} は拒否");
        }
    }

    #[test]
    fn test_summary_is_shown_before_reading_the_answer() {
        let mut output = Vec::new();
        ask("y\n".as_bytes(), &mut output, "操作: delete_mail").expect("ask");
        let shown = String::from_utf8(output).expect("utf-8");
        assert!(shown.contains("操作: delete_mail"), "{shown}");
        assert!(shown.ends_with("[y/N]: "), "{shown}");
    }
}
