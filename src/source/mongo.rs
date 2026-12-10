use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use async_trait::async_trait;
use futures::TryStreamExt;
use mongodb::{
    Client, Database,
    bson::{Bson, Document, doc},
    options::ClientOptions,
};

use super::{DataSource, QueryResult, SourceKind};

pub struct MongoSource {
    db: Database,
}

impl MongoSource {
    pub async fn connect(uri: &str) -> Result<Self> {
        let mut options = ClientOptions::parse(uri).await?;
        // 기본값(30초)은 서버가 없을 때 너무 오래 기다리게 된다.
        options.server_selection_timeout = Some(Duration::from_secs(5));
        options.connect_timeout = Some(Duration::from_secs(5));
        let client = Client::with_options(options)?;
        let db = client.default_database().ok_or_else(|| {
            anyhow!("URI에 데이터베이스 이름이 필요합니다 (예: mongodb://localhost:27017/mydb)")
        })?;
        // 드라이버는 실제 요청 전까지 연결하지 않으므로, ping으로 연결을 바로 확인한다.
        db.run_command(doc! { "ping": 1 }).await?;
        Ok(Self { db })
    }

    async fn find(&self, collection: &str, filter: Document, limit: usize) -> Result<QueryResult> {
        let coll = self.db.collection::<Document>(collection);
        let mut cursor = coll.find(filter).limit(limit as i64).await?;
        let mut docs = Vec::new();
        while let Some(doc) = cursor.try_next().await? {
            // ObjectId, Date 등은 relaxed Extended JSON 형태로 변환된다.
            docs.push(Bson::Document(doc).into_relaxed_extjson());
        }
        Ok(QueryResult::Documents(docs))
    }
}

/// 사용자가 입력한 JSON 문자열을 MongoDB 필터 도큐먼트로 바꾼다.
/// `{"_id": {"$oid": "..."}}` 같은 Extended JSON도 지원한다.
fn parse_filter(input: &str) -> Result<Document> {
    let input = input.trim();
    if input.is_empty() {
        return Ok(Document::new());
    }
    let json: serde_json::Value = serde_json::from_str(input)?;
    match Bson::try_from(json)? {
        Bson::Document(doc) => Ok(doc),
        _ => bail!("필터는 JSON 객체여야 합니다 (예: {{\"age\": {{\"$gt\": 20}}}})"),
    }
}

#[async_trait]
impl DataSource for MongoSource {
    fn kind(&self) -> SourceKind {
        SourceKind::Document
    }

    fn label(&self) -> String {
        format!("mongodb: {}", self.db.name())
    }

    async fn list_containers(&self) -> Result<Vec<String>> {
        let mut names = self.db.list_collection_names().await?;
        names.sort();
        Ok(names)
    }

    async fn fetch(&self, container: &str, limit: usize) -> Result<QueryResult> {
        self.find(container, Document::new(), limit).await
    }

    async fn execute(&self, container: Option<&str>, query: &str) -> Result<QueryResult> {
        let collection = container.ok_or_else(|| anyhow!("먼저 왼쪽에서 컬렉션을 선택하세요"))?;
        self.find(collection, parse_filter(query)?, 100).await
    }

    fn default_query(&self, _container: &str, _limit: usize) -> String {
        "{}".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_empty_filter() {
        assert!(parse_filter("  ").unwrap().is_empty());
    }

    #[test]
    fn parses_operator_filter() {
        let doc = parse_filter(r#"{"age": {"$gt": 20}}"#).unwrap();
        assert_eq!(doc.get_document("age").unwrap().get_i32("$gt").unwrap(), 20);
    }

    #[test]
    fn parses_extended_json_oid() {
        let doc = parse_filter(r#"{"_id": {"$oid": "64f1a2b3c4d5e6f708091a2b"}}"#).unwrap();
        assert!(doc.get_object_id("_id").is_ok());
    }

    #[test]
    fn rejects_non_object() {
        assert!(parse_filter("[1, 2]").is_err());
    }
}
