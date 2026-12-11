use ratatui::{
    Frame,
    layout::{Constraint, Flex, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, Borders, Cell, Clear, List, ListItem, Paragraph, Row, Table, Wrap},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::{
    app::{App, Mode, Pane, Screen},
    input::LineEdit,
    source::{QueryResult, SourceKind, redact_url},
    tree::{self, ValueKind},
};

/// 한 컬럼의 최대 표시 폭
const MAX_COL_WIDTH: usize = 40;
const COL_SPACING: usize = 2;
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub fn draw(f: &mut Frame, app: &mut App) {
    let [main, status, message] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(1), Constraint::Length(1)]).areas(f.area());

    match app.screen {
        Screen::Picker => draw_picker(f, app, main),
        Screen::Browser => draw_browser(f, app, main),
    }
    draw_statusline(f, app, status);
    draw_message_line(f, app, message);

    if app.confirm.is_some() {
        draw_confirm(f, app, f.area());
    }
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
    Style::default()
        .bg(Color::Blue)
        .fg(Color::White)
        .add_modifier(Modifier::BOLD)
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

/// 화면 폭에 맞게 자른다 (한글처럼 두 칸 차지하는 글자 고려)
fn truncate(s: &str, width: usize) -> String {
    if s.width() <= width {
        return s.to_string();
    }
    let mut out = String::new();
    let mut w = 0;
    for c in s.chars() {
        let cw = c.width().unwrap_or(0);
        if w + cw + 1 > width {
            break;
        }
        out.push(c);
        w += cw;
    }
    out.push('…');
    out
}

// ───────────────────────── 연결 선택 화면 ─────────────────────────

fn draw_picker(f: &mut Frame, app: &mut App, area: Rect) {
    let height = (app.connections.len() as u16 + 2).max(14);
    let area = centered(area, 96, height);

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
            Line::from("  readonly = false".green()),
            Line::from(""),
            Line::from("또는 바로 연결:  :conn <url>"),
            Line::from("  예) :conn ./sample.db   :conn mongodb://localhost/test"),
        ];
        f.render_widget(
            Paragraph::new(text)
                .block(block("Connections", true))
                .wrap(Wrap { trim: false }),
            area,
        );
        return;
    }

    let name_width = app.connections.iter().map(|c| c.name.width()).max().unwrap_or(0);
    let items: Vec<ListItem> = app
        .connections
        .iter()
        .map(|c| {
            let pad = " ".repeat(name_width.saturating_sub(c.name.width()));
            let mut spans = vec![Span::from(format!("{}{pad}", c.name)).bold(), Span::from("   ")];
            if c.readonly {
                spans.push(Span::from("[RO] ").magenta());
            }
            spans.push(Span::from(redact_url(&c.url)).dark_gray());
            ListItem::new(Line::from(spans))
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
    let title = format!("{title} ({})", app.containers.len());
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
        format!("{title} · Enter: 실행 · ↑↓: 히스토리 · Esc: Normal")
    } else if focused {
        format!("{title} · i: 입력 · Enter: 실행")
    } else {
        title
    };

    let inner_width = area.width.saturating_sub(2) as usize;
    let show_cursor = focused && matches!(app.mode, Mode::Normal | Mode::Insert);
    let (line, cursor_x) = edit_line(&app.query, inner_width, show_cursor && app.mode == Mode::Normal);
    f.render_widget(Paragraph::new(line).block(block(title, focused)), area);

    if show_cursor && app.mode == Mode::Insert {
        f.set_cursor_position((area.x + 1 + cursor_x, area.y + 1));
    }
}

/// 편집 중인 한 줄을 그린다. 커서가 항상 보이도록 가로로 스크롤하고,
/// `block_cursor`면 커서 위치 글자를 반전시켜 vim Normal 모드 커서처럼 보이게 한다.
/// 반환값의 두 번째는 화면상 커서 x 위치 (한글은 두 칸).
fn edit_line(edit: &LineEdit, width: usize, block_cursor: bool) -> (Line<'static>, u16) {
    let chars: Vec<char> = edit.text().chars().collect();
    let cursor = edit.cursor().min(chars.len());
    let width = width.max(1);
    let cw = |c: &char| c.width().unwrap_or(0);

    // 커서(와 커서 위 글자)가 보이도록 시작 위치를 정한다.
    let cursor_cell = chars.get(cursor).map_or(1, cw).max(1);
    let mut start = 0;
    while chars[start..cursor].iter().map(cw).sum::<usize>() + cursor_cell > width && start < cursor {
        start += 1;
    }
    let mut visible = Vec::new();
    let mut used = 0;
    for c in &chars[start..] {
        if used + cw(c) > width {
            break;
        }
        used += cw(c);
        visible.push(*c);
    }
    let cx = cursor - start;
    let x: usize = visible.iter().take(cx).map(cw).sum();

    if !block_cursor {
        return (Line::from(visible.iter().collect::<String>()), x as u16);
    }
    let before: String = visible.iter().take(cx).collect();
    let at: String = visible.get(cx).map_or(" ".to_string(), |c| c.to_string());
    let after: String = visible.iter().skip(cx + 1).collect();
    (
        Line::from(vec![
            Span::from(before),
            Span::from(at).reversed(),
            Span::from(after),
        ]),
        x as u16,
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
    let name = app.result_title.clone();

    // 상세 보기(도큐먼트 트리 / 행 레코드)를 오른쪽에 붙인다.
    let (main, detail) = match &app.result {
        QueryResult::Documents(_) => {
            let [a, b] =
                Layout::horizontal([Constraint::Percentage(35), Constraint::Percentage(65)]).areas(area);
            (a, Some(b))
        }
        QueryResult::Rows { .. } if app.record_view => {
            let [a, b] =
                Layout::horizontal([Constraint::Percentage(60), Constraint::Percentage(40)]).areas(area);
            (a, Some(b))
        }
        _ => (area, None),
    };

    match &app.result {
        QueryResult::Empty => {
            let help = Paragraph::new(vec![
                Line::from("왼쪽에서 테이블/컬렉션을 고르고 Enter (또는 l)"),
                Line::from(""),
                Line::from("  j/k  gg/G  Ctrl-d/u   이동 (5j 처럼 숫자 접두사 가능)"),
                Line::from("  Ctrl-h/j/k/l, Tab     창 이동"),
                Line::from("  i / a                 쿼리 입력 (Insert 모드)"),
                Line::from("  /pattern  n/N         검색"),
                Line::from("  D  :desc              테이블 구조"),
                Line::from("  :e users  :conn  :q   명령"),
                Line::from("  ?                     전체 도움말"),
            ])
            .block(block("Results", focused));
            f.render_widget(help, main);
        }
        QueryResult::Message(msg) => {
            f.render_widget(
                Paragraph::new(msg.as_str())
                    .wrap(Wrap { trim: false })
                    .block(block(format!("Results {name}"), focused)),
                main,
            );
        }
        QueryResult::Rows { .. } => draw_table(f, app, main, focused),
        QueryResult::Documents(docs) => {
            let items: Vec<ListItem> = docs.iter().map(|d| ListItem::new(summarize(d))).collect();
            let title = format!("{name} · {}", position(app.doc_state.selected(), docs.len()));
            let list = List::new(items)
                .block(block(title, focused))
                .highlight_style(highlight())
                .highlight_symbol("> ");
            f.render_stateful_widget(list, main, &mut app.doc_state);
        }
    }

    if let Some(detail) = detail {
        draw_tree(f, app, detail);
    }
}

/// 컬럼 i의 표시 폭
fn column_width(columns: &[String], rows: &[Vec<String>], i: usize) -> usize {
    rows.iter()
        .map(|r| r.get(i).map_or(0, |c| c.width()))
        .chain(std::iter::once(columns[i].width()))
        .max()
        .unwrap_or(0)
        .clamp(1, MAX_COL_WIDTH)
}

/// `off`부터 시작해서 화면 폭 안에 다 들어가는 컬럼 수
fn visible_columns(widths: &[usize], off: usize, avail: usize) -> usize {
    let mut used = 0;
    let mut n = 0;
    for w in &widths[off..] {
        let need = if n == 0 { *w } else { w + COL_SPACING };
        if n > 0 && used + need > avail {
            break;
        }
        used += need;
        n += 1;
    }
    n
}

fn draw_table(f: &mut Frame, app: &mut App, area: Rect, focused: bool) {
    let QueryResult::Rows { columns, rows } = &app.result else {
        return;
    };
    if columns.is_empty() {
        return;
    }
    let widths: Vec<usize> = (0..columns.len())
        .map(|i| column_width(columns, rows, i))
        .collect();
    // 테두리(2) + 선택 표시 "> "(2)를 뺀 폭. 넘치는 컬럼까지 넘기면 ratatui가 모든 컬럼을
    // 억지로 줄여 버리므로, 다 들어가는 컬럼만 그린다.
    let avail = (area.width as usize).saturating_sub(4);

    // 선택한 컬럼이 항상 보이도록 가로 스크롤 위치를 조정한다.
    let col = app.col.min(columns.len() - 1);
    let mut off = app.col_offset.min(col);
    while off < col && off + visible_columns(&widths, off, avail) <= col {
        off += 1;
    }
    app.col_offset = off;
    let end = off + visible_columns(&widths, off, avail);

    let header = Row::new(columns[off..end].iter().map(|c| Cell::from(c.as_str())))
        .style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD));
    let body = rows
        .iter()
        .map(|r| Row::new(r.iter().skip(off).take(end - off).map(|c| Cell::from(c.as_str()))));

    let mut title = format!(
        "Results {} · {}",
        app.result_title,
        position(app.table_state.selected(), rows.len())
    );
    title.push_str(&format!(" · col {}/{} {}", col + 1, columns.len(), columns[col]));
    if off > 0 || end < columns.len() {
        let left = if off > 0 { "◀" } else { " " };
        let right = if end < columns.len() { "▶" } else { " " };
        title.push_str(&format!(" {left}{right}"));
    }

    let table = Table::new(
        body,
        widths[off..end].iter().map(|w| Constraint::Length(*w as u16)),
    )
    .header(header)
    .column_spacing(COL_SPACING as u16)
    .block(block(title, focused))
    .row_highlight_style(Style::default().bg(Color::Rgb(40, 50, 80)))
    .cell_highlight_style(if focused { highlight() } else { Style::default() })
    .highlight_symbol("> ");
    app.table_state.select_column(Some(col - off));
    f.render_stateful_widget(table, area, &mut app.table_state);
}

fn draw_tree(f: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.pane == Pane::Detail;
    let lines = app.tree_lines();
    let key_width = lines
        .iter()
        .filter(|l| l.depth == 0)
        .map(|l| l.key.width())
        .max()
        .unwrap_or(0)
        .min(24);
    let is_record = matches!(app.result, QueryResult::Rows { .. });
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
            // 행 상세 보기에서는 값이 모두 문자열이라 따옴표 없이, 컬럼 이름을 정렬해서 보여준다.
            let (key, value) = if is_record {
                let pad = " ".repeat(key_width.saturating_sub(l.key.width()));
                let v = l
                    .value
                    .strip_prefix('"')
                    .and_then(|v| v.strip_suffix('"'))
                    .unwrap_or(&l.value);
                (format!("{}{pad}", l.key), v.to_string())
            } else {
                (l.key.clone(), l.value.clone())
            };
            ListItem::new(Line::from(vec![
                Span::from("  ".repeat(l.depth)),
                Span::from(marker),
                Span::styled(key, Style::default().fg(Color::Cyan)),
                Span::from(": "),
                Span::styled(value, value_style),
            ]))
        })
        .collect();
    let title = match (is_record, focused) {
        (true, true) => "Row · yy: 값 복사 · Esc: 닫기",
        (true, false) => "Row (Enter: 닫기)",
        (false, true) => "Document · za: 접기/펴기 · zR/zM: 전체",
        (false, false) => "Document (l: 트리로 이동)",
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

    let right_text = format!(
        " limit {} · timeout {}s ",
        app.limit, app.settings.query_timeout_secs
    );
    let right_width = showcmd.width() + 2 + right_text.width();
    let left_room = (area.width as usize).saturating_sub(right_width + mode.len() + 4);

    let mut left = vec![Span::styled(
        format!(" {mode} "),
        Style::default().bg(color).fg(Color::Black).bold(),
    )];
    if app.readonly && app.screen == Screen::Browser {
        left.push(Span::styled(
            " RO ",
            Style::default().bg(Color::Magenta).fg(Color::Black).bold(),
        ));
    }
    left.push(Span::styled(
        format!(" {} ", truncate(&label, left_room.saturating_sub(4))),
        Style::default().bg(Color::DarkGray).fg(Color::White),
    ));
    let right = Line::from(vec![
        Span::from(format!("{showcmd}  ")),
        Span::styled(right_text, Style::default().bg(Color::DarkGray).fg(Color::White)),
    ])
    .right_aligned();

    f.render_widget(Paragraph::new(Line::from(left)).on_black(), area);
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
            let width = area.width as usize;
            let line = if let Some(busy) = &app.busy {
                let frame = SPINNER[(app.tick as usize) % SPINNER.len()];
                Line::from(truncate(&format!("{frame} {busy}  (Esc: 취소)"), width)).yellow()
            } else if app.is_error {
                Line::from(truncate(&app.status, width)).red()
            } else {
                Line::from(truncate(&app.status, width))
            };
            f.render_widget(Paragraph::new(line), area);
        }
    }
}

// ───────────────────────── 팝업 ─────────────────────────

fn draw_confirm(f: &mut Frame, app: &App, area: Rect) {
    let Some(c) = &app.confirm else { return };
    let width = 70.min(area.width);
    let query = truncate(&c.query, width.saturating_sub(4) as usize);
    let lines = vec![
        Line::from(""),
        Line::from(format!(" 위험한 쿼리입니다: {}", c.reason))
            .red()
            .bold(),
        Line::from(""),
        Line::from(format!(" {query}")),
        Line::from(""),
        Line::from(vec![
            Span::from(" 실행하려면 "),
            Span::from("y").bold().yellow(),
            Span::from(", 취소하려면 아무 키나 누르세요"),
        ]),
    ];
    let area = centered(area, width, lines.len() as u16 + 2);
    f.render_widget(Clear, area);
    f.render_widget(
        Paragraph::new(lines).block(block("확인", true).border_style(Style::default().fg(Color::Red))),
        area,
    );
}

const HELP: &[(&str, &str)] = &[
    ("", "이동"),
    (
        "j k  gg G  12G",
        "위아래 / 처음 / 끝 / 12번째 줄 (5j 처럼 숫자 접두사)",
    ),
    ("Ctrl-d/u  Ctrl-f/b", "반 페이지 / 한 페이지"),
    ("h l  w b  0 $", "테이블 컬럼 이동 (화면이 따라 스크롤)"),
    ("Enter", "테이블 열기 · 행 상세 보기 · 도큐먼트 트리"),
    ("Ctrl-h/j/k/l  Ctrl-w", "창 이동 (Tab 도 가능)"),
    ("", "쿼리"),
    ("i a I A", "Insert 모드 (Esc로 Normal) · Enter: 실행"),
    ("↑ ↓  Ctrl-p/n", "쿼리 히스토리"),
    ("h l w b e 0 ^ $", "커서 이동 (Normal)"),
    ("x D C s S dd cc dw p", "편집 / 붙여넣기 (Normal)"),
    ("", "복사 (OSC 52 클립보드)"),
    ("yy", "행 / 도큐먼트 / 값 / 쿼리 / 이름"),
    ("yc  yh", "셀 하나 / 결과 전체 (TSV)"),
    ("", "도큐먼트 트리"),
    ("za Enter  zo zc  zR zM", "접기·펴기 / 펴기 / 접기 / 전체"),
    ("", "명령"),
    ("/pattern  n N", "검색"),
    (":e <name>  D  :desc", "열기 (앞부분만 써도 됨) / 구조 보기"),
    (":w file.csv  :w!", "결과 저장 (.csv .tsv .json .jsonl, ++enc=cp949)"),
    (":conn [url]", "연결 선택 화면 / url로 바로 연결"),
    (":limit n  :timeout s", "가져올 행 수 / 쿼리 시간 제한"),
    (":r  R  :q  q", "새로고침 / 종료 · Esc: 실행 취소"),
];

fn draw_help(f: &mut Frame, area: Rect) {
    let lines: Vec<Line> = HELP
        .iter()
        .map(|(k, d)| {
            if k.is_empty() {
                Line::from(format!(" {d}")).bold().yellow()
            } else {
                Line::from(vec![Span::from(format!("   {k:<24}")).cyan(), Span::from(*d)])
            }
        })
        .collect();
    let area = centered(area, 84, lines.len() as u16 + 2);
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
    use crate::{app::Confirm, config::Config, history::History};

    fn app(path: &str) -> App {
        App::with_history(Config::default(), PathBuf::from(path), History::default())
    }

    fn render(app: &mut App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(110, 24)).unwrap();
        terminal.draw(|f| draw(f, app)).unwrap();
        let buf = terminal.backend().buffer().clone();
        let mut out = String::new();
        for y in 0..buf.area.height {
            let mut skip = 0;
            for x in 0..buf.area.width {
                // 두 칸짜리 글자 뒤의 빈 칸은 건너뛴다
                if skip > 0 {
                    skip -= 1;
                    continue;
                }
                let sym = buf[(x, y)].symbol();
                skip = sym.width().saturating_sub(1);
                out.push_str(sym);
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn picker_shows_hint_when_empty() {
        let mut app = app("/home/me/.config/polydb-tui/config.toml");
        let screen = render(&mut app);
        assert!(screen.contains("config.toml"), "{screen}");
        assert!(screen.contains("NORMAL"), "{screen}");
    }

    #[test]
    fn documents_render_as_tree() {
        let mut app = app("");
        app.screen = Screen::Browser;
        app.apply_result(QueryResult::Documents(vec![json!({
            "_id": {"$oid": "64f1a2b3c4d5e6f708091a2b"},
            "name": "kim",
            "address": {"city": "Seoul"}
        })]));
        let screen = render(&mut app);
        assert!(screen.contains("> 64f1a2b3c4d5e6f708091a2b"), "{screen}");
        assert!(
            screen.contains("_id: ObjectId(64f1a2b3c4d5e6f708091a2b)"),
            "{screen}"
        );
        assert!(screen.contains("▸ address: {1 fields}"), "{screen}");
    }

    #[test]
    fn column_cursor_scrolls_wide_tables() {
        let mut app = app("");
        app.screen = Screen::Browser;
        app.apply_result(QueryResult::Rows {
            columns: (0..20).map(|i| format!("column_{i:02}")).collect(),
            rows: vec![(0..20).map(|i| format!("v{i}")).collect()],
        });
        let before = render(&mut app);
        assert!(
            before.contains("column_00") && !before.contains("column_15"),
            "{before}"
        );
        assert!(before.contains("col 1/20 column_00  ▶"), "{before}");
        app.col = 15;
        let after = render(&mut app);
        assert!(
            after.contains("column_15") && !after.contains("column_00"),
            "{after}"
        );
        assert!(after.contains("col 16/20 column_15 ◀▶"), "{after}");
        // 다시 왼쪽으로 가면 스크롤도 따라온다
        app.col = 2;
        let back = render(&mut app);
        assert!(back.contains("column_02") && app.col_offset == 2, "{back}");
    }

    #[test]
    fn record_view_and_confirm_popup() {
        let mut app = app("");
        app.screen = Screen::Browser;
        app.apply_result(QueryResult::Rows {
            columns: vec!["id".into(), "이름".into()],
            rows: vec![vec!["1".into(), "김철수".into()]],
        });
        app.record_view = true;
        app.readonly = true;
        let screen = render(&mut app);
        assert!(screen.contains("이름: 김철수"), "{screen}");
        assert!(screen.contains(" RO "), "{screen}");

        app.confirm = Some(Confirm {
            reason: "DROP TABLE".into(),
            query: "DROP TABLE users".into(),
        });
        let screen = render(&mut app);
        assert!(screen.contains("위험한 쿼리입니다: DROP TABLE"), "{screen}");
    }

    #[test]
    fn edit_line_handles_wide_chars() {
        let mut e = LineEdit::default();
        e.set("SELECT '한글'");
        let (_, x) = edit_line(&e, 80, false);
        assert_eq!(x, 13); // SELECT '(8) + 한글(4) + '(1)
        // 좁은 창에서는 커서가 보이도록 앞부분을 잘라낸다
        let (line, x) = edit_line(&e, 6, false);
        assert!(x <= 6);
        assert!(line.to_string().ends_with('\''));
    }

    #[test]
    fn truncates_by_display_width() {
        assert_eq!(truncate("가나다라", 5), "가나…");
        assert_eq!(truncate("abc", 5), "abc");
    }
}
