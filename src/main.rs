mod app;
mod config;
mod input;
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
  -h, --help            도움말

연결 문자열 예시:
  ./sample.db                         SQLite (sqlite://./sample.db 도 가능)
  postgres://user:pw@localhost/app    PostgreSQL
  mysql://user:pw@localhost/app       MySQL (mariadb:// 도 가능)
  mongodb://localhost:27017/app       MongoDB";

struct Args {
    config: Option<PathBuf>,
    url: Option<String>,
}

fn parse_args() -> Result<Option<Args>> {
    let mut args = Args { config: None, url: None };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "-c" | "--config" => match it.next() {
                Some(path) => args.config = Some(PathBuf::from(path)),
                None => bail!("{arg} 뒤에 설정 파일 경로가 필요합니다"),
            },
            s if s.starts_with('-') => bail!("알 수 없는 옵션: {s}\n\n{USAGE}"),
            _ if args.url.is_some() => bail!("연결 문자열은 하나만 줄 수 있습니다"),
            _ => args.url = Some(arg),
        }
    }
    Ok(Some(args))
}

#[tokio::main]
async fn main() -> Result<()> {
    let Some(args) = parse_args()? else {
        println!("{USAGE}");
        return Ok(());
    };

    // 설정 파일 에러는 TUI를 켜기 전에 일반 에러로 보여준다.
    let explicit = args.config.is_some();
    let config_path = args.config.unwrap_or_else(config::default_path);
    let cfg = config::Config::load(&config_path, explicit)?;

    let mut app = App::new(cfg.connections, config_path);
    app.start(args.url);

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
