//! 쿼리 히스토리 (`~/.local/state/polydb-tui/history`).
//!
//! 한 줄에 쿼리 하나. 쿼리에 민감한 값이 들어갈 수 있으므로 파일 권한을 600으로 만든다.
//! 설정에서 `history = false`면 메모리에만 보관한다.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::PathBuf,
};

const MAX_ENTRIES: usize = 1000;

#[derive(Debug, Default)]
pub struct History {
    entries: Vec<String>,
    path: Option<PathBuf>,
    /// 탐색 중인 위치 (None이면 탐색 중이 아님)
    pos: Option<usize>,
    /// 탐색을 시작할 때 입력창에 있던 내용
    draft: String,
}

impl History {
    pub fn load(path: Option<PathBuf>) -> Self {
        let entries = path
            .as_ref()
            .and_then(|p| fs::read_to_string(p).ok())
            .map(|text| {
                text.lines()
                    .filter(|l| !l.trim().is_empty())
                    .map(String::from)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let skip = entries.len().saturating_sub(MAX_ENTRIES);
        Self {
            entries: entries.into_iter().skip(skip).collect(),
            path,
            pos: None,
            draft: String::new(),
        }
    }

    #[cfg(test)]
    pub fn entries(&self) -> &[String] {
        &self.entries
    }

    /// 실행한 쿼리를 추가한다. 직전과 같으면 추가하지 않는다.
    pub fn push(&mut self, query: &str) {
        self.pos = None;
        let query = query.trim();
        if query.is_empty() || query.contains('\n') || self.entries.last().is_some_and(|l| l == query) {
            return;
        }
        self.entries.push(query.to_string());
        if self.entries.len() > MAX_ENTRIES {
            self.entries.remove(0);
            self.rewrite();
        } else {
            self.append(query);
        }
    }

    /// 이전 항목 (Up / Ctrl-p). 처음 호출하면 현재 입력을 보관한다.
    pub fn prev(&mut self, current: &str) -> Option<&str> {
        if self.entries.is_empty() {
            return None;
        }
        let next = match self.pos {
            None => {
                self.draft = current.to_string();
                self.entries.len() - 1
            }
            Some(0) => 0,
            Some(p) => p - 1,
        };
        self.pos = Some(next);
        Some(&self.entries[next])
    }

    /// 다음 항목 (Down / Ctrl-n). 끝을 지나면 보관했던 입력으로 돌아간다.
    pub fn next(&mut self) -> Option<&str> {
        let p = self.pos?;
        if p + 1 < self.entries.len() {
            self.pos = Some(p + 1);
            Some(&self.entries[p + 1])
        } else {
            self.pos = None;
            Some(&self.draft)
        }
    }

    pub fn reset_navigation(&mut self) {
        self.pos = None;
    }

    fn open_options() -> OpenOptions {
        let mut opts = OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        opts
    }

    fn append(&self, line: &str) {
        let Some(path) = &self.path else { return };
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        // 히스토리 저장 실패는 앱 사용을 막을 이유가 없으므로 무시한다.
        if let Ok(mut f) = Self::open_options().create(true).append(true).open(path) {
            let _ = writeln!(f, "{line}");
        }
    }

    fn rewrite(&self) {
        let Some(path) = &self.path else { return };
        if let Ok(mut f) = Self::open_options()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)
        {
            let _ = f.write_all((self.entries.join("\n") + "\n").as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigates_and_restores_draft() {
        let mut h = History::default();
        h.push("SELECT 1");
        h.push("SELECT 2");
        h.push("SELECT 2");
        assert_eq!(h.entries().len(), 2);
        assert_eq!(h.prev("draft"), Some("SELECT 2"));
        assert_eq!(h.prev(""), Some("SELECT 1"));
        assert_eq!(h.prev(""), Some("SELECT 1"));
        assert_eq!(h.next(), Some("SELECT 2"));
        assert_eq!(h.next(), Some("draft"));
        assert_eq!(h.next(), None);
    }

    #[test]
    fn persists_to_file() {
        let dir = std::env::temp_dir().join(format!("polydb-hist-{}", std::process::id()));
        let path = dir.join("history");
        let _ = fs::remove_dir_all(&dir);
        {
            let mut h = History::load(Some(path.clone()));
            h.push("SELECT a");
            h.push("  ");
            h.push("SELECT b");
        }
        let h = History::load(Some(path.clone()));
        assert_eq!(h.entries(), ["SELECT a", "SELECT b"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
