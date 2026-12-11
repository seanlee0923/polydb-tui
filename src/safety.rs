//! 쿼리 안전성 검사.
//!
//! - 읽기 전용 연결에서 쓰기 쿼리를 막는다.
//! - DROP, TRUNCATE, WHERE 없는 DELETE/UPDATE 같은 위험한 쿼리는 실행 전에 확인을 받는다.
//!
//! 완벽한 SQL 파서가 아니라 보수적인 휴리스틱이다. 애매하면 "쓰기"로 분류해서
//! 읽기 전용 모드에서 실수로 데이터를 바꾸는 일이 없도록 한다.

use crate::source::SourceKind;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Verdict {
    /// 데이터나 스키마를 바꿀 수 있는 쿼리인가
    pub writes: bool,
    /// 실행 전에 확인을 받아야 하는 이유
    pub danger: Option<String>,
}

pub fn check(kind: SourceKind, query: &str) -> Verdict {
    match kind {
        SourceKind::Relational => check_sql(query),
        SourceKind::KeyValue => check_redis(query),
        // MongoDB는 find 필터만 실행하므로 항상 읽기
        SourceKind::Document => Verdict::default(),
    }
}

// ───────────────────────── SQL ─────────────────────────

const SQL_READ: &[&str] = &[
    "select", "show", "explain", "describe", "desc", "values", "table", "pragma", "with",
];
const SQL_WRITE_WORDS: &[&str] = &[
    "insert", "update", "delete", "merge", "upsert", "replace", "drop", "truncate", "alter", "create",
    "grant", "revoke", "rename", "into",
];

fn check_sql(query: &str) -> Verdict {
    let mut verdict = Verdict::default();
    for stmt in split_statements(&strip_sql_comments(query)) {
        let words = words(&stmt);
        let Some(first) = words.first() else { continue };

        let read = SQL_READ.contains(&first.as_str())
            // WITH ... DELETE 같은 CTE, SELECT ... INTO 는 쓰기
            && !words.iter().any(|w| SQL_WRITE_WORDS.contains(&w.as_str()))
            // EXPLAIN ANALYZE 는 실제로 쿼리를 실행한다
            && !(first == "explain" && words.get(1).is_some_and(|w| w == "analyze"));
        // PRAGMA x = y 는 설정 변경
        let read = read && !(first == "pragma" && stmt.contains('='));
        if !read {
            verdict.writes = true;
        }

        if verdict.danger.is_none() {
            verdict.danger = sql_danger(&words);
        }
    }
    verdict
}

fn sql_danger(words: &[String]) -> Option<String> {
    let first = words.first()?.as_str();
    let has = |w: &str| words.iter().any(|x| x == w);
    match first {
        "drop" => Some(format!(
            "DROP {}",
            words.get(1).map_or("", |s| s.as_str()).to_uppercase()
        )),
        "truncate" => Some("TRUNCATE (모든 행 삭제)".to_string()),
        "delete" if !has("where") => Some("WHERE 없는 DELETE (모든 행 삭제)".to_string()),
        "update" if !has("where") => Some("WHERE 없는 UPDATE (모든 행 변경)".to_string()),
        "alter" if has("drop") => Some("ALTER ... DROP".to_string()),
        _ => None,
    }
}

/// `--` 한 줄 주석과 `/* */` 블록 주석을 제거한다. 문자열 리터럴 안은 건드리지 않는다.
fn strip_sql_comments(sql: &str) -> String {
    let chars: Vec<char> = sql.chars().collect();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    let mut quote: Option<char> = None;
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = quote {
            out.push(c);
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match c {
            '\'' | '"' | '`' => {
                quote = Some(c);
                out.push(c);
                i += 1;
            }
            '-' if chars.get(i + 1) == Some(&'-') => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '/' if chars.get(i + 1) == Some(&'*') => {
                i += 2;
                while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                    i += 1;
                }
                i += 2;
                out.push(' ');
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// 문자열 리터럴 밖의 `;`로 문장을 나눈다.
fn split_statements(sql: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for c in sql.chars() {
        match quote {
            Some(q) => {
                cur.push(c);
                if c == q {
                    quote = None;
                }
            }
            None if c == ';' => out.push(std::mem::take(&mut cur)),
            None => {
                if matches!(c, '\'' | '"' | '`') {
                    quote = Some(c);
                }
                cur.push(c);
            }
        }
    }
    out.push(cur);
    out.into_iter().filter(|s| !s.trim().is_empty()).collect()
}

/// 문자열 리터럴을 뺀 키워드 후보들 (소문자)
fn words(stmt: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for c in stmt.chars() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            continue;
        }
        if matches!(c, '\'' | '"' | '`') {
            quote = Some(c);
        }
        if c.is_alphanumeric() || c == '_' {
            cur.push(c.to_ascii_lowercase());
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

// ───────────────────────── Redis ─────────────────────────

/// 데이터를 바꾸지 않는 Redis 명령 (허용 목록 방식: 목록에 없으면 쓰기로 본다)
const REDIS_READ: &[&str] = &[
    "get",
    "mget",
    "strlen",
    "getrange",
    "substr",
    "exists",
    "type",
    "ttl",
    "pttl",
    "expiretime",
    "pexpiretime",
    "scan",
    "keys",
    "randomkey",
    "dbsize",
    "info",
    "ping",
    "echo",
    "time",
    "lastsave",
    "hget",
    "hmget",
    "hgetall",
    "hkeys",
    "hvals",
    "hlen",
    "hexists",
    "hscan",
    "hstrlen",
    "hrandfield",
    "lrange",
    "llen",
    "lindex",
    "lpos",
    "smembers",
    "scard",
    "sismember",
    "smismember",
    "srandmember",
    "sscan",
    "sinter",
    "sintercard",
    "sunion",
    "sdiff",
    "zrange",
    "zrangebyscore",
    "zrangebylex",
    "zrevrange",
    "zrevrangebyscore",
    "zrevrangebylex",
    "zscore",
    "zmscore",
    "zcard",
    "zcount",
    "zlexcount",
    "zrank",
    "zrevrank",
    "zscan",
    "zrandmember",
    "zinter",
    "zunion",
    "zdiff",
    "xrange",
    "xrevrange",
    "xlen",
    "xinfo",
    "xpending",
    "bitcount",
    "bitpos",
    "getbit",
    "pfcount",
    "geopos",
    "geodist",
    "geohash",
    "geosearch",
    "georadius_ro",
    "georadiusbymember_ro",
    "dump",
    "object",
    "memory",
    "json.get",
    "json.type",
    "json.mget",
    "json.objkeys",
    "json.objlen",
    "json.arrlen",
    "json.strlen",
];

const REDIS_DANGER: &[&str] = &["flushdb", "flushall", "shutdown", "debug", "swapdb", "config"];

fn check_redis(query: &str) -> Verdict {
    let cmd = query.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
    if cmd.is_empty() {
        return Verdict::default();
    }
    Verdict {
        writes: !REDIS_READ.contains(&cmd.as_str()),
        danger: REDIS_DANGER.contains(&cmd.as_str()).then(|| cmd.to_uppercase()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sql(q: &str) -> Verdict {
        check(SourceKind::Relational, q)
    }

    #[test]
    fn reads_are_reads() {
        for q in [
            "SELECT * FROM users",
            "  select 1",
            "WITH x AS (SELECT 1) SELECT * FROM x",
            "EXPLAIN SELECT 1",
            "SHOW TABLES",
            "PRAGMA table_info(users)",
            "SELECT 'drop table x' AS s",
            "-- delete everything\nSELECT 1",
            "/* update */ SELECT 1",
        ] {
            assert_eq!(sql(q), Verdict::default(), "{q}");
        }
    }

    #[test]
    fn writes_are_writes() {
        for q in [
            "INSERT INTO t VALUES (1)",
            "update t set a = 1 where id = 2",
            "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d",
            "SELECT * INTO backup FROM t",
            "EXPLAIN ANALYZE DELETE FROM t WHERE id = 1",
            "CREATE TABLE x (id int)",
            "PRAGMA journal_mode = WAL",
            "SELECT 1; DELETE FROM t WHERE id = 1",
            "VACUUM",
        ] {
            assert!(sql(q).writes, "{q}");
        }
    }

    #[test]
    fn dangerous_statements_need_confirmation() {
        assert!(sql("DROP TABLE users").danger.unwrap().contains("TABLE"));
        assert!(sql("truncate users").danger.is_some());
        assert!(sql("DELETE FROM users").danger.is_some());
        assert!(sql("UPDATE users SET a = 1").danger.is_some());
        assert!(sql("ALTER TABLE users DROP COLUMN a").danger.is_some());
        assert!(sql("SELECT 1; DROP TABLE x").danger.is_some());
        assert!(sql("DELETE FROM users WHERE id = 1").danger.is_none());
        assert!(
            sql("UPDATE users SET note = 'no where' WHERE id = 1")
                .danger
                .is_none()
        );
    }

    #[test]
    fn where_inside_string_does_not_count() {
        assert!(sql("DELETE FROM users -- where id = 1").danger.is_some());
        assert!(sql("UPDATE t SET a = 'where'").danger.is_some());
    }

    #[test]
    fn redis_commands() {
        let r = |q| check(SourceKind::KeyValue, q);
        assert!(!r("HGETALL user:1").writes);
        assert!(!r("get a").writes);
        assert!(r("SET a 1").writes);
        assert!(r("EVAL 'return 1' 0").writes);
        assert_eq!(r("FLUSHALL").danger.as_deref(), Some("FLUSHALL"));
        assert!(r("DEL a").danger.is_none());
    }

    #[test]
    fn mongo_is_always_read() {
        assert_eq!(check(SourceKind::Document, r#"{"a": 1}"#), Verdict::default());
    }
}
