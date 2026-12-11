//! 클립보드 복사 (OSC 52).
//!
//! 터미널 이스케이프 시퀀스로 복사하기 때문에 SSH 너머나 WSL(Windows Terminal)에서도
//! 별도 프로그램 없이 동작한다. 지원하지 않는 터미널에서는 조용히 무시된다.
//! tmux 안에서는 `set -g set-clipboard on` 설정이 필요하다.

use std::io::Write;

use base64::{Engine, engine::general_purpose::STANDARD};

/// 너무 큰 내용은 터미널이 거부하므로 제한한다 (대부분 터미널이 ~100KB 까지 허용)
const MAX_BYTES: usize = 74_000;

pub fn copy(text: &str) -> Result<(), String> {
    if text.len() > MAX_BYTES {
        return Err(format!(
            "복사할 내용이 너무 큽니다 ({} bytes). :w 로 파일에 저장하세요",
            text.len()
        ));
    }
    let mut out = std::io::stdout();
    out.write_all(sequence(text).as_bytes())
        .and_then(|_| out.flush())
        .map_err(|e| e.to_string())
}

fn sequence(text: &str) -> String {
    format!("\x1b]52;c;{}\x07", STANDARD.encode(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_osc52() {
        assert_eq!(sequence("hi"), "\x1b]52;c;aGk=\x07");
    }

    #[test]
    fn rejects_huge_content() {
        assert!(copy(&"x".repeat(MAX_BYTES + 1)).is_err());
    }
}
