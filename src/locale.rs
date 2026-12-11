//! 문자셋과 시간대 설정.
//!
//! - `encoding`: DB에서 온 값이 UTF-8이 아닐 때 다시 읽어 볼 인코딩 (기본 `utf-8`)
//! - `export_encoding`: `:w`로 CSV/TSV를 저장할 때의 인코딩 (기본 `utf-8`)
//! - `timezone`: 시간대가 있는 시각을 보여 줄 기준이자 DB 세션의 시간대 (기본 `local`)

use anyhow::{Result, anyhow, bail};
use chrono::{DateTime, FixedOffset, Local, SecondsFormat, Utc};
use encoding_rs::{Encoding, UTF_8};

/// 인코딩 이름을 해석한다. WHATWG 이름(`euc-kr`, `shift_jis` 등)과 `cp949` 같은 별칭을 받는다.
pub fn encoding(label: &str) -> Result<&'static Encoding> {
    let label = label.trim();
    let alias = match label.to_ascii_lowercase().as_str() {
        // encoding_rs의 EUC-KR은 실제로는 CP949(확장 완성형)다.
        "cp949" | "ms949" | "uhc" => "euc-kr",
        "cp932" | "ms932" => "shift_jis",
        "cp936" => "gbk",
        _ => label,
    }
    .to_string();
    Encoding::for_label(alias.as_bytes())
        .ok_or_else(|| anyhow!("알 수 없는 인코딩입니다: {label} (예: utf-8, cp949, euc-kr, shift_jis)"))
}

/// 값을 화면에 보여 줄 때 쓰는 설정. 연결마다 하나씩 가진다.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Locale {
    pub encoding: &'static Encoding,
    pub timezone: Zone,
}

impl Default for Locale {
    fn default() -> Self {
        Self {
            encoding: UTF_8,
            timezone: Zone::Local,
        }
    }
}

impl Locale {
    pub fn new(encoding_label: &str, timezone: &str) -> Result<Self> {
        Ok(Self {
            encoding: encoding(encoding_label)?,
            timezone: Zone::parse(timezone)?,
        })
    }

    /// 바이트를 글자로 바꾼다.
    ///
    /// 유효한 UTF-8이면 항상 UTF-8로 읽고, 아니면 설정한 인코딩으로 읽어 본다.
    /// 그래도 글자로 볼 수 없으면 `<binary N bytes>`로 표시한다.
    pub fn text(&self, bytes: &[u8]) -> String {
        if let Ok(s) = std::str::from_utf8(bytes) {
            return s.to_string();
        }
        if self.encoding != UTF_8
            && let Some(s) = self.encoding.decode_without_bom_handling_and_without_replacement(bytes)
            // 1바이트 인코딩은 아무 바이트나 글자로 바꿔 버리므로, 제어 문자가 섞이면 바이너리로 본다.
            && !s.chars().any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
        {
            return s.into_owned();
        }
        binary(bytes)
    }
}

/// 바이너리 타입(BLOB, bytea 등)의 값: UTF-8 글자면 보여 주고 아니면 `<binary N bytes>`.
///
/// CP949 같은 인코딩은 거의 모든 바이트 조합을 글자로 읽어 버리므로 바이너리에는 쓰지 않는다.
pub fn binary(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => format!("<binary {} bytes>", bytes.len()),
    }
}

/// 시각을 보여 줄 시간대
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Zone {
    /// 컴퓨터의 시스템 시간대
    Local,
    Utc,
    /// `+09:00` 같은 고정 오프셋
    Fixed(FixedOffset),
    /// `Asia/Seoul` 같은 IANA 이름 (서머타임 반영)
    Named(chrono_tz::Tz),
}

impl Zone {
    pub fn parse(s: &str) -> Result<Self> {
        let t = s.trim();
        match t.to_ascii_lowercase().as_str() {
            "" | "local" | "system" => return Ok(Self::Local),
            "utc" | "z" | "gmt" => return Ok(Self::Utc),
            _ => {}
        }
        if let Some(offset) = parse_offset(t) {
            return Ok(Self::Fixed(offset));
        }
        t.parse::<chrono_tz::Tz>()
            .map(Self::Named)
            .map_err(|_| anyhow!("알 수 없는 시간대입니다: {t} (예: local, UTC, Asia/Seoul, +09:00)"))
    }

    fn convert(&self, dt: DateTime<Utc>) -> DateTime<FixedOffset> {
        match self {
            Self::Local => dt.with_timezone(&Local).fixed_offset(),
            Self::Utc => dt.fixed_offset(),
            Self::Fixed(offset) => dt.with_timezone(offset),
            Self::Named(tz) => dt.with_timezone(tz).fixed_offset(),
        }
    }

    /// SQL 결과용: `2024-01-02 03:04:05 +09:00`
    pub fn sql(&self, dt: DateTime<Utc>) -> String {
        self.convert(dt).format("%Y-%m-%d %H:%M:%S%.f %:z").to_string()
    }

    /// Extended JSON용 ISO 8601: `2024-01-02T03:04:05+09:00` (UTC는 `Z`)
    pub fn iso(&self, dt: DateTime<Utc>) -> String {
        self.convert(dt).to_rfc3339_opts(SecondsFormat::AutoSi, true)
    }

    /// 지금 이 시간대의 오프셋 (`+09:00`). MySQL 세션 시간대에 쓴다.
    pub fn offset_now(&self) -> String {
        self.convert(Utc::now()).offset().to_string()
    }

    /// PostgreSQL 세션 시간대를 맞추는 문장
    pub fn pg_set_statement(&self) -> String {
        let named = |tz: chrono_tz::Tz| format!("SET TIME ZONE '{}'", tz.name().replace('\'', "''"));
        let interval = |offset: String| format!("SET TIME ZONE INTERVAL '{offset}' HOUR TO MINUTE");
        match self {
            Self::Utc => "SET TIME ZONE 'UTC'".to_string(),
            Self::Named(tz) => named(*tz),
            Self::Fixed(offset) => interval(offset.to_string()),
            // 시스템 시간대 이름을 알면 이름으로 (서머타임까지 맞게), 모르면 지금 오프셋으로
            Self::Local => match iana_time_zone::get_timezone()
                .ok()
                .and_then(|name| name.parse::<chrono_tz::Tz>().ok())
            {
                Some(tz) => named(tz),
                None => interval(self.offset_now()),
            },
        }
    }
}

/// `+09:00`, `+0900`, `+09`, `-05:30` 형태의 오프셋
fn parse_offset(s: &str) -> Option<FixedOffset> {
    let (sign, rest) = match s.as_bytes().first()? {
        b'+' => (1, &s[1..]),
        b'-' => (-1, &s[1..]),
        _ => return None,
    };
    let digits: String = rest.chars().filter(|c| *c != ':').collect();
    if !digits.chars().all(|c| c.is_ascii_digit()) || rest.matches(':').count() > 1 {
        return None;
    }
    let (h, m) = match digits.len() {
        1 | 2 => (digits.parse::<i32>().ok()?, 0),
        4 => (digits[..2].parse::<i32>().ok()?, digits[2..].parse::<i32>().ok()?),
        _ => return None,
    };
    if h > 23 || m > 59 {
        return None;
    }
    FixedOffset::east_opt(sign * (h * 3600 + m * 60))
}

/// `:w`로 CSV/TSV를 저장할 때의 인코딩
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExportEncoding {
    encoding: &'static Encoding,
    bom: bool,
}

impl Default for ExportEncoding {
    fn default() -> Self {
        Self {
            encoding: UTF_8,
            bom: false,
        }
    }
}

impl ExportEncoding {
    /// `utf-8`, `utf-8-bom`(엑셀용), `cp949` 등
    pub fn parse(label: &str) -> Result<Self> {
        let lower = label.trim().to_ascii_lowercase();
        if matches!(lower.as_str(), "utf-8-bom" | "utf8-bom" | "utf-8-sig") {
            return Ok(Self {
                encoding: UTF_8,
                bom: true,
            });
        }
        let encoding = encoding(label)?;
        // UTF-16 등은 encoding_rs가 쓰기를 지원하지 않는다.
        if encoding.output_encoding() != encoding {
            bail!(
                "{}(으)로는 저장할 수 없습니다 (utf-8, utf-8-bom, cp949 등을 쓰세요)",
                encoding.name()
            );
        }
        Ok(Self { encoding, bom: false })
    }

    pub fn is_plain_utf8(&self) -> bool {
        self.encoding == UTF_8 && !self.bom
    }

    pub fn encode(&self, text: &str) -> Result<Vec<u8>> {
        if self.encoding == UTF_8 {
            let mut out = Vec::with_capacity(text.len() + 3);
            if self.bom {
                out.extend_from_slice(b"\xEF\xBB\xBF");
            }
            out.extend_from_slice(text.as_bytes());
            return Ok(out);
        }
        let (bytes, _, had_errors) = self.encoding.encode(text);
        if had_errors {
            let bad = text
                .chars()
                .find(|c| self.encoding.encode(c.encode_utf8(&mut [0; 4])).2)
                .unwrap_or('?');
            bail!(
                "E513: {}(으)로 바꿀 수 없는 문자가 있습니다: '{bad}' (utf-8 또는 utf-8-bom으로 저장하세요)",
                self.encoding.name()
            );
        }
        Ok(bytes.into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn encoding_names_and_aliases() {
        assert_eq!(encoding("UTF-8").unwrap(), UTF_8);
        assert_eq!(encoding("utf8").unwrap(), UTF_8);
        assert_eq!(encoding("cp949").unwrap(), encoding_rs::EUC_KR);
        assert_eq!(encoding("euc-kr").unwrap(), encoding_rs::EUC_KR);
        assert_eq!(encoding("Shift_JIS").unwrap(), encoding_rs::SHIFT_JIS);
        assert!(encoding("klingon").is_err());
    }

    #[test]
    fn text_prefers_utf8_then_configured_encoding() {
        let (euc, _, _) = encoding_rs::EUC_KR.encode("한글");
        let utf8 = Locale::default();
        assert_eq!(utf8.text("한글".as_bytes()), "한글");
        assert_eq!(utf8.text(&euc), "<binary 4 bytes>");

        let korean = Locale::new("cp949", "UTC").unwrap();
        assert_eq!(korean.text(&euc), "한글");
        // UTF-8은 인코딩 설정과 상관없이 그대로 읽는다
        assert_eq!(korean.text("한글".as_bytes()), "한글");
        // 이 인코딩으로도 읽을 수 없으면 바이너리로
        assert_eq!(korean.text(&[0xff, 0xff, 0x80]), "<binary 3 bytes>");
        // 바이너리 타입 컬럼은 인코딩 설정과 상관없이 UTF-8일 때만 글자로 본다
        assert_eq!(binary(&[0xde, 0xad, 0xbe, 0xef]), "<binary 4 bytes>");
        assert_eq!(binary(b"abc"), "abc");
        let latin = Locale::new("windows-1252", "UTC").unwrap();
        assert_eq!(latin.text(&[0x00, 0xff, 0x01]), "<binary 3 bytes>");
        assert_eq!(latin.text(&[0x63, 0x61, 0x66, 0xe9]), "café");
    }

    #[test]
    fn zones_parse() {
        assert_eq!(Zone::parse("local").unwrap(), Zone::Local);
        assert_eq!(Zone::parse("").unwrap(), Zone::Local);
        assert_eq!(Zone::parse("UTC").unwrap(), Zone::Utc);
        assert_eq!(
            Zone::parse("Asia/Seoul").unwrap(),
            Zone::Named(chrono_tz::Asia::Seoul)
        );
        let nine = FixedOffset::east_opt(9 * 3600).unwrap();
        for s in ["+09:00", "+0900", "+09", "+9"] {
            assert_eq!(Zone::parse(s).unwrap(), Zone::Fixed(nine), "{s}");
        }
        assert_eq!(
            Zone::parse("-05:30").unwrap(),
            Zone::Fixed(FixedOffset::west_opt(5 * 3600 + 1800).unwrap())
        );
        for bad in ["Mars/Olympus", "+25:00", "+09:60", "+1:2:3", "09:00"] {
            assert!(Zone::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn formats_in_zone() {
        let dt = Utc.with_ymd_and_hms(2024, 1, 1, 18, 4, 5).unwrap();
        let seoul = Zone::parse("Asia/Seoul").unwrap();
        assert_eq!(seoul.sql(dt), "2024-01-02 03:04:05 +09:00");
        assert_eq!(seoul.iso(dt), "2024-01-02T03:04:05+09:00");
        assert_eq!(Zone::Utc.sql(dt), "2024-01-01 18:04:05 +00:00");
        assert_eq!(Zone::Utc.iso(dt), "2024-01-01T18:04:05Z");
        // 서머타임: 뉴욕은 1월 -05:00, 7월 -04:00
        let ny = Zone::parse("America/New_York").unwrap();
        assert!(ny.sql(dt).ends_with("-05:00"));
        let summer = Utc.with_ymd_and_hms(2024, 7, 1, 12, 0, 0).unwrap();
        assert!(ny.sql(summer).ends_with("-04:00"));
        let frac = Utc.timestamp_opt(0, 123_456_000).unwrap();
        assert_eq!(Zone::Utc.sql(frac), "1970-01-01 00:00:00.123456 +00:00");
    }

    #[test]
    fn session_statements() {
        assert_eq!(Zone::Utc.pg_set_statement(), "SET TIME ZONE 'UTC'");
        assert_eq!(
            Zone::parse("Asia/Seoul").unwrap().pg_set_statement(),
            "SET TIME ZONE 'Asia/Seoul'"
        );
        assert_eq!(
            Zone::parse("+09:00").unwrap().pg_set_statement(),
            "SET TIME ZONE INTERVAL '+09:00' HOUR TO MINUTE"
        );
        assert_eq!(Zone::parse("+09:00").unwrap().offset_now(), "+09:00");
        assert!(Zone::Local.pg_set_statement().starts_with("SET TIME ZONE "));
    }

    #[test]
    fn export_encodings() {
        assert!(ExportEncoding::parse("utf-8").unwrap().is_plain_utf8());
        assert_eq!(
            ExportEncoding::default().encode("a,한").unwrap(),
            "a,한".as_bytes()
        );

        let bom = ExportEncoding::parse("utf-8-bom").unwrap();
        assert!(!bom.is_plain_utf8());
        assert_eq!(bom.encode("a").unwrap(), b"\xEF\xBB\xBFa");

        let cp949 = ExportEncoding::parse("cp949").unwrap();
        assert_eq!(cp949.encode("한").unwrap(), vec![0xc7, 0xd1]);
        let err = cp949.encode("한😀").unwrap_err().to_string();
        assert!(err.contains("E513") && err.contains('😀'), "{err}");

        assert!(ExportEncoding::parse("utf-16le").is_err());
        assert!(ExportEncoding::parse("nope").is_err());
    }
}
