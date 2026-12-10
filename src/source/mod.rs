//! 데이터 소스 추상화.
//!
//! RDB(SQLite 등)와 도큐먼트 DB(MongoDB 등)를 하나의 trait 뒤에 숨겨서
//! UI 코드는 어떤 DB에 붙어 있는지 몰라도 되도록 한다.

mod mongo;
mod sqlite;

pub use mongo::MongoSource;
pub use sqlite::SqliteSource;

use anyhow::Result;
use async_trait::async_trait;

/// 데이터 소스의 종류. UI에서 쿼리 입력창 안내 문구 등을 바꿀 때 쓴다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    /// 테이블/행 기반 (SQL)
    Relational,
    /// 컬렉션/도큐먼트 기반
    Document,
}

/// 쿼리 실행 결과.
#[derive(Debug, Clone)]
pub enum QueryResult {
    /// 아직 아무것도 실행하지 않음
    Empty,
    /// RDB 결과: 컬럼 이름 + 문자열로 변환된 행들
    Rows {
        columns: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    /// 도큐먼트 DB 결과: JSON으로 변환된 도큐먼트들
    Documents(Vec<serde_json::Value>),
    /// 행을 반환하지 않는 명령의 결과 (INSERT/UPDATE 등)
    Message(String),
}

#[async_trait]
pub trait DataSource: Send + Sync {
    fn kind(&self) -> SourceKind;

    /// 화면에 표시할 연결 이름
    fn label(&self) -> String;

    /// 테이블 또는 컬렉션 목록
    async fn list_containers(&self) -> Result<Vec<String>>;

    /// 테이블/컬렉션의 앞부분을 가져온다.
    async fn fetch(&self, container: &str, limit: usize) -> Result<QueryResult>;

    /// 사용자가 입력한 쿼리를 실행한다.
    /// - SQL 소스: `query`는 SQL 문장, `container`는 무시
    /// - 도큐먼트 소스: `query`는 JSON 필터, `container`는 대상 컬렉션
    async fn execute(&self, container: Option<&str>, query: &str) -> Result<QueryResult>;

    /// 테이블/컬렉션을 열었을 때 입력창에 미리 채워 둘 기본 쿼리
    fn default_query(&self, container: &str, limit: usize) -> String;
}

/// 연결 문자열을 보고 적절한 소스를 연다.
///
/// - `mongodb://...` 또는 `mongodb+srv://...` → MongoDB
/// - `sqlite://path` 또는 그냥 파일 경로 → SQLite
pub async fn connect(target: &str) -> Result<Box<dyn DataSource>> {
    if target.starts_with("mongodb://") || target.starts_with("mongodb+srv://") {
        Ok(Box::new(MongoSource::connect(target).await?))
    } else {
        let path = target.strip_prefix("sqlite://").unwrap_or(target);
        Ok(Box::new(SqliteSource::open(path)?))
    }
}
