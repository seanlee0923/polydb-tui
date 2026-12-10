use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::Line,
    widgets::{Block, Borders, Cell, List, ListItem, Paragraph, Row, Table, Wrap},
};

use crate::{
    app::{App, Focus},
    source::{QueryResult, SourceKind},
};

/// 한 컬럼의 최대 표시 폭
const MAX_COL_WIDTH: usize = 40;

pub fn draw(f: &mut Frame, app: &mut App) {
    let [main, status] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(f.area());
    let [sidebar, right] = Layout::horizontal([Constraint::Length(28), Constraint::Min(1)]).areas(main);
    let [query, results] = Layout::vertical([Constraint::Length(3), Constraint::Min(1)]).areas(right);

    draw_sidebar(f, app, sidebar);
    draw_query(f, app, query);
    draw_results(f, app, results);

    let status_line = Line::from(vec![
        format!(" {} ", app.source.label()).black().on_cyan(),
        format!(" {}", app.status).into(),
    ]);
    f.render_widget(Paragraph::new(status_line), status);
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
    Style::default().bg(Color::Blue).add_modifier(Modifier::BOLD)
}

fn draw_sidebar(f: &mut Frame, app: &mut App, area: Rect) {
    let title = match app.source.kind() {
        SourceKind::Relational => "Tables",
        SourceKind::Document => "Collections",
    };
    let items: Vec<ListItem> = app
        .containers
        .iter()
        .map(|name| {
            let item = ListItem::new(name.as_str());
            if app.current.as_deref() == Some(name) {
                item.bold()
            } else {
                item
            }
        })
        .collect();
    let list = List::new(items)
        .block(block(title, app.focus == Focus::Sidebar))
        .highlight_style(highlight())
        .highlight_symbol("> ");
    f.render_stateful_widget(list, area, &mut app.sidebar_state);
}

fn draw_query(f: &mut Frame, app: &App, area: Rect) {
    let focused = app.focus == Focus::Query;
    let title = match (app.source.kind(), &app.current) {
        (SourceKind::Relational, _) => "SQL (Enter: 실행)".to_string(),
        (SourceKind::Document, Some(c)) => format!("Filter JSON on {c} (Enter: 실행)"),
        (SourceKind::Document, None) => "Filter JSON (먼저 컬렉션을 선택)".to_string(),
    };
    f.render_widget(Paragraph::new(app.query.as_str()).block(block(title, focused)), area);

    if focused {
        let width = app.query.chars().count() as u16;
        let x = (area.x + 1 + width).min(area.right().saturating_sub(2));
        f.set_cursor_position((x, area.y + 1));
    }
}

fn draw_results(f: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == Focus::Results;
    let title = match &app.current {
        Some(c) => format!("Results: {c}"),
        None => "Results".to_string(),
    };

    match &app.result {
        QueryResult::Empty => {
            let help = Paragraph::new(vec![
                Line::from("왼쪽에서 테이블/컬렉션을 고르고 Enter를 누르세요."),
                Line::from(""),
                Line::from("  Tab        포커스 이동"),
                Line::from("  j/k, ↑/↓   이동"),
                Line::from("  / 또는 i   쿼리 입력"),
                Line::from("  J/K        도큐먼트 상세 스크롤"),
                Line::from("  r          목록 새로고침"),
                Line::from("  q          종료"),
            ])
            .block(block(title, focused));
            f.render_widget(help, area);
        }
        QueryResult::Message(msg) => {
            f.render_widget(Paragraph::new(msg.as_str()).block(block(title, focused)), area);
        }
        QueryResult::Rows { columns, rows } => {
            let widths: Vec<Constraint> = columns
                .iter()
                .enumerate()
                .map(|(i, col)| {
                    let max = rows
                        .iter()
                        .map(|r| r.get(i).map_or(0, |c| c.chars().count()))
                        .chain(std::iter::once(col.chars().count()))
                        .max()
                        .unwrap_or(0);
                    Constraint::Length(max.min(MAX_COL_WIDTH) as u16)
                })
                .collect();
            let header = Row::new(columns.iter().map(|c| Cell::from(c.as_str())))
                .style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD));
            let body = rows
                .iter()
                .map(|r| Row::new(r.iter().map(|c| Cell::from(c.as_str()))));
            let table = Table::new(body, widths)
                .header(header)
                .column_spacing(2)
                .block(block(title, focused))
                .row_highlight_style(highlight())
                .highlight_symbol("> ");
            f.render_stateful_widget(table, area, &mut app.table_state);
        }
        QueryResult::Documents(docs) => {
            let [list_area, detail_area] =
                Layout::horizontal([Constraint::Percentage(35), Constraint::Percentage(65)]).areas(area);

            let items: Vec<ListItem> = docs.iter().map(|d| ListItem::new(summarize(d))).collect();
            let list = List::new(items)
                .block(block(title, focused))
                .highlight_style(highlight())
                .highlight_symbol("> ");
            f.render_stateful_widget(list, list_area, &mut app.doc_state);

            let detail = app
                .doc_state
                .selected()
                .and_then(|i| docs.get(i))
                .map(|d| serde_json::to_string_pretty(d).unwrap_or_default())
                .unwrap_or_default();
            let para = Paragraph::new(detail)
                .block(block("Document (J/K: 스크롤)", focused))
                .wrap(Wrap { trim: false })
                .scroll((app.detail_scroll, 0));
            f.render_widget(para, detail_area);
        }
    }
}

/// 도큐먼트 목록에 보여줄 한 줄 요약: `_id`와 첫 번째 일반 필드
fn summarize(doc: &serde_json::Value) -> String {
    let Some(obj) = doc.as_object() else {
        return doc.to_string();
    };
    let id = obj.get("_id").map(short_value).unwrap_or_default();
    let first = obj
        .iter()
        .find(|(k, _)| k.as_str() != "_id")
        .map(|(k, v)| format!("{k}: {}", short_value(v)))
        .unwrap_or_default();
    format!("{id}  {first}")
}

fn short_value(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Object(o) => match o.get("$oid").and_then(|x| x.as_str()) {
            Some(oid) => oid.to_string(),
            None => "{...}".to_string(),
        },
        serde_json::Value::Array(a) => format!("[{} items]", a.len()),
        other => other.to_string(),
    }
}
