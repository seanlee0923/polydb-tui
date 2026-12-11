//! SQLite / PostgreSQL / MySQL 공통 구현 (sqlx).

use std::{
    str::FromStr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::Result;
use async_trait::async_trait;
use futures::TryStreamExt;
use sqlx::{
    AssertSqlSafe, Column, Either, Row, TypeInfo, ValueRef,
    mysql::{MySqlConnectOptions, MySqlPool, MySqlPoolOptions, MySqlRow},
    postgres::{PgPool, PgPoolOptions, PgRow},
    sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions, SqliteRow},
    types::{
        Decimal, JsonValue, Uuid,
        chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc},
    },
};

use super::{DataSource, QueryResult, SourceKind, redact_url};
use crate::locale::{Locale, binary};

/// 한 번의 쿼리에서 가져올 최대 행 수 (너무 큰 결과로 메모리가 터지지 않도록)
const MAX_ROWS: usize = 1000;

/// 사용자가 입력한 SQL을 그대로 실행한다.
///
/// `raw_sql`은 바인드 파라미터 없이 문자열을 그대로 보내므로 sqlx가 `AssertSqlSafe`를
/// 요구한다. 이 앱은 사용자가 직접 SQL을 입력하는 DB 클라이언트라서 의도된 사용이다.
/// (앱이 만드는 쿼리의 식별자는 `quote_*` 함수로 이스케이프한다.)
///
/// `fetch_many`는 결과 행(Right)과 영향받은 행 수(Left)를 함께 돌려준다.
macro_rules! run_raw {
    ($pool:expr, $sql:expr, $decode:ident, $locale:expr) => {{
        let mut stream = sqlx::raw_sql(AssertSqlSafe($sql)).fetch_many($pool);
        let mut columns: Vec<String> = Vec::new();
        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut affected: u64 = 0;
        while let Some(item) = stream.try_next().await? {
            match item {
                Either::Left(done) => affected += done.rows_affected(),
                Either::Right(row) => {
                    if columns.is_empty() {
                        columns = row.columns().iter().map(|c| c.name().to_string()).collect();
                    }
                    rows.push((0..row.len()).map(|i| $decode(&row, i, $locale)).collect());
                    if rows.len() >= MAX_ROWS {
                        break;
                    }
                }
            }
        }
        if columns.is_empty() {
            Ok(QueryResult::Message(format!("{affected} rows affected")))
        } else {
            Ok(QueryResult::Rows { columns, rows })
        }
    }};
}

enum Pool {
    /// SQLite는 쿼리 중단용 인터럽트 플래그를 함께 가진다.
    Sqlite(SqlitePool, Arc<AtomicBool>),
    Postgres(PgPool),
    MySql(MySqlPool),
}

pub struct SqlSource {
    pool: Pool,
    label: String,
    locale: Locale,
}

/// SQLite 쿼리가 중간에 취소(future drop)되면 인터럽트 플래그를 세운다.
///
/// sqlx의 SQLite 드라이버는 별도 스레드에서 쿼리를 돌리기 때문에, future를 drop해도
/// 쿼리는 계속 실행되고 연결이 묶인다. 플래그를 세우면 progress handler가 false를
/// 돌려줘서 SQLite가 쿼리를 실제로 중단한다.
struct InterruptOnDrop {
    flag: Arc<AtomicBool>,
    done: bool,
}

impl Drop for InterruptOnDrop {
    fn drop(&mut self) {
        if !self.done {
            self.flag.store(true, Ordering::SeqCst);
        }
    }
}

impl SqlSource {
    pub async fn sqlite(path: &str, locale: Locale) -> Result<Self> {
        let opts = if path == ":memory:" {
            SqliteConnectOptions::from_str("sqlite::memory:")?
        } else {
            // 경로를 잘못 쓰면 빈 DB 파일이 조용히 생기는 일이 없도록, 없는 파일은 에러로 처리한다.
            if !std::path::Path::new(path).is_file() {
                anyhow::bail!("SQLite 파일이 없습니다: {path}");
            }
            SqliteConnectOptions::new().filename(path)
        };
        let interrupt = Arc::new(AtomicBool::new(false));
        let flag = interrupt.clone();
        // SQLite는 연결 하나로 충분하고, :memory: DB는 연결이 끊기면 내용이 사라지므로
        // 연결을 계속 유지한다.
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .min_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .after_connect(move |conn, _meta| {
                let flag = flag.clone();
                Box::pin(async move {
                    conn.lock_handle()
                        .await?
                        .set_progress_handler(10_000, move || !flag.load(Ordering::SeqCst));
                    Ok(())
                })
            })
            .connect_with(opts)
            .await?;
        Ok(Self {
            pool: Pool::Sqlite(pool, interrupt),
            label: format!("sqlite: {path}"),
            locale,
        })
    }

    pub async fn postgres(url: &str, locale: Locale) -> Result<Self> {
        // sqlx는 세션 시간대를 UTC로 고정하므로, now()::timestamp 같은 값도 설정한
        // 시간대로 나오도록 연결할 때마다 바꾼다. 서버에 없는 시간대 이름이면 UTC로 남는다.
        let set_zone = locale.timezone.pg_set_statement();
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .acquire_timeout(Duration::from_secs(5))
            .after_connect(move |conn, _meta| {
                let set_zone = set_zone.clone();
                Box::pin(async move {
                    let _ = sqlx::raw_sql(AssertSqlSafe(set_zone)).execute(&mut *conn).await;
                    Ok(())
                })
            })
            .connect(url)
            .await?;
        Ok(Self {
            pool: Pool::Postgres(pool),
            label: redact_url(url),
            locale,
        })
    }

    pub async fn mysql(url: &str, locale: Locale) -> Result<Self> {
        let mut options = MySqlConnectOptions::from_str(url)?;
        // sqlx 기본값은 세션 시간대 +00:00이라 TIMESTAMP와 NOW()가 UTC로 나온다.
        // URL에 ?timezone= 을 직접 줬으면 그쪽을 따른다.
        if !has_query_param(url, &["timezone", "time-zone"]) {
            options = options.timezone(Some(locale.timezone.offset_now()));
        }
        let pool = MySqlPoolOptions::new()
            .max_connections(4)
            .acquire_timeout(Duration::from_secs(5))
            .connect_with(options)
            .await?;
        Ok(Self {
            pool: Pool::MySql(pool),
            label: redact_url(url),
            locale,
        })
    }

    async fn run(&self, sql: String) -> Result<QueryResult> {
        match &self.pool {
            Pool::Sqlite(p, flag) => {
                // 이전 쿼리가 인터럽트로 끝나 연결이 반환된 뒤에 플래그를 내려야 한다.
                let mut conn = p.acquire().await?;
                flag.store(false, Ordering::SeqCst);
                let mut guard = InterruptOnDrop {
                    flag: flag.clone(),
                    done: false,
                };
                let result: Result<QueryResult> = run_raw!(&mut *conn, sql, decode_sqlite, &self.locale);
                guard.done = true;
                result.map_err(|e| match e.downcast_ref::<sqlx::Error>() {
                    Some(sqlx::Error::Database(db)) if db.message().contains("interrupted") => {
                        anyhow::anyhow!("쿼리가 중단되었습니다")
                    }
                    _ => e,
                })
            }
            Pool::Postgres(p) => run_raw!(p, sql, decode_pg, &self.locale),
            Pool::MySql(p) => run_raw!(p, sql, decode_mysql, &self.locale),
        }
    }

    /// 첫 번째 컬럼만 문자열 목록으로 가져온다.
    async fn first_column(&self, sql: &'static str) -> Result<Vec<String>> {
        match self.run(sql.to_string()).await? {
            QueryResult::Rows { rows, .. } => {
                Ok(rows.into_iter().filter_map(|r| r.into_iter().next()).collect())
            }
            _ => Ok(Vec::new()),
        }
    }
}

/// 주어진 타입들로 차례대로 디코딩을 시도해서 처음 성공한 값을 문자열로 돌려준다.
/// sqlx는 컬럼 타입과 맞지 않으면 에러를 내므로, 순서대로 시도하면 맞는 타입을 찾을 수 있다.
macro_rules! try_types {
    ($row:expr, $i:expr; $($t:ty),* $(,)?) => {
        $(
            if let Ok(v) = $row.try_get::<$t, _>($i) {
                return v.to_string();
            }
        )*
    };
}

macro_rules! check_null {
    ($row:expr, $i:expr) => {
        match $row.try_get_raw($i) {
            Ok(v) if v.is_null() => return "NULL".to_string(),
            Err(e) => return format!("<{e}>"),
            _ => {}
        }
    };
}

fn decode_sqlite(row: &SqliteRow, i: usize, locale: &Locale) -> String {
    check_null!(row, i);
    try_types!(row, i; String, i64, f64, bool);
    if let Ok(b) = row.try_get::<Vec<u8>, _>(i) {
        // SQLite는 값마다 저장 형식이 있다. UTF-8이 아닌 TEXT(예: CP949로 저장한 옛 DB)만
        // 설정한 인코딩으로 읽고, BLOB은 바이너리로 본다.
        let is_text = row.try_get_raw(i).is_ok_and(|v| v.type_info().name() == "TEXT");
        return if is_text { locale.text(&b) } else { binary(&b) };
    }
    unknown(row.columns()[i].type_info().name())
}

/// 타입별 디코딩이 모두 실패했을 때: 서버가 보낸 값을 그대로 텍스트로 보여준다.
///
/// `raw_sql`은 PostgreSQL simple query / MySQL text protocol을 쓰므로 값이 이미
/// psql·mysql 클라이언트가 보여주는 텍스트 표현이다. 그래서 interval, inet, 배열, enum,
/// `infinity`, 24시간을 넘는 TIME, `0000-00-00` 같은 값도 `<TYPE>` 대신 그대로 보인다.
macro_rules! raw_text {
    ($row:expr, $i:expr, $db:ty) => {
        if let Ok(raw) = $row.try_get_raw($i)
            && let Ok(bytes) = <&[u8] as sqlx::Decode<$db>>::decode(raw)
        {
            // 서버가 UTF-8로 바꿔서 보내므로 인코딩 설정은 필요 없다.
            return binary(bytes);
        }
    };
}

fn decode_pg(row: &PgRow, i: usize, locale: &Locale) -> String {
    check_null!(row, i);
    // timestamptz는 설정한 시간대로 바꾸고 오프셋을 붙여 보여 준다.
    if row.columns()[i].type_info().name() == "TIMESTAMPTZ"
        && let Ok(v) = row.try_get::<DateTime<Utc>, _>(i)
    {
        return locale.timezone.sql(v);
    }
    try_types!(row, i;
        String, i16, i32, i64, f32, f64, bool, Decimal,
        NaiveDateTime, NaiveDate, NaiveTime, Uuid, JsonValue,
    );
    if let Ok(b) = row.try_get::<Vec<u8>, _>(i) {
        return binary(&b);
    }
    raw_text!(row, i, sqlx::Postgres);
    unknown(row.columns()[i].type_info().name())
}

/// MySQL은 서버가 UTF-8(utf8mb4)로 바꿔서 보내고, TIMESTAMP는 세션 시간대로 오므로 locale을 쓰지 않는다.
fn decode_mysql(row: &MySqlRow, i: usize, _locale: &Locale) -> String {
    check_null!(row, i);
    // BIT(n)은 텍스트 프로토콜에서도 바이트로 오므로 숫자로 바꾼다.
    if row.columns()[i].type_info().name() == "BIT"
        && let Ok(raw) = row.try_get_raw(i)
        && let Ok(bytes) = <&[u8] as sqlx::Decode<sqlx::MySql>>::decode(raw)
    {
        return bit_to_string(bytes);
    }
    // f32는 넣지 않는다: sqlx의 f32가 DOUBLE도 받아들여서 정밀도가 잘린다.
    try_types!(row, i;
        String, i8, i16, i32, i64, u8, u16, u32, u64, f64, Decimal,
        NaiveDateTime, DateTime<Utc>, NaiveDate, NaiveTime, JsonValue,
    );
    if let Ok(b) = row.try_get::<Vec<u8>, _>(i) {
        return binary(&b);
    }
    raw_text!(row, i, sqlx::MySql);
    unknown(row.columns()[i].type_info().name())
}

/// BIT 컬럼의 바이트(빅엔디언)를 정수 문자열로
fn bit_to_string(bytes: &[u8]) -> String {
    if bytes.len() > 16 {
        return format!("<binary {} bytes>", bytes.len());
    }
    bytes
        .iter()
        .fold(0u128, |acc, b| (acc << 8) | *b as u128)
        .to_string()
}

/// URL 쿼리 문자열에 주어진 이름의 파라미터가 있는지
fn has_query_param(url: &str, names: &[&str]) -> bool {
    url.split_once('?').is_some_and(|(_, query)| {
        query
            .split('&')
            .any(|pair| names.contains(&pair.split('=').next().unwrap_or("")))
    })
}

fn unknown(type_name: &str) -> String {
    format!("<{type_name}>")
}

/// `"name"` 형태로 감싼다 (SQLite, PostgreSQL). `schema.table`이면 각각 감싼다.
fn quote_double(name: &str) -> String {
    name.split('.')
        .map(|part| format!("\"{}\"", part.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(".")
}

/// `` `name` `` 형태로 감싼다 (MySQL).
fn quote_backtick(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

#[async_trait]
impl DataSource for SqlSource {
    fn kind(&self) -> SourceKind {
        SourceKind::Relational
    }

    fn label(&self) -> String {
        self.label.clone()
    }

    async fn list_containers(&self) -> Result<Vec<String>> {
        let sql = match self.pool {
            Pool::Sqlite(..) => {
                "SELECT name FROM sqlite_master \
                 WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%' \
                 ORDER BY name"
            }
            // public 스키마는 이름만, 그 외 스키마는 schema.table 로 표시
            Pool::Postgres(_) => {
                "SELECT CASE WHEN table_schema = 'public' THEN table_name::text \
                        ELSE (table_schema || '.' || table_name)::text END \
                 FROM information_schema.tables \
                 WHERE table_schema NOT IN ('pg_catalog', 'information_schema') \
                 ORDER BY table_schema <> 'public', 1"
            }
            Pool::MySql(_) => {
                "SELECT CAST(table_name AS CHAR) FROM information_schema.tables \
                 WHERE table_schema = DATABASE() ORDER BY 1"
            }
        };
        self.first_column(sql).await
    }

    async fn fetch(&self, container: &str, limit: usize) -> Result<QueryResult> {
        self.run(self.default_query(container, limit)).await
    }

    async fn execute(&self, _container: Option<&str>, query: &str) -> Result<QueryResult> {
        self.run(query.to_string()).await
    }

    fn default_query(&self, container: &str, limit: usize) -> String {
        let table = match self.pool {
            Pool::MySql(_) => quote_backtick(container),
            Pool::Postgres(_) => quote_double(container),
            // SQLite 테이블 이름에는 점이 들어갈 수 있으므로 통째로 감싼다.
            Pool::Sqlite(..) => format!("\"{}\"", container.replace('"', "\"\"")),
        };
        format!("SELECT * FROM {table} LIMIT {limit}")
    }

    async fn describe(&self, container: &str) -> Result<QueryResult> {
        let sql = match self.pool {
            Pool::Sqlite(..) => format!(
                "SELECT name AS \"column\", type, \
                        CASE WHEN \"notnull\" THEN 'NO' ELSE 'YES' END AS nullable, \
                        COALESCE(dflt_value, '') AS \"default\", \
                        CASE WHEN pk > 0 THEN 'PK' ELSE '' END AS \"key\" \
                 FROM pragma_table_info({}) ORDER BY cid",
                sql_literal(container, false)
            ),
            Pool::Postgres(_) => {
                let (schema, table) = container.split_once('.').unwrap_or(("public", container));
                format!(
                    "SELECT c.column_name::text AS \"column\", \
                            (CASE WHEN c.data_type IN ('USER-DEFINED', 'ARRAY') THEN c.udt_name::text \
                                  ELSE c.data_type::text END) \
                              || COALESCE('(' || c.character_maximum_length::text || ')', '') AS type, \
                            c.is_nullable::text AS nullable, \
                            COALESCE(c.column_default::text, '') AS \"default\", \
                            COALESCE((SELECT string_agg(tc.constraint_type::text, ',') \
                                      FROM information_schema.key_column_usage k \
                                      JOIN information_schema.table_constraints tc \
                                        ON tc.constraint_name = k.constraint_name \
                                       AND tc.table_schema = k.table_schema \
                                      WHERE k.table_schema = c.table_schema \
                                        AND k.table_name = c.table_name \
                                        AND k.column_name = c.column_name), '') AS \"key\" \
                     FROM information_schema.columns c \
                     WHERE c.table_schema = {} AND c.table_name = {} \
                     ORDER BY c.ordinal_position",
                    sql_literal(schema, false),
                    sql_literal(table, false)
                )
            }
            Pool::MySql(_) => format!(
                "SELECT CAST(column_name AS CHAR) AS `column`, CAST(column_type AS CHAR) AS `type`, \
                        CAST(is_nullable AS CHAR) AS nullable, \
                        CAST(COALESCE(column_default, '') AS CHAR) AS `default`, \
                        CAST(CONCAT_WS(' ', NULLIF(column_key, ''), NULLIF(extra, '')) AS CHAR) AS `key` \
                 FROM information_schema.columns \
                 WHERE table_schema = DATABASE() AND table_name = {} \
                 ORDER BY ordinal_position",
                sql_literal(container, true)
            ),
        };
        match self.run(sql).await? {
            r @ QueryResult::Rows { .. } => Ok(r),
            _ => anyhow::bail!("{container} 의 컬럼 정보를 찾을 수 없습니다"),
        }
    }
}

/// 문자열 리터럴로 감싼다. MySQL은 기본 설정에서 백슬래시도 이스케이프 문자로 취급한다.
fn sql_literal(value: &str, escape_backslash: bool) -> String {
    let mut v = value.replace('\'', "''");
    if escape_backslash {
        v = v.replace('\\', "\\\\");
    }
    format!("'{v}'")
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn sample() -> SqlSource {
        let src = SqlSource::sqlite(":memory:", Locale::default()).await.unwrap();
        src.execute(
            None,
            "CREATE TABLE users (id INTEGER, name TEXT, score REAL, data BLOB);
             INSERT INTO users VALUES (1, 'kim', 9.5, x'ff00'), (2, NULL, 7.25, NULL);",
        )
        .await
        .unwrap();
        src
    }

    #[tokio::test]
    async fn lists_tables() {
        let src = sample().await;
        assert_eq!(src.list_containers().await.unwrap(), vec!["users"]);
    }

    #[tokio::test]
    async fn fetches_rows_with_types() {
        let src = sample().await;
        match src.fetch("users", 10).await.unwrap() {
            QueryResult::Rows { columns, rows } => {
                assert_eq!(columns, vec!["id", "name", "score", "data"]);
                assert_eq!(rows[0], vec!["1", "kim", "9.5", "<binary 2 bytes>"]);
                assert_eq!(rows[1], vec!["2", "NULL", "7.25", "NULL"]);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn decodes_expression_columns() {
        let src = sample().await;
        match src
            .execute(None, "SELECT count(*) AS n, 1.5 * 2, 'x' || 'y' FROM users")
            .await
            .unwrap()
        {
            QueryResult::Rows { rows, .. } => assert_eq!(rows[0], vec!["2", "3", "xy"]),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn reports_affected_rows() {
        let src = sample().await;
        match src.execute(None, "DELETE FROM users WHERE id = 2").await.unwrap() {
            QueryResult::Message(m) => assert_eq!(m, "1 rows affected"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn reports_sql_errors() {
        let src = sample().await;
        assert!(src.execute(None, "SELECT * FROM nope").await.is_err());
    }

    #[tokio::test]
    async fn describes_sqlite_table() {
        let src = SqlSource::sqlite(":memory:", Locale::default()).await.unwrap();
        src.execute(
            None,
            "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT NOT NULL DEFAULT 'x', note TEXT)",
        )
        .await
        .unwrap();
        match src.describe("t").await.unwrap() {
            QueryResult::Rows { columns, rows } => {
                assert_eq!(columns, vec!["column", "type", "nullable", "default", "key"]);
                assert_eq!(rows[0], vec!["id", "INTEGER", "YES", "", "PK"]);
                assert_eq!(rows[1], vec!["name", "TEXT", "NO", "'x'", ""]);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(src.describe("missing").await.is_err());
        // 이름에 따옴표가 있어도 SQL이 깨지지 않는다
        assert!(src.describe("x' OR '1'='1").await.is_err());
    }

    #[tokio::test]
    async fn cancelled_sqlite_query_is_interrupted() {
        let src = sample().await;
        let endless =
            "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c";
        let res = tokio::time::timeout(Duration::from_millis(200), src.execute(None, endless)).await;
        assert!(res.is_err(), "endless query should time out");
        // 연결이 묶여 있지 않아야 다음 쿼리가 바로 실행된다
        let next = tokio::time::timeout(Duration::from_secs(3), src.execute(None, "SELECT 1")).await;
        assert!(matches!(next, Ok(Ok(QueryResult::Rows { .. }))), "{next:?}");
    }

    #[tokio::test]
    async fn missing_sqlite_file_is_an_error() {
        let path = std::env::temp_dir().join(format!("polydb-missing-{}.db", std::process::id()));
        let err = SqlSource::sqlite(path.to_str().unwrap(), Locale::default())
            .await
            .err()
            .unwrap();
        assert!(err.to_string().contains("SQLite 파일이 없습니다"));
        assert!(!path.exists(), "must not create the file");
    }

    #[tokio::test]
    async fn non_utf8_text_uses_configured_encoding() {
        let (euc, _, _) = encoding_rs::EUC_KR.encode("한글");
        let hex: String = euc.iter().map(|b| format!("{b:02X}")).collect();
        // CAST(blob AS TEXT)로 UTF-8이 아닌 TEXT 값을 만든다 (옛 프로그램이 CP949로 저장한 DB처럼)
        let sql = format!("SELECT CAST(X'{hex}' AS TEXT) AS t, X'DEADBEEF' AS b");

        let utf8 = SqlSource::sqlite(":memory:", Locale::default()).await.unwrap();
        let rows = |r| match r {
            QueryResult::Rows { rows, .. } => rows,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            rows(utf8.execute(None, &sql).await.unwrap()),
            vec![vec!["<binary 4 bytes>", "<binary 4 bytes>"]]
        );

        let cp949 = SqlSource::sqlite(":memory:", Locale::new("cp949", "UTC").unwrap())
            .await
            .unwrap();
        assert_eq!(
            rows(cp949.execute(None, &sql).await.unwrap()),
            vec![vec!["한글", "<binary 4 bytes>"]]
        );
    }

    #[test]
    fn query_params() {
        assert!(has_query_param("mysql://h/db?timezone=%2B09:00", &["timezone"]));
        assert!(has_query_param(
            "mysql://h/db?ssl-mode=x&time-zone=UTC",
            &["timezone", "time-zone"]
        ));
        assert!(!has_query_param("mysql://h/db?charset=utf8mb4", &["timezone"]));
        assert!(!has_query_param("mysql://h/timezone", &["timezone"]));
    }

    #[test]
    fn bit_values() {
        assert_eq!(bit_to_string(&[0x01]), "1");
        assert_eq!(bit_to_string(&[0x01, 0x00]), "256");
        assert_eq!(bit_to_string(&[]), "0");
    }

    #[test]
    fn literals_are_escaped() {
        assert_eq!(sql_literal("o'neil", false), "'o''neil'");
        assert_eq!(sql_literal("a\\b'", true), "'a\\\\b'''");
    }

    #[test]
    fn quotes_identifiers() {
        assert_eq!(quote_double("users"), "\"users\"");
        assert_eq!(quote_double("app.users"), "\"app\".\"users\"");
        assert_eq!(quote_double("we\"ird"), "\"we\"\"ird\"");
        assert_eq!(quote_backtick("we`ird"), "`we``ird`");
    }

    // ── 실제 DB에 붙는 통합 테스트 ──
    // POLYDB_TEST_*_URL 환경 변수가 없으면 아무것도 하지 않고 통과한다.
    // 로컬에서는 dev/compose.yml로 DB를 띄우고 dev/README.md의 변수를 export해서 돌린다.

    /// (컬럼 이름, 컬럼 타입, INSERT에 넣을 SQL 리터럴, 기대하는 표시 문자열)
    /// 컬럼 이름이 `c_json`으로 시작하면 문자열 대신 JSON 값으로 비교한다.
    type Case = (&'static str, &'static str, &'static str, &'static str);

    const PG_CASES: &[Case] = &[
        ("c_int2", "int2", "-12", "-12"),
        ("c_int4", "int4", "123456", "123456"),
        ("c_int8", "int8", "9000000000", "9000000000"),
        ("c_numeric", "numeric(12,3)", "1234.5", "1234.500"),
        ("c_float4", "float4", "1.5", "1.5"),
        ("c_float8", "float8", "3.141592653589793", "3.141592653589793"),
        ("c_bool", "bool", "true", "true"),
        ("c_text", "text", "'hello'", "hello"),
        ("c_varchar", "varchar(32)", "'한글 ok'", "한글 ok"),
        ("c_bytea", "bytea", r"'\xdeadbeef'", "<binary 4 bytes>"),
        ("c_bytea_utf8", "bytea", "'abc'::bytea", "abc"),
        ("c_date", "date", "'2024-01-02'", "2024-01-02"),
        ("c_time", "time", "'13:45:30'", "13:45:30"),
        (
            "c_timestamp",
            "timestamp",
            "'2024-01-02 03:04:05.123456'",
            "2024-01-02 03:04:05.123456",
        ),
        (
            "c_timestamptz",
            "timestamptz",
            "'2024-01-02 03:04:05+09'",
            // 통합 테스트는 timezone = "Asia/Seoul" 로 연결한다
            "2024-01-02 03:04:05 +09:00",
        ),
        (
            "c_uuid",
            "uuid",
            "'A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11'",
            "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11",
        ),
        (
            "c_json",
            "json",
            r#"'{"a": 1, "b": [true, null]}'"#,
            r#"{"a":1,"b":[true,null]}"#,
        ),
        (
            "c_jsonb",
            "jsonb",
            r#"'{"b": [true, null], "a": 1}'"#,
            r#"{"a":1,"b":[true,null]}"#,
        ),
        // 타입별 디코딩이 없는 타입은 서버의 텍스트 표현이 그대로 보여야 한다
        ("c_interval", "interval", "'1 day 02:00:00'", "1 day 02:00:00"),
        ("c_inet", "inet", "'192.168.0.1'", "192.168.0.1"),
        ("c_int_array", "int4[]", "'{1,2,3}'", "{1,2,3}"),
        ("c_ts_infinity", "timestamp", "'infinity'", "infinity"),
    ];

    /// MySQL과 MariaDB에서 같이 쓴다.
    const MYSQL_CASES: &[Case] = &[
        ("c_tinyint", "TINYINT", "-5", "-5"),
        ("c_tinyint_u", "TINYINT UNSIGNED", "200", "200"),
        ("c_int", "INT", "-70000", "-70000"),
        ("c_int_u", "INT UNSIGNED", "4000000000", "4000000000"),
        ("c_bigint", "BIGINT", "-9000000000", "-9000000000"),
        (
            "c_bigint_u",
            "BIGINT UNSIGNED",
            "18446744073709551615",
            "18446744073709551615",
        ),
        ("c_decimal", "DECIMAL(12,3)", "1234.5", "1234.500"),
        ("c_float", "FLOAT", "1.5", "1.5"),
        ("c_double", "DOUBLE", "3.141592653589793", "3.141592653589793"),
        ("c_varchar", "VARCHAR(32)", "'한글 ok'", "한글 ok"),
        ("c_text", "TEXT", "'hello'", "hello"),
        ("c_blob", "BLOB", "X'DEADBEEF'", "<binary 4 bytes>"),
        ("c_date", "DATE", "'2024-01-02'", "2024-01-02"),
        (
            "c_datetime",
            "DATETIME(6)",
            "'2024-01-02 03:04:05.123456'",
            "2024-01-02 03:04:05.123456",
        ),
        (
            "c_timestamp",
            "TIMESTAMP NULL",
            "'2024-01-02 03:04:05'",
            "2024-01-02 03:04:05",
        ),
        ("c_time", "TIME", "'13:45:30'", "13:45:30"),
        (
            "c_json",
            "JSON",
            r#"'{"a": 1, "b": [true, null]}'"#,
            r#"{"a":1,"b":[true,null]}"#,
        ),
        ("c_enum", "ENUM('small', 'large')", "'large'", "large"),
        ("c_time_long", "TIME", "'838:59:59'", "838:59:59"),
        ("c_bit", "BIT(8)", "b'101'", "5"),
    ];

    /// 환경 변수에서 접속 URL을 읽는다. 없으면 건너뛴다는 메시지를 남긴다.
    fn live_url(var: &str) -> Option<String> {
        match std::env::var(var) {
            Ok(url) if !url.trim().is_empty() => Some(url),
            _ => {
                eprintln!("{var}가 설정되지 않아 통합 테스트를 건너뜁니다");
                None
            }
        }
    }

    /// 동시에 도는 다른 테스트/CI 작업과 겹치지 않는 테이블 이름
    fn unique_table() -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        format!("polydb_it_{}_{}", std::process::id(), nanos % 1_000_000_000_000)
    }

    fn expect_rows(result: QueryResult) -> (Vec<String>, Vec<Vec<String>>) {
        match result {
            QueryResult::Rows { columns, rows } => (columns, rows),
            other => panic!("expected rows, got {other:?}"),
        }
    }

    /// `decode_*`가 타입을 몰라 `<TYPENAME>`(또는 `<에러>`)으로 표시한 셀이 없는지 확인한다.
    fn assert_all_decoded(columns: &[String], rows: &[Vec<String>]) {
        for row in rows {
            for (column, cell) in columns.iter().zip(row) {
                let fallback = cell.starts_with('<') && cell.ends_with('>') && !cell.starts_with("<binary ");
                assert!(!fallback, "column {column} was not decoded: {cell}");
            }
        }
    }

    /// 여러 타입의 컬럼을 가진 테이블을 만들고 목록/조회/수정/에러를 확인한 뒤 지운다.
    /// - `table_options`: CREATE TABLE 뒤에 붙일 옵션 (MySQL 문자셋 등)
    /// - `update_value`: `c_text`에 넣을 SQL 식 (DB마다 문자열 연결 문법이 다르다)
    async fn check_live_sql(url: &str, cases: &[Case], table_options: &str, update_value: &str) {
        use futures::FutureExt;

        let locale = Locale::new("utf-8", "Asia/Seoul").unwrap();
        let src = super::super::connect(url, locale).await.expect("connect");
        let table = unique_table();
        let defs: Vec<String> = cases.iter().map(|(c, t, _, _)| format!("{c} {t}")).collect();
        let create = format!(
            "CREATE TABLE {table} (id INT PRIMARY KEY, {}) {table_options}",
            defs.join(", ")
        );
        src.execute(None, &create).await.expect("create table");

        let body = async {
            let values: Vec<&str> = cases.iter().map(|c| c.2).collect();
            let nulls = vec!["NULL"; cases.len()];
            let insert = format!(
                "INSERT INTO {table} VALUES (1, {}), (2, {})",
                values.join(", "),
                nulls.join(", ")
            );
            match src.execute(None, &insert).await.expect("insert") {
                QueryResult::Message(m) => assert_eq!(m, "2 rows affected"),
                other => panic!("unexpected {other:?}"),
            }

            let tables = src.list_containers().await.unwrap();
            assert!(tables.contains(&table), "{table} not in {tables:?}");

            let (columns, mut rows) = expect_rows(src.fetch(&table, 100).await.unwrap());
            let mut expected_columns = vec!["id".to_string()];
            expected_columns.extend(cases.iter().map(|c| c.0.to_string()));
            assert_eq!(columns, expected_columns);
            assert_eq!(rows.len(), 2);
            rows.sort_by_key(|r| r[0].parse::<i64>().unwrap());
            assert_all_decoded(&columns, &rows);

            // 틀린 값을 한 번에 모두 보여주도록 모아서 검사한다.
            assert_eq!(rows[0][0], "1");
            let mut mismatches = Vec::new();
            for ((column, ty, _, expected), actual) in cases.iter().zip(&rows[0][1..]) {
                let same = if column.starts_with("c_json") {
                    let parse = |s: &str| serde_json::from_str::<serde_json::Value>(s).ok();
                    parse(actual).is_some() && parse(actual) == parse(expected)
                } else {
                    actual == expected
                };
                if !same {
                    mismatches.push(format!("{column} ({ty}): expected {expected:?}, got {actual:?}"));
                }
            }
            assert!(
                mismatches.is_empty(),
                "decode mismatches:\n{}",
                mismatches.join("\n")
            );
            assert_eq!(rows[1][0], "2");
            assert!(rows[1][1..].iter().all(|c| c == "NULL"), "{:?}", rows[1]);

            let update = format!("UPDATE {table} SET c_text = {update_value}");
            match src.execute(None, &update).await.expect("update") {
                QueryResult::Message(m) => assert_eq!(m, "2 rows affected"),
                other => panic!("unexpected {other:?}"),
            }
            let select = format!("SELECT c_text FROM {table} WHERE id = 2");
            let (_, rows) = expect_rows(src.execute(None, &select).await.unwrap());
            assert_eq!(rows, vec![vec!["u2".to_string()]]);

            assert!(src.execute(None, "SELEC 1").await.is_err());
            let missing_column = format!("SELECT nope FROM {table}");
            assert!(src.execute(None, &missing_column).await.is_err());
        };
        // 검사가 실패해도 테이블은 지우고 나서 패닉을 다시 던진다.
        let outcome = std::panic::AssertUnwindSafe(body).catch_unwind().await;
        let dropped = src.execute(None, &format!("DROP TABLE {table}")).await;
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
        dropped.expect("drop table");
        assert!(!src.list_containers().await.unwrap().contains(&table));
    }

    #[tokio::test]
    async fn live_postgres() {
        let Some(url) = live_url("POLYDB_TEST_POSTGRES_URL") else {
            return;
        };
        check_live_sql(&url, PG_CASES, "", "'u' || id").await;
    }

    #[tokio::test]
    async fn live_mysql() {
        let Some(url) = live_url("POLYDB_TEST_MYSQL_URL") else {
            return;
        };
        let options = "DEFAULT CHARSET=utf8mb4";
        check_live_sql(&url, MYSQL_CASES, options, "CONCAT('u', id)").await;
    }

    /// `mariadb://` 스킴도 받으므로 `connect`의 스킴 변환까지 같이 확인된다.
    #[tokio::test]
    async fn live_mariadb() {
        let Some(url) = live_url("POLYDB_TEST_MARIADB_URL") else {
            return;
        };
        let options = "DEFAULT CHARSET=utf8mb4";
        check_live_sql(&url, MYSQL_CASES, options, "CONCAT('u', id)").await;
    }
}
