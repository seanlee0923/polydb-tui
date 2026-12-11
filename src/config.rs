//! 연결 설정 파일 (`~/.config/polydb-tui/config.toml`).
//!
//! ```toml
//! [settings]
//! limit = 100              # 테이블을 열 때 가져올 행 수
//! query_timeout_secs = 60  # 0이면 제한 없음
//! history = true           # 쿼리 히스토리 저장 여부
//! encoding = "utf-8"        # UTF-8이 아닌 값을 읽을 인코딩 (예: cp949)
//! export_encoding = "utf-8" # :w 로 저장하는 CSV/TSV 인코딩 (엑셀용: utf-8-bom)
//! timezone = "local"        # 시각 표시·DB 세션 시간대 (예: UTC, Asia/Seoul, +09:00)
//!
//! [[connections]]
//! name = "prod (읽기 전용)"
//! url = "postgres://me:${PG_PASSWORD}@db.internal:5432/app"
//! readonly = true
//! timezone = "UTC"          # 연결마다 encoding / timezone 을 따로 줄 수 있다
//! ```
//!
//! 비밀번호는 파일에 직접 쓰지 말고 `${ENV_VAR}` 형태로 환경 변수에서 읽는 것을 권장한다.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::locale::{ExportEncoding, Locale};

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub settings: Settings,
    #[serde(default)]
    pub connections: Vec<Connection>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub limit: usize,
    pub query_timeout_secs: u64,
    pub history: bool,
    /// UTF-8로 읽을 수 없는 값을 다시 읽어 볼 인코딩
    pub encoding: String,
    /// `:w`로 저장하는 CSV/TSV의 인코딩
    pub export_encoding: String,
    /// 시각을 보여 줄 시간대 (`local`, `UTC`, `Asia/Seoul`, `+09:00`)
    pub timezone: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            limit: 100,
            query_timeout_secs: 60,
            history: true,
            encoding: "utf-8".to_string(),
            export_encoding: "utf-8".to_string(),
            timezone: "local".to_string(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Connection {
    pub name: String,
    pub url: String,
    /// true면 쓰기 쿼리를 막는다.
    #[serde(default)]
    pub readonly: bool,
    /// 이 연결에서만 쓸 인코딩 (없으면 settings.encoding)
    #[serde(default)]
    pub encoding: Option<String>,
    /// 이 연결에서만 쓸 시간대 (없으면 settings.timezone)
    #[serde(default)]
    pub timezone: Option<String>,
}

impl Settings {
    /// 연결에 적용할 인코딩·시간대 (연결별 설정이 있으면 그쪽이 우선)
    pub fn locale_for(&self, conn: &Connection) -> Result<Locale> {
        Locale::new(
            conn.encoding.as_deref().unwrap_or(&self.encoding),
            conn.timezone.as_deref().unwrap_or(&self.timezone),
        )
    }

    pub fn export_encoding(&self) -> Result<ExportEncoding> {
        ExportEncoding::parse(&self.export_encoding)
    }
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
        let cfg = Self::parse(&text).with_context(|| format!("설정 파일 형식 오류: {}", path.display()))?;
        warn_if_world_readable(path, &cfg);
        Ok(cfg)
    }

    pub fn parse(text: &str) -> Result<Self> {
        let cfg: Self = toml::from_str(text)?;
        if cfg.settings.limit == 0 {
            bail!("settings.limit 은 1 이상이어야 합니다");
        }
        // 잘못된 인코딩·시간대 이름은 연결할 때가 아니라 시작할 때 알려 준다.
        cfg.settings
            .export_encoding()
            .context("settings.export_encoding")?;
        cfg.settings
            .locale_for(&Connection::default())
            .context("settings.encoding / settings.timezone")?;
        for conn in &cfg.connections {
            cfg.settings
                .locale_for(conn)
                .with_context(|| format!("connections \"{}\"", conn.name))?;
        }
        Ok(cfg)
    }
}

/// URL에 비밀번호를 그대로 적었는데 다른 사용자도 읽을 수 있는 파일이면 경고한다.
#[cfg(unix)]
fn warn_if_world_readable(path: &Path, cfg: &Config) {
    use std::os::unix::fs::PermissionsExt;
    let has_inline_password = cfg
        .connections
        .iter()
        .any(|c| crate::source::redact_url(&c.url) != c.url && !c.url.contains("${"));
    if let Ok(meta) = std::fs::metadata(path)
        && has_inline_password
        && meta.permissions().mode() & 0o077 != 0
    {
        eprintln!(
            "경고: {} 에 비밀번호가 들어 있는데 다른 사용자도 읽을 수 있습니다. \
             `chmod 600 {}` 을 권장합니다.",
            path.display(),
            path.display()
        );
    }
}

#[cfg(not(unix))]
fn warn_if_world_readable(_path: &Path, _cfg: &Config) {}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn xdg_dir(var: &str, fallback: &[&str]) -> PathBuf {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| home().map(|h| fallback.iter().fold(h, |p, s| p.join(s))))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("polydb-tui")
}

/// `$XDG_CONFIG_HOME/polydb-tui/config.toml`, 없으면 `~/.config/polydb-tui/config.toml`
pub fn default_path() -> PathBuf {
    xdg_dir("XDG_CONFIG_HOME", &[".config"]).join("config.toml")
}

/// 히스토리, 로그 같은 상태 파일 디렉터리: `~/.local/state/polydb-tui`
pub fn state_dir() -> PathBuf {
    xdg_dir("XDG_STATE_HOME", &[".local", "state"])
}

/// `~/` 로 시작하는 경로를 홈 디렉터리로 바꾼다.
pub fn expand_tilde(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), home()) {
        (Some(rest), Some(h)) => h.join(rest),
        _ => PathBuf::from(path),
    }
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
            bail!("닫히지 않은 ${{ 가 있습니다");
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
    fn parses_connections_and_settings() {
        let cfg = Config::parse(
            r#"
            [settings]
            limit = 500

            [[connections]]
            name = "pg"
            url = "postgres://localhost/app"
            readonly = true

            [[connections]]
            name = "mongo"
            url = "mongodb://localhost/test"
            "#,
        )
        .unwrap();
        assert_eq!(cfg.connections.len(), 2);
        assert!(cfg.connections[0].readonly);
        assert!(!cfg.connections[1].readonly);
        assert_eq!(cfg.settings.limit, 500);
        // 지정하지 않은 설정은 기본값
        assert_eq!(cfg.settings.query_timeout_secs, 60);
        assert!(cfg.settings.history);
    }

    #[test]
    fn rejects_typos_and_bad_values() {
        assert!(Config::parse("[[connections]]\nname = \"a\"\nurl = \"x\"\nreadOnly = true").is_err());
        assert!(Config::parse("[settings]\nlimit = 0").is_err());
        assert!(Config::parse("[settings]\nencoding = \"klingon\"").is_err());
        assert!(Config::parse("[settings]\nexport_encoding = \"utf-16le\"").is_err());
        assert!(Config::parse("[settings]\ntimezone = \"Mars/Olympus\"").is_err());
        let err =
            Config::parse("[[connections]]\nname = \"old\"\nurl = \"x\"\ntimezone = \"nope\"").unwrap_err();
        assert!(format!("{err:#}").contains("\"old\""), "{err:#}");
    }

    #[test]
    fn locale_defaults_and_overrides() {
        let cfg = Config::parse(
            r#"
            [settings]
            encoding = "cp949"
            timezone = "Asia/Seoul"
            export_encoding = "utf-8-bom"

            [[connections]]
            name = "default"
            url = "x"

            [[connections]]
            name = "override"
            url = "y"
            encoding = "utf-8"
            timezone = "UTC"
            "#,
        )
        .unwrap();
        let s = &cfg.settings;
        let base = s.locale_for(&cfg.connections[0]).unwrap();
        assert_eq!(base, Locale::new("euc-kr", "Asia/Seoul").unwrap());
        let over = s.locale_for(&cfg.connections[1]).unwrap();
        assert_eq!(over, Locale::new("utf-8", "UTC").unwrap());
        assert_eq!(
            s.export_encoding().unwrap(),
            ExportEncoding::parse("utf-8-bom").unwrap()
        );

        // 아무것도 안 쓰면 UTF-8, 시스템 시간대
        let d = Settings::default();
        assert_eq!(d.locale_for(&Connection::default()).unwrap(), Locale::default());
        assert!(d.export_encoding().unwrap().is_plain_utf8());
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
