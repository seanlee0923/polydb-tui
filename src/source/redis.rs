//! Redis 구현 (redis-rs + ConnectionManager).
//!
//! - 키 목록은 `SCAN`으로 앞부분만 가져오고, 각 키의 타입은 파이프라인으로 한 번에 조회해 캐시한다.
//! - 쿼리 입력창에는 redis-cli처럼 명령 한 줄을 입력한다 (예: `HGETALL user:1`).

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    iter::Peekable,
    str::Chars,
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use anyhow::{Result, anyhow, bail};
use async_trait::async_trait;
use redis::{
    Client, ConnectionAddr, ConnectionInfo, RedisError, RedisResult, ServerError, Value,
    aio::{ConnectionManager, ConnectionManagerConfig},
};

use super::{DataSource, QueryResult, SourceKind};
use crate::locale::Locale;

/// 연결 + PING 전체에 허용하는 시간
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// 명령 하나의 응답을 기다리는 최대 시간 (redis-rs 기본값 0.5초는 브라우저 용도로 너무 짧다)
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);
/// 사이드바에 보여 줄 최대 키 수
const MAX_KEYS: usize = 1000;
/// SCAN 계열 명령 한 번에 요청할 개수 (서버에 주는 힌트일 뿐 정확하지 않다)
const SCAN_COUNT: usize = 500;

pub struct RedisSource {
    /// 끊기면 알아서 다시 연결하는 멀티플렉스 연결. clone은 같은 연결을 공유한다.
    conn: ConnectionManager,
    label: String,
    /// `list_containers`/`fetch`에서 알아낸 키 → 타입 ("string", "hash", ...)
    types: Mutex<HashMap<String, String>>,
    /// 값이 UTF-8이 아닐 때 읽을 인코딩 (키 이름에는 쓰지 않는다)
    locale: Locale,
}

impl RedisSource {
    pub async fn connect(url: &str, locale: Locale) -> Result<Self> {
        super::install_crypto_provider();
        let client = Client::open(url)
            .map_err(|e| anyhow!("Redis URL을 해석할 수 없습니다: {}", redis_message(&e)))?;
        let label = label_for(client.get_connection_info());
        let config = ConnectionManagerConfig::new()
            .set_connection_timeout(Some(CONNECT_TIMEOUT))
            .set_response_timeout(Some(RESPONSE_TIMEOUT))
            // 재시도를 길게 하면 '연결 거부' 같은 실제 원인 대신 타임아웃만 보이게 된다.
            .set_number_of_retries(2)
            .set_max_delay(Duration::from_secs(1));
        let connect = async {
            let mut conn = ConnectionManager::new_with_config(client, config).await?;
            redis::cmd("PING").query_async::<Value>(&mut conn).await?;
            Ok::<_, RedisError>(conn)
        };
        let conn = match tokio::time::timeout(CONNECT_TIMEOUT, connect).await {
            Ok(Ok(conn)) => conn,
            Ok(Err(e)) => bail!("Redis 연결 실패 ({label}): {}", redis_message(&e)),
            Err(_) => bail!(
                "Redis 서버가 {}초 안에 응답하지 않습니다 ({label})",
                CONNECT_TIMEOUT.as_secs()
            ),
        };
        Ok(Self {
            conn,
            label,
            types: Mutex::new(HashMap::new()),
            locale,
        })
    }

    fn conn(&self) -> ConnectionManager {
        self.conn.clone()
    }

    fn types(&self) -> MutexGuard<'_, HashMap<String, String>> {
        // 캐시일 뿐이므로 다른 스레드가 패닉했더라도 그대로 쓴다.
        self.types.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn cached_type(&self, key: &str) -> Option<String> {
        self.types().get(key).cloned()
    }

    /// `TYPE`으로 타입을 조회하고 캐시를 갱신한다. 키가 없으면 `"none"`.
    async fn key_type(&self, key: &str) -> RedisResult<String> {
        let ty: String = redis::cmd("TYPE").arg(key).query_async(&mut self.conn()).await?;
        let mut types = self.types();
        if ty == "none" {
            types.remove(key);
        } else {
            types.insert(key.to_string(), ty.clone());
        }
        Ok(ty)
    }

    /// 타입에 맞는 읽기 명령으로 키의 앞부분을 가져온다.
    async fn fetch_typed(&self, key: &str, ty: &str, limit: usize) -> RedisResult<QueryResult> {
        // LRANGE 0 -1 처럼 전체를 읽어 버리지 않도록 최소 1개로 맞춘다.
        let limit = limit.max(1);
        let mut conn = self.conn();
        Ok(match ty {
            "none" => nil(),
            "string" => match redis::cmd("GET").arg(key).query_async(&mut conn).await? {
                Value::Nil => nil(),
                v => rows(&["value"], vec![vec![display(&v, &self.locale)]]),
            },
            "hash" => rows(
                &["field", "value"],
                self.scan_members("HSCAN", key, limit, 2).await?,
            ),
            "set" => rows(&["member"], self.scan_members("SSCAN", key, limit, 1).await?),
            "list" => {
                let items: Vec<Value> = redis::cmd("LRANGE")
                    .arg(key)
                    .arg(0)
                    .arg(limit - 1)
                    .query_async(&mut conn)
                    .await?;
                let data = items
                    .iter()
                    .enumerate()
                    .map(|(i, v)| vec![i.to_string(), display(v, &self.locale)])
                    .collect();
                rows(&["index", "value"], data)
            }
            "zset" => {
                let v: Value = redis::cmd("ZRANGE")
                    .arg(key)
                    .arg(0)
                    .arg(limit - 1)
                    .arg("WITHSCORES")
                    .query_async(&mut conn)
                    .await?;
                let data = pairs(&v, &self.locale)
                    .into_iter()
                    .map(|(m, s)| vec![m, s])
                    .collect();
                rows(&["member", "score"], data)
            }
            "stream" => {
                let entries: Vec<Value> = redis::cmd("XRANGE")
                    .arg(key)
                    .arg("-")
                    .arg("+")
                    .arg("COUNT")
                    .arg(limit)
                    .query_async(&mut conn)
                    .await?;
                rows(
                    &["id", "fields"],
                    entries.iter().map(|e| stream_entry(e, &self.locale)).collect(),
                )
            }
            other => QueryResult::Message(format!("{other} 타입은 아직 지원하지 않습니다")),
        })
    }

    /// `HSCAN`/`SSCAN`을 커서가 끝나거나 `limit`개를 채울 때까지 반복한다.
    /// `width`는 원소 하나를 이루는 값의 개수 (HSCAN은 field+value라서 2).
    async fn scan_members(
        &self,
        command: &str,
        key: &str,
        limit: usize,
        width: usize,
    ) -> RedisResult<Vec<Vec<String>>> {
        let mut conn = self.conn();
        let mut cursor: u64 = 0;
        // SCAN 계열은 같은 원소를 두 번 돌려줄 수 있다.
        let mut seen: HashSet<Vec<u8>> = HashSet::new();
        let mut out = Vec::new();
        loop {
            let (next, batch): (u64, Vec<Vec<u8>>) = redis::cmd(command)
                .arg(key)
                .arg(cursor)
                .arg("COUNT")
                .arg(SCAN_COUNT)
                .query_async(&mut conn)
                .await?;
            for chunk in batch.chunks(width) {
                if out.len() >= limit {
                    break;
                }
                if seen.insert(chunk[0].clone()) {
                    out.push(chunk.iter().map(|b| bytes_text(b, &self.locale)).collect());
                }
            }
            cursor = next;
            if cursor == 0 || out.len() >= limit {
                return Ok(out);
            }
        }
    }
}

#[async_trait]
impl DataSource for RedisSource {
    fn kind(&self) -> SourceKind {
        SourceKind::KeyValue
    }

    fn label(&self) -> String {
        self.label.clone()
    }

    async fn list_containers(&self) -> Result<Vec<String>> {
        let mut conn = self.conn();
        // KEYS는 서버 전체를 막으므로 쓰지 않는다. BTreeSet으로 중복 제거 + 정렬.
        let mut keys: BTreeSet<Vec<u8>> = BTreeSet::new();
        let mut cursor: u64 = 0;
        loop {
            let (next, batch): (u64, Vec<Vec<u8>>) = redis::cmd("SCAN")
                .arg(cursor)
                .arg("COUNT")
                .arg(SCAN_COUNT)
                .query_async(&mut conn)
                .await
                .map_err(redis_err)?;
            for key in batch {
                if keys.len() >= MAX_KEYS {
                    break;
                }
                keys.insert(key);
            }
            cursor = next;
            if cursor == 0 || keys.len() >= MAX_KEYS {
                break;
            }
        }

        let types: Vec<String> = if keys.is_empty() {
            Vec::new()
        } else {
            let mut pipe = redis::pipe();
            for key in &keys {
                pipe.cmd("TYPE").arg(key.as_slice());
            }
            pipe.query_async(&mut conn).await.map_err(redis_err)?
        };

        let mut cache = self.types();
        cache.clear();
        let mut names = Vec::with_capacity(keys.len());
        for (key, ty) in keys.iter().zip(types) {
            // SCAN과 TYPE 사이에 지워진 키는 뺀다.
            if ty == "none" {
                continue;
            }
            let name = String::from_utf8_lossy(key).into_owned();
            cache.insert(name.clone(), ty);
            names.push(name);
        }
        Ok(names)
    }

    async fn fetch(&self, container: &str, limit: usize) -> Result<QueryResult> {
        if let Some(ty) = self.cached_type(container) {
            match self.fetch_typed(container, &ty, limit).await {
                Ok(result) if !looks_missing(&result) => return Ok(result),
                // 캐시가 오래돼서 키가 지워졌거나 타입이 바뀌었을 수 있다. 아래에서 다시 확인한다.
                Ok(_) => {}
                Err(e) if e.code() == Some("WRONGTYPE") => {}
                Err(e) => return Err(redis_err(e)),
            }
        }
        let ty = self.key_type(container).await.map_err(redis_err)?;
        self.fetch_typed(container, &ty, limit).await.map_err(redis_err)
    }

    async fn execute(&self, _container: Option<&str>, query: &str) -> Result<QueryResult> {
        let tokens = tokenize(query)?;
        let Some((name, args)) = tokens.split_first() else {
            bail!("Redis 명령을 입력하세요 (예: HGETALL user:1)");
        };
        let name = std::str::from_utf8(name).map_err(|_| anyhow!("명령 이름이 올바르지 않습니다"))?;
        check_command(name)?;
        let mut cmd = redis::cmd(name);
        for arg in args {
            cmd.arg(arg.as_slice());
        }
        let value: Value = cmd.query_async(&mut self.conn()).await.map_err(redis_err)?;
        Ok(value_to_result(value, &self.locale))
    }

    fn default_query(&self, container: &str, limit: usize) -> String {
        default_query_for(self.cached_type(container).as_deref(), container, limit)
    }
}

/// `redis: host:port/db` 형태의 이름. URL의 비밀번호는 아예 쓰지 않는다.
fn label_for(info: &ConnectionInfo) -> String {
    let addr = match info.addr() {
        ConnectionAddr::Tcp(host, port) | ConnectionAddr::TcpTls { host, port, .. } => {
            // IPv6 주소는 포트와 구분되도록 대괄호로 감싼다.
            if host.contains(':') {
                format!("[{host}]:{port}")
            } else {
                format!("{host}:{port}")
            }
        }
        ConnectionAddr::Unix(path) => path.display().to_string(),
        other => format!("{other}"),
    };
    format!("redis: {addr}/{}", info.redis_settings().db())
}

/// 공유 연결의 상태를 바꾸거나 연결을 계속 붙잡는 명령은 막는다.
fn check_command(name: &str) -> Result<()> {
    match name.to_ascii_uppercase().as_str() {
        "SELECT" => {
            bail!("SELECT 대신 URL 끝에 DB 번호를 붙여 연결하세요 (예: redis://localhost:6379/2)")
        }
        upper @ ("SUBSCRIBE" | "PSUBSCRIBE" | "SSUBSCRIBE" | "MONITOR") => {
            bail!("{upper} 명령은 연결을 계속 점유하므로 지원하지 않습니다")
        }
        _ => Ok(()),
    }
}

/// 캐시된 타입에 맞는 읽기 명령. 타입을 모르면 `TYPE key`.
fn default_query_for(ty: Option<&str>, key: &str, limit: usize) -> String {
    let limit = limit.max(1);
    let key = quote_arg(key);
    match ty {
        Some("string") => format!("GET {key}"),
        Some("hash") => format!("HGETALL {key}"),
        Some("list") => format!("LRANGE {key} 0 {}", limit - 1),
        Some("set") => format!("SMEMBERS {key}"),
        Some("zset") => format!("ZRANGE {key} 0 {} WITHSCORES", limit - 1),
        Some("stream") => format!("XRANGE {key} - + COUNT {limit}"),
        _ => format!("TYPE {key}"),
    }
}

/// `tokenize`로 다시 읽었을 때 같은 값이 되도록 필요하면 큰따옴표로 감싼다.
fn quote_arg(arg: &str) -> String {
    let needs_quote = arg.is_empty()
        || arg
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '\\'));
    if !needs_quote {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    for c in arg.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if c.is_ascii_control() => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// redis-cli 비슷한 명령줄을 인자 목록으로 나눈다.
///
/// - 공백으로 구분
/// - `"..."` 안에서는 `\n`, `\t`, `\r`, `\\`, `\"`, `\xHH` 이스케이프를 해석한다
///   (그 밖의 `\x`는 셸처럼 백슬래시째 그대로 둔다)
/// - `'...'` 안은 그대로
/// - `a"b c"d`처럼 붙어 있으면 하나의 인자가 된다
///
/// `\xHH`로 UTF-8이 아닌 바이트도 만들 수 있으므로 인자는 바이트열이다.
fn tokenize(line: &str) -> Result<Vec<Vec<u8>>> {
    let mut tokens = Vec::new();
    let mut chars = line.chars().peekable();
    loop {
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
        if chars.peek().is_none() {
            return Ok(tokens);
        }
        // 여기까지 왔으면 빈 문자열(`""`)이라도 인자 하나다.
        let mut token = Vec::new();
        while let Some(c) = chars.next_if(|c| !c.is_whitespace()) {
            match c {
                '"' => read_double_quoted(&mut chars, &mut token)?,
                '\'' => loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => push_char(&mut token, c),
                        None => bail!("작은따옴표(')가 닫히지 않았습니다"),
                    }
                },
                c => push_char(&mut token, c),
            }
        }
        tokens.push(token);
    }
}

fn read_double_quoted(chars: &mut Peekable<Chars>, token: &mut Vec<u8>) -> Result<()> {
    const UNTERMINATED: &str = "큰따옴표(\")가 닫히지 않았습니다";
    loop {
        match chars.next().ok_or_else(|| anyhow!(UNTERMINATED))? {
            '"' => return Ok(()),
            '\\' => match chars.next().ok_or_else(|| anyhow!(UNTERMINATED))? {
                'n' => token.push(b'\n'),
                't' => token.push(b'\t'),
                'r' => token.push(b'\r'),
                '\\' => token.push(b'\\'),
                '"' => token.push(b'"'),
                'x' => {
                    let hi = chars.next().and_then(|c| c.to_digit(16));
                    let lo = chars.next().and_then(|c| c.to_digit(16));
                    match (hi, lo) {
                        (Some(hi), Some(lo)) => token.push((hi * 16 + lo) as u8),
                        _ => bail!("\\x 뒤에는 16진수 두 자리가 와야 합니다 (예: \\x41)"),
                    }
                }
                other => {
                    token.push(b'\\');
                    push_char(token, other);
                }
            },
            c => push_char(token, c),
        }
    }
}

fn push_char(buf: &mut Vec<u8>, c: char) {
    buf.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
}

/// redis-rs 오류를 Redis가 보낸 그대로의 메시지로 (`WRONGTYPE Operation against ...`).
fn redis_message(e: &RedisError) -> String {
    match (e.code(), e.detail()) {
        (Some(code), Some(detail)) => format!("{code} {detail}"),
        (Some(code), None) => code.to_string(),
        _ => e.to_string(),
    }
}

fn redis_err(e: RedisError) -> anyhow::Error {
    anyhow!(redis_message(&e))
}

fn server_error_text(e: &ServerError) -> String {
    match e.details() {
        Some(detail) => format!("(error) {} {detail}", e.code()),
        None => format!("(error) {}", e.code()),
    }
}

fn nil() -> QueryResult {
    QueryResult::Message("(nil)".to_string())
}

fn rows(columns: &[&str], rows: Vec<Vec<String>>) -> QueryResult {
    QueryResult::Rows {
        columns: columns.iter().map(|c| c.to_string()).collect(),
        rows,
    }
}

/// 캐시된 타입으로 읽었는데 비어 있으면 키가 사라졌을 가능성이 있다.
/// (Redis는 빈 hash/list/set/zset을 남겨 두지 않는다. 빈 stream은 있을 수 있어서 다시 확인한다.)
fn looks_missing(result: &QueryResult) -> bool {
    match result {
        QueryResult::Rows { rows, .. } => rows.is_empty(),
        QueryResult::Message(m) => m == "(nil)",
        _ => false,
    }
}

/// UTF-8이면 그대로, 아니면 설정한 인코딩으로 읽어 보고, 안 되면 `<binary N bytes>`.
fn bytes_text(bytes: &[u8], l: &Locale) -> String {
    l.text(bytes)
}

/// 값 하나를 한 줄짜리 텍스트로 (중첩 배열은 `[a, b, [c]]`).
fn display(value: &Value, l: &Locale) -> String {
    let join = |items: &[Value]| items.iter().map(|v| display(v, l)).collect::<Vec<_>>().join(", ");
    match value {
        Value::Nil => "(nil)".to_string(),
        Value::Int(n) => n.to_string(),
        Value::BulkString(bytes) => bytes_text(bytes, l),
        Value::SimpleString(s) => s.clone(),
        Value::Okay => "OK".to_string(),
        Value::Array(items) | Value::Set(items) | Value::Push { data: items, .. } => {
            format!("[{}]", join(items))
        }
        Value::Map(entries) => {
            let body = entries
                .iter()
                .map(|(k, v)| format!("{}: {}", display(k, l), display(v, l)))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{{{body}}}")
        }
        Value::Attribute { data, .. } => display(data, l),
        Value::Double(d) => d.to_string(),
        Value::Boolean(b) => b.to_string(),
        Value::VerbatimString { text, .. } => text.clone(),
        // num-bigint 기능을 끄면 BigNumber는 숫자 문자열의 바이트열이다.
        Value::BigNumber(digits) => String::from_utf8_lossy(digits).into_owned(),
        Value::ServerError(e) => server_error_text(e),
        other => format!("{other:?}"),
    }
}

/// `execute` 결과를 화면용으로 바꾼다. 표기는 redis-cli를 따른다.
fn value_to_result(value: Value, l: &Locale) -> QueryResult {
    match value {
        Value::Nil => nil(),
        Value::Int(n) => QueryResult::Message(format!("(integer) {n}")),
        Value::Okay => QueryResult::Message("OK".to_string()),
        Value::SimpleString(s) => QueryResult::Message(s),
        Value::BulkString(bytes) => rows(&["value"], vec![vec![bytes_text(&bytes, l)]]),
        Value::Array(items) | Value::Set(items) | Value::Push { data: items, .. } => {
            let data = items
                .iter()
                .enumerate()
                .map(|(i, v)| vec![(i + 1).to_string(), display(v, l)])
                .collect();
            rows(&["#", "value"], data)
        }
        Value::Map(entries) => {
            let data = entries
                .iter()
                .map(|(k, v)| vec![display(k, l), display(v, l)])
                .collect();
            rows(&["key", "value"], data)
        }
        Value::Attribute { data, .. } => value_to_result(*data, l),
        Value::Double(d) => QueryResult::Message(format!("(double) {d}")),
        Value::Boolean(b) => QueryResult::Message(format!("({b})")),
        Value::BigNumber(digits) => {
            QueryResult::Message(format!("(big number) {}", String::from_utf8_lossy(&digits)))
        }
        Value::VerbatimString { text, .. } => QueryResult::Message(text),
        other => QueryResult::Message(display(&other, l)),
    }
}

/// `[k, v, k, v]`(RESP2), `[[k, v], [k, v]]`(RESP3 WITHSCORES), Map 모두 (k, v) 쌍으로.
fn pairs(value: &Value, l: &Locale) -> Vec<(String, String)> {
    match value {
        Value::Map(entries) => entries
            .iter()
            .map(|(k, v)| (display(k, l), display(v, l)))
            .collect(),
        Value::Array(items) => {
            let nested =
                !items.is_empty() && items.iter().all(|i| matches!(i, Value::Array(p) if p.len() == 2));
            if nested {
                items
                    .iter()
                    .filter_map(|i| match i {
                        Value::Array(p) => Some((display(&p[0], l), display(&p[1], l))),
                        _ => None,
                    })
                    .collect()
            } else {
                items
                    .chunks(2)
                    .map(|c| {
                        (
                            display(&c[0], l),
                            c.get(1).map(|v| display(v, l)).unwrap_or_default(),
                        )
                    })
                    .collect()
            }
        }
        _ => Vec::new(),
    }
}

/// XRANGE 항목 `[id, [k, v, ...]]` → `[id, "k=v k=v"]`
fn stream_entry(entry: &Value, l: &Locale) -> Vec<String> {
    match entry {
        Value::Array(parts) if parts.len() == 2 => {
            let fields = pairs(&parts[1], l)
                .into_iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(" ");
            vec![display(&parts[0], l), fields]
        }
        other => vec![display(other, l), String::new()],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use redis::{PushKind, VerbatimFormat};
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::{TcpListener, TcpStream},
    };

    #[test]
    fn non_utf8_values_use_configured_encoding() {
        let (euc, _, _) = encoding_rs::EUC_KR.encode("한글");
        let v = Value::BulkString(euc.into_owned());
        assert_eq!(display(&v), "<binary 4 bytes>");
        assert_eq!(super::display(&v, &Locale::new("cp949", "UTC").unwrap()), "한글");
    }

    // 테스트에서는 기본 설정(UTF-8)으로 부른다. glob import보다 이 정의가 우선한다.
    fn display(v: &Value) -> String {
        super::display(v, &Locale::default())
    }

    fn value_to_result(v: Value) -> QueryResult {
        super::value_to_result(v, &Locale::default())
    }

    fn toks(line: &str) -> Vec<Vec<u8>> {
        tokenize(line).unwrap()
    }

    fn b(s: &str) -> Vec<u8> {
        s.as_bytes().to_vec()
    }

    fn bulk(s: &str) -> Value {
        Value::BulkString(b(s))
    }

    #[test]
    fn tokenizes_plain_words() {
        assert_eq!(toks("  HGETALL   user:1 "), vec![b("HGETALL"), b("user:1")]);
        assert!(toks("   ").is_empty());
        assert!(toks("").is_empty());
    }

    #[test]
    fn tokenizes_quotes() {
        assert_eq!(toks(r#"SET "a b" 'c d'"#), vec![b("SET"), b("a b"), b("c d")]);
        // 빈 따옴표도 인자 하나
        assert_eq!(toks(r#"SET k """#), vec![b("SET"), b("k"), b("")]);
        assert_eq!(toks("SET k ''"), vec![b("SET"), b("k"), b("")]);
        // 붙어 있는 조각은 하나로 합친다
        assert_eq!(toks(r#"a"b c"'d e'f"#), vec![b("ab cd ef")]);
        // 작은따옴표 안은 이스케이프를 해석하지 않는다
        assert_eq!(toks(r"'a\nb'"), vec![b(r"a\nb")]);
        assert_eq!(toks(r#"'say "hi"'"#), vec![b(r#"say "hi""#)]);
        assert_eq!(toks("\"한글 키\""), vec![b("한글 키")]);
    }

    #[test]
    fn tokenizes_escapes() {
        assert_eq!(toks(r#""a\nb\tc\rd""#), vec![b("a\nb\tc\rd")]);
        assert_eq!(toks(r#""q\"q\\""#), vec![b("q\"q\\")]);
        assert_eq!(toks(r#""\x41\xff\x00""#), vec![vec![b'A', 0xff, 0x00]]);
        // 모르는 이스케이프와 따옴표 밖 백슬래시는 그대로
        assert_eq!(toks(r#""\d+""#), vec![b(r"\d+")]);
        assert_eq!(toks(r"a\b"), vec![b(r"a\b")]);
    }

    #[test]
    fn tokenizer_errors() {
        assert!(
            tokenize(r#"GET "abc"#)
                .unwrap_err()
                .to_string()
                .contains("큰따옴표")
        );
        assert!(
            tokenize("GET 'abc")
                .unwrap_err()
                .to_string()
                .contains("작은따옴표")
        );
        assert!(tokenize(r#"GET "abc\"#).is_err());
        assert!(
            tokenize(r#"GET "\xZZ""#)
                .unwrap_err()
                .to_string()
                .contains("16진수")
        );
        assert!(tokenize(r#"GET "\x4""#).is_err());
    }

    #[test]
    fn default_query_round_trips_keys() {
        let keys = [
            "user:1",
            "",
            "with space",
            "tab\there",
            "new\nline",
            "q\"uote",
            "s'ingle",
            "back\\slash",
            "bell\u{7}",
            "한글 키",
            "  ",
        ];
        for key in keys {
            for ty in [
                None,
                Some("string"),
                Some("hash"),
                Some("list"),
                Some("set"),
                Some("zset"),
                Some("stream"),
            ] {
                let query = default_query_for(ty, key, 50);
                let tokens = tokenize(&query).unwrap();
                assert_eq!(tokens[1], key.as_bytes(), "{query}");
            }
        }
        assert_eq!(quote_arg("user:1"), "user:1");
        assert_eq!(quote_arg("a b"), "\"a b\"");
    }

    #[test]
    fn default_query_per_type() {
        assert_eq!(default_query_for(Some("string"), "k", 100), "GET k");
        assert_eq!(default_query_for(Some("hash"), "k", 100), "HGETALL k");
        assert_eq!(default_query_for(Some("list"), "k", 100), "LRANGE k 0 99");
        assert_eq!(default_query_for(Some("set"), "k", 100), "SMEMBERS k");
        assert_eq!(
            default_query_for(Some("zset"), "k", 100),
            "ZRANGE k 0 99 WITHSCORES"
        );
        assert_eq!(
            default_query_for(Some("stream"), "k", 100),
            "XRANGE k - + COUNT 100"
        );
        assert_eq!(default_query_for(Some("ReJSON-RL"), "k", 100), "TYPE k");
        assert_eq!(default_query_for(None, "a b", 100), "TYPE \"a b\"");
        // limit 0이어도 LRANGE k 0 -1(전체)이 되지 않는다
        assert_eq!(default_query_for(Some("list"), "k", 0), "LRANGE k 0 0");
    }

    #[test]
    fn label_hides_password() {
        let label = |url: &str| label_for(Client::open(url).unwrap().get_connection_info());
        let l = label("redis://admin:s3cr3t@cache.internal:6380/2");
        assert_eq!(l, "redis: cache.internal:6380/2");
        assert!(!l.contains("s3cr3t") && !l.contains("admin"));
        assert_eq!(label("redis://:onlypass@localhost"), "redis: localhost:6379/0");
        assert_eq!(
            label("rediss://u:pw@secure.example.com:6390/1"),
            "redis: secure.example.com:6390/1"
        );
        assert_eq!(label("redis://[::1]:6379/3"), "redis: [::1]:6379/3");
    }

    fn message(r: QueryResult) -> String {
        match r {
            QueryResult::Message(m) => m,
            other => panic!("expected message, got {other:?}"),
        }
    }

    fn table(r: QueryResult) -> (Vec<String>, Vec<Vec<String>>) {
        match r {
            QueryResult::Rows { columns, rows } => (columns, rows),
            other => panic!("expected rows, got {other:?}"),
        }
    }

    #[test]
    fn converts_scalar_values() {
        assert_eq!(message(value_to_result(Value::Nil)), "(nil)");
        assert_eq!(message(value_to_result(Value::Int(-3))), "(integer) -3");
        assert_eq!(message(value_to_result(Value::Okay)), "OK");
        assert_eq!(
            message(value_to_result(Value::SimpleString("PONG".into()))),
            "PONG"
        );
        assert_eq!(message(value_to_result(Value::Double(1.5))), "(double) 1.5");
        assert_eq!(message(value_to_result(Value::Boolean(true))), "(true)");
        assert_eq!(
            message(value_to_result(Value::BigNumber(b(
                "123456789012345678901234567890"
            )))),
            "(big number) 123456789012345678901234567890"
        );
        assert_eq!(
            message(value_to_result(Value::VerbatimString {
                format: VerbatimFormat::Text,
                text: "# Server\nredis_version:7".into(),
            })),
            "# Server\nredis_version:7"
        );
    }

    #[test]
    fn converts_bulk_strings() {
        let (columns, rows) = table(value_to_result(bulk("hello")));
        assert_eq!(columns, vec!["value"]);
        assert_eq!(rows, vec![vec!["hello"]]);
        let (_, rows) = table(value_to_result(Value::BulkString(vec![0xff, 0xfe, 0x00])));
        assert_eq!(rows, vec![vec!["<binary 3 bytes>"]]);
    }

    #[test]
    fn converts_arrays_and_maps() {
        let arr = Value::Array(vec![
            bulk("a"),
            Value::Nil,
            Value::Int(7),
            Value::Array(vec![bulk("b"), Value::Array(vec![bulk("c")])]),
        ]);
        let (columns, rows) = table(value_to_result(arr));
        assert_eq!(columns, vec!["#", "value"]);
        assert_eq!(
            rows,
            vec![
                vec!["1", "a"],
                vec!["2", "(nil)"],
                vec!["3", "7"],
                vec!["4", "[b, [c]]"]
            ]
        );

        let (_, rows) = table(value_to_result(Value::Set(vec![bulk("x")])));
        assert_eq!(rows, vec![vec!["1", "x"]]);
        let (_, rows) = table(value_to_result(Value::Array(vec![])));
        assert!(rows.is_empty());

        let map = Value::Map(vec![
            (bulk("name"), bulk("kim")),
            (bulk("tags"), Value::Set(vec![bulk("a"), bulk("b")])),
            (bulk("meta"), Value::Map(vec![(bulk("k"), Value::Double(0.5))])),
        ]);
        let (columns, rows) = table(value_to_result(map));
        assert_eq!(columns, vec!["key", "value"]);
        assert_eq!(
            rows,
            vec![
                vec!["name", "kim"],
                vec!["tags", "[a, b]"],
                vec!["meta", "{k: 0.5}"]
            ]
        );
    }

    #[test]
    fn converts_wrapped_values() {
        let attr = Value::Attribute {
            data: Box::new(Value::Int(1)),
            attributes: vec![(bulk("ttl"), Value::Int(3))],
        };
        assert_eq!(message(value_to_result(attr)), "(integer) 1");
        let push = Value::Push {
            kind: PushKind::Message,
            data: vec![bulk("ch"), bulk("hi")],
        };
        assert_eq!(
            table(value_to_result(push)).1,
            vec![vec!["1", "ch"], vec!["2", "hi"]]
        );
        let nested = Value::Array(vec![
            Value::Boolean(false),
            Value::Okay,
            Value::SimpleString("QUEUED".into()),
            Value::BulkString(vec![0xc3]),
        ]);
        assert_eq!(display(&nested), "[false, OK, QUEUED, <binary 1 bytes>]");
    }

    #[test]
    fn pairs_handle_resp2_and_resp3() {
        let flat = Value::Array(vec![bulk("a"), bulk("1"), bulk("b"), bulk("2.5")]);
        let nested = Value::Array(vec![
            Value::Array(vec![bulk("a"), Value::Double(1.0)]),
            Value::Array(vec![bulk("b"), Value::Double(2.5)]),
        ]);
        let expected = vec![
            ("a".to_string(), "1".to_string()),
            ("b".to_string(), "2.5".to_string()),
        ];
        assert_eq!(super::pairs(&flat, &Locale::default()), expected);
        assert_eq!(super::pairs(&nested, &Locale::default()), expected);
        let entry = Value::Array(vec![
            bulk("1-0"),
            Value::Array(vec![bulk("temp"), bulk("21"), bulk("room"), bulk("a")]),
        ]);
        assert_eq!(
            super::stream_entry(&entry, &Locale::default()),
            vec!["1-0", "temp=21 room=a"]
        );
    }

    #[test]
    fn rejects_connection_state_commands() {
        assert!(check_command("select").is_err());
        assert!(check_command("SUBSCRIBE").is_err());
        assert!(check_command("hgetall").is_ok());
    }

    // ── 가짜 RESP2 서버: 실제 Redis 없이 연결/파이프라인/변환 경로를 확인한다 ──

    fn resp_bulk(s: &str) -> String {
        format!("${}\r\n{s}\r\n", s.len())
    }

    fn resp_array(items: &[String]) -> String {
        format!("*{}\r\n{}", items.len(), items.concat())
    }

    fn resp_strs(items: &[&str]) -> String {
        resp_array(&items.iter().map(|s| resp_bulk(s)).collect::<Vec<_>>())
    }

    fn fake_reply(args: &[String]) -> String {
        // 실제 Redis처럼 명령 이름은 대소문자를 가리지 않는다.
        let mut args = args.to_vec();
        args[0] = args[0].to_ascii_uppercase();
        let line = args.join(" ");
        match line.as_str() {
            "PING" => "+PONG\r\n".into(),
            l if l.starts_with("CLIENT ") => "+OK\r\n".into(),
            // 두 페이지에 걸쳐 키를 주고, 중복도 섞는다.
            "SCAN 0 COUNT 500" => resp_array(&[resp_bulk("7"), resp_strs(&["user:1", "list:a", "doc"])]),
            "SCAN 7 COUNT 500" => resp_array(&[resp_bulk("0"), resp_strs(&["user:1", "str key", "gone"])]),
            "TYPE user:1" => "+hash\r\n".into(),
            "TYPE list:a" => "+list\r\n".into(),
            "TYPE str key" => "+string\r\n".into(),
            "TYPE doc" => "+ReJSON-RL\r\n".into(),
            "TYPE gone" | "TYPE missing" => "+none\r\n".into(),
            "HSCAN user:1 0 COUNT 500" => resp_array(&[
                resp_bulk("0"),
                resp_strs(&["name", "kim", "age", "30", "name", "kim"]),
            ]),
            "LRANGE list:a 0 1" => resp_strs(&["x", "y"]),
            "GET str key" => resp_bulk("hello"),
            "HGET user:1 name" => resp_bulk("kim"),
            "INCR n" => ":1\r\n".into(),
            "HGET str key f" => {
                "-WRONGTYPE Operation against a key holding the wrong kind of value\r\n".into()
            }
            _ => format!("-ERR unknown command '{}'\r\n", args[0]),
        }
    }

    async fn read_command(reader: &mut BufReader<TcpStream>) -> Option<Vec<String>> {
        let mut line = String::new();
        reader.read_line(&mut line).await.ok()?;
        let n: usize = line.trim().strip_prefix('*')?.parse().ok()?;
        let mut args = Vec::with_capacity(n);
        for _ in 0..n {
            line.clear();
            reader.read_line(&mut line).await.ok()?;
            let len: usize = line.trim().strip_prefix('$')?.parse().ok()?;
            let mut buf = vec![0; len + 2];
            reader.read_exact(&mut buf).await.ok()?;
            buf.truncate(len);
            args.push(String::from_utf8(buf).ok()?);
        }
        Some(args)
    }

    async fn fake_server() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut reader = BufReader::new(socket);
                    while let Some(args) = read_command(&mut reader).await {
                        let reply = fake_reply(&args);
                        if reader.get_mut().write_all(reply.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        port
    }

    #[tokio::test]
    async fn browses_fake_server() {
        let port = fake_server().await;
        let src = RedisSource::connect(&format!("redis://127.0.0.1:{port}/0"), Locale::default())
            .await
            .unwrap();
        assert_eq!(src.kind(), SourceKind::KeyValue);
        assert_eq!(src.label(), format!("redis: 127.0.0.1:{port}/0"));

        // 정렬 + 중복 제거, TYPE이 none인 키는 빠진다
        assert_eq!(
            src.list_containers().await.unwrap(),
            vec!["doc", "list:a", "str key", "user:1"]
        );
        assert_eq!(src.default_query("str key", 10), "GET \"str key\"");
        assert_eq!(src.default_query("user:1", 10), "HGETALL user:1");

        let (columns, rows) = table(src.fetch("user:1", 10).await.unwrap());
        assert_eq!(columns, vec!["field", "value"]);
        assert_eq!(rows, vec![vec!["name", "kim"], vec!["age", "30"]]);
        let (_, rows) = table(src.fetch("user:1", 1).await.unwrap());
        assert_eq!(rows.len(), 1);
        let (columns, rows) = table(src.fetch("list:a", 2).await.unwrap());
        assert_eq!(columns, vec!["index", "value"]);
        assert_eq!(rows, vec![vec!["0", "x"], vec!["1", "y"]]);
        assert_eq!(
            table(src.fetch("str key", 10).await.unwrap()).1,
            vec![vec!["hello"]]
        );
        assert_eq!(
            message(src.fetch("doc", 10).await.unwrap()),
            "ReJSON-RL 타입은 아직 지원하지 않습니다"
        );
        assert_eq!(message(src.fetch("missing", 10).await.unwrap()), "(nil)");

        assert_eq!(
            table(src.execute(None, "hget user:1 name").await.unwrap()).1,
            vec![vec!["kim"]]
        );
        assert_eq!(message(src.execute(None, "INCR n").await.unwrap()), "(integer) 1");
        let err = src
            .execute(None, "HGET 'str key' f")
            .await
            .unwrap_err()
            .to_string();
        assert!(err.starts_with("WRONGTYPE Operation"), "{err}");
        let err = src.execute(None, "NOPE").await.unwrap_err().to_string();
        assert!(err.starts_with("ERR unknown command"), "{err}");
        let err = src.execute(None, "  ").await.unwrap_err().to_string();
        assert!(err.contains("HGETALL user:1"), "{err}");
    }

    #[tokio::test]
    async fn fails_fast_when_nothing_listens() {
        let port = {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            listener.local_addr().unwrap().port()
        };
        let started = std::time::Instant::now();
        let err = RedisSource::connect(&format!("redis://127.0.0.1:{port}"), Locale::default())
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("Redis"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(6));
    }

    #[tokio::test]
    async fn times_out_when_server_is_silent() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        // 연결은 받지만 아무 응답도 하지 않는다.
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                held.push(socket);
            }
        });
        let started = std::time::Instant::now();
        let err = RedisSource::connect(&format!("redis://127.0.0.1:{port}"), Locale::default())
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("5초"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(7));
    }

    #[tokio::test]
    async fn rediss_attempts_tls_handshake() {
        // TLS 설정(rustls 암호 공급자 포함)이 패닉 없이 만들어지는지만 본다.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                drop(socket);
            }
        });
        let err = RedisSource::connect(&format!("rediss://127.0.0.1:{port}"), Locale::default())
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("Redis"), "{err}");
    }

    // ── 실제 Redis 대상 테스트 (CI에서 POLYDB_TEST_REDIS_URL을 설정했을 때만) ──

    #[tokio::test]
    async fn live_redis() {
        let Ok(url) = std::env::var("POLYDB_TEST_REDIS_URL") else {
            return;
        };
        let src = RedisSource::connect(&url, Locale::default()).await.unwrap();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let prefix = format!("polydb_test:{}:{nanos}:", std::process::id());
        let keys: Vec<String> = ["str", "hash", "list", "set", "zset", "stream", "bin", "sp ace"]
            .iter()
            .map(|k| format!("{prefix}{k}"))
            .collect();

        use futures::FutureExt;
        let outcome = std::panic::AssertUnwindSafe(live_redis_body(&src, &prefix))
            .catch_unwind()
            .await;

        // 성공/실패와 상관없이 만든 키는 지운다.
        let mut del = redis::cmd("DEL");
        for key in &keys {
            del.arg(key);
        }
        del.query_async::<Value>(&mut src.conn()).await.unwrap();
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
    }

    async fn live_redis_body(src: &RedisSource, prefix: &str) {
        let k = |name: &str| format!("{prefix}{name}");
        let q = |name: &str| quote_arg(&k(name));
        let run = |cmd: String| async move { src.execute(None, &cmd).await.unwrap() };

        assert_eq!(
            message(run(format!("SET {} \"hello world\"", q("str"))).await),
            "OK"
        );
        assert_eq!(
            message(run(format!("HSET {} name kim age 30", q("hash"))).await),
            "(integer) 2"
        );
        run(format!("RPUSH {} a b c", q("list"))).await;
        run(format!("SADD {} x y", q("set"))).await;
        run(format!("ZADD {} 1 one 2.5 two", q("zset"))).await;
        run(format!("XADD {} 1-1 temp 21 room a", q("stream"))).await;
        run(format!("SET {} \"\\xff\\xfe\"", q("bin"))).await;
        run(format!("SET {} 'v'", q("sp ace"))).await;

        let names = src.list_containers().await.unwrap();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted);
        if names.len() < MAX_KEYS {
            for name in ["str", "hash", "list", "set", "zset", "stream", "bin", "sp ace"] {
                assert!(names.contains(&k(name)), "{name} missing from {names:?}");
            }
            assert_eq!(
                src.default_query(&k("list"), 10),
                format!("LRANGE {} 0 9", q("list"))
            );
            assert_eq!(
                src.default_query(&k("sp ace"), 10),
                format!("GET {}", q("sp ace"))
            );
        }

        assert_eq!(
            table(src.fetch(&k("str"), 10).await.unwrap()).1,
            vec![vec!["hello world"]]
        );
        assert_eq!(
            table(src.fetch(&k("bin"), 10).await.unwrap()).1,
            vec![vec!["<binary 2 bytes>"]]
        );
        let (columns, mut rows) = table(src.fetch(&k("hash"), 10).await.unwrap());
        rows.sort();
        assert_eq!(columns, vec!["field", "value"]);
        assert_eq!(rows, vec![vec!["age", "30"], vec!["name", "kim"]]);
        assert_eq!(table(src.fetch(&k("hash"), 1).await.unwrap()).1.len(), 1);
        assert_eq!(
            table(src.fetch(&k("list"), 2).await.unwrap()).1,
            vec![vec!["0", "a"], vec!["1", "b"]]
        );
        let (_, mut rows) = table(src.fetch(&k("set"), 10).await.unwrap());
        rows.sort();
        assert_eq!(rows, vec![vec!["x"], vec!["y"]]);
        assert_eq!(
            table(src.fetch(&k("zset"), 10).await.unwrap()).1,
            vec![vec!["one", "1"], vec!["two", "2.5"]]
        );
        assert_eq!(
            table(src.fetch(&k("stream"), 10).await.unwrap()),
            (
                vec!["id".to_string(), "fields".to_string()],
                vec![vec!["1-1".to_string(), "temp=21 room=a".to_string()]]
            )
        );
        assert_eq!(message(src.fetch(&k("nope"), 10).await.unwrap()), "(nil)");

        // 캐시된 타입이 낡아도 다시 확인해서 읽는다 (list → string).
        run(format!("DEL {}", q("list"))).await;
        assert_eq!(message(src.fetch(&k("list"), 10).await.unwrap()), "(nil)");
        run(format!("SET {} now-a-string", q("list"))).await;
        assert_eq!(
            table(src.fetch(&k("list"), 10).await.unwrap()).1,
            vec![vec!["now-a-string"]]
        );
        run(format!("DEL {}", q("set"))).await;
        run(format!("HSET {} f v", q("set"))).await;
        assert_eq!(
            table(src.fetch(&k("set"), 10).await.unwrap()).1,
            vec![vec!["f", "v"]]
        );

        // execute 결과 변환
        assert_eq!(message(run("PING".into()).await), "PONG");
        assert_eq!(message(run(format!("EXISTS {}", q("str"))).await), "(integer) 1");
        assert_eq!(message(run(format!("GET {}", q("nope"))).await), "(nil)");
        assert_eq!(
            table(run(format!("ZRANGE {} 0 -1", q("zset"))).await).1,
            vec![vec!["1", "one"], vec!["2", "two"]]
        );
        let (_, rows) = table(run(format!("XRANGE {} - +", q("stream"))).await);
        assert_eq!(rows, vec![vec!["1", "[1-1, [temp, 21, room, a]]"]]);
        let err = src
            .execute(None, &format!("LPUSH {} x", q("str")))
            .await
            .unwrap_err();
        assert!(err.to_string().starts_with("WRONGTYPE"), "{err}");
        let err = src.execute(None, "NOSUCHCOMMAND").await.unwrap_err();
        assert!(err.to_string().starts_with("ERR unknown command"), "{err}");
        assert!(src.execute(None, "").await.is_err());
    }
}
