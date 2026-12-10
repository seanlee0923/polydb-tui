mod app;
mod source;
mod ui;

use std::time::Duration;

use anyhow::Result;
use ratatui::{
    DefaultTerminal,
    crossterm::event::{self, Event, KeyEventKind},
};

use app::App;

const USAGE: &str = "\
사용법: polydb-tui <연결 문자열>

예시:
  polydb-tui ./sample.db
  polydb-tui sqlite://./sample.db
  polydb-tui mongodb://localhost:27017/mydb";

#[tokio::main]
async fn main() -> Result<()> {
    let Some(target) = std::env::args().nth(1) else {
        eprintln!("{USAGE}");
        std::process::exit(1);
    };
    if target == "-h" || target == "--help" {
        println!("{USAGE}");
        return Ok(());
    }

    // 연결은 터미널을 TUI 모드로 바꾸기 전에 해서, 실패하면 일반 에러로 보이게 한다.
    let source = source::connect(&target).await?;
    let mut app = App::new(source);

    let mut terminal = ratatui::init();
    let result = run(&mut terminal, &mut app).await;
    ratatui::restore();
    result
}

async fn run(terminal: &mut DefaultTerminal, app: &mut App) -> Result<()> {
    app.refresh_containers().await;
    while !app.should_quit {
        terminal.draw(|f| ui::draw(f, app))?;
        if event::poll(Duration::from_millis(200))?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            app.on_key(key).await;
        }
    }
    Ok(())
}
