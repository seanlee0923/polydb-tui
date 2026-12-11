mod app;
mod clipboard;
mod config;
mod export;
mod history;
mod input;
mod locale;
mod safety;
mod source;
mod tree;
mod ui;

use std::{path::PathBuf, time::Duration};

use anyhow::{Result, bail};
use ratatui::{
    DefaultTerminal,
    crossterm::event::{self, Event, KeyEventKind},
};

use app::App;

const USAGE: &str = "\
사용법: polydb-tui [옵션] [연결 문자열]

연결 문자열 없이 실행하면 설정 파일의 연결 목록에서 고를 수 있습니다.

옵션:
  -c, --config <파일>   설정 파일 경로 (기본: ~/.config/polydb-tui/config.toml)
  -r, --readonly        읽기 전용으로 연결 (데이터를 바꾸는 쿼리 차단)
  -h, --help            도움말
  -V, --version         버전

연결 문자열 예시:
  ./sample.db                         SQLite (sqlite://./sample.db 도 가능)
  postgres://user:pw@localhost/app    PostgreSQL
  mysql://user:pw@localhost/app       MySQL (mariadb:// 도 가능)
  mongodb://localhost:27017/app       MongoDB

비밀번호는 환경 변수로 넘기는 것을 권장합니다 (셸 히스토리에 남지 않도록):
  polydb-tui 'postgres://me:${PGPASSWORD}@localhost/app'

실행 중에는 ? 를 누르면 전체 키 바인딩을 볼 수 있습니다.";

#[derive(Debug, Default, PartialEq)]
struct Args {
    config: Option<PathBuf>,
    url: Option<String>,
    readonly: bool,
}

enum Cli {
    Run(Args),
    Help,
    Version,
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Cli> {
    let mut out = Args::default();
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Cli::Help),
            "-V" | "--version" => return Ok(Cli::Version),
            "-r" | "--readonly" => out.readonly = true,
            "-c" | "--config" => match it.next() {
                Some(path) => out.config = Some(PathBuf::from(path)),
                None => bail!("{arg} 뒤에 설정 파일 경로가 필요합니다"),
            },
            s if s.starts_with('-') && s != "-" => bail!("알 수 없는 옵션: {s}\n\n{USAGE}"),
            _ if out.url.is_some() => bail!("연결 문자열은 하나만 줄 수 있습니다"),
            _ => out.url = Some(arg),
        }
    }
    Ok(Cli::Run(out))
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = match parse_args(std::env::args().skip(1))? {
        Cli::Help => {
            println!("{USAGE}");
            return Ok(());
        }
        Cli::Version => {
            println!("polydb-tui {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Cli::Run(args) => args,
    };

    // 설정 파일 에러는 TUI를 켜기 전에 일반 에러로 보여준다.
    let explicit = args.config.is_some();
    let config_path = args.config.unwrap_or_else(config::default_path);
    let cfg = config::Config::load(&config_path, explicit)?;

    let mut app = App::new(cfg, config_path);
    app.start(args.url, args.readonly);

    // ratatui::init 은 패닉이 나도 터미널을 원래대로 되돌리는 훅을 설치한다.
    let mut terminal = ratatui::init();
    let result = run(&mut terminal, &mut app);
    ratatui::restore();
    result
}

fn run(terminal: &mut DefaultTerminal, app: &mut App) -> Result<()> {
    while !app.should_quit {
        app.drain_messages();
        terminal.draw(|f| ui::draw(f, app))?;
        app.tick = app.tick.wrapping_add(1);
        // DB 작업은 tokio 태스크에서 돌기 때문에 여기서는 키 입력만 짧게 기다린다.
        if event::poll(Duration::from_millis(50))?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            app.on_key(key);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli> {
        parse_args(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn parses_cli() {
        let Cli::Run(a) = parse(&["-r", "--config", "x.toml", "pg://h/db"]).unwrap() else {
            panic!()
        };
        assert_eq!(
            a,
            Args {
                config: Some("x.toml".into()),
                url: Some("pg://h/db".into()),
                readonly: true
            }
        );
        assert!(matches!(parse(&["--version"]).unwrap(), Cli::Version));
        assert!(parse(&["--bogus"]).is_err());
        assert!(parse(&["a", "b"]).is_err());
        assert!(parse(&["-c"]).is_err());
    }
}
