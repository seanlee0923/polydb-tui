//! Microsoft SQL Server 소스 (tiberius + rustls).
//!
//! 연결 문자열 형식:
//! `mssql://user:password@host:1433/database?trust_cert=true`
//! (`sqlserver://` 스킴도 같다. 사용자 이름/비밀번호는 퍼센트 인코딩 가능)

use std::fmt;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use async_trait::async_trait;
use futures::TryStreamExt;
use percent_encoding::percent_decode_str;
use tiberius::numeric::Numeric;
use tiberius::time::chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime};
use tiberius::{AuthMethod, Client, ColumnData, Config, FromSql, QueryItem};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

use super::{DataSource, QueryResult, SourceKind};

/// 한 번의 쿼리에서 가져올 최대 행 수 (너무 큰 결과로 UI가 멈추지 않도록)
const MAX_ROWS: usize = 1000;

/// 포트를 생략했을 때 쓰는 SQL Server 기본 포트
const DEFAULT_PORT: u16 = 1433;

/// TCP 연결 + TLS + 로그인 전체에 걸리는 제한 시간
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// 스키마를 생략한 테이블 이름에 붙이는 기본 스키마
const DEFAULT_SCHEMA: &str = "dbo";

const NULL: &str = "NULL";

type MssqlClient = Client<Compat<TcpStream>>;

/// URL에서 뽑아낸 연결 정보. tiberius `Config`를 만들기 전 단계라서
/// 서버 없이도 단위 테스트할 수 있다.
#[derive(Clone, PartialEq, Eq)]
struct ConnInfo {
    host: String,
    port: u16,
    /// `None`이면 로그인 계정의 기본 데이터베이스를 쓴다.
    database: Option<String>,
    user: String,
    password: String,
    trust_cert: bool,
}

// 비밀번호가 로그나 패닉 메시지에 찍히지 않도록 Debug를 직접 구현한다.
impl fmt::Debug for ConnInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnInfo")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("database", &self.database)
            .field("user", &self.user)
            .field("password", &"<redacted>")
            .field("trust_cert", &self.trust_cert)
            .finish()
    }
}

impl ConnInfo {
    /// `mssql://user:password@host:port/database?trust_cert=true` 형식을 파싱한다.
    fn parse(target: &str) -> Result<Self> {
        let url =
            url::Url::parse(target).map_err(|e| anyhow!("SQL Server URL 형식이 잘못되었습니다: {e}"))?;
        if !matches!(url.scheme(), "mssql" | "sqlserver") {
            bail!(
                "지원하지 않는 스킴입니다: {} (mssql:// 또는 sqlserver://)",
                url.scheme()
            );
        }

        let host = url
            .host_str()
            .filter(|h| !h.is_empty())
            .ok_or_else(|| {
                anyhow!("SQL Server URL에 호스트가 필요합니다 (예: mssql://sa:pw@localhost:1433/mydb)")
            })?
            .to_string();
        let port = url.port().unwrap_or(DEFAULT_PORT);

        let user = decode(url.username())?;
        if user.is_empty() {
            bail!("SQL Server URL에 사용자 이름이 필요합니다 (예: mssql://sa:pw@localhost/mydb)");
        }
        let password = decode(url.password().unwrap_or(""))?;

        // 경로의 첫 '/' 뒤가 데이터베이스 이름. 비어 있으면 서버 기본값을 쓴다.
        let database = decode(url.path().trim_start_matches('/'))?;
        if database.contains('/') {
            bail!("데이터베이스 이름에 '/'를 쓸 수 없습니다 (필요하면 %2F로 인코딩하세요)");
        }
        let database = (!database.is_empty()).then_some(database);

        let mut trust_cert = false;
        for (key, value) in url.query_pairs() {
            match key.as_ref() {
                "trust_cert" => trust_cert = parse_bool(&key, &value)?,
                other => bail!("알 수 없는 URL 옵션입니다: {other} (지원: trust_cert)"),
            }
        }

        Ok(Self {
            host,
            port,
            database,
            user,
            password,
            trust_cert,
        })
    }

    fn to_config(&self) -> Config {
        let mut config = Config::new();
        config.host(&self.host);
        config.port(self.port);
        if let Some(db) = &self.database {
            config.database(db);
        }
        config.authentication(AuthMethod::sql_server(&self.user, &self.password));
        if self.trust_cert {
            // 자체 서명 인증서(로컬 개발용 SQL Server 등)를 그대로 받아들인다.
            config.trust_cert();
        }
        config.application_name("polydb-tui");
        config
    }

    /// 화면 표시용 이름. 비밀번호는 절대 넣지 않는다.
    fn label(&self) -> String {
        let mut label = format!("mssql: {}@{}:{}", self.user, self.host, self.port);
        if let Some(db) = &self.database {
            label.push('/');
            label.push_str(db);
        }
        label
    }
}

fn decode(s: &str) -> Result<String> {
    Ok(percent_decode_str(s)
        .decode_utf8()
        .map_err(|e| anyhow!("퍼센트 인코딩된 값이 UTF-8이 아닙니다: {e}"))?
        .into_owned())
}

fn parse_bool(key: &str, value: &str) -> Result<bool> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        _ => bail!("{key} 값은 true 또는 false여야 합니다: {value}"),
    }
}

/// TCP 연결 후 로그인까지 한 번 시도한다.
async fn connect_once(config: Config) -> tiberius::Result<MssqlClient> {
    let tcp = TcpStream::connect(config.get_addr()).await?;
    tcp.set_nodelay(true)?;
    Client::connect(config, tcp.compat_write()).await
}

/// 로그인 시 서버가 다른 주소로 가라고 하면(Azure SQL의 redirect 정책)
/// tiberius 문서대로 새 주소로 한 번만 다시 연결한다.
async fn open_client(info: &ConnInfo) -> Result<MssqlClient> {
    let config = info.to_config();
    match connect_once(config.clone()).await {
        Ok(client) => Ok(client),
        Err(tiberius::error::Error::Routing { host, port }) => {
            let mut config = config;
            config.host(&host);
            config.port(port);
            // redirect는 한 번만 따라간다 (다시 Routing이 오면 그대로 에러).
            connect_once(config).await.map_err(to_anyhow)
        }
        Err(e) => Err(to_anyhow(e)),
    }
}

/// tiberius 에러를 사용자에게 보여줄 메시지로 바꾼다.
/// 서버 에러는 서버가 보낸 메시지를 그대로 쓴다.
fn to_anyhow(e: tiberius::error::Error) -> anyhow::Error {
    match e {
        tiberius::error::Error::Server(t) => {
            anyhow!("SQL Server 오류 {} (줄 {}): {}", t.code(), t.line(), t.message())
        }
        other => anyhow!(other),
    }
}

pub struct MssqlSource {
    label: String,
    // tiberius Client는 &mut self가 필요해서 비동기 Mutex로 감싼다.
    client: Mutex<MssqlClient>,
}

impl MssqlSource {
    pub async fn connect(target: &str) -> Result<Self> {
        super::install_crypto_provider();
        let info = ConnInfo::parse(target)?;
        let client = tokio::time::timeout(CONNECT_TIMEOUT, open_client(&info))
            .await
            .map_err(|_| {
                anyhow!(
                    "SQL Server 연결 시간 초과 ({}초): {}:{}",
                    CONNECT_TIMEOUT.as_secs(),
                    info.host,
                    info.port
                )
            })??;
        Ok(Self {
            label: info.label(),
            client: Mutex::new(client),
        })
    }

    async fn run(&self, sql: &str) -> Result<QueryResult> {
        let mut client = self.client.lock().await;
        let mut stream = client.simple_query(sql).await.map_err(to_anyhow)?;

        // 컬럼이 있는 첫 번째 결과 셋만 보여준다. 행이 0개여도 컬럼 이름은 남긴다.
        let mut first: Option<(usize, Vec<String>)> = None;
        let mut rows = Vec::new();
        while let Some(item) = stream.try_next().await.map_err(to_anyhow)? {
            match item {
                QueryItem::Metadata(meta) => {
                    if first.is_none() && !meta.columns().is_empty() {
                        let columns = meta.columns().iter().map(|c| c.name().to_string()).collect();
                        first = Some((meta.result_index(), columns));
                    }
                }
                QueryItem::Row(row) => {
                    if first.as_ref().is_some_and(|(idx, _)| *idx == row.result_index()) {
                        rows.push(row.cells().map(|(_, data)| cell_to_string(data)).collect());
                        if rows.len() >= MAX_ROWS {
                            // 나머지는 읽지 않고 버린다. 다음 쿼리 전에 tiberius가
                            // 남은 패킷을 디코딩 없이 비워 준다.
                            break;
                        }
                    }
                }
            }
        }

        Ok(match first {
            Some((_, columns)) => QueryResult::Rows { columns, rows },
            // simple_query 스트림은 DONE 토큰의 영향받은 행 수를 노출하지 않는다.
            None => QueryResult::Message("명령이 완료되었습니다".to_string()),
        })
    }
}

/// tiberius 셀 값을 화면에 보여줄 문자열로 바꾼다.
fn cell_to_string(data: &ColumnData<'static>) -> String {
    match data {
        ColumnData::U8(v) => opt_to_string(v),
        ColumnData::I16(v) => opt_to_string(v),
        ColumnData::I32(v) => opt_to_string(v),
        ColumnData::I64(v) => opt_to_string(v),
        ColumnData::F32(v) => opt_to_string(v),
        ColumnData::F64(v) => opt_to_string(v),
        ColumnData::Bit(v) => match v {
            Some(true) => "1".to_string(),
            Some(false) => "0".to_string(),
            None => NULL.to_string(),
        },
        ColumnData::String(v) => v.as_deref().unwrap_or(NULL).to_string(),
        // SSMS처럼 대문자로 보여준다.
        ColumnData::Guid(v) => v.map_or_else(|| NULL.to_string(), |g| g.to_string().to_uppercase()),
        ColumnData::Binary(v) => v
            .as_ref()
            .map_or_else(|| NULL.to_string(), |b| format!("<binary {} bytes>", b.len())),
        ColumnData::Numeric(v) => v.map_or_else(|| NULL.to_string(), format_numeric),
        ColumnData::Xml(v) => v.as_ref().map_or_else(|| NULL.to_string(), |x| x.to_string()),
        // 날짜/시간 값은 tiberius의 chrono 변환을 거쳐 읽기 쉬운 형태로 만든다.
        ColumnData::DateTime(_) | ColumnData::SmallDateTime(_) | ColumnData::DateTime2(_) => {
            chrono_to_string::<NaiveDateTime>(data)
        }
        ColumnData::Date(_) => chrono_to_string::<NaiveDate>(data),
        ColumnData::Time(_) => chrono_to_string::<NaiveTime>(data),
        ColumnData::DateTimeOffset(_) => chrono_to_string::<DateTime<FixedOffset>>(data),
    }
}

fn opt_to_string<T: ToString>(v: &Option<T>) -> String {
    v.as_ref().map_or_else(|| NULL.to_string(), ToString::to_string)
}

fn chrono_to_string<'a, T: FromSql<'a> + fmt::Display>(data: &'a ColumnData<'static>) -> String {
    match T::from_sql(data) {
        Ok(Some(v)) => v.to_string(),
        Ok(None) => NULL.to_string(),
        Err(e) => format!("<변환 실패: {e}>"),
    }
}

/// DECIMAL/NUMERIC 값을 정밀도 손실 없이 문자열로 바꾼다.
/// (f64나 rust_decimal을 거치면 38자리 값이 잘리므로 i128에서 직접 만든다)
fn format_numeric(n: Numeric) -> String {
    let scale = n.scale() as usize;
    let sign = if n.value() < 0 { "-" } else { "" };
    let digits = n.value().unsigned_abs().to_string();
    if scale == 0 {
        return format!("{sign}{digits}");
    }
    // 정수부가 0인 경우(0.05 등)를 위해 앞을 0으로 채운다.
    let digits = format!("{digits:0>width$}", width = scale + 1);
    let (int_part, frac_part) = digits.split_at(digits.len() - scale);
    format!("{sign}{int_part}.{frac_part}")
}

/// 식별자를 대괄호로 감싼다. 이름 안의 `]`는 `]]`로 이스케이프한다.
fn quote_ident(name: &str) -> String {
    format!("[{}]", name.replace(']', "]]"))
}

/// 목록에 보이는 이름을 (스키마, 테이블)로 나눈다.
/// 첫 번째 `.` 앞이 스키마이고, `.`이 없으면 dbo 스키마로 본다.
fn split_container(container: &str) -> (&str, &str) {
    container.split_once('.').unwrap_or((DEFAULT_SCHEMA, container))
}

fn qualified_name(container: &str) -> String {
    let (schema, table) = split_container(container);
    format!("{}.{}", quote_ident(schema), quote_ident(table))
}

fn select_top(container: &str, limit: usize) -> String {
    format!("SELECT TOP {limit} * FROM {}", qualified_name(container))
}

/// (스키마, 테이블) 목록을 화면용 이름으로 바꾼다.
/// dbo 테이블은 이름만, 나머지는 `schema.table`로 보여주고 dbo를 맨 앞에 둔다.
fn container_names(mut tables: Vec<(String, String)>) -> Vec<String> {
    tables.sort_by(|(sa, ta), (sb, tb)| (sa != DEFAULT_SCHEMA, sa, ta).cmp(&(sb != DEFAULT_SCHEMA, sb, tb)));
    tables
        .into_iter()
        .map(|(schema, table)| {
            // dbo 테이블 이름에 '.'이 있으면 split_container가 스키마로 오해하지
            // 않도록 스키마를 붙여 둔다.
            if schema == DEFAULT_SCHEMA && !table.contains('.') {
                table
            } else {
                format!("{schema}.{table}")
            }
        })
        .collect()
}

#[async_trait]
impl DataSource for MssqlSource {
    fn kind(&self) -> SourceKind {
        SourceKind::Relational
    }

    fn label(&self) -> String {
        self.label.clone()
    }

    async fn list_containers(&self) -> Result<Vec<String>> {
        let result = self
            .run("SELECT TABLE_SCHEMA, TABLE_NAME FROM INFORMATION_SCHEMA.TABLES")
            .await?;
        match result {
            QueryResult::Rows { rows, .. } => Ok(container_names(
                rows.into_iter()
                    .filter_map(|r| {
                        let mut it = r.into_iter();
                        Some((it.next()?, it.next()?))
                    })
                    .collect(),
            )),
            _ => Ok(Vec::new()),
        }
    }

    async fn fetch(&self, container: &str, limit: usize) -> Result<QueryResult> {
        self.run(&self.default_query(container, limit)).await
    }

    async fn execute(&self, _container: Option<&str>, query: &str) -> Result<QueryResult> {
        self.run(query).await
    }

    fn default_query(&self, container: &str, limit: usize) -> String {
        select_top(container, limit)
    }

    async fn describe(&self, container: &str) -> Result<QueryResult> {
        let result = self.run(&describe_query(container)).await?;
        match result {
            QueryResult::Rows { ref rows, .. } if !rows.is_empty() => Ok(result),
            _ => bail!("{container} 의 컬럼 정보를 찾을 수 없습니다"),
        }
    }
}

/// N'...' 유니코드 문자열 리터럴 (작은따옴표는 두 번 써서 이스케이프)
fn nliteral(value: &str) -> String {
    format!("N'{}'", value.replace('\'', "''"))
}

fn describe_query(container: &str) -> String {
    let (schema, table) = split_container(container);
    format!(
        "SELECT c.COLUMN_NAME AS [column], \
                c.DATA_TYPE + CASE WHEN c.CHARACTER_MAXIMUM_LENGTH = -1 THEN '(max)' \
                                   WHEN c.CHARACTER_MAXIMUM_LENGTH IS NOT NULL \
                                   THEN '(' + CAST(c.CHARACTER_MAXIMUM_LENGTH AS varchar(12)) + ')' \
                                   ELSE '' END AS [type], \
                c.IS_NULLABLE AS [nullable], \
                COALESCE(c.COLUMN_DEFAULT, '') AS [default], \
                COALESCE((SELECT STRING_AGG(tc.CONSTRAINT_TYPE, ',') \
                          FROM INFORMATION_SCHEMA.KEY_COLUMN_USAGE k \
                          JOIN INFORMATION_SCHEMA.TABLE_CONSTRAINTS tc \
                            ON tc.CONSTRAINT_NAME = k.CONSTRAINT_NAME \
                           AND tc.TABLE_SCHEMA = k.TABLE_SCHEMA \
                          WHERE k.TABLE_SCHEMA = c.TABLE_SCHEMA \
                            AND k.TABLE_NAME = c.TABLE_NAME \
                            AND k.COLUMN_NAME = c.COLUMN_NAME), '') AS [key] \
         FROM INFORMATION_SCHEMA.COLUMNS c \
         WHERE c.TABLE_SCHEMA = {} AND c.TABLE_NAME = {} \
         ORDER BY c.ORDINAL_POSITION",
        nliteral(schema),
        nliteral(table)
    )
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use tiberius::Uuid;
    use tiberius::time::{Date, DateTime2, DateTimeOffset, SmallDateTime, Time};
    use tiberius::xml::XmlData;

    use super::*;

    #[test]
    fn describe_query_escapes_names() {
        let q = describe_query("sales.o'brien");
        assert!(q.contains("TABLE_SCHEMA = N'sales'"));
        assert!(q.contains("TABLE_NAME = N'o''brien'"));
        assert!(describe_query("users").contains("TABLE_SCHEMA = N'dbo'"));
    }

    #[test]
    fn parses_full_url() {
        let info = ConnInfo::parse("mssql://sa:p%40ss%3Aw%2Frd@db.local:14330/shop?trust_cert=true").unwrap();
        assert_eq!(info.host, "db.local");
        assert_eq!(info.port, 14330);
        assert_eq!(info.database.as_deref(), Some("shop"));
        assert_eq!(info.user, "sa");
        assert_eq!(info.password, "p@ss:w/rd");
        assert!(info.trust_cert);
        assert_eq!(info.to_config().get_addr(), "db.local:14330");
    }

    #[test]
    fn parses_sqlserver_scheme_with_defaults() {
        let info = ConnInfo::parse("sqlserver://app%20user:pw@localhost/db").unwrap();
        assert_eq!(info.port, DEFAULT_PORT);
        assert_eq!(info.user, "app user");
        assert!(!info.trust_cert);
        assert_eq!(info.to_config().get_addr(), "localhost:1433");
    }

    #[test]
    fn missing_database_uses_server_default() {
        for url in ["mssql://sa:pw@localhost", "mssql://sa:pw@localhost:1433/"] {
            let info = ConnInfo::parse(url).unwrap();
            assert_eq!(info.database, None, "{url}");
        }
    }

    #[test]
    fn trust_cert_values() {
        let parse = |q: &str| ConnInfo::parse(&format!("mssql://sa:pw@h/db?{q}"));
        assert!(parse("trust_cert=TRUE").unwrap().trust_cert);
        assert!(parse("trust_cert=1").unwrap().trust_cert);
        assert!(!parse("trust_cert=false").unwrap().trust_cert);
        assert!(parse("trust_cert=maybe").is_err());
        assert!(parse("encrypt=true").is_err());
    }

    #[test]
    fn rejects_bad_urls() {
        assert!(ConnInfo::parse("mssql://localhost/db").is_err()); // 사용자 없음
        assert!(ConnInfo::parse("postgres://sa:pw@localhost/db").is_err());
        assert!(ConnInfo::parse("mssql://sa:pw@localhost/a/b").is_err());
        assert!(ConnInfo::parse("not a url").is_err());
    }

    #[test]
    fn label_hides_password() {
        let info = ConnInfo::parse("mssql://sa:s3cr3t@localhost/shop").unwrap();
        assert_eq!(info.label(), "mssql: sa@localhost:1433/shop");
        assert!(!format!("{info:?}").contains("s3cr3t"));

        let info = ConnInfo::parse("mssql://sa:s3cr3t@localhost").unwrap();
        assert_eq!(info.label(), "mssql: sa@localhost:1433");
    }

    #[test]
    fn quotes_identifiers() {
        assert_eq!(quote_ident("users"), "[users]");
        assert_eq!(quote_ident("we]ird"), "[we]]ird]");
        assert_eq!(qualified_name("users"), "[dbo].[users]");
        assert_eq!(qualified_name("sales.orders"), "[sales].[orders]");
        assert_eq!(qualified_name("dbo.a.b"), "[dbo].[a.b]");
        assert_eq!(qualified_name("x].[y"), "[x]]].[[y]");
    }

    #[test]
    fn builds_default_query() {
        assert_eq!(
            select_top("sales.orders", 50),
            "SELECT TOP 50 * FROM [sales].[orders]"
        );
        assert_eq!(select_top("users", 200), "SELECT TOP 200 * FROM [dbo].[users]");
    }

    #[test]
    fn orders_container_names() {
        let tables = vec![
            ("sales".to_string(), "orders".to_string()),
            ("dbo".to_string(), "users".to_string()),
            ("audit".to_string(), "log".to_string()),
            ("dbo".to_string(), "accounts".to_string()),
            ("dbo".to_string(), "a.b".to_string()),
        ];
        assert_eq!(
            container_names(tables),
            vec!["dbo.a.b", "accounts", "users", "audit.log", "sales.orders"]
        );
    }

    #[test]
    fn converts_scalars() {
        assert_eq!(cell_to_string(&ColumnData::U8(Some(255))), "255");
        assert_eq!(cell_to_string(&ColumnData::I16(Some(-12))), "-12");
        assert_eq!(cell_to_string(&ColumnData::I32(Some(42))), "42");
        assert_eq!(
            cell_to_string(&ColumnData::I64(Some(i64::MAX))),
            "9223372036854775807"
        );
        assert_eq!(cell_to_string(&ColumnData::F32(Some(1.5))), "1.5");
        assert_eq!(cell_to_string(&ColumnData::F64(Some(0.1))), "0.1");
        assert_eq!(cell_to_string(&ColumnData::Bit(Some(true))), "1");
        assert_eq!(cell_to_string(&ColumnData::Bit(Some(false))), "0");
        assert_eq!(
            cell_to_string(&ColumnData::String(Some(Cow::Borrowed("한글")))),
            "한글"
        );
        let guid = Uuid::parse_str("6f9619ff-8b86-d011-b42d-00c04fc964ff").unwrap();
        assert_eq!(
            cell_to_string(&ColumnData::Guid(Some(guid))),
            "6F9619FF-8B86-D011-B42D-00C04FC964FF"
        );
        assert_eq!(
            cell_to_string(&ColumnData::Binary(Some(Cow::Owned(vec![1, 2, 3])))),
            "<binary 3 bytes>"
        );
        assert_eq!(
            cell_to_string(&ColumnData::Xml(Some(Cow::Owned(XmlData::new("<a>1</a>"))))),
            "<a>1</a>"
        );
    }

    #[test]
    fn converts_nulls() {
        let nulls = [
            ColumnData::U8(None),
            ColumnData::I16(None),
            ColumnData::I32(None),
            ColumnData::I64(None),
            ColumnData::F32(None),
            ColumnData::F64(None),
            ColumnData::Bit(None),
            ColumnData::String(None),
            ColumnData::Guid(None),
            ColumnData::Binary(None),
            ColumnData::Numeric(None),
            ColumnData::Xml(None),
            ColumnData::DateTime(None),
            ColumnData::SmallDateTime(None),
            ColumnData::Time(None),
            ColumnData::Date(None),
            ColumnData::DateTime2(None),
            ColumnData::DateTimeOffset(None),
        ];
        for v in &nulls {
            assert_eq!(cell_to_string(v), "NULL", "{v:?}");
        }
    }

    #[test]
    fn converts_numerics() {
        let num = |v: i128, s: u8| cell_to_string(&ColumnData::Numeric(Some(Numeric::new_with_scale(v, s))));
        assert_eq!(num(12345, 2), "123.45");
        assert_eq!(num(-5, 2), "-0.05");
        assert_eq!(num(150, 2), "1.50");
        assert_eq!(num(42, 0), "42");
        assert_eq!(num(-42, 0), "-42");
        // DECIMAL(38, 0) 최대값도 잘리지 않아야 한다.
        let max38 = 10i128.pow(38) - 1;
        assert_eq!(num(max38, 0), "99999999999999999999999999999999999999");
    }

    #[test]
    fn converts_dates_and_times() {
        // date: 0001-01-01부터의 일수
        let date = Date::new(738_885); // 2024-01-01
        assert_eq!(cell_to_string(&ColumnData::Date(Some(date))), "2024-01-01");

        // time(7): 100ns 단위
        let time = Time::new((3600 + 2 * 60 + 3) * 10_000_000 + 5_000_000, 7);
        assert_eq!(cell_to_string(&ColumnData::Time(Some(time))), "01:02:03.500");

        let dt2 = DateTime2::new(date, Time::new((13 * 3600 + 30 * 60) * 10_000_000, 7));
        assert_eq!(
            cell_to_string(&ColumnData::DateTime2(Some(dt2))),
            "2024-01-01 13:30:00"
        );

        // datetimeoffset은 저장된 값이 UTC 기준이고, 오프셋(분)을 더해 현지 시각으로 보여준다.
        let dto = DateTimeOffset::new(dt2, 9 * 60);
        assert_eq!(
            cell_to_string(&ColumnData::DateTimeOffset(Some(dto))),
            "2024-01-01 22:30:00 +09:00"
        );

        // datetime: 1900-01-01부터의 일수 + 1/300초 단위
        let dt = tiberius::time::DateTime::new(45_290, 300 * 60); // 2024-01-01 00:01:00
        assert_eq!(
            cell_to_string(&ColumnData::DateTime(Some(dt))),
            "2024-01-01 00:01:00"
        );

        // smalldatetime: 1900-01-01부터의 일수 + 분
        let sdt = SmallDateTime::new(45_290, 90); // 2024-01-01 01:30
        assert_eq!(
            cell_to_string(&ColumnData::SmallDateTime(Some(sdt))),
            "2024-01-01 01:30:00"
        );
    }

    /// 실제 SQL Server가 있을 때만 도는 통합 테스트.
    /// 예: `POLYDB_TEST_MSSQL_URL='mssql://sa:Passw0rd!@localhost:1433/master?trust_cert=true' cargo test mssql`
    #[tokio::test]
    async fn integration_with_server() {
        let Ok(url) = std::env::var("POLYDB_TEST_MSSQL_URL") else {
            eprintln!("POLYDB_TEST_MSSQL_URL이 없어서 SQL Server 통합 테스트를 건너뜁니다");
            return;
        };
        let src = MssqlSource::connect(&url).await.expect("SQL Server 연결 실패");
        let table = format!("polydb_it_{}", std::process::id());

        let result = integration_body(&src, &table).await;
        // 성공/실패와 관계없이 테이블은 지운다.
        let _ = src
            .execute(None, &format!("DROP TABLE IF EXISTS {}", quote_ident(&table)))
            .await;
        result.unwrap();
    }

    async fn integration_body(src: &MssqlSource, table: &str) -> Result<()> {
        let t = quote_ident(table);
        src.execute(
            None,
            &format!(
                "CREATE TABLE {t} (
                    id INT PRIMARY KEY,
                    big BIGINT,
                    name NVARCHAR(50),
                    price DECIMAL(10, 2),
                    active BIT,
                    ratio FLOAT,
                    created DATETIME2(3),
                    day DATE,
                    uid UNIQUEIDENTIFIER,
                    data VARBINARY(10)
                )"
            ),
        )
        .await?;
        let msg = src
            .execute(
                None,
                &format!(
                    "INSERT INTO {t} VALUES
                     (1, 9000000000, N'김철수', 12.50, 1, 0.25, '2024-01-02 03:04:05.500', '2024-01-02',
                      '6F9619FF-8B86-D011-B42D-00C04FC964FF', 0x010203),
                     (2, NULL, NULL, NULL, 0, NULL, NULL, NULL, NULL, NULL)"
                ),
            )
            .await?;
        assert!(matches!(msg, QueryResult::Message(_)), "{msg:?}");

        let containers = src.list_containers().await?;
        assert!(containers.iter().any(|c| c == table), "{containers:?}");

        match src.fetch(table, 10).await? {
            QueryResult::Rows { columns, rows } => {
                assert_eq!(
                    columns,
                    vec![
                        "id", "big", "name", "price", "active", "ratio", "created", "day", "uid", "data"
                    ]
                );
                assert_eq!(rows.len(), 2);
                assert_eq!(
                    rows[0],
                    vec![
                        "1",
                        "9000000000",
                        "김철수",
                        "12.50",
                        "1",
                        "0.25",
                        "2024-01-02 03:04:05.500",
                        "2024-01-02",
                        "6F9619FF-8B86-D011-B42D-00C04FC964FF",
                        "<binary 3 bytes>",
                    ]
                );
                assert_eq!(rows[1][1], "NULL");
                assert_eq!(rows[1][4], "0");
            }
            other => panic!("unexpected {other:?}"),
        }

        let msg = src
            .execute(None, &format!("UPDATE {t} SET name = N'updated' WHERE id = 2"))
            .await?;
        assert!(matches!(msg, QueryResult::Message(_)), "{msg:?}");
        match src
            .execute(None, &format!("SELECT name FROM {t} WHERE id = 2"))
            .await?
        {
            QueryResult::Rows { rows, .. } => assert_eq!(rows, vec![vec!["updated"]]),
            other => panic!("unexpected {other:?}"),
        }

        // 행이 없어도 컬럼 이름은 나와야 한다.
        match src
            .execute(None, &format!("SELECT id, name FROM {t} WHERE 1 = 0"))
            .await?
        {
            QueryResult::Rows { columns, rows } => {
                assert_eq!(columns, vec!["id", "name"]);
                assert!(rows.is_empty());
            }
            other => panic!("unexpected {other:?}"),
        }

        // 서버 에러는 Err로, 서버 메시지를 담아서 돌아와야 한다.
        let err = src
            .execute(None, "SELECT * FROM no_such_table_polydb")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no_such_table_polydb"), "{err}");
        Ok(())
    }
}
