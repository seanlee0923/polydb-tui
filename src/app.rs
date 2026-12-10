use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    widgets::{ListState, TableState},
};

use crate::source::{DataSource, QueryResult};

/// 테이블/컬렉션을 열 때 가져올 기본 개수
const FETCH_LIMIT: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Sidebar,
    Query,
    Results,
}

impl Focus {
    fn next(self) -> Self {
        match self {
            Focus::Sidebar => Focus::Query,
            Focus::Query => Focus::Results,
            Focus::Results => Focus::Sidebar,
        }
    }
}

pub struct App {
    pub source: Box<dyn DataSource>,
    pub containers: Vec<String>,
    pub sidebar_state: ListState,
    /// 현재 열려 있는 테이블/컬렉션
    pub current: Option<String>,
    pub query: String,
    pub result: QueryResult,
    /// RDB 결과의 선택 행
    pub table_state: TableState,
    /// 도큐먼트 결과의 선택 도큐먼트
    pub doc_state: ListState,
    /// 도큐먼트 상세 보기의 세로 스크롤
    pub detail_scroll: u16,
    pub focus: Focus,
    pub status: String,
    pub should_quit: bool,
}

impl App {
    pub fn new(source: Box<dyn DataSource>) -> Self {
        Self {
            source,
            containers: Vec::new(),
            sidebar_state: ListState::default(),
            current: None,
            query: String::new(),
            result: QueryResult::Empty,
            table_state: TableState::default(),
            doc_state: ListState::default(),
            detail_scroll: 0,
            focus: Focus::Sidebar,
            status: "Tab: 포커스 이동 · Enter: 열기/실행 · /: 쿼리 입력 · q: 종료".to_string(),
            should_quit: false,
        }
    }

    pub async fn refresh_containers(&mut self) {
        match self.source.list_containers().await {
            Ok(list) => {
                self.status = format!("{}개의 테이블/컬렉션", list.len());
                self.containers = list;
                self.sidebar_state
                    .select(if self.containers.is_empty() { None } else { Some(0) });
            }
            Err(e) => self.status = format!("목록 조회 실패: {e}"),
        }
    }

    pub async fn on_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }

        if self.focus == Focus::Query {
            self.on_query_key(key).await;
            return;
        }

        // 쿼리 입력 중이 아닐 때만 동작하는 공통 단축키
        match key.code {
            KeyCode::Char('q') => {
                self.should_quit = true;
                return;
            }
            KeyCode::Tab => {
                self.focus = self.focus.next();
                return;
            }
            KeyCode::Char('/') | KeyCode::Char('i') => {
                self.focus = Focus::Query;
                return;
            }
            KeyCode::Char('r') => {
                self.refresh_containers().await;
                return;
            }
            _ => {}
        }

        match self.focus {
            Focus::Sidebar => self.on_sidebar_key(key).await,
            Focus::Results => self.on_results_key(key),
            Focus::Query => unreachable!(),
        }
    }

    async fn on_query_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('u') {
            self.query.clear();
            return;
        }
        match key.code {
            KeyCode::Esc => self.focus = Focus::Sidebar,
            KeyCode::Tab => self.focus = self.focus.next(),
            KeyCode::Enter => self.run_query().await,
            KeyCode::Backspace => {
                self.query.pop();
            }
            KeyCode::Char(c) => self.query.push(c),
            _ => {}
        }
    }

    async fn on_sidebar_key(&mut self, key: KeyEvent) {
        let len = self.containers.len();
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => move_selection(&mut self.sidebar_state, len, 1),
            KeyCode::Up | KeyCode::Char('k') => move_selection(&mut self.sidebar_state, len, -1),
            KeyCode::Enter | KeyCode::Char('l') | KeyCode::Right => self.open_selected().await,
            _ => {}
        }
    }

    fn on_results_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc | KeyCode::Char('h') | KeyCode::Left => self.focus = Focus::Sidebar,
            _ => {}
        }
        match &self.result {
            QueryResult::Rows { rows, .. } => {
                let len = rows.len();
                match key.code {
                    KeyCode::Down | KeyCode::Char('j') => move_table(&mut self.table_state, len, 1),
                    KeyCode::Up | KeyCode::Char('k') => move_table(&mut self.table_state, len, -1),
                    KeyCode::PageDown => move_table(&mut self.table_state, len, 20),
                    KeyCode::PageUp => move_table(&mut self.table_state, len, -20),
                    _ => {}
                }
            }
            QueryResult::Documents(docs) => {
                let len = docs.len();
                match key.code {
                    KeyCode::Down | KeyCode::Char('j') => {
                        move_selection(&mut self.doc_state, len, 1);
                        self.detail_scroll = 0;
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        move_selection(&mut self.doc_state, len, -1);
                        self.detail_scroll = 0;
                    }
                    // 상세 JSON 스크롤
                    KeyCode::Char('J') | KeyCode::PageDown => {
                        self.detail_scroll = self.detail_scroll.saturating_add(5)
                    }
                    KeyCode::Char('K') | KeyCode::PageUp => {
                        self.detail_scroll = self.detail_scroll.saturating_sub(5)
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    async fn open_selected(&mut self) {
        let Some(name) = self.sidebar_state.selected().and_then(|i| self.containers.get(i)).cloned()
        else {
            return;
        };
        self.query = self.source.default_query(&name, FETCH_LIMIT);
        let result = self.source.fetch(&name, FETCH_LIMIT).await;
        self.current = Some(name);
        self.apply_result(result);
        self.focus = Focus::Results;
    }

    async fn run_query(&mut self) {
        let result = self.source.execute(self.current.as_deref(), &self.query).await;
        let ok = result.is_ok();
        self.apply_result(result);
        if ok {
            self.focus = Focus::Results;
        }
        // INSERT/CREATE 등으로 테이블이 바뀌었을 수 있으니 목록을 다시 읽는다.
        if matches!(self.result, QueryResult::Message(_)) {
            let status = self.status.clone();
            self.refresh_containers().await;
            self.status = status;
        }
    }

    fn apply_result(&mut self, result: anyhow::Result<QueryResult>) {
        match result {
            Ok(r) => {
                self.status = match &r {
                    QueryResult::Rows { rows, .. } => format!("{} rows", rows.len()),
                    QueryResult::Documents(d) => format!("{} documents", d.len()),
                    QueryResult::Message(m) => m.clone(),
                    QueryResult::Empty => String::new(),
                };
                let has_items = match &r {
                    QueryResult::Rows { rows, .. } => !rows.is_empty(),
                    QueryResult::Documents(d) => !d.is_empty(),
                    _ => false,
                };
                let first = if has_items { Some(0) } else { None };
                self.table_state.select(first);
                self.doc_state.select(first);
                self.detail_scroll = 0;
                self.result = r;
            }
            Err(e) => self.status = format!("에러: {e}"),
        }
    }
}

fn move_selection(state: &mut ListState, len: usize, delta: isize) {
    if len == 0 {
        return;
    }
    let cur = state.selected().unwrap_or(0) as isize;
    state.select(Some((cur + delta).clamp(0, len as isize - 1) as usize));
}

fn move_table(state: &mut TableState, len: usize, delta: isize) {
    if len == 0 {
        return;
    }
    let cur = state.selected().unwrap_or(0) as isize;
    state.select(Some((cur + delta).clamp(0, len as isize - 1) as usize));
}
