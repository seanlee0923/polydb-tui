use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow};
use async_trait::async_trait;
use rusqlite::{Connection, types::ValueRef};

use super::{DataSource, QueryResult, SourceKind};

/// 한 번의 쿼리에서 가져올 최대 행 수 (너무 큰 결과로 UI가 멈추지 않도록)
const MAX_ROWS: usize = 1000;

pub struct SqliteSource {
    path: String,
    // rusqlite는 동기 API라서 spawn_blocking 안에서 쓰기 위해 Arc<Mutex<_>>로 감싼다.
    conn: Arc<Mutex<Connection>>,
}

impl SqliteSource {
    pub fn open(path: &str) -> Result<Self> {
        let conn = Connection::open(path)?;
        Ok(Self {
            path: path.to_string(),
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    async fn run(&self, sql: String) -> Result<QueryResult> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|_| anyhow!("SQLite 연결 잠금 실패"))?;
            run_sql(&conn, &sql)
        })
        .await?
    }
}

fn run_sql(conn: &Connection, sql: &str) -> Result<QueryResult> {
    let mut stmt = conn.prepare(sql)?;
    let columns: Vec<String> = stmt.column_names().map(String::from).collect();

    // 컬럼이 없으면 INSERT/UPDATE/DELETE 같은 명령
    if columns.is_empty() {
        let affected = stmt.execute([])?;
        return Ok(QueryResult::Message(format!("{affected} rows affected")));
    }

    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let mut cells = Vec::with_capacity(columns.len());
        for i in 0..columns.len() {
            cells.push(value_to_string(row.get_ref(i)?));
        }
        out.push(cells);
        if out.len() >= MAX_ROWS {
            break;
        }
    }
    Ok(QueryResult::Rows { columns, rows: out })
}

fn value_to_string(v: ValueRef<'_>) -> String {
    match v {
        ValueRef::Null => "NULL".to_string(),
        ValueRef::Integer(i) => i.to_string(),
        ValueRef::Real(f) => f.to_string(),
        ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned(),
        ValueRef::Blob(b) => format!("<blob {} bytes>", b.len()),
    }
}

/// 테이블 이름을 SQL 식별자로 안전하게 감싼다.
fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

#[async_trait]
impl DataSource for SqliteSource {
    fn kind(&self) -> SourceKind {
        SourceKind::Relational
    }

    fn label(&self) -> String {
        format!("sqlite: {}", self.path)
    }

    async fn list_containers(&self) -> Result<Vec<String>> {
        let result = self
            .run(
                "SELECT name FROM sqlite_master \
                 WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%' \
                 ORDER BY name"
                    .to_string(),
            )
            .await?;
        match result {
            QueryResult::Rows { rows, .. } => Ok(rows.into_iter().filter_map(|mut r| r.pop()).collect()),
            _ => Ok(Vec::new()),
        }
    }

    async fn fetch(&self, container: &str, limit: usize) -> Result<QueryResult> {
        self.run(self.default_query(container, limit)).await
    }

    async fn execute(&self, _container: Option<&str>, query: &str) -> Result<QueryResult> {
        self.run(query.to_string()).await
    }

    fn default_query(&self, container: &str, limit: usize) -> String {
        format!("SELECT * FROM {} LIMIT {limit}", quote_ident(container))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn sample() -> SqliteSource {
        let src = SqliteSource::open(":memory:").unwrap();
        src.execute(None, "CREATE TABLE users (id INTEGER, name TEXT, score REAL)")
            .await
            .unwrap();
        src.execute(None, "INSERT INTO users VALUES (1, 'kim', 9.5), (2, NULL, 7.0)")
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
    async fn fetches_rows() {
        let src = sample().await;
        match src.fetch("users", 10).await.unwrap() {
            QueryResult::Rows { columns, rows } => {
                assert_eq!(columns, vec!["id", "name", "score"]);
                assert_eq!(rows[0], vec!["1", "kim", "9.5"]);
                assert_eq!(rows[1][1], "NULL");
            }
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
}
