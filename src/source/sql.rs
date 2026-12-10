//! SQLite / PostgreSQL / MySQL 공통 구현 (sqlx).

use std::{str::FromStr, time::Duration};

use anyhow::Result;
use async_trait::async_trait;
use futures::TryStreamExt;
use sqlx::{
    AssertSqlSafe, Column, Either, Row, TypeInfo, ValueRef,
    mysql::{MySqlPool, MySqlPoolOptions, MySqlRow},
    postgres::{PgPool, PgPoolOptions, PgRow},
    sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions, SqliteRow},
    types::{
        Decimal, JsonValue, Uuid,
        chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc},
    },
};

use super::{DataSource, QueryResult, SourceKind, redact_url};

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
    ($pool:expr, $sql:expr, $decode:ident) => {{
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
                    rows.push((0..row.len()).map(|i| $decode(&row, i)).collect());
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
    Sqlite(SqlitePool),
    Postgres(PgPool),
    MySql(MySqlPool),
}

pub struct SqlSource {
    pool: Pool,
    label: String,
}

impl SqlSource {
    pub async fn sqlite(path: &str) -> Result<Self> {
        let opts = if path == ":memory:" {
            SqliteConnectOptions::from_str("sqlite::memory:")?
        } else {
            SqliteConnectOptions::new().filename(path).create_if_missing(true)
        };
        // SQLite는 연결 하나로 충분하고, :memory: DB는 연결이 끊기면 내용이 사라지므로
        // 연결을 계속 유지한다.
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .min_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(opts)
            .await?;
        Ok(Self {
            pool: Pool::Sqlite(pool),
            label: format!("sqlite: {path}"),
        })
    }

    pub async fn postgres(url: &str) -> Result<Self> {
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .acquire_timeout(Duration::from_secs(5))
            .connect(url)
            .await?;
        Ok(Self {
            pool: Pool::Postgres(pool),
            label: redact_url(url),
        })
    }

    pub async fn mysql(url: &str) -> Result<Self> {
        let pool = MySqlPoolOptions::new()
            .max_connections(4)
            .acquire_timeout(Duration::from_secs(5))
            .connect(url)
            .await?;
        Ok(Self {
            pool: Pool::MySql(pool),
            label: redact_url(url),
        })
    }

    async fn run(&self, sql: String) -> Result<QueryResult> {
        match &self.pool {
            Pool::Sqlite(p) => run_raw!(p, sql, decode_sqlite),
            Pool::Postgres(p) => run_raw!(p, sql, decode_pg),
            Pool::MySql(p) => run_raw!(p, sql, decode_mysql),
        }
    }

    /// 첫 번째 컬럼만 문자열 목록으로 가져온다.
    async fn first_column(&self, sql: &'static str) -> Result<Vec<String>> {
        match self.run(sql.to_string()).await? {
            QueryResult::Rows { rows, .. } => Ok(rows
                .into_iter()
                .filter_map(|r| r.into_iter().next())
                .collect()),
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

fn decode_sqlite(row: &SqliteRow, i: usize) -> String {
    check_null!(row, i);
    try_types!(row, i; String, i64, f64, bool);
    if let Ok(b) = row.try_get::<Vec<u8>, _>(i) {
        return bytes_to_string(&b);
    }
    unknown(row.columns()[i].type_info().name())
}

fn decode_pg(row: &PgRow, i: usize) -> String {
    check_null!(row, i);
    try_types!(row, i;
        String, i16, i32, i64, f32, f64, bool, Decimal,
        NaiveDateTime, DateTime<Utc>, NaiveDate, NaiveTime, Uuid, JsonValue,
    );
    if let Ok(b) = row.try_get::<Vec<u8>, _>(i) {
        return bytes_to_string(&b);
    }
    unknown(row.columns()[i].type_info().name())
}

fn decode_mysql(row: &MySqlRow, i: usize) -> String {
    check_null!(row, i);
    try_types!(row, i;
        String, i8, i16, i32, i64, u8, u16, u32, u64, f32, f64, Decimal,
        NaiveDateTime, DateTime<Utc>, NaiveDate, NaiveTime, JsonValue,
    );
    if let Ok(b) = row.try_get::<Vec<u8>, _>(i) {
        return bytes_to_string(&b);
    }
    unknown(row.columns()[i].type_info().name())
}

fn bytes_to_string(b: &[u8]) -> String {
    match std::str::from_utf8(b) {
        Ok(s) => s.to_string(),
        Err(_) => format!("<binary {} bytes>", b.len()),
    }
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
            Pool::Sqlite(_) => {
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
            Pool::Sqlite(_) => format!("\"{}\"", container.replace('"', "\"\"")),
        };
        format!("SELECT * FROM {table} LIMIT {limit}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn sample() -> SqlSource {
        let src = SqlSource::sqlite(":memory:").await.unwrap();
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
        match src.execute(None, "SELECT count(*) AS n, 1.5 * 2, 'x' || 'y' FROM users").await.unwrap() {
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

    #[test]
    fn quotes_identifiers() {
        assert_eq!(quote_double("users"), "\"users\"");
        assert_eq!(quote_double("app.users"), "\"app\".\"users\"");
        assert_eq!(quote_double("we\"ird"), "\"we\"\"ird\"");
        assert_eq!(quote_backtick("we`ird"), "`we``ird`");
    }
}
