//! 데이터 소스 추상화.
//!
//! RDB(SQLite, PostgreSQL, MySQL, SQL Server), 도큐먼트 DB(MongoDB), 키-값 DB(Redis)를
//! 하나의 trait 뒤에 숨겨서 UI 코드는 어떤 DB에 붙어 있는지 몰라도 되도록 한다.

mod mongo;
mod mssql;
mod redis;
mod sql;

pub use mongo::MongoSource;
pub use mssql::MssqlSource;
// `redis` 크레이트와 이름이 겹치므로 self:: 로 이 모듈임을 분명히 한다.
pub use self::redis::RedisSource;
pub use sql::SqlSource;

use std::sync::Arc;

use crate::locale::Locale;

use anyhow::Result;
use async_trait::async_trait;

/// 데이터 소스의 종류. UI에서 쿼리 입력창 안내 문구 등을 바꿀 때 쓴다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    /// 테이블/행 기반 (SQL)
    Relational,
    /// 컬렉션/도큐먼트 기반
    Document,
    /// 키-값 기반 (Redis)
    KeyValue,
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

    /// 화면에 표시할 연결 이름 (비밀번호는 가린다)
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

    /// 테이블 구조 (컬럼, 타입 등). 도큐먼트 DB는 샘플에서 추론한다.
    async fn describe(&self, container: &str) -> Result<QueryResult> {
        let _ = container;
        anyhow::bail!("이 DB는 구조 보기를 지원하지 않습니다")
    }
}

/// 연결 문자열을 보고 적절한 소스를 연다.
///
/// - `mongodb://...`, `mongodb+srv://...` → MongoDB
/// - `postgres://...`, `postgresql://...` → PostgreSQL
/// - `mysql://...`, `mariadb://...` → MySQL
/// - `mssql://...`, `sqlserver://...` → SQL Server
/// - `redis://...`, `rediss://...`(TLS) → Redis
/// - `sqlite://path` 또는 그냥 파일 경로 → SQLite
///
/// `locale`은 UTF-8이 아닌 값을 읽을 인코딩과 시각을 보여 줄 시간대다.
/// SQL Server는 컬럼 콜레이션으로 문자열을 디코딩하고 `datetimeoffset`은 저장된 오프셋 그대로 보여 주므로 쓰지 않는다.
pub async fn connect(url: &str, locale: Locale) -> Result<Arc<dyn DataSource>> {
    install_crypto_provider();
    let scheme = url.split_once("://").map(|(s, _)| s.to_ascii_lowercase());
    Ok(match scheme.as_deref() {
        Some("mongodb" | "mongodb+srv") => Arc::new(MongoSource::connect(url, locale).await?),
        Some("postgres" | "postgresql") => Arc::new(SqlSource::postgres(url, locale).await?),
        Some("mysql") => Arc::new(SqlSource::mysql(url, locale).await?),
        Some("mariadb") => {
            let url = format!("mysql://{}", &url["mariadb://".len()..]);
            Arc::new(SqlSource::mysql(&url, locale).await?)
        }
        Some("redis" | "rediss") => Arc::new(RedisSource::connect(url, locale).await?),
        Some("mssql" | "sqlserver") => Arc::new(MssqlSource::connect(url).await?),
        Some("sqlite") => Arc::new(SqlSource::sqlite(&url["sqlite://".len()..], locale).await?),
        Some(other) => anyhow::bail!("지원하지 않는 DB 종류입니다: {other}://"),
        None => Arc::new(SqlSource::sqlite(url, locale).await?),
    })
}

/// rustls의 프로세스 기본 암호화 백엔드를 aws-lc-rs(양자내성 키 교환 지원)로 정한다.
///
/// 의존성들이 ring과 aws-lc-rs를 둘 다 켜기 때문에 rustls가 기본값을 스스로 고르지 못하고,
/// 기본값에 의존하는 드라이버(redis 등)가 TLS 연결 시 패닉한다. 여러 번 불려도 안전하다.
pub fn install_crypto_provider() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // 이미 다른 곳에서 설치했다면 그 값을 그대로 쓴다.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });
}

/// 연결 문자열에서 비밀번호를 `***`로 가린다.
/// `postgres://user:pass@host/db` → `postgres://user:***@host/db`
pub fn redact_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    // userinfo는 첫 번째 '/' 이전의 마지막 '@' 앞부분
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let Some(at) = rest[..authority_end].rfind('@') else {
        return url.to_string();
    };
    let userinfo = &rest[..at];
    match userinfo.split_once(':') {
        Some((user, _)) => format!("{scheme}://{user}:***{}", &rest[at..]),
        None => url.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_password() {
        assert_eq!(
            redact_url("postgres://me:s3cr@t@localhost:5432/app"),
            "postgres://me:***@localhost:5432/app"
        );
        assert_eq!(
            redact_url("mysql://root@localhost/db"),
            "mysql://root@localhost/db"
        );
        assert_eq!(redact_url("mongodb://localhost/db"), "mongodb://localhost/db");
        assert_eq!(redact_url("./file.db"), "./file.db");
    }

    #[tokio::test]
    async fn rejects_unknown_scheme() {
        let err = connect("cassandra://localhost", Locale::default())
            .await
            .err()
            .unwrap();
        assert!(err.to_string().contains("cassandra"));
    }

    #[tokio::test]
    async fn opens_sqlite_by_scheme() {
        let src = connect("sqlite://:memory:", Locale::default()).await.unwrap();
        assert_eq!(src.kind(), SourceKind::Relational);
    }
}
