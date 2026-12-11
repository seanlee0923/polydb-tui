//! JSON 도큐먼트를 접었다 펼 수 있는 트리 줄 목록으로 펼친다.

use std::collections::HashSet;

use serde_json::Value;

/// 경로 구분자. 필드 이름에 들어갈 일이 거의 없는 제어 문자를 쓴다.
const SEP: char = '\u{1f}';

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueKind {
    Container,
    String,
    Number,
    Bool,
    Null,
    /// ObjectId, Date 같은 Extended JSON 특수 타입
    Special,
}

#[derive(Debug, Clone)]
pub struct TreeLine {
    pub depth: usize,
    /// 접기/펴기 상태를 기억하기 위한 고유 경로
    pub path: String,
    pub key: String,
    pub value: String,
    pub kind: ValueKind,
    pub expandable: bool,
    pub expanded: bool,
}

/// 도큐먼트를 화면에 보일 줄 목록으로 펼친다. `expanded`에 들어 있는 경로만 펼친다.
pub fn flatten(doc: &Value, expanded: &HashSet<String>) -> Vec<TreeLine> {
    let mut out = Vec::new();
    walk(doc, "", 0, expanded, &mut out);
    out
}

/// 펼칠 수 있는 모든 경로 (전체 펼치기용)
pub fn all_paths(doc: &Value) -> HashSet<String> {
    let mut all = HashSet::new();
    collect_paths(doc, "", &mut all);
    all
}

/// 경로가 가리키는 값 (복사용)
pub fn value_at<'a>(doc: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = doc;
    for key in path.split(SEP).skip(1) {
        cur = match cur {
            Value::Object(o) => o.get(key)?,
            Value::Array(a) => {
                let idx = key.strip_prefix('[')?.strip_suffix(']')?.parse::<usize>().ok()?;
                a.get(idx)?
            }
            _ => return None,
        };
    }
    Some(cur)
}

/// 부모 줄의 경로. 최상위 필드면 `None`.
pub fn parent_path(path: &str) -> Option<&str> {
    let idx = path.rfind(SEP)?;
    (idx > 0).then(|| &path[..idx])
}

/// 한 줄 요약에 쓸 짧은 값 표현
pub fn short_value(v: &Value) -> String {
    if let Some(s) = special(v) {
        return s;
    }
    match v {
        Value::String(s) => s.clone(),
        Value::Object(o) => format!("{{{} fields}}", o.len()),
        Value::Array(a) => format!("[{} items]", a.len()),
        other => other.to_string(),
    }
}

fn children(v: &Value) -> Vec<(String, &Value)> {
    match v {
        Value::Object(o) => o.iter().map(|(k, v)| (k.clone(), v)).collect(),
        Value::Array(a) => a.iter().enumerate().map(|(i, v)| (format!("[{i}]"), v)).collect(),
        _ => Vec::new(),
    }
}

fn walk(v: &Value, parent: &str, depth: usize, expanded: &HashSet<String>, out: &mut Vec<TreeLine>) {
    for (key, child) in children(v) {
        let path = format!("{parent}{SEP}{key}");
        let (value, kind, expandable) = describe(child);
        let is_open = expandable && expanded.contains(&path);
        out.push(TreeLine {
            depth,
            path: path.clone(),
            key,
            value,
            kind,
            expandable,
            expanded: is_open,
        });
        if is_open {
            walk(child, &path, depth + 1, expanded, out);
        }
    }
}

fn collect_paths(v: &Value, parent: &str, all: &mut HashSet<String>) {
    for (key, child) in children(v) {
        let path = format!("{parent}{SEP}{key}");
        if describe(child).2 {
            collect_paths(child, &path, all);
            all.insert(path);
        }
    }
}

fn describe(v: &Value) -> (String, ValueKind, bool) {
    if let Some(s) = special(v) {
        return (s, ValueKind::Special, false);
    }
    match v {
        Value::Object(o) if o.is_empty() => ("{}".into(), ValueKind::Container, false),
        Value::Array(a) if a.is_empty() => ("[]".into(), ValueKind::Container, false),
        Value::Object(o) => (format!("{{{} fields}}", o.len()), ValueKind::Container, true),
        Value::Array(a) => (format!("[{} items]", a.len()), ValueKind::Container, true),
        Value::String(s) => (format!("\"{s}\""), ValueKind::String, false),
        Value::Number(n) => (n.to_string(), ValueKind::Number, false),
        Value::Bool(b) => (b.to_string(), ValueKind::Bool, false),
        Value::Null => ("null".into(), ValueKind::Null, false),
    }
}

/// `{"$oid": "..."}` 처럼 키가 하나이고 `$`로 시작하는 Extended JSON 값을
/// `ObjectId("...")` 같은 읽기 쉬운 형태로 바꾼다.
fn special(v: &Value) -> Option<String> {
    let obj = v.as_object()?;
    if obj.len() != 1 {
        return None;
    }
    let (key, inner) = obj.iter().next()?;
    let name = match key.as_str() {
        "$oid" => "ObjectId",
        "$date" => "Date",
        "$numberDecimal" => "Decimal",
        "$numberLong" => "Long",
        "$numberDouble" => "Double",
        "$binary" => "Binary",
        "$timestamp" => "Timestamp",
        "$regularExpression" => "Regex",
        k if k.starts_with('$') => k,
        _ => return None,
    };
    let text = match inner {
        Value::String(s) => s.clone(),
        // {"$date": {"$numberLong": "..."}} 같은 중첩 표현
        other => special(other).unwrap_or_else(|| other.to_string()),
    };
    Some(format!("{name}({text})"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn doc() -> Value {
        json!({
            "_id": {"$oid": "64f1a2b3c4d5e6f708091a2b"},
            "name": "kim",
            "age": 28,
            "address": {"city": "Seoul", "zip": null},
            "tags": ["a", "b"],
            "empty": {}
        })
    }

    #[test]
    fn collapsed_by_default() {
        let lines = flatten(&doc(), &HashSet::new());
        let keys: Vec<_> = lines.iter().map(|l| l.key.as_str()).collect();
        assert_eq!(keys, vec!["_id", "name", "age", "address", "tags", "empty"]);
        assert_eq!(lines[0].value, "ObjectId(64f1a2b3c4d5e6f708091a2b)");
        assert_eq!(lines[0].kind, ValueKind::Special);
        assert!(lines[3].expandable && !lines[3].expanded);
        assert_eq!(lines[3].value, "{2 fields}");
        assert!(!lines[5].expandable);
    }

    #[test]
    fn expands_selected_path() {
        let d = doc();
        let address = flatten(&d, &HashSet::new())[3].path.clone();
        let lines = flatten(&d, &HashSet::from([address]));
        assert_eq!(lines.len(), 8);
        assert_eq!(lines[4].key, "city");
        assert_eq!(lines[4].depth, 1);
        assert_eq!(lines[5].value, "null");
    }

    #[test]
    fn expand_all_opens_everything() {
        let d = doc();
        let lines = flatten(&d, &all_paths(&d));
        assert_eq!(lines.len(), 10);
        assert_eq!(lines[8].key, "[1]");
    }

    #[test]
    fn finds_value_by_path() {
        let d = doc();
        let lines = flatten(&d, &all_paths(&d));
        let tags1 = lines.iter().find(|l| l.key == "[1]").unwrap();
        assert_eq!(value_at(&d, &tags1.path), Some(&json!("b")));
        let address = lines.iter().find(|l| l.key == "address").unwrap();
        assert_eq!(
            value_at(&d, &address.path),
            Some(&json!({"city": "Seoul", "zip": null}))
        );
        assert_eq!(
            parent_path(&tags1.path),
            Some(lines.iter().find(|l| l.key == "tags").unwrap().path.as_str())
        );
    }

    #[test]
    fn short_values() {
        assert_eq!(
            short_value(&json!({"$date": "2024-01-01T00:00:00Z"})),
            "Date(2024-01-01T00:00:00Z)"
        );
        assert_eq!(short_value(&json!({"a": 1, "b": 2})), "{2 fields}");
        assert_eq!(short_value(&json!("x")), "x");
    }
}
