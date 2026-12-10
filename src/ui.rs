use ratatui::{
    Frame,
    layout::{Constraint, Flex, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, Borders, Cell, Clear, List, ListItem, Paragraph, Row, Table, Wrap},
};

use crate::{
    app::{App, Mode, Pane, Screen},
    input::LineEdit,
    source::{QueryResult, SourceKind, redact_url},
    tree::{self, ValueKind},
};

/// 한 컬럼의 최대 표시 폭
const MAX_COL_WIDTH: usize = 40;
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub fn draw(f: &mut Frame, app: &mut App) {
    let [main, status, message] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(f.area());

    match app.screen {
        Screen::Picker => draw_picker(f, app, main),
        Screen::Browser => draw_browser(f, app, main),
    }
    draw_statusline(f, app, status);
    draw_message_line(f, app, message);

    if app.show_help {
        draw_help(f, f.area());
    }
}

fn block(title: impl Into<String>, focused: bool) -> Block<'static> {
    let style = if focused {
        Style::default().fg(Color::Yellow)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    Block::default()
        .borders(Borders::ALL)
        .border_style(style)
        .title(format!(" {} ", title.into()))
}

fn highlight() -> Style {
    Style::default().bg(Color::Blue).fg(Color::White).add_modifier(Modifier::BOLD)
}

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let [area] = Layout::horizontal([Constraint::Length(width.min(area.width))])
        .flex(Flex::Center)
        .areas(area);
    let [area] = Layout::vertical([Constraint::Length(height.min(area.height))])
        .flex(Flex::Center)
        .areas(area);
    area
}

// ───────────────────────── 연결 선택 화면 ─────────────────────────

fn draw_picker(f: &mut Frame, app: &mut App, area: Rect) {
    let height = (app.connections.len() as u16 + 2).max(14);
    let area = centered(area, 90, height);

    if app.connections.is_empty() {
        let path = app.config_path.display().to_string();
        let text = vec![
            Line::from("저장된 연결이 없습니다.".bold()),
            Line::from(""),
            Line::from(format!("설정 파일: {path}")),
            Line::from(""),
            Line::from("  [[connections]]".green()),
            Line::from("  name = \"local postgres\"".green()),
            Line::from("  url = \"postgres://me:${PG_PASSWORD}@localhost/app\"".green()),
            Line::from(""),
            Line::from("또는 바로 연결:  :conn <url>"),
            Line::from("  예) :conn ./sample.db   :conn mongodb://localhost/test"),
        ];
        f.render_widget(
            Paragraph::new(text).block(block("Connections", true)).wrap(Wrap { trim: false }),
            area,
        );
        return;
    }

    let name_width = app.connections.iter().map(|c| c.name.chars().count()).max().unwrap_or(0);
    let items: Vec<ListItem> = app
        .connections
        .iter()
        .map(|c| {
            ListItem::new(Line::from(vec![
                Span::from(format!("{:<name_width$}", c.name)).bold(),
                Span::from("   "),
                Span::from(redact_url(&c.url)).dark_gray(),
            ]))
        })
        .collect();
    let list = List::new(items)
        .block(block("Connections (Enter: 연결)", true))
        .highlight_style(highlight())
        .highlight_symbol("> ");
    f.render_stateful_widget(list, area, &mut app.picker_state);
}

// ───────────────────────── 탐색 화면 ─────────────────────────

fn draw_browser(f: &mut Frame, app: &mut App, area: Rect) {
    let [sidebar, right] = Layout::horizontal([Constraint::Length(28), Constraint::Min(1)]).areas(area);
    let [query, results] = Layout::vertical([Constraint::Length(3), Constraint::Min(1)]).areas(right);

    draw_sidebar(f, app, sidebar);
    draw_query(f, app, query);
    draw_results(f, app, results);
}

fn draw_sidebar(f: &mut Frame, app: &mut App, area: Rect) {
    let title = match app.kind() {
        Some(SourceKind::Document) => "Collections",
        Some(SourceKind::KeyValue) => "Keys",
        _ => "Tables",
    };
    let items: Vec<ListItem> = app
        .containers
        .iter()
        .map(|name| {
            let item = ListItem::new(name.as_str());
            if app.current.as_deref() == Some(name) {
                item.bold().green()
            } else {
                item
            }
        })
        .collect();
    let list = List::new(items)
        .block(block(title, app.pane == Pane::Sidebar))
        .highlight_style(highlight())
        .highlight_symbol("> ");
    f.render_stateful_widget(list, area, &mut app.sidebar_state);
}

fn draw_query(f: &mut Frame, app: &App, area: Rect) {
    let focused = app.pane == Pane::Query;
    let title = match (app.kind(), &app.current) {
        (Some(SourceKind::Document), Some(c)) => format!("Filter JSON · {c}"),
        (Some(SourceKind::Document), None) => "Filter JSON (먼저 컬렉션 선택)".to_string(),
        (Some(SourceKind::KeyValue), _) => "Command".to_string(),
        _ => "SQL".to_string(),
    };
    let title = if focused && app.mode == Mode::Insert {
        format!("{title} · Enter: 실행 · Esc: Normal")
    } else if focused {
        format!("{title} · i: 입력 · Enter: 실행")
    } else {
        title
    };

    let inner_width = area.width.saturating_sub(2) as usize;
    let show_cursor = focused && app.mode != Mode::Command && app.mode != Mode::Search;
    let (line, cursor_x) = edit_line(&app.query, inner_width, show_cursor && app.mode == Mode::Normal);
    f.render_widget(Paragraph::new(line).block(block(title, focused)), area);

    if show_cursor && app.mode == Mode::Insert {
        f.set_cursor_position((area.x + 1 + cursor_x, area.y + 1));
    }
}

/// 편집 중인 한 줄을 그린다. 커서가 항상 보이도록 가로로 스크롤하고,
/// `block_cursor`면 커서 위치 글자를 반전시켜 vim Normal 모드 커서처럼 보이게 한다.
fn edit_line(edit: &LineEdit, width: usize, block_cursor: bool) -> (Line<'static>, u16) {
    let chars: Vec<char> = edit.text().chars().collect();
    let cursor = edit.cursor();
    let width = width.max(1);
    let start = (cursor + 1).saturating_sub(width);
    let visible: Vec<char> = chars.iter().skip(start).take(width).copied().collect();
    let cx = cursor - start;

    if !block_cursor {
        return (Line::from(visible.iter().collect::<String>()), cx as u16);
    }
    let before: String = visible.iter().take(cx).collect();
    let at: String = visible.get(cx).map_or(" ".to_string(), |c| c.to_string());
    let after: String = visible.iter().skip(cx + 1).collect();
    (
        Line::from(vec![Span::from(before), Span::from(at).reversed(), Span::from(after)]),
        cx as u16,
    )
}

fn position(selected: Option<usize>, len: usize) -> String {
    match selected {
        Some(i) if len > 0 => format!("{}/{len}", i + 1),
        _ => format!("0/{len}"),
    }
}

fn draw_results(f: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.pane == Pane::Results;
    let name = app.current.clone().unwrap_or_default();

    match &app.result {
        QueryResult::Empty => {
            let help = Paragraph::new(vec![
                Line::from("왼쪽에서 테이블/컬렉션을 고르고 Enter (또는 l)"),
                Line::from(""),
                Line::from("  j/k  gg/G  Ctrl-d/u   이동 (5j 처럼 숫자 접두사 가능)"),
                Line::from("  Ctrl-h/j/k/l, Tab     창 이동"),
                Line::from("  i / a                 쿼리 입력 (Insert 모드)"),
                Line::from("  /pattern  n/N         검색"),
                Line::from("  :e users  :conn  :q   명령"),
                Line::from("  ?                     전체 도움말"),
            ])
            .block(block("Results", focused));
            f.render_widget(help, area);
        }
        QueryResult::Message(msg) => {
            f.render_widget(
                Paragraph::new(msg.as_str())
                    .wrap(Wrap { trim: false })
                    .block(block(format!("Results {name}"), focused)),
                area,
            );
        }
        QueryResult::Rows { columns, rows } => {
            const SPACING: usize = 2;
            let off = app.col_offset.min(columns.len().saturating_sub(1));
            // 테두리(2) + 선택 표시 "> "(2)를 뺀 폭에 다 들어가는 컬럼만 그린다.
            // 넘치는 컬럼까지 넘기면 ratatui가 모든 컬럼을 억지로 줄여 버린다.
            let avail = (area.width as usize).saturating_sub(4);
            let mut widths: Vec<Constraint> = Vec::new();
            let mut used = 0;
            for i in off..columns.len() {
                let max = rows
                    .iter()
                    .map(|r| r.get(i).map_or(0, |c| c.chars().count()))
                    .chain(std::iter::once(columns[i].chars().count()))
                    .max()
                    .unwrap_or(0)
                    .clamp(1, MAX_COL_WIDTH);
                let need = if widths.is_empty() { max } else { max + SPACING };
                if !widths.is_empty() && used + need > avail {
                    break;
                }
                used += need;
                widths.push(Constraint::Length(max as u16));
            }
            let end = off + widths.len();
            let header = Row::new(columns[off..end].iter().map(|c| Cell::from(c.as_str())))
                .style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD));
            let body = rows.iter().map(|r| {
                Row::new(r.iter().skip(off).take(end - off).map(|c| Cell::from(c.as_str())))
            });
            let mut title = format!("Results {name} · {}", position(app.table_state.selected(), rows.len()));
            if off > 0 || end < columns.len() {
                let left = if off > 0 { "◀ " } else { "" };
                let right = if end < columns.len() { " ▶" } else { "" };
                title.push_str(&format!(
                    " · {left}col {}-{end}/{}{right} (h/l)",
                    off + 1,
                    columns.len()
                ));
            }
            let table = Table::new(body, widths)
                .header(header)
                .column_spacing(SPACING as u16)
                .block(block(title, focused))
                .row_highlight_style(highlight())
                .highlight_symbol("> ");
            f.render_stateful_widget(table, area, &mut app.table_state);
        }
        QueryResult::Documents(docs) => {
            let [list_area, detail_area] =
                Layout::horizontal([Constraint::Percentage(35), Constraint::Percentage(65)]).areas(area);

            let items: Vec<ListItem> = docs.iter().map(|d| ListItem::new(summarize(d))).collect();
            let title = format!("{name} · {}", position(app.doc_state.selected(), docs.len()));
            let list = List::new(items)
                .block(block(title, focused))
                .highlight_style(highlight())
                .highlight_symbol("> ");
            f.render_stateful_widget(list, list_area, &mut app.doc_state);

            draw_tree(f, app, detail_area);
        }
    }
}

fn draw_tree(f: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.pane == Pane::Detail;
    let lines = app.tree_lines();
    let items: Vec<ListItem> = lines
        .iter()
        .map(|l| {
            let marker = match (l.expandable, l.expanded) {
                (true, true) => "▾ ",
                (true, false) => "▸ ",
                _ => "  ",
            };
            let value_style = match l.kind {
                ValueKind::String => Style::default().fg(Color::Green),
                ValueKind::Number => Style::default().fg(Color::Yellow),
                ValueKind::Bool => Style::default().fg(Color::Magenta),
                ValueKind::Null => Style::default().fg(Color::DarkGray),
                ValueKind::Special => Style::default().fg(Color::LightBlue),
                ValueKind::Container => Style::default().fg(Color::Gray),
            };
            ListItem::new(Line::from(vec![
                Span::from("  ".repeat(l.depth)),
                Span::from(marker),
                Span::styled(l.key.clone(), Style::default().fg(Color::Cyan)),
                Span::from(": "),
                Span::styled(l.value.clone(), value_style),
            ]))
        })
        .collect();
    let title = if focused {
        "Document · za: 접기/펴기 · zR/zM: 전체"
    } else {
        "Document (l: 트리로 이동)"
    };
    let list = List::new(items)
        .block(block(title, focused))
        .highlight_style(if focused { highlight() } else { Style::default() });
    f.render_stateful_widget(list, area, &mut app.tree_state);
}

/// 도큐먼트 목록에 보여줄 한 줄 요약: `_id`와 첫 번째 일반 필드
fn summarize(doc: &serde_json::Value) -> String {
    let Some(obj) = doc.as_object() else {
        return doc.to_string();
    };
    let id = obj.get("_id").map(tree::short_value).unwrap_or_default();
    let id = id
        .strip_prefix("ObjectId(")
        .and_then(|s| s.strip_suffix(')'))
        .map(String::from)
        .unwrap_or(id);
    let first = obj
        .iter()
        .find(|(k, _)| k.as_str() != "_id")
        .map(|(k, v)| format!("{k}: {}", tree::short_value(v)))
        .unwrap_or_default();
    format!("{id}  {first}")
}

// ───────────────────────── 상태줄 / 명령줄 ─────────────────────────

fn draw_statusline(f: &mut Frame, app: &App, area: Rect) {
    let (mode, color) = match app.mode {
        Mode::Normal => ("NORMAL", Color::Blue),
        Mode::Insert => ("INSERT", Color::Green),
        Mode::Command => ("COMMAND", Color::Yellow),
        Mode::Search => ("SEARCH", Color::Yellow),
    };
    let label = match (&app.source, app.screen) {
        (_, Screen::Picker) => "connections".to_string(),
        (Some(s), _) => s.label(),
        (None, _) => String::new(),
    };
    let showcmd = format!(
        "{}{}",
        app.count.map(|n| n.to_string()).unwrap_or_default(),
        match app.pending {
            Some('W') => "^W".to_string(),
            Some(c) => c.to_string(),
            None => String::new(),
        }
    );

    let left = Line::from(vec![
        Span::styled(format!(" {mode} "), Style::default().bg(color).fg(Color::Black).bold()),
        Span::styled(format!(" {label} "), Style::default().bg(Color::DarkGray).fg(Color::White)),
    ]);
    let right = Line::from(vec![
        Span::from(format!("{showcmd}  ")),
        Span::styled(format!(" limit {} ", app.limit), Style::default().bg(Color::DarkGray).fg(Color::White)),
    ])
    .right_aligned();

    f.render_widget(Paragraph::new(left).on_black(), area);
    f.render_widget(Paragraph::new(right), area);
}

fn draw_message_line(f: &mut Frame, app: &App, area: Rect) {
    match app.mode {
        Mode::Command | Mode::Search => {
            let prefix = if app.mode == Mode::Command { ":" } else { "/" };
            let width = area.width.saturating_sub(1) as usize;
            let (line, cx) = edit_line(&app.cmdline, width, false);
            let mut spans = vec![Span::from(prefix)];
            spans.extend(line.spans);
            f.render_widget(Paragraph::new(Line::from(spans)), area);
            f.set_cursor_position((area.x + 1 + cx, area.y));
        }
        _ => {
            let line = if let Some(busy) = &app.busy {
                let frame = SPINNER[(app.tick as usize) % SPINNER.len()];
                Line::from(format!("{frame} {busy}  (Esc: 취소)")).yellow()
            } else if app.is_error {
                Line::from(app.status.as_str()).red()
            } else {
                Line::from(app.status.as_str())
            };
            f.render_widget(Paragraph::new(line), area);
        }
    }
}

// ───────────────────────── 도움말 ─────────────────────────

const HELP: &[(&str, &str)] = &[
    ("", "이동"),
    ("j k / ↑ ↓", "위아래 (5j 처럼 숫자 접두사)"),
    ("gg  G  12G", "처음 / 끝 / 12번째 줄"),
    ("Ctrl-d Ctrl-u", "반 페이지 아래/위"),
    ("Ctrl-f Ctrl-b", "한 페이지 아래/위"),
    ("h l", "테이블 가로 스크롤 · 0 $: 처음/끝 컬럼"),
    ("Enter / l", "테이블 열기 · 도큐먼트 트리로"),
    ("", "창"),
    ("Ctrl-h/j/k/l", "왼쪽/아래/위/오른쪽 창으로"),
    ("Ctrl-w h/j/k/l/w", "위와 같음 (vim 방식)"),
    ("Tab Shift-Tab", "다음/이전 창"),
    ("", "쿼리 입력창"),
    ("i a I A", "Insert 모드 (Esc로 Normal)"),
    ("Enter", "쿼리 실행"),
    ("h l w b e 0 ^ $", "커서 이동 (Normal)"),
    ("x D C s S dd cc dw", "편집 (Normal)"),
    ("Ctrl-w Ctrl-u", "단어/앞부분 삭제 (Insert)"),
    ("", "도큐먼트 트리"),
    ("za Enter Space", "접기/펴기"),
    ("zo zc  l h", "펴기 / 접기(부모로)"),
    ("zR zM", "전체 펴기 / 전체 접기"),
    ("", "검색·명령"),
    ("/pattern  n N", "검색 / 다음 / 이전"),
    (":e <name>", "테이블/컬렉션 열기 (앞부분만 써도 됨)"),
    (":conn [url]", "연결 선택 화면 / url로 바로 연결"),
    (":limit <n>", "가져올 행 수 변경"),
    (":<n>", "n번째 줄로"),
    (":r  R  Ctrl-r", "목록 새로고침"),
    (":q  q", "종료"),
    ("Esc", "실행 중인 작업 취소"),
];

fn draw_help(f: &mut Frame, area: Rect) {
    let lines: Vec<Line> = HELP
        .iter()
        .map(|(k, d)| {
            if k.is_empty() {
                Line::from(format!(" {d}")).bold().yellow()
            } else {
                Line::from(vec![Span::from(format!("   {k:<20}")).cyan(), Span::from(*d)])
            }
        })
        .collect();
    let area = centered(area, 72, lines.len() as u16 + 2);
    f.render_widget(Clear, area);
    f.render_widget(
        Paragraph::new(lines).block(block("도움말 (아무 키나 누르면 닫힘)", true)),
        area,
    );
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use ratatui::{Terminal, backend::TestBackend};
    use serde_json::json;

    use super::*;
    use crate::app::App;

    fn render(app: &mut App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(110, 24)).unwrap();
        terminal.draw(|f| draw(f, app)).unwrap();
        let buf = terminal.backend().buffer().clone();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn picker_shows_hint_when_empty() {
        let mut app = App::new(Vec::new(), PathBuf::from("/home/me/.config/polydb-tui/config.toml"));
        let screen = render(&mut app);
        assert!(screen.contains("config.toml"), "{screen}");
        assert!(screen.contains("NORMAL"), "{screen}");
    }

    #[test]
    fn documents_render_as_tree() {
        let mut app = App::new(Vec::new(), PathBuf::new());
        app.screen = Screen::Browser;
        app.result = QueryResult::Documents(vec![json!({
            "_id": {"$oid": "64f1a2b3c4d5e6f708091a2b"},
            "name": "kim",
            "address": {"city": "Seoul"}
        })]);
        app.doc_state.select(Some(0));
        app.tree_state.select(Some(0));
        let screen = render(&mut app);
        assert!(screen.contains("> 64f1a2b3c4d5e6f708091a2b"), "{screen}");
        assert!(screen.contains("_id: ObjectId(64f1a2b3c4d5e6f708091a2b)"), "{screen}");
        assert!(screen.contains("▸ address: {1 fields}"), "{screen}");
    }

    #[test]
    fn wide_tables_scroll_horizontally() {
        let mut app = App::new(Vec::new(), PathBuf::new());
        app.screen = Screen::Browser;
        app.result = QueryResult::Rows {
            columns: (0..20).map(|i| format!("column_{i:02}")).collect(),
            rows: vec![(0..20).map(|i| format!("v{i}")).collect()],
        };
        let before = render(&mut app);
        assert!(before.contains("column_00") && !before.contains("column_15"), "{before}");
        assert!(before.contains("col 1-") && before.contains("▶"), "{before}");
        app.col_offset = 15;
        let after = render(&mut app);
        assert!(after.contains("column_15") && !after.contains("column_00"), "{after}");
        assert!(after.contains("◀ col 16-20/20"), "{after}");
    }
}
