use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use async_trait::async_trait;
use futures::TryStreamExt;
use mongodb::{
    Client, Database,
    bson::{Bson, Document, doc},
    options::ClientOptions,
};

use chrono::{DateTime, Utc};

use super::{DataSource, QueryResult, SourceKind};
use crate::locale::{Locale, Zone};

pub struct MongoSource {
    db: Database,
    locale: Locale,
}

impl MongoSource {
    pub async fn connect(uri: &str, locale: Locale) -> Result<Self> {
        super::install_crypto_provider();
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
        Ok(Self { db, locale })
    }

    async fn find(&self, collection: &str, filter: Document, limit: usize) -> Result<QueryResult> {
        let coll = self.db.collection::<Document>(collection);
        let mut cursor = coll.find(filter).limit(limit as i64).await?;
        let mut docs = Vec::new();
        while let Some(doc) = cursor.try_next().await? {
            // ObjectId, Date 등은 relaxed Extended JSON 형태로 변환된다.
            let mut json = Bson::Document(doc).into_relaxed_extjson();
            localize_dates(&mut json, &self.locale.timezone);
            docs.push(json);
        }
        Ok(QueryResult::Documents(docs))
    }
}

/// `{"$date": "2024-01-01T00:00:00Z"}`(항상 UTC)를 설정한 시간대로 바꾼다.
/// 오프셋이 붙은 ISO 8601이라 Extended JSON으로도 그대로 유효하다.
/// 9999년 이후처럼 `{"$numberLong": ...}`로 표현된 날짜는 그대로 둔다.
fn localize_dates(value: &mut serde_json::Value, zone: &Zone) {
    match value {
        serde_json::Value::Object(map) => {
            if map.len() == 1
                && let Some(serde_json::Value::String(s)) = map.get_mut("$date")
            {
                if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
                    *s = zone.iso(dt.with_timezone(&Utc));
                }
                return;
            }
            map.values_mut().for_each(|v| localize_dates(v, zone));
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(|v| localize_dates(v, zone)),
        _ => {}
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
        self.find(collection, parse_filter(query)?, MAX_DOCS).await
    }

    fn default_query(&self, _container: &str, _limit: usize) -> String {
        "{}".to_string()
    }

    async fn describe(&self, container: &str) -> Result<QueryResult> {
        let coll = self.db.collection::<Document>(container);
        let mut cursor = coll.find(Document::new()).limit(SCHEMA_SAMPLE as i64).await?;
        let mut docs = Vec::new();
        while let Some(doc) = cursor.try_next().await? {
            docs.push(doc);
        }
        if docs.is_empty() {
            bail!("{container} 에 도큐먼트가 없어서 구조를 추론할 수 없습니다");
        }
        Ok(infer_schema(&docs))
    }
}

/// filter 쿼리 결과의 최대 개수
const MAX_DOCS: usize = 1000;
/// 구조 추론에 쓸 샘플 개수
const SCHEMA_SAMPLE: usize = 200;
/// 중첩 필드를 몇 단계까지 펼칠지
const SCHEMA_DEPTH: usize = 4;

/// 샘플 도큐먼트들에서 필드 경로별 타입과 등장 비율을 계산한다.
fn infer_schema(docs: &[Document]) -> QueryResult {
    use std::collections::BTreeMap;

    // 필드 경로 → (등장 횟수, 타입별 횟수)
    let mut fields: BTreeMap<String, (usize, BTreeMap<&'static str, usize>)> = BTreeMap::new();

    fn walk(
        doc: &Document,
        prefix: &str,
        depth: usize,
        fields: &mut BTreeMap<String, (usize, BTreeMap<&'static str, usize>)>,
    ) {
        for (key, value) in doc {
            let path = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            let entry = fields.entry(path.clone()).or_default();
            entry.0 += 1;
            *entry.1.entry(bson_type(value)).or_default() += 1;
            if let Bson::Document(inner) = value
                && depth + 1 < SCHEMA_DEPTH
            {
                walk(inner, &path, depth + 1, fields);
            }
        }
    }

    for doc in docs {
        walk(doc, "", 0, &mut fields);
    }

    let total = docs.len();
    let rows = fields
        .into_iter()
        .map(|(path, (count, types))| {
            let types = types
                .into_iter()
                .map(|(t, n)| {
                    if n == count {
                        t.to_string()
                    } else {
                        format!("{t}({n})")
                    }
                })
                .collect::<Vec<_>>()
                .join(" | ");
            vec![path, types, format!("{}%", count * 100 / total)]
        })
        .collect();
    QueryResult::Rows {
        columns: vec!["field".into(), "type".into(), format!("present (n={total})")],
        rows,
    }
}

fn bson_type(v: &Bson) -> &'static str {
    match v {
        Bson::Double(_) => "double",
        Bson::String(_) => "string",
        Bson::Document(_) => "object",
        Bson::Array(_) => "array",
        Bson::Boolean(_) => "bool",
        Bson::Null => "null",
        Bson::Int32(_) => "int",
        Bson::Int64(_) => "long",
        Bson::ObjectId(_) => "objectId",
        Bson::DateTime(_) => "date",
        Bson::Decimal128(_) => "decimal",
        Bson::Binary(_) => "binData",
        Bson::Timestamp(_) => "timestamp",
        Bson::RegularExpression(_) => "regex",
        Bson::JavaScriptCode(_) | Bson::JavaScriptCodeWithScope(_) => "javascript",
        Bson::Symbol(_) => "symbol",
        Bson::Undefined => "undefined",
        Bson::MaxKey => "maxKey",
        Bson::MinKey => "minKey",
        Bson::DbPointer(_) => "dbPointer",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_follow_timezone() {
        let mut v = serde_json::json!({
            "joined": {"$date": "2024-01-01T18:04:05Z"},
            "events": [{"at": {"$date": "2024-07-01T00:00:00.5Z"}}],
            "far": {"$date": {"$numberLong": "253402300800000"}},
            "note": "2024-01-01T18:04:05Z"
        });
        localize_dates(&mut v, &Zone::parse("Asia/Seoul").unwrap());
        assert_eq!(v["joined"]["$date"], "2024-01-02T03:04:05+09:00");
        assert_eq!(v["events"][0]["at"]["$date"], "2024-07-01T09:00:00.500+09:00");
        // 숫자로 표현된 날짜와 일반 문자열은 건드리지 않는다
        assert_eq!(v["far"]["$date"]["$numberLong"], "253402300800000");
        assert_eq!(v["note"], "2024-01-01T18:04:05Z");

        let mut utc = serde_json::json!({"$date": "2024-01-01T18:04:05Z"});
        localize_dates(&mut utc, &Zone::Utc);
        assert_eq!(utc["$date"], "2024-01-01T18:04:05Z");
    }

    #[test]
    fn infers_schema_from_samples() {
        let docs = vec![
            doc! { "_id": 1, "name": "kim", "address": { "city": "Seoul" } },
            doc! { "_id": 2, "name": Bson::Null, "tags": ["a"] },
        ];
        let QueryResult::Rows { columns, rows } = infer_schema(&docs) else {
            panic!()
        };
        assert_eq!(columns[2], "present (n=2)");
        let find = |f: &str| rows.iter().find(|r| r[0] == f).unwrap().clone();
        assert_eq!(find("_id"), vec!["_id", "int", "100%"]);
        assert_eq!(find("name"), vec!["name", "null(1) | string(1)", "100%"]);
        assert_eq!(find("address.city"), vec!["address.city", "string", "50%"]);
        assert_eq!(find("tags"), vec!["tags", "array", "50%"]);
    }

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

    // ── 실제 MongoDB에 붙는 통합 테스트 ──
    // POLYDB_TEST_MONGODB_URL이 없으면 아무것도 하지 않고 통과한다.
    // URL에는 데이터베이스 이름이 있어야 한다 (예: mongodb://localhost:27017/polydb_test).

    /// `execute`/`fetch` 결과에서 `name` 필드만 정렬해서 꺼낸다.
    fn names(result: QueryResult) -> Vec<String> {
        let QueryResult::Documents(docs) = result else {
            panic!("expected documents, got {result:?}");
        };
        let mut names: Vec<String> = docs
            .iter()
            .map(|d| d["name"].as_str().expect("name").to_string())
            .collect();
        names.sort();
        names
    }

    /// 사용자가 쿼리 입력창에 필터를 입력하고 실행한 것과 같다.
    async fn find(src: &MongoSource, collection: &str, filter: &str) -> Result<QueryResult> {
        src.execute(Some(collection), filter).await
    }

    #[tokio::test]
    async fn live_mongodb() {
        use futures::FutureExt;
        use mongodb::bson::{DateTime, Decimal128, oid::ObjectId};
        use serde_json::json;

        let Some(url) = std::env::var("POLYDB_TEST_MONGODB_URL")
            .ok()
            .filter(|u| !u.trim().is_empty())
        else {
            eprintln!("POLYDB_TEST_MONGODB_URL가 설정되지 않아 통합 테스트를 건너뜁니다");
            return;
        };
        let src = MongoSource::connect(&url, Locale::new("utf-8", "UTC").unwrap())
            .await
            .expect("connect");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let name = format!("polydb_it_{}_{}", std::process::id(), nanos % 1_000_000_000_000);
        let coll = src.db.collection::<Document>(&name);

        let (kim, lee, park) = (ObjectId::new(), ObjectId::new(), ObjectId::new());
        // 2024-01-02T03:04:05.123Z
        let joined = DateTime::from_millis(1_704_164_645_123);
        let balance: Decimal128 = "1234.50".parse().unwrap();
        coll.insert_many([
            doc! {
                "_id": kim, "name": "kim", "age": 28, "manager": lee,
                "profile": { "city": "Seoul", "tags": ["admin", "dev"], "address": { "zip": "04524" } },
                "scores": [90, 85.5, "n/a"], "joined": joined, "balance": balance,
                "active": true, "nickname": Bson::Null,
            },
            doc! {
                "_id": lee, "name": "lee", "age": 34,
                "profile": { "city": "Busan", "tags": [] },
                "scores": [], "joined": DateTime::from_millis(1_600_000_000_000),
            },
            doc! { "_id": park, "name": "park", "age": 41_i64, "profile": { "city": "Seoul" } },
        ])
        .await
        .expect("insert");

        let body = async {
            let collections = src.list_containers().await.unwrap();
            assert!(collections.contains(&name), "{name} not in {collections:?}");

            let QueryResult::Documents(docs) = src.fetch(&name, 100).await.unwrap() else {
                panic!("expected documents");
            };
            assert_eq!(docs.len(), 3);
            let k = docs.iter().find(|d| d["name"] == "kim").expect("kim");
            assert_eq!(k["_id"], json!({ "$oid": kim.to_hex() }));
            assert_eq!(k["manager"], json!({ "$oid": lee.to_hex() }));
            assert_eq!(k["age"], json!(28));
            assert_eq!(k["profile"]["city"], "Seoul");
            assert_eq!(k["profile"]["tags"], json!(["admin", "dev"]));
            assert_eq!(k["profile"]["address"]["zip"], "04524");
            assert_eq!(k["scores"], json!([90, 85.5, "n/a"]));
            assert_eq!(k["balance"], json!({ "$numberDecimal": "1234.50" }));
            assert_eq!(k["active"], json!(true));
            assert_eq!(k["nickname"], json!(null));
            let date = k["joined"]["$date"].as_str().expect("relaxed $date string");
            assert!(date.starts_with("2024-01-02T03:04:05"), "{date}");
            let p = docs.iter().find(|d| d["name"] == "park").expect("park");
            assert_eq!(p["age"], json!(41));

            assert_eq!(
                names(find(&src, &name, r#"{"age": {"$gt": 30}}"#).await.unwrap()),
                ["lee", "park"]
            );
            let by_oid = format!(r#"{{"_id": {{"$oid": "{}"}}}}"#, kim.to_hex());
            assert_eq!(names(find(&src, &name, &by_oid).await.unwrap()), ["kim"]);
            let combined = format!(
                r#"{{"manager": {{"$oid": "{}"}}, "age": {{"$gt": 20}}}}"#,
                lee.to_hex()
            );
            assert_eq!(names(find(&src, &name, &combined).await.unwrap()), ["kim"]);
            assert_eq!(
                names(find(&src, &name, r#"{"profile.city": "Seoul"}"#).await.unwrap()),
                ["kim", "park"]
            );
            let after = r#"{"joined": {"$gt": {"$date": "2023-01-01T00:00:00Z"}}}"#;
            assert_eq!(names(find(&src, &name, after).await.unwrap()), ["kim"]);
            assert_eq!(names(find(&src, &name, "").await.unwrap()).len(), 3);

            // 잘못된 JSON, 객체가 아닌 필터, 서버가 거부하는 연산자, 컬렉션 미선택은 모두 에러
            assert!(find(&src, &name, r#"{"age": "#).await.is_err());
            assert!(find(&src, &name, "[1]").await.is_err());
            assert!(find(&src, &name, r#"{"age": {"$nope": 1}}"#).await.is_err());
            assert!(src.execute(None, "{}").await.is_err());
        };
        // 검사가 실패해도 컬렉션은 지우고 나서 패닉을 다시 던진다.
        let outcome = std::panic::AssertUnwindSafe(body).catch_unwind().await;
        let dropped = coll.drop().await;
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
        dropped.expect("drop collection");
        assert!(!src.list_containers().await.unwrap().contains(&name));
    }
}
