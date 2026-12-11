//! 쿼리 결과 내보내기 (`:w result.csv`, `:w result.json`, `:w result.jsonl`).
//!
//! CSV/TSV는 설정한 인코딩(`export_encoding`, `:w ++enc=...`)으로 저장한다.
//! JSON은 표준(RFC 8259)상 UTF-8만 허용되므로 항상 BOM 없는 UTF-8이다.

use std::{collections::BTreeSet, fs, path::Path};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};

use crate::{locale::ExportEncoding, source::QueryResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Csv,
    Tsv,
    Json,
    JsonLines,
}

impl Format {
    pub fn from_path(path: &Path) -> Result<Self> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        Ok(match ext.as_str() {
            "csv" => Self::Csv,
            "tsv" => Self::Tsv,
            "json" => Self::Json,
            "jsonl" | "ndjson" => Self::JsonLines,
            _ => bail!("확장자로 형식을 알 수 없습니다 (.csv .tsv .json .jsonl 지원)"),
        })
    }
}

/// 결과를 파일로 저장하고, 저장한 행 수를 돌려준다.
/// `force`가 아니면 기존 파일을 덮어쓰지 않는다 (vim `:w` / `:w!`).
/// `explicit`은 인코딩을 `++enc=`로 직접 골랐는지: JSON에 UTF-8이 아닌 인코딩을 고르면 에러로 알려 준다.
pub fn write(
    result: &QueryResult,
    path: &Path,
    force: bool,
    encoding: ExportEncoding,
    explicit: bool,
) -> Result<usize> {
    let format = Format::from_path(path)?;
    let text_table = matches!(format, Format::Csv | Format::Tsv);
    if explicit && !text_table && !encoding.is_plain_utf8() {
        bail!("JSON은 항상 UTF-8로 저장합니다 (++enc 는 .csv/.tsv 에만 쓸 수 있습니다)");
    }
    if path.exists() && !force {
        bail!("E13: File exists (덮어쓰려면 :w! 사용)");
    }
    let (bytes, count) = render(result, format)?;
    let bytes = if text_table {
        // render는 항상 UTF-8을 만든다
        encoding.encode(std::str::from_utf8(&bytes)?)?
    } else {
        bytes
    };
    fs::write(path, bytes).with_context(|| format!("{} 에 쓸 수 없습니다", path.display()))?;
    Ok(count)
}

pub fn render(result: &QueryResult, format: Format) -> Result<(Vec<u8>, usize)> {
    let (columns, rows) = table(result)?;
    let count = rows.len();
    let bytes = match format {
        Format::Csv | Format::Tsv => {
            let mut w = csv::WriterBuilder::new()
                .delimiter(if format == Format::Tsv { b'\t' } else { b',' })
                .from_writer(Vec::new());
            w.write_record(&columns)?;
            for row in &rows {
                w.write_record(row)?;
            }
            w.into_inner().map_err(|e| anyhow::anyhow!("{e}"))?
        }
        Format::Json | Format::JsonLines => {
            let objects = objects(result)?;
            if format == Format::Json {
                serde_json::to_vec_pretty(&objects)?
            } else {
                let mut out = Vec::new();
                for o in &objects {
                    serde_json::to_writer(&mut out, o)?;
                    out.push(b'\n');
                }
                out
            }
        }
    };
    Ok((bytes, count))
}

/// 결과를 표 형태로. 도큐먼트는 최상위 필드를 컬럼으로 펼치고, 중첩 값은 JSON 문자열로 쓴다.
pub fn table(result: &QueryResult) -> Result<(Vec<String>, Vec<Vec<String>>)> {
    match result {
        QueryResult::Rows { columns, rows } => Ok((columns.clone(), rows.clone())),
        QueryResult::Documents(docs) => {
            let mut keys: Vec<String> = Vec::new();
            let mut seen = BTreeSet::new();
            for d in docs {
                if let Some(o) = d.as_object() {
                    for k in o.keys() {
                        if seen.insert(k.clone()) {
                            keys.push(k.clone());
                        }
                    }
                }
            }
            let rows = docs
                .iter()
                .map(|d| {
                    keys.iter()
                        .map(|k| d.get(k).map(cell).unwrap_or_default())
                        .collect()
                })
                .collect();
            Ok((keys, rows))
        }
        _ => bail!("내보낼 결과가 없습니다"),
    }
}

fn objects(result: &QueryResult) -> Result<Vec<Value>> {
    match result {
        QueryResult::Documents(docs) => Ok(docs.clone()),
        QueryResult::Rows { columns, rows } => Ok(rows
            .iter()
            .map(|r| {
                let mut m = Map::new();
                for (c, v) in columns.iter().zip(r) {
                    m.insert(c.clone(), Value::String(v.clone()));
                }
                Value::Object(m)
            })
            .collect()),
        _ => bail!("내보낼 결과가 없습니다"),
    }
}

/// 셀 하나를 문자열로 (문자열은 따옴표 없이, 나머지는 JSON)
pub fn cell(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rows() -> QueryResult {
        QueryResult::Rows {
            columns: vec!["id".into(), "note".into()],
            rows: vec![
                vec!["1".into(), "hello, \"world\"".into()],
                vec!["2".into(), "줄\n바꿈".into()],
            ],
        }
    }

    #[test]
    fn csv_quotes_properly() {
        let (bytes, n) = render(&rows(), Format::Csv).unwrap();
        assert_eq!(n, 2);
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "id,note\n1,\"hello, \"\"world\"\"\"\n2,\"줄\n바꿈\"\n"
        );
    }

    #[test]
    fn documents_flatten_to_columns() {
        let docs = QueryResult::Documents(vec![json!({"a": 1, "b": {"x": 1}}), json!({"c": "s", "a": null})]);
        let (cols, rows) = table(&docs).unwrap();
        assert_eq!(cols, vec!["a", "b", "c"]);
        assert_eq!(rows[0], vec!["1", "{\"x\":1}", ""]);
        assert_eq!(rows[1], vec!["", "", "s"]);
    }

    #[test]
    fn json_lines() {
        let (bytes, _) = render(&rows(), Format::JsonLines).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert!(text.starts_with(r#"{"id":"1","note":"hello, \"world\""}"#));
    }

    #[test]
    fn refuses_overwrite_without_force() {
        let path = std::env::temp_dir().join(format!("polydb-export-{}.csv", std::process::id()));
        let utf8 = ExportEncoding::default();
        write(&rows(), &path, true, utf8, false).unwrap();
        assert!(
            write(&rows(), &path, false, utf8, false)
                .unwrap_err()
                .to_string()
                .starts_with("E13")
        );
        assert_eq!(write(&rows(), &path, true, utf8, false).unwrap(), 2);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn writes_csv_in_chosen_encoding() {
        let dir = std::env::temp_dir();
        let pid = std::process::id();
        let korean = QueryResult::Rows {
            columns: vec!["이름".into()],
            rows: vec![vec!["한글".into()]],
        };

        let bom = dir.join(format!("polydb-bom-{pid}.csv"));
        write(
            &korean,
            &bom,
            true,
            ExportEncoding::parse("utf-8-bom").unwrap(),
            false,
        )
        .unwrap();
        assert_eq!(fs::read(&bom).unwrap(), "\u{feff}이름\n한글\n".as_bytes());

        let cp949 = dir.join(format!("polydb-cp949-{pid}.tsv"));
        write(
            &korean,
            &cp949,
            true,
            ExportEncoding::parse("cp949").unwrap(),
            true,
        )
        .unwrap();
        let (expected, _, _) = encoding_rs::EUC_KR.encode("이름\n한글\n");
        assert_eq!(fs::read(&cp949).unwrap(), expected.as_ref());

        // JSON은 설정과 상관없이 UTF-8, ++enc 로 직접 고르면 에러
        let json = dir.join(format!("polydb-enc-{pid}.json"));
        let enc = ExportEncoding::parse("cp949").unwrap();
        write(&korean, &json, true, enc, false).unwrap();
        assert!(
            String::from_utf8(fs::read(&json).unwrap())
                .unwrap()
                .contains("한글")
        );
        assert!(write(&korean, &json, true, enc, true).is_err());

        for p in [bom, cp949, json] {
            let _ = fs::remove_file(p);
        }
    }

    #[test]
    fn unknown_extension() {
        assert!(Format::from_path(Path::new("out.xlsx")).is_err());
    }
}
