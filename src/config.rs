//! 연결 설정 파일 (`~/.config/polydb-tui/config.toml`).
//!
//! ```toml
//! [[connections]]
//! name = "local postgres"
//! url = "postgres://me:${PG_PASSWORD}@localhost:5432/app"
//! ```
//!
//! 비밀번호는 파일에 직접 쓰지 말고 `${ENV_VAR}` 형태로 환경 변수에서 읽는 것을 권장한다.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub connections: Vec<Connection>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Connection {
    pub name: String,
    pub url: String,
}

impl Config {
    /// 설정 파일을 읽는다. 기본 경로에 파일이 없으면 빈 설정을 돌려준다.
    /// `explicit`로 직접 지정한 경로가 없으면 에러를 낸다.
    pub fn load(path: &Path, explicit: bool) -> Result<Self> {
        if !path.exists() {
            if explicit {
                bail!("설정 파일이 없습니다: {}", path.display());
            }
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("설정 파일을 읽을 수 없습니다: {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("설정 파일 형식 오류: {}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self> {
        Ok(toml::from_str(text)?)
    }
}

/// `$XDG_CONFIG_HOME/polydb-tui/config.toml`, 없으면 `~/.config/polydb-tui/config.toml`
pub fn default_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("polydb-tui").join("config.toml")
}

/// 문자열 안의 `${VAR}`를 환경 변수 값으로 바꾼다.
pub fn expand_env(input: &str) -> Result<String> {
    expand_with(input, |name| std::env::var(name).ok())
}

fn expand_with(input: &str, lookup: impl Fn(&str) -> Option<String>) -> Result<String> {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            bail!("닫히지 않은 ${{ 가 있습니다: {input}");
        };
        let name = &after[..end];
        match lookup(name) {
            Some(value) => out.push_str(&value),
            None => bail!("환경 변수 {name} 가 설정되어 있지 않습니다"),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_connections() {
        let cfg = Config::parse(
            r#"
            [[connections]]
            name = "pg"
            url = "postgres://localhost/app"

            [[connections]]
            name = "mongo"
            url = "mongodb://localhost/test"
            "#,
        )
        .unwrap();
        assert_eq!(cfg.connections.len(), 2);
        assert_eq!(cfg.connections[1].name, "mongo");
    }

    #[test]
    fn empty_file_is_ok() {
        assert!(Config::parse("").unwrap().connections.is_empty());
    }

    #[test]
    fn missing_default_file_is_empty() {
        let cfg = Config::load(Path::new("/nonexistent/polydb.toml"), false).unwrap();
        assert!(cfg.connections.is_empty());
        assert!(Config::load(Path::new("/nonexistent/polydb.toml"), true).is_err());
    }

    #[test]
    fn expands_env_vars() {
        let lookup = |name: &str| (name == "PW").then(|| "s3cret".to_string());
        assert_eq!(
            expand_with("postgres://me:${PW}@host/db", lookup).unwrap(),
            "postgres://me:s3cret@host/db"
        );
        assert_eq!(expand_with("no vars", lookup).unwrap(), "no vars");
        assert!(expand_with("${MISSING}", lookup).is_err());
        assert!(expand_with("${PW", lookup).is_err());
    }
}
