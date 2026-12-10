//! 한 줄짜리 텍스트 편집기 (쿼리 입력창, `:` 명령줄, `/` 검색에서 공용으로 사용).
//! 커서는 문자(char) 단위 위치다.

#[derive(Debug, Clone, Default)]
pub struct LineEdit {
    text: String,
    cursor: usize,
}

impl LineEdit {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn len(&self) -> usize {
        self.text.chars().count()
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn set(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.cursor = self.len();
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
    }

    fn byte_at(&self, char_idx: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_idx)
            .map_or(self.text.len(), |(b, _)| b)
    }

    fn chars(&self) -> Vec<char> {
        self.text.chars().collect()
    }

    pub fn insert(&mut self, c: char) {
        let at = self.byte_at(self.cursor);
        self.text.insert(at, c);
        self.cursor += 1;
    }

    /// 커서 앞 글자 삭제 (Backspace)
    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            let at = self.byte_at(self.cursor);
            self.text.remove(at);
        }
    }

    /// 커서 위치 글자 삭제 (Delete, vim `x`)
    pub fn delete(&mut self) {
        if self.cursor < self.len() {
            let at = self.byte_at(self.cursor);
            self.text.remove(at);
        }
    }

    /// 커서부터 끝까지 삭제 (vim `D`)
    pub fn delete_to_end(&mut self) {
        let at = self.byte_at(self.cursor);
        self.text.truncate(at);
    }

    /// 커서 앞 단어 삭제 (Ctrl-w)
    pub fn delete_word_back(&mut self) {
        let end = self.cursor;
        self.word_back();
        let (a, b) = (self.byte_at(self.cursor), self.byte_at(end));
        self.text.replace_range(a..b, "");
    }

    /// 커서 앞부분 전체 삭제 (Ctrl-u)
    pub fn delete_to_start(&mut self) {
        let at = self.byte_at(self.cursor);
        self.text.replace_range(..at, "");
        self.cursor = 0;
    }

    pub fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.len());
    }

    pub fn home(&mut self) {
        self.cursor = 0;
    }

    pub fn end(&mut self) {
        self.cursor = self.len();
    }

    /// 첫 번째 공백이 아닌 글자로 (vim `^`)
    pub fn first_non_blank(&mut self) {
        self.cursor = self.chars().iter().position(|c| !c.is_whitespace()).unwrap_or(0);
    }

    /// Normal 모드에서는 커서가 마지막 글자 위에 있어야 한다 (vim 동작).
    pub fn clamp_normal(&mut self) {
        let len = self.len();
        if len > 0 && self.cursor >= len {
            self.cursor = len - 1;
        }
    }

    /// 다음 단어 시작으로 (vim `w`)
    pub fn word_forward(&mut self) {
        let chars = self.chars();
        let mut i = self.cursor;
        if i < chars.len() {
            let start_class = class(chars[i]);
            while i < chars.len() && class(chars[i]) == start_class && start_class != 0 {
                i += 1;
            }
        }
        while i < chars.len() && class(chars[i]) == 0 {
            i += 1;
        }
        self.cursor = i.min(chars.len());
    }

    /// 이전 단어 시작으로 (vim `b`)
    pub fn word_back(&mut self) {
        let chars = self.chars();
        let mut i = self.cursor;
        while i > 0 && class(chars[i - 1]) == 0 {
            i -= 1;
        }
        if i > 0 {
            let c = class(chars[i - 1]);
            while i > 0 && class(chars[i - 1]) == c {
                i -= 1;
            }
        }
        self.cursor = i;
    }

    /// 현재 단어 끝으로 (vim `e`)
    pub fn word_end(&mut self) {
        let chars = self.chars();
        if chars.is_empty() {
            return;
        }
        let mut i = (self.cursor + 1).min(chars.len() - 1);
        while i < chars.len() - 1 && class(chars[i]) == 0 {
            i += 1;
        }
        let c = class(chars[i]);
        while i + 1 < chars.len() && class(chars[i + 1]) == c {
            i += 1;
        }
        self.cursor = i;
    }
}

/// 0: 공백, 1: 단어 글자, 2: 구두점 (vim의 word 구분 방식)
fn class(c: char) -> u8 {
    if c.is_whitespace() {
        0
    } else if c.is_alphanumeric() || c == '_' {
        1
    } else {
        2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(text: &str, cursor: usize) -> LineEdit {
        let mut e = LineEdit::default();
        e.set(text);
        e.cursor = cursor;
        e
    }

    #[test]
    fn inserts_and_deletes_multibyte() {
        let mut e = edit("한글", 1);
        e.insert('X');
        assert_eq!(e.text(), "한X글");
        e.backspace();
        e.delete();
        assert_eq!(e.text(), "한");
    }

    #[test]
    fn word_motions() {
        let mut e = edit("SELECT * FROM users", 0);
        e.word_forward();
        assert_eq!(e.cursor(), 7);
        e.word_forward();
        assert_eq!(e.cursor(), 9);
        e.word_end();
        assert_eq!(e.cursor(), 12);
        e.word_back();
        assert_eq!(e.cursor(), 9);
    }

    #[test]
    fn delete_word_back() {
        let mut e = edit("SELECT name", 11);
        e.delete_word_back();
        assert_eq!(e.text(), "SELECT ");
    }

    #[test]
    fn delete_to_start_and_end() {
        let mut e = edit("abcdef", 3);
        e.delete_to_end();
        assert_eq!(e.text(), "abc");
        let mut e = edit("abcdef", 3);
        e.delete_to_start();
        assert_eq!((e.text(), e.cursor()), ("def", 0));
    }
}
