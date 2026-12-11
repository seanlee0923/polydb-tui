//! 앱 상태와 vim 스타일 키 처리.
//!
//! DB 작업은 모두 tokio 태스크로 실행하고 결과를 채널(`Msg`)로 받는다.
//! 그래서 느린 쿼리가 실행되는 동안에도 화면이 멈추지 않고, Esc로 취소할 수 있다.

use std::{collections::HashSet, future::Future, path::PathBuf, sync::Arc, time::Duration};

use anyhow::anyhow;
use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    widgets::{ListState, TableState},
};
use serde_json::{Map, Value};
use tokio::{
    sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
    task::AbortHandle,
};

use crate::{
    clipboard,
    config::{self, Config, Connection, Settings},
    export,
    history::History,
    input::LineEdit,
    locale::ExportEncoding,
    safety,
    source::{self, DataSource, QueryResult, SourceKind, redact_url},
    tree::{self, TreeLine},
};

/// Ctrl-d / Ctrl-u 로 움직이는 줄 수
const HALF_PAGE: isize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    /// 연결 선택 화면
    Picker,
    /// DB 탐색 화면
    Browser,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Insert,
    /// `:` 명령줄
    Command,
    /// `/` 검색
    Search,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    Sidebar,
    Query,
    Results,
    /// 도큐먼트 트리 / 행 상세 보기
    Detail,
}

/// 실행 전에 확인을 받는 중인 쿼리
#[derive(Debug, Clone)]
pub struct Confirm {
    pub reason: String,
    pub query: String,
}

/// 백그라운드 태스크가 보내는 결과
pub enum Msg {
    Connected {
        generation: u64,
        name: String,
        readonly: bool,
        result: anyhow::Result<Arc<dyn DataSource>>,
    },
    Containers {
        generation: u64,
        result: anyhow::Result<Vec<String>>,
    },
    Loaded {
        generation: u64,
        seq: u64,
        /// 결과를 연 테이블/컬렉션 (구조 보기처럼 바꾸지 않을 때는 None)
        container: Option<String>,
        title: Option<String>,
        result: anyhow::Result<QueryResult>,
    },
}

pub struct App {
    pub screen: Screen,
    pub mode: Mode,
    pub pane: Pane,
    pub settings: Settings,

    // ── 연결 선택 ──
    pub connections: Vec<Connection>,
    pub config_path: PathBuf,
    pub picker_state: ListState,

    // ── DB 탐색 ──
    pub source: Option<Arc<dyn DataSource>>,
    pub connection_name: String,
    pub readonly: bool,
    pub containers: Vec<String>,
    pub sidebar_state: ListState,
    /// 현재 열려 있는 테이블/컬렉션
    pub current: Option<String>,
    /// 결과 영역 제목 (예: "users", "describe users")
    pub result_title: String,
    pub query: LineEdit,
    pub history: History,
    pub result: QueryResult,
    pub table_state: TableState,
    /// 선택된 컬럼 (테이블 결과)
    pub col: usize,
    /// 가로 스크롤: 맨 왼쪽에 보이는 컬럼. 화면 폭에 따라 UI가 조정한다.
    pub col_offset: usize,
    pub doc_state: ListState,
    /// 테이블 결과에서 선택한 행을 세로로 보여주는 상세 보기
    pub record_view: bool,
    /// 펼쳐진 트리 경로
    pub expanded: HashSet<String>,
    pub tree_state: ListState,
    pub limit: usize,
    pub confirm: Option<Confirm>,

    // ── vim ──
    /// `:` 명령줄과 `/` 검색 입력
    pub cmdline: LineEdit,
    /// 숫자 접두사 (예: `5j`)
    pub count: Option<usize>,
    /// 두 글자 명령의 첫 글자 (`g`, `z`, `d`, `c`, `y`, Ctrl-w)
    pub pending: Option<char>,
    pub last_search: Option<String>,
    /// 마지막으로 복사한 내용 (`p`로 붙여넣기)
    pub register: String,
    pub show_help: bool,

    // ── 상태 표시 ──
    pub status: String,
    pub is_error: bool,
    /// 실행 중인 작업 설명 (스피너와 함께 표시)
    pub busy: Option<String>,
    pub tick: u64,
    pub should_quit: bool,

    /// 연결이 바뀔 때마다 증가. 이전 연결에서 늦게 도착한 결과를 버리는 데 쓴다.
    generation: u64,
    /// 쿼리 요청마다 증가. 마지막 요청의 결과만 반영한다.
    seq: u64,
    /// 실행 중인 쿼리/연결 태스크 (Esc로 중단)
    task: Option<AbortHandle>,
    tx: UnboundedSender<Msg>,
    rx: UnboundedReceiver<Msg>,
}

impl App {
    pub fn new(cfg: Config, config_path: PathBuf) -> Self {
        let history_path = cfg.settings.history.then(|| config::state_dir().join("history"));
        Self::with_history(cfg, config_path, History::load(history_path))
    }

    pub fn with_history(cfg: Config, config_path: PathBuf, history: History) -> Self {
        let (tx, rx) = unbounded_channel();
        let mut picker_state = ListState::default();
        picker_state.select((!cfg.connections.is_empty()).then_some(0));
        Self {
            screen: Screen::Picker,
            mode: Mode::Normal,
            pane: Pane::Sidebar,
            limit: cfg.settings.limit,
            settings: cfg.settings,
            connections: cfg.connections,
            config_path,
            picker_state,
            source: None,
            connection_name: String::new(),
            readonly: false,
            containers: Vec::new(),
            sidebar_state: ListState::default(),
            current: None,
            result_title: String::new(),
            query: LineEdit::default(),
            history,
            result: QueryResult::Empty,
            table_state: TableState::default(),
            col: 0,
            col_offset: 0,
            doc_state: ListState::default(),
            record_view: false,
            expanded: HashSet::new(),
            tree_state: ListState::default(),
            confirm: None,
            cmdline: LineEdit::default(),
            count: None,
            pending: None,
            last_search: None,
            register: String::new(),
            show_help: false,
            status: "j/k: 이동 · Enter: 연결 · ?: 도움말 · :q 종료".to_string(),
            is_error: false,
            busy: None,
            tick: 0,
            should_quit: false,
            generation: 0,
            seq: 0,
            task: None,
            tx,
            rx,
        }
    }

    /// 명령줄 인자로 받은 연결 문자열이 있으면 바로 연결한다.
    pub fn start(&mut self, initial_url: Option<String>, readonly: bool) {
        if let Some(url) = initial_url {
            self.connections.insert(
                0,
                Connection {
                    name: redact_url(&url),
                    url,
                    readonly,
                    ..Default::default()
                },
            );
            self.picker_state.select(Some(0));
            self.connect_selected();
        }
    }

    pub fn kind(&self) -> Option<SourceKind> {
        self.source.as_ref().map(|s| s.kind())
    }

    // ───────────────────────── 백그라운드 작업 ─────────────────────────

    fn spawn(&self, fut: impl Future<Output = Msg> + Send + 'static) -> AbortHandle {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let _ = tx.send(fut.await);
        })
        .abort_handle()
    }

    /// 설정된 시간 안에 끝나지 않으면 에러로 바꾼다.
    fn timed<T: Send + 'static>(
        &self,
        fut: impl Future<Output = anyhow::Result<T>> + Send + 'static,
    ) -> impl Future<Output = anyhow::Result<T>> + Send + 'static {
        let secs = self.settings.query_timeout_secs;
        async move {
            if secs == 0 {
                return fut.await;
            }
            tokio::time::timeout(Duration::from_secs(secs), fut)
                .await
                .unwrap_or_else(|_| Err(anyhow!("시간 초과 ({secs}초). :timeout <초> 로 바꿀 수 있습니다")))
        }
    }

    fn connect_selected(&mut self) {
        let Some(conn) = self
            .picker_state
            .selected()
            .and_then(|i| self.connections.get(i))
            .cloned()
        else {
            return;
        };
        self.connect(conn);
    }

    fn connect(&mut self, conn: Connection) {
        self.generation += 1;
        let generation = self.generation;
        self.busy = Some(format!("{} 연결 중...", conn.name));
        let locale = self.settings.locale_for(&conn);
        let Connection {
            name, url, readonly, ..
        } = conn;
        let fut = self.timed(async move {
            let url = config::expand_env(&url)?;
            source::connect(&url, locale?).await
        });
        self.task = Some(self.spawn(async move {
            Msg::Connected {
                generation,
                name,
                readonly,
                result: fut.await,
            }
        }));
    }

    fn request_containers(&mut self) {
        let Some(src) = self.source.clone() else { return };
        let generation = self.generation;
        let fut = self.timed(async move { src.list_containers().await });
        self.spawn(async move {
            Msg::Containers {
                generation,
                result: fut.await,
            }
        });
    }

    /// 결과를 돌려주는 DB 작업을 실행한다. 이전에 실행 중이던 작업은 중단한다.
    fn load(
        &mut self,
        busy: String,
        container: Option<String>,
        title: Option<String>,
        fut: impl Future<Output = anyhow::Result<QueryResult>> + Send + 'static,
    ) {
        if let Some(t) = self.task.take() {
            t.abort();
        }
        self.seq += 1;
        let (generation, seq) = (self.generation, self.seq);
        self.busy = Some(busy);
        let fut = self.timed(fut);
        self.task = Some(self.spawn(async move {
            Msg::Loaded {
                generation,
                seq,
                container,
                title,
                result: fut.await,
            }
        }));
    }

    fn open_container(&mut self, name: String) {
        let Some(src) = self.source.clone() else { return };
        self.query.set(src.default_query(&name, self.limit));
        let limit = self.limit;
        let n = name.clone();
        self.load(
            format!("{name} 불러오는 중..."),
            Some(name.clone()),
            Some(name),
            async move { src.fetch(&n, limit).await },
        );
    }

    fn describe(&mut self, name: String) {
        let Some(src) = self.source.clone() else { return };
        let n = name.clone();
        self.load(
            format!("{name} 구조 확인 중..."),
            None,
            Some(format!("describe {name}")),
            async move { src.describe(&n).await },
        );
    }

    /// 쿼리 입력창의 내용을 실행한다. 읽기 전용/위험 쿼리 검사를 먼저 한다.
    fn run_query(&mut self) {
        let Some(src) = self.source.clone() else { return };
        let query = self.query.text().trim().to_string();
        if query.is_empty() && src.kind() != SourceKind::Document {
            return;
        }
        self.history.push(&query);

        let verdict = safety::check(src.kind(), &query);
        if self.readonly && verdict.writes {
            return self.set_error("읽기 전용 연결입니다: 데이터를 바꾸는 쿼리는 실행할 수 없습니다");
        }
        match verdict.danger {
            Some(reason) => self.confirm = Some(Confirm { reason, query }),
            None => self.execute(query),
        }
    }

    fn execute(&mut self, query: String) {
        let Some(src) = self.source.clone() else { return };
        let container = self.current.clone();
        let title = container.clone();
        self.load(
            "쿼리 실행 중...".to_string(),
            container.clone(),
            title,
            async move { src.execute(container.as_deref(), &query).await },
        );
    }

    /// 메인 루프에서 매 프레임 호출: 도착한 결과를 상태에 반영한다.
    pub fn drain_messages(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            self.handle_msg(msg);
        }
    }

    fn handle_msg(&mut self, msg: Msg) {
        match msg {
            Msg::Connected {
                generation,
                name,
                readonly,
                result,
            } => {
                if generation != self.generation {
                    return;
                }
                self.busy = None;
                self.task = None;
                match result {
                    Ok(src) => {
                        self.reset_browser();
                        self.source = Some(src);
                        self.connection_name = name.clone();
                        self.readonly = readonly;
                        self.screen = Screen::Browser;
                        self.pane = Pane::Sidebar;
                        let ro = if readonly { " (읽기 전용)" } else { "" };
                        self.set_status(format!("{name} 연결됨{ro} · ?: 도움말"));
                        self.request_containers();
                    }
                    Err(e) => self.set_error(format!("{name} 연결 실패: {e:#}")),
                }
            }
            Msg::Containers { generation, result } => {
                if generation != self.generation {
                    return;
                }
                match result {
                    Ok(list) => {
                        let keep = self.sidebar_state.selected().filter(|&i| i < list.len());
                        self.containers = list;
                        self.sidebar_state
                            .select(keep.or((!self.containers.is_empty()).then_some(0)));
                    }
                    Err(e) => self.set_error(format!("목록 조회 실패: {e:#}")),
                }
            }
            Msg::Loaded {
                generation,
                seq,
                container,
                title,
                result,
            } => {
                if generation != self.generation || seq != self.seq {
                    return;
                }
                self.busy = None;
                self.task = None;
                match result {
                    Ok(r) => {
                        if container.is_some() {
                            self.current = container;
                        }
                        if let Some(t) = title {
                            self.result_title = t;
                        }
                        let changed_schema = matches!(r, QueryResult::Message(_));
                        self.apply_result(r);
                        if changed_schema {
                            // CREATE/DROP 등으로 테이블 목록이 바뀌었을 수 있다.
                            self.request_containers();
                        } else if self.pane != Pane::Detail {
                            self.pane = Pane::Results;
                        }
                    }
                    Err(e) => self.set_error(format!("{e:#}")),
                }
            }
        }
    }

    pub fn apply_result(&mut self, r: QueryResult) {
        let (status, has_items) = match &r {
            QueryResult::Rows { rows, .. } => (format!("{} rows", rows.len()), !rows.is_empty()),
            QueryResult::Documents(d) => (format!("{} documents", d.len()), !d.is_empty()),
            QueryResult::Message(m) => (m.clone(), false),
            QueryResult::Empty => (String::new(), false),
        };
        self.set_status(status);
        let first = has_items.then_some(0);
        self.table_state.select(first);
        self.doc_state.select(first);
        self.col = 0;
        self.col_offset = 0;
        self.result = r;
        self.reset_tree();
        if self.pane == Pane::Detail && !self.has_detail() {
            self.pane = Pane::Results;
        }
    }

    fn reset_browser(&mut self) {
        self.containers.clear();
        self.sidebar_state = ListState::default();
        self.current = None;
        self.result_title.clear();
        self.query.clear();
        self.result = QueryResult::Empty;
        self.table_state = TableState::default();
        self.doc_state = ListState::default();
        self.col = 0;
        self.col_offset = 0;
        self.record_view = false;
        self.reset_tree();
    }

    fn reset_tree(&mut self) {
        self.expanded.clear();
        self.tree_state.select(Some(0));
    }

    fn set_status(&mut self, msg: impl Into<String>) {
        self.status = msg.into();
        self.is_error = false;
    }

    fn set_error(&mut self, msg: impl Into<String>) {
        self.status = msg.into();
        self.is_error = true;
    }

    // ───────────────────────── 상세 보기 / 트리 ─────────────────────────

    /// 상세 보기에 표시할 값: 선택한 도큐먼트, 또는 선택한 행을 {컬럼: 값} 객체로
    pub fn current_doc(&self) -> Option<Value> {
        match &self.result {
            QueryResult::Documents(docs) => self.doc_state.selected().and_then(|i| docs.get(i)).cloned(),
            QueryResult::Rows { columns, rows } if self.record_view => {
                let row = rows.get(self.table_state.selected()?)?;
                let mut m = Map::new();
                for (c, v) in columns.iter().zip(row) {
                    m.insert(c.clone(), Value::String(v.clone()));
                }
                Some(Value::Object(m))
            }
            _ => None,
        }
    }

    pub fn tree_lines(&self) -> Vec<TreeLine> {
        self.current_doc()
            .map(|d| tree::flatten(&d, &self.expanded))
            .unwrap_or_default()
    }

    fn selected_tree_line(&self) -> Option<TreeLine> {
        let i = self.tree_state.selected()?;
        self.tree_lines().into_iter().nth(i)
    }

    fn tree_toggle(&mut self) {
        if let Some(line) = self.selected_tree_line().filter(|l| l.expandable)
            && !self.expanded.remove(&line.path)
        {
            self.expanded.insert(line.path);
        }
    }

    fn tree_open(&mut self) {
        if let Some(line) = self.selected_tree_line().filter(|l| l.expandable) {
            self.expanded.insert(line.path);
        }
    }

    /// 펼쳐져 있으면 접고, 아니면 부모 줄로 이동 (vim `zc` / 트리 탐색기의 `h`)
    fn tree_close_or_parent(&mut self) -> bool {
        let Some(line) = self.selected_tree_line() else {
            return false;
        };
        if line.expanded {
            self.expanded.remove(&line.path);
            return true;
        }
        let Some(parent) = tree::parent_path(&line.path) else {
            return false;
        };
        if let Some(idx) = self.tree_lines().iter().position(|l| l.path == parent) {
            self.tree_state.select(Some(idx));
        }
        true
    }

    fn close_detail(&mut self) {
        self.pane = Pane::Results;
        if matches!(self.result, QueryResult::Rows { .. }) {
            self.record_view = false;
        }
    }

    // ───────────────────────── 복사 ─────────────────────────

    fn yank(&mut self, text: String, what: &str) {
        let chars = text.chars().count();
        match clipboard::copy(&text) {
            Ok(()) => self.set_status(format!("{what} 복사됨 ({chars}자)")),
            Err(e) => self.set_error(e),
        }
        self.register = text;
    }

    /// `yy`: 현재 위치의 항목을 복사
    fn yank_line(&mut self) {
        let (text, what) = match self.pane {
            Pane::Sidebar => match self.sidebar_state.selected().and_then(|i| self.containers.get(i)) {
                Some(n) => (n.clone(), "이름"),
                None => return,
            },
            Pane::Query => (self.query.text().to_string(), "쿼리"),
            Pane::Results => match &self.result {
                QueryResult::Rows { rows, .. } => match self.table_state.selected().and_then(|i| rows.get(i))
                {
                    Some(r) => (r.join("\t"), "행"),
                    None => return,
                },
                QueryResult::Documents(_) => match self.current_doc() {
                    Some(d) => (serde_json::to_string_pretty(&d).unwrap_or_default(), "도큐먼트"),
                    None => return,
                },
                QueryResult::Message(m) => (m.clone(), "메시지"),
                QueryResult::Empty => return,
            },
            Pane::Detail => {
                let (Some(doc), Some(line)) = (self.current_doc(), self.selected_tree_line()) else {
                    return;
                };
                match tree::value_at(&doc, &line.path) {
                    Some(Value::String(s)) => (s.clone(), "값"),
                    Some(v) => (serde_json::to_string_pretty(v).unwrap_or_default(), "값"),
                    None => return,
                }
            }
        };
        self.yank(text, what);
    }

    /// `yc`: 선택한 셀 복사
    fn yank_cell(&mut self) {
        if let QueryResult::Rows { rows, .. } = &self.result
            && let Some(v) = self
                .table_state
                .selected()
                .and_then(|i| rows.get(i))
                .and_then(|r| r.get(self.col))
        {
            let v = v.clone();
            self.yank(v, "셀");
        }
    }

    /// `yh`: 컬럼 이름 포함해서 결과 전체를 TSV로 복사 (스프레드시트에 붙여넣기 좋게)
    fn yank_all(&mut self) {
        match export::render(&self.result, export::Format::Tsv) {
            Ok((bytes, n)) => {
                let text = String::from_utf8_lossy(&bytes).into_owned();
                self.yank(text, &format!("{n}행"));
            }
            Err(e) => self.set_error(format!("{e:#}")),
        }
    }

    // ───────────────────────── 선택/이동 ─────────────────────────

    /// 현재 포커스된 목록의 (선택 위치, 길이)
    fn cursor_info(&self) -> Option<(Option<usize>, usize)> {
        Some(match (self.screen, self.pane) {
            (Screen::Picker, _) => (self.picker_state.selected(), self.connections.len()),
            (_, Pane::Sidebar) => (self.sidebar_state.selected(), self.containers.len()),
            (_, Pane::Results) => match &self.result {
                QueryResult::Rows { rows, .. } => (self.table_state.selected(), rows.len()),
                QueryResult::Documents(d) => (self.doc_state.selected(), d.len()),
                _ => return None,
            },
            (_, Pane::Detail) => (self.tree_state.selected(), self.tree_lines().len()),
            (_, Pane::Query) => return None,
        })
    }

    fn select(&mut self, idx: usize) {
        match (self.screen, self.pane) {
            (Screen::Picker, _) => self.picker_state.select(Some(idx)),
            (_, Pane::Sidebar) => self.sidebar_state.select(Some(idx)),
            (_, Pane::Results) => match &self.result {
                // 선택이 바뀌면 상세 보기 트리를 초기화한다.
                QueryResult::Rows { .. } if self.table_state.selected() != Some(idx) => {
                    self.table_state.select(Some(idx));
                    self.reset_tree();
                }
                QueryResult::Documents(_) if self.doc_state.selected() != Some(idx) => {
                    self.doc_state.select(Some(idx));
                    self.reset_tree();
                }
                _ => {}
            },
            (_, Pane::Detail) => self.tree_state.select(Some(idx)),
            (_, Pane::Query) => {}
        }
    }

    fn move_by(&mut self, delta: isize) {
        let Some((cur, len)) = self.cursor_info() else {
            return;
        };
        if len == 0 {
            return;
        }
        let next = (cur.unwrap_or(0) as isize + delta).clamp(0, len as isize - 1);
        self.select(next as usize);
    }

    /// 1부터 시작하는 줄 번호로 이동. `None`이면 마지막 줄 (vim `G`).
    fn goto(&mut self, line: Option<usize>) {
        let Some((_, len)) = self.cursor_info() else {
            return;
        };
        if len == 0 {
            return;
        }
        let idx = line.map_or(len - 1, |n| n.saturating_sub(1).min(len - 1));
        self.select(idx);
    }

    pub fn column_count(&self) -> usize {
        match &self.result {
            QueryResult::Rows { columns, .. } => columns.len(),
            _ => 0,
        }
    }

    pub fn has_detail(&self) -> bool {
        match &self.result {
            QueryResult::Documents(d) => !d.is_empty(),
            QueryResult::Rows { rows, .. } => self.record_view && !rows.is_empty(),
            _ => false,
        }
    }

    // ───────────────────────── 창 이동 ─────────────────────────

    fn cycle_pane(&mut self, forward: bool) {
        let mut order = vec![Pane::Sidebar, Pane::Query, Pane::Results];
        if self.has_detail() {
            order.push(Pane::Detail);
        }
        let i = order.iter().position(|p| *p == self.pane).unwrap_or(0);
        let n = order.len();
        self.pane = order[if forward { (i + 1) % n } else { (i + n - 1) % n }];
    }

    /// Ctrl-w h/j/k/l 또는 Ctrl-h/j/k/l: 화면 배치 기준으로 창 이동
    fn window_move(&mut self, dir: char) {
        self.pane = match (dir, self.pane) {
            ('h', Pane::Query | Pane::Results) => Pane::Sidebar,
            ('h', Pane::Detail) => Pane::Results,
            ('l', Pane::Sidebar) => Pane::Results,
            ('l', Pane::Results) if self.has_detail() => Pane::Detail,
            ('j', Pane::Query) => Pane::Results,
            ('k', Pane::Results | Pane::Detail) => Pane::Query,
            (_, p) => p,
        };
    }

    // ───────────────────────── 키 처리 ─────────────────────────

    pub fn on_key(&mut self, key: KeyEvent) {
        // 터미널은 Esc 다음에 바로 온 글자를 Alt+글자로 보낸다 (예: 빠르게 친 `Esc :`).
        // vim처럼 입력 모드에서는 Esc 후 그 글자로, Normal 모드에서는 Alt 없이 그 글자로 처리한다.
        if key.modifiers.contains(KeyModifiers::ALT)
            && let KeyCode::Char(c) = key.code
        {
            if self.mode != Mode::Normal {
                self.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
            }
            self.on_key(KeyEvent::new(KeyCode::Char(c), key.modifiers - KeyModifiers::ALT));
            return;
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        // 위험한 쿼리 확인: y 만 실행, 나머지는 취소
        if let Some(c) = self.confirm.take() {
            if key.code == KeyCode::Char('y') && !ctrl {
                self.execute(c.query);
            } else {
                self.set_status("실행 취소됨");
            }
            return;
        }

        if ctrl && key.code == KeyCode::Char('c') {
            // vim처럼 Ctrl-c는 먼저 입력/작업을 취소하고, Normal 모드에서는 종료한다.
            if self.mode != Mode::Normal {
                self.mode = Mode::Normal;
                self.cmdline.clear();
            } else if self.busy.is_some() {
                self.cancel();
            } else {
                self.should_quit = true;
            }
            return;
        }

        if self.show_help {
            self.show_help = false;
            return;
        }

        match self.mode {
            Mode::Command | Mode::Search => self.on_cmdline_key(key),
            Mode::Insert => self.on_insert_key(key),
            Mode::Normal => self.on_normal_key(key),
        }
    }

    fn cancel(&mut self) {
        if let Some(t) = self.task.take() {
            t.abort();
        }
        // 이미 보내진 결과도 무시하도록 번호를 올린다.
        if self.screen == Screen::Picker {
            self.generation += 1;
        } else {
            self.seq += 1;
        }
        self.busy = None;
        self.set_status("취소됨");
    }

    fn on_cmdline_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => {
                self.mode = Mode::Normal;
                self.cmdline.clear();
            }
            KeyCode::Enter => {
                let text = self.cmdline.text().to_string();
                let mode = self.mode;
                self.mode = Mode::Normal;
                self.cmdline.clear();
                if mode == Mode::Command {
                    self.run_command(&text);
                } else if !text.is_empty() {
                    self.last_search = Some(text);
                    self.search_next(true);
                } else if self.last_search.is_some() {
                    self.search_next(true);
                }
            }
            KeyCode::Backspace if self.cmdline.is_empty() => self.mode = Mode::Normal,
            KeyCode::Backspace => self.cmdline.backspace(),
            KeyCode::Delete => self.cmdline.delete(),
            KeyCode::Left => self.cmdline.left(),
            KeyCode::Right => self.cmdline.right(),
            KeyCode::Home => self.cmdline.home(),
            KeyCode::End => self.cmdline.end(),
            KeyCode::Char('w') if ctrl => self.cmdline.delete_word_back(),
            KeyCode::Char('u') if ctrl => self.cmdline.delete_to_start(),
            KeyCode::Char(c) if !ctrl => self.cmdline.insert(c),
            _ => {}
        }
    }

    fn history_prev(&mut self) {
        if let Some(q) = self.history.prev(self.query.text()).map(String::from) {
            self.query.set(q);
        }
    }

    fn history_next(&mut self) {
        if let Some(q) = self.history.next().map(String::from) {
            self.query.set(q);
        }
    }

    fn on_insert_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => {
                self.mode = Mode::Normal;
                self.query.left();
                self.query.clamp_normal();
            }
            KeyCode::Enter => {
                self.mode = Mode::Normal;
                self.query.clamp_normal();
                self.run_query();
            }
            KeyCode::Up => self.history_prev(),
            KeyCode::Down => self.history_next(),
            KeyCode::Char('p') if ctrl => self.history_prev(),
            KeyCode::Char('n') if ctrl => self.history_next(),
            KeyCode::Backspace => self.query.backspace(),
            KeyCode::Delete => self.query.delete(),
            KeyCode::Left => self.query.left(),
            KeyCode::Right => self.query.right(),
            KeyCode::Home => self.query.home(),
            KeyCode::End => self.query.end(),
            KeyCode::Char('w') if ctrl => self.query.delete_word_back(),
            KeyCode::Char('u') if ctrl => self.query.delete_to_start(),
            KeyCode::Char('a') if ctrl => self.query.home(),
            KeyCode::Char('e') if ctrl => self.query.end(),
            KeyCode::Char(c) if !ctrl => self.query.insert(c),
            _ => {}
        }
    }

    fn enter_insert(&mut self, how: char) {
        if self.screen != Screen::Browser {
            return;
        }
        self.history.reset_navigation();
        if self.pane != Pane::Query {
            self.pane = Pane::Query;
            self.query.end();
        } else {
            match how {
                'a' => self.query.right(),
                'I' => self.query.first_non_blank(),
                'A' => self.query.end(),
                _ => {}
            }
        }
        self.mode = Mode::Insert;
    }

    fn on_normal_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        // 두 글자 명령의 두 번째 글자
        if let Some(p) = self.pending.take() {
            let count = self.count.take();
            self.on_pending(p, key, count);
            return;
        }

        // 숫자 접두사 (0은 숫자가 이미 입력된 경우에만 숫자로 취급)
        if let KeyCode::Char(d) = key.code
            && !ctrl
            && d.is_ascii_digit()
            && (d != '0' || self.count.is_some())
        {
            let n = self.count.unwrap_or(0).saturating_mul(10) + d.to_digit(10).unwrap_or(0) as usize;
            self.count = Some(n.min(100_000));
            return;
        }
        let count = self.count.take();
        let n = count.unwrap_or(1) as isize;

        if ctrl {
            match key.code {
                KeyCode::Char('d') => self.move_by(HALF_PAGE),
                KeyCode::Char('u') => self.move_by(-HALF_PAGE),
                KeyCode::Char('f') => self.move_by(HALF_PAGE * 2),
                KeyCode::Char('b') => self.move_by(-HALF_PAGE * 2),
                KeyCode::Char('e') => self.move_by(1),
                KeyCode::Char('y') => self.move_by(-1),
                KeyCode::Char('w') => self.pending = Some('W'),
                KeyCode::Char('p') if self.pane == Pane::Query => self.history_prev(),
                KeyCode::Char('n') if self.pane == Pane::Query => self.history_next(),
                KeyCode::Char(c @ ('h' | 'j' | 'k' | 'l')) if self.screen == Screen::Browser => {
                    self.window_move(c)
                }
                KeyCode::Char('r') => self.refresh(),
                _ => {}
            }
            return;
        }

        // 화면과 관계없는 공통 키
        match key.code {
            KeyCode::Char(':') => {
                self.mode = Mode::Command;
                self.cmdline.clear();
                return;
            }
            KeyCode::Char('/') => {
                self.mode = Mode::Search;
                self.cmdline.clear();
                return;
            }
            KeyCode::Char('n') => return self.search_next(true),
            KeyCode::Char('N') => return self.search_next(false),
            KeyCode::Char('?') => {
                self.show_help = true;
                return;
            }
            KeyCode::Char('q') => {
                self.should_quit = true;
                return;
            }
            KeyCode::Char(c @ ('g' | 'y')) => {
                self.count = count;
                self.pending = Some(c);
                return;
            }
            KeyCode::Char('G') => return self.goto(count),
            KeyCode::Esc if self.busy.is_some() => return self.cancel(),
            _ => {}
        }

        match self.screen {
            Screen::Picker => self.on_picker_key(key, n),
            Screen::Browser => self.on_browser_key(key, n, count),
        }
    }

    fn on_pending(&mut self, p: char, key: KeyEvent, count: Option<usize>) {
        let KeyCode::Char(c) = key.code else { return };
        let browser = self.screen == Screen::Browser;
        match (p, c) {
            ('g', 'g') => self.goto(Some(count.unwrap_or(1))),
            ('W', 'w') if browser => self.cycle_pane(true),
            ('W', 'W') if browser => self.cycle_pane(false),
            ('W', 'h' | 'j' | 'k' | 'l') if browser => self.window_move(c),
            ('y', 'y') if browser => self.yank_line(),
            ('y', 'c') if browser => self.yank_cell(),
            ('y', 'h') if browser => self.yank_all(),
            ('z', 'a') => self.tree_toggle(),
            ('z', 'o') => self.tree_open(),
            ('z', 'c') => {
                self.tree_close_or_parent();
            }
            ('z', 'R') => {
                if let Some(d) = self.current_doc() {
                    self.expanded = tree::all_paths(&d);
                }
            }
            ('z', 'M') => self.reset_tree(),
            ('d', 'd') => self.query.clear(),
            ('c', 'c') => {
                self.query.clear();
                self.mode = Mode::Insert;
            }
            ('d', 'w') => {
                let end = {
                    let mut e = self.query.clone();
                    e.word_forward();
                    e.cursor()
                };
                for _ in self.query.cursor()..end {
                    self.query.delete();
                }
            }
            _ => {}
        }
    }

    fn on_picker_key(&mut self, key: KeyEvent, n: isize) {
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => self.move_by(n),
            KeyCode::Char('k') | KeyCode::Up => self.move_by(-n),
            KeyCode::Enter | KeyCode::Char('l') | KeyCode::Char('o') | KeyCode::Right => {
                if self.busy.is_none() {
                    self.connect_selected();
                }
            }
            // 이미 연결된 DB가 있으면 탐색 화면으로 돌아간다.
            KeyCode::Esc if self.source.is_some() => self.screen = Screen::Browser,
            _ => {}
        }
    }

    fn on_browser_key(&mut self, key: KeyEvent, n: isize, count: Option<usize>) {
        // 공통 키
        match key.code {
            KeyCode::Tab => return self.cycle_pane(true),
            KeyCode::BackTab => return self.cycle_pane(false),
            KeyCode::Char(c @ ('i' | 'a' | 'I' | 'A')) => return self.enter_insert(c),
            KeyCode::Char('R') => return self.refresh(),
            _ => {}
        }

        match self.pane {
            Pane::Sidebar => match key.code {
                KeyCode::Char('j') | KeyCode::Down => self.move_by(n),
                KeyCode::Char('k') | KeyCode::Up => self.move_by(-n),
                KeyCode::Enter | KeyCode::Char('l') | KeyCode::Char('o') | KeyCode::Right => {
                    if let Some(name) = self.selected_container() {
                        self.open_container(name);
                    }
                }
                KeyCode::Char('D') => {
                    if let Some(name) = self.selected_container() {
                        self.describe(name);
                    }
                }
                _ => {}
            },
            Pane::Query => self.on_query_normal_key(key, n),
            Pane::Results => self.on_results_key(key, n),
            Pane::Detail => match key.code {
                KeyCode::Char('j') | KeyCode::Down => self.move_by(n),
                KeyCode::Char('k') | KeyCode::Up => self.move_by(-n),
                KeyCode::Enter | KeyCode::Char(' ') => self.tree_toggle(),
                KeyCode::Char('l') | KeyCode::Right => self.tree_open(),
                KeyCode::Char('h') | KeyCode::Left => {
                    if !self.tree_close_or_parent() {
                        self.close_detail();
                    }
                }
                KeyCode::Char('z') => {
                    self.count = count;
                    self.pending = Some('z');
                }
                KeyCode::Esc | KeyCode::Backspace => self.close_detail(),
                _ => {}
            },
        }
    }

    fn on_results_key(&mut self, key: KeyEvent, n: isize) {
        let is_rows = matches!(self.result, QueryResult::Rows { .. });
        let last_col = self.column_count().saturating_sub(1);
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => self.move_by(n),
            KeyCode::Char('k') | KeyCode::Up => self.move_by(-n),
            KeyCode::Esc | KeyCode::Backspace => self.pane = Pane::Sidebar,
            // 테이블: 컬럼 이동 (맨 왼쪽에서 h 는 사이드바로)
            KeyCode::Char('h') | KeyCode::Left => {
                if is_rows && self.col > 0 {
                    self.col = self.col.saturating_sub(n as usize);
                } else {
                    self.pane = Pane::Sidebar;
                }
            }
            KeyCode::Char('l') | KeyCode::Right if is_rows => {
                self.col = (self.col + n as usize).min(last_col);
            }
            KeyCode::Char('w') if is_rows => self.col = (self.col + n as usize).min(last_col),
            KeyCode::Char('b') if is_rows => self.col = self.col.saturating_sub(n as usize),
            KeyCode::Char('0') | KeyCode::Char('^') if is_rows => self.col = 0,
            KeyCode::Char('$') if is_rows => self.col = last_col,
            // 테이블: 행 상세 보기 열기/닫기
            KeyCode::Enter if is_rows => {
                self.record_view = !self.record_view;
                if self.record_view && self.has_detail() {
                    self.reset_tree();
                    self.pane = Pane::Detail;
                }
            }
            // 도큐먼트: 트리로 이동
            KeyCode::Char('l') | KeyCode::Right | KeyCode::Enter if self.has_detail() => {
                self.pane = Pane::Detail;
            }
            _ => {}
        }
    }

    fn selected_container(&self) -> Option<String> {
        self.sidebar_state
            .selected()
            .and_then(|i| self.containers.get(i))
            .cloned()
    }

    /// 쿼리 입력창 Normal 모드 (vim 한 줄 편집)
    fn on_query_normal_key(&mut self, key: KeyEvent, n: isize) {
        let q = &mut self.query;
        match key.code {
            KeyCode::Char('h') | KeyCode::Left => (0..n).for_each(|_| q.left()),
            KeyCode::Char('l') | KeyCode::Right => {
                (0..n).for_each(|_| q.right());
                q.clamp_normal();
            }
            KeyCode::Char('0') | KeyCode::Home => q.home(),
            KeyCode::Char('^') => q.first_non_blank(),
            KeyCode::Char('$') | KeyCode::End => {
                q.end();
                q.clamp_normal();
            }
            KeyCode::Char('w') => (0..n).for_each(|_| q.word_forward()),
            KeyCode::Char('b') => (0..n).for_each(|_| q.word_back()),
            KeyCode::Char('e') => (0..n).for_each(|_| q.word_end()),
            KeyCode::Char('x') | KeyCode::Delete => {
                (0..n).for_each(|_| q.delete());
                q.clamp_normal();
            }
            KeyCode::Char('D') => {
                q.delete_to_end();
                q.clamp_normal();
            }
            KeyCode::Char('C') => {
                q.delete_to_end();
                self.mode = Mode::Insert;
            }
            KeyCode::Char('s') => {
                q.delete();
                self.mode = Mode::Insert;
            }
            KeyCode::Char('S') => {
                q.clear();
                self.mode = Mode::Insert;
            }
            // 붙여넣기: p 는 커서 뒤, P 는 커서 앞
            KeyCode::Char(c @ ('p' | 'P')) => {
                if !q.is_empty() && c == 'p' {
                    q.right();
                }
                let text = self.register.replace(['\n', '\t'], " ");
                for _ in 0..n {
                    text.chars().for_each(|ch| q.insert(ch));
                }
                q.left();
                q.clamp_normal();
            }
            KeyCode::Up => self.history_prev(),
            KeyCode::Down => self.history_next(),
            KeyCode::Char(c @ ('d' | 'c')) => self.pending = Some(c),
            KeyCode::Enter => self.run_query(),
            KeyCode::Char('j') => self.pane = Pane::Results,
            KeyCode::Esc => self.pane = Pane::Sidebar,
            _ => {}
        }
    }

    fn refresh(&mut self) {
        if self.screen == Screen::Browser {
            self.request_containers();
            self.set_status("목록 새로고침");
        }
    }

    // ───────────────────────── `:` 명령 ─────────────────────────

    pub fn run_command(&mut self, input: &str) {
        let input = input.trim();
        let (cmd, arg) = input.split_once(' ').map_or((input, ""), |(c, a)| (c, a.trim()));
        match cmd {
            "" => {}
            "q" | "q!" | "qa" | "qa!" | "quit" | "x" => self.should_quit = true,
            "conn" | "connect" | "c" => {
                if arg.is_empty() {
                    self.screen = Screen::Picker;
                    self.mode = Mode::Normal;
                } else {
                    self.connect(Connection {
                        name: redact_url(arg),
                        url: arg.to_string(),
                        ..Default::default()
                    });
                }
            }
            "e" | "edit" | "o" | "open" => self.open_by_name(arg),
            "desc" | "describe" => {
                let name = if arg.is_empty() {
                    self.current.clone().or_else(|| self.selected_container())
                } else {
                    Some(arg.to_string())
                };
                match (name, &self.source) {
                    (Some(n), Some(_)) => self.describe(n),
                    (_, None) => self.set_error("먼저 DB에 연결하세요 (:conn)"),
                    (None, _) => self.set_error("사용법: :desc <테이블>"),
                }
            }
            "w" | "w!" | "write" | "write!" => {
                // vim처럼 `:w ++enc=cp949 file.csv` 로 이번 저장만 인코딩을 바꿀 수 있다.
                let (enc, arg) = match arg.strip_prefix("++enc=") {
                    Some(rest) => {
                        let (label, path) = rest.split_once(' ').unwrap_or((rest, ""));
                        (Some(label), path.trim())
                    }
                    None => (None, arg),
                };
                if arg.is_empty() {
                    return self.set_error("사용법: :w [++enc=cp949] <파일.csv|.tsv|.json|.jsonl>");
                }
                let encoding = match enc {
                    Some(label) => ExportEncoding::parse(label),
                    None => self.settings.export_encoding(),
                };
                let encoding = match encoding {
                    Ok(e) => e,
                    Err(e) => return self.set_error(format!("{e:#}")),
                };
                let path = config::expand_tilde(arg);
                match export::write(&self.result, &path, cmd.ends_with('!'), encoding, enc.is_some()) {
                    Ok(n) => self.set_status(format!("\"{}\" {n}행 저장됨", path.display())),
                    Err(e) => self.set_error(format!("{e:#}")),
                }
            }
            "r" | "refresh" => self.refresh(),
            "limit" => match arg.parse::<usize>() {
                Ok(n) if n > 0 => {
                    self.limit = n;
                    self.set_status(format!("limit = {n}"));
                }
                _ => self.set_status(format!("limit = {} (사용법: :limit 500)", self.limit)),
            },
            "timeout" => match arg.parse::<u64>() {
                Ok(n) => {
                    self.settings.query_timeout_secs = n;
                    self.set_status(if n == 0 {
                        "timeout 없음".to_string()
                    } else {
                        format!("timeout = {n}초")
                    });
                }
                _ => self.set_status(format!(
                    "timeout = {}초 (사용법: :timeout 120, 0이면 없음)",
                    self.settings.query_timeout_secs
                )),
            },
            "h" | "help" => self.show_help = true,
            "noh" | "nohlsearch" => self.last_search = None,
            _ => match cmd.parse::<usize>() {
                Ok(n) => self.goto(Some(n)),
                Err(_) => self.set_error(format!("E492: Not an editor command: {input}")),
            },
        }
    }

    fn open_by_name(&mut self, name: &str) {
        if self.source.is_none() {
            return self.set_error("먼저 DB에 연결하세요 (:conn)");
        }
        if name.is_empty() {
            if let Some(n) = self.selected_container() {
                self.open_container(n);
            }
            return;
        }
        let lower = name.to_lowercase();
        let found = self.containers.iter().position(|c| c == name).or_else(|| {
            self.containers
                .iter()
                .position(|c| c.to_lowercase().starts_with(&lower))
        });
        match found {
            Some(i) => {
                self.sidebar_state.select(Some(i));
                self.open_container(self.containers[i].clone());
            }
            None => self.set_error(format!("E94: No matching table/collection for {name}")),
        }
    }

    // ───────────────────────── `/` 검색 ─────────────────────────

    /// 검색 대상 목록의 각 항목을 문자열로
    fn search_items(&self) -> Vec<String> {
        match (self.screen, self.pane) {
            (Screen::Picker, _) => self
                .connections
                .iter()
                .map(|c| format!("{} {}", c.name, c.url))
                .collect(),
            (_, Pane::Sidebar) => self.containers.clone(),
            (_, Pane::Detail) => self
                .tree_lines()
                .iter()
                .map(|l| format!("{} {}", l.key, l.value))
                .collect(),
            (_, Pane::Results | Pane::Query) => match &self.result {
                QueryResult::Rows { rows, .. } => rows.iter().map(|r| r.join(" ")).collect(),
                QueryResult::Documents(d) => d.iter().map(|v| v.to_string()).collect(),
                _ => Vec::new(),
            },
        }
    }

    fn search_next(&mut self, forward: bool) {
        let Some(pattern) = self.last_search.clone() else {
            return self.set_error("E35: No previous regular expression");
        };
        if self.pane == Pane::Query {
            self.pane = Pane::Results;
        }
        let items = self.search_items();
        let Some((cur, len)) = self.cursor_info().filter(|(_, len)| *len > 0) else {
            return self.set_error(format!("E486: Pattern not found: {pattern}"));
        };
        let needle = pattern.to_lowercase();
        let start = cur.unwrap_or(0);
        for step in 1..=len {
            let idx = if forward {
                (start + step) % len
            } else {
                (start + len * 2 - step) % len
            };
            if items.get(idx).is_some_and(|s| s.to_lowercase().contains(&needle)) {
                self.select(idx);
                let wrapped = if forward { idx <= start } else { idx >= start };
                if wrapped && step != len {
                    self.set_status(if forward {
                        "search hit BOTTOM, continuing at TOP"
                    } else {
                        "search hit TOP, continuing at BOTTOM"
                    });
                } else {
                    self.set_status(format!("/{pattern}"));
                }
                return;
            }
        }
        self.set_error(format!("E486: Pattern not found: {pattern}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    fn code(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn typed(app: &mut App, s: &str) {
        s.chars().for_each(|c| app.on_key(key(c)));
    }

    fn command(app: &mut App, s: &str) {
        typed(app, &format!(":{s}"));
        app.on_key(code(KeyCode::Enter));
    }

    pub(crate) fn test_app() -> App {
        App::with_history(Config::default(), PathBuf::new(), History::default())
    }

    fn browser_with(result: QueryResult) -> App {
        let mut app = test_app();
        app.screen = Screen::Browser;
        app.containers = vec!["orders".into(), "users".into(), "user_logs".into()];
        app.sidebar_state.select(Some(0));
        app.apply_result(result);
        app.pane = Pane::Sidebar;
        app
    }

    fn rows(n: usize) -> QueryResult {
        QueryResult::Rows {
            columns: vec!["id".into(), "name".into(), "email".into()],
            rows: (0..n)
                .map(|i| vec![i.to_string(), format!("user{i}"), "x".into()])
                .collect(),
        }
    }

    #[test]
    fn counts_and_gg_g() {
        let mut app = browser_with(rows(50));
        app.pane = Pane::Results;
        typed(&mut app, "5j");
        assert_eq!(app.table_state.selected(), Some(5));
        typed(&mut app, "G");
        assert_eq!(app.table_state.selected(), Some(49));
        typed(&mut app, "gg");
        assert_eq!(app.table_state.selected(), Some(0));
        typed(&mut app, "12G");
        assert_eq!(app.table_state.selected(), Some(11));
    }

    #[test]
    fn column_cursor() {
        let mut app = browser_with(rows(3));
        app.pane = Pane::Results;
        typed(&mut app, "l");
        assert_eq!(app.col, 1);
        typed(&mut app, "$");
        assert_eq!(app.col, 2);
        typed(&mut app, "l");
        assert_eq!(app.col, 2);
        typed(&mut app, "0h");
        assert_eq!(app.pane, Pane::Sidebar);
    }

    #[test]
    fn record_view_shows_selected_row() {
        let mut app = browser_with(rows(3));
        app.pane = Pane::Results;
        typed(&mut app, "j");
        app.on_key(code(KeyCode::Enter));
        assert_eq!(app.pane, Pane::Detail);
        let lines = app.tree_lines();
        assert_eq!(lines.len(), 3);
        assert_eq!(
            (lines[1].key.as_str(), lines[1].value.as_str()),
            ("name", "\"user1\"")
        );
        app.on_key(code(KeyCode::Esc));
        assert_eq!(app.pane, Pane::Results);
        assert!(!app.record_view);
    }

    #[test]
    fn insert_mode_edits_query() {
        let mut app = browser_with(QueryResult::Empty);
        typed(&mut app, "i");
        assert_eq!((app.mode, app.pane), (Mode::Insert, Pane::Query));
        typed(&mut app, "SELECT 1");
        app.on_key(code(KeyCode::Esc));
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.query.cursor(), 7);
        typed(&mut app, "0");
        assert_eq!(app.query.cursor(), 0);
        typed(&mut app, "dd");
        assert!(app.query.is_empty());
        typed(&mut app, "ccabc");
        assert_eq!((app.mode, app.query.text()), (Mode::Insert, "abc"));
    }

    #[test]
    fn fast_escape_is_not_alt() {
        let mut app = browser_with(QueryResult::Empty);
        typed(&mut app, "iSELECT 1");
        // 빠르게 친 `Esc :q` 는 터미널에서 Alt+: 로 들어온다
        app.on_key(KeyEvent::new(KeyCode::Char(':'), KeyModifiers::ALT));
        assert_eq!(app.mode, Mode::Command);
        assert_eq!(app.query.text(), "SELECT 1");
        typed(&mut app, "q");
        app.on_key(code(KeyCode::Enter));
        assert!(app.should_quit);
    }

    #[test]
    fn yank_and_paste() {
        let mut app = browser_with(rows(3));
        app.pane = Pane::Results;
        typed(&mut app, "jlyc");
        assert_eq!(app.register, "user1");
        typed(&mut app, "yy");
        assert_eq!(app.register, "1\tuser1\tx");
        typed(&mut app, "yh");
        assert!(app.register.starts_with("id\tname\temail\n0\tuser0\tx\n"));
        // 쿼리 입력창에 붙여넣기
        app.register = "users".into();
        app.query.set("SELECT * FROM ");
        app.pane = Pane::Query;
        app.query.clamp_normal();
        typed(&mut app, "p");
        assert_eq!(app.query.text(), "SELECT * FROM users");
    }

    #[test]
    fn command_line() {
        let mut app = browser_with(rows(30));
        app.pane = Pane::Results;
        command(&mut app, "15");
        assert_eq!(app.table_state.selected(), Some(14));
        command(&mut app, "bogus");
        assert!(app.is_error && app.status.starts_with("E492"));
        command(&mut app, "limit 500");
        assert_eq!(app.limit, 500);
        command(&mut app, "timeout 5");
        assert_eq!(app.settings.query_timeout_secs, 5);
        command(&mut app, "q");
        assert!(app.should_quit);
    }

    #[test]
    fn write_command_exports() {
        let mut app = browser_with(rows(2));
        let path = std::env::temp_dir().join(format!("polydb-app-{}.csv", std::process::id()));
        let _ = std::fs::remove_file(&path);
        command(&mut app, &format!("w {}", path.display()));
        assert!(!app.is_error, "{}", app.status);
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .starts_with("id,name,email\n0,user0,x\n")
        );
        command(&mut app, &format!("w {}", path.display()));
        assert!(app.status.starts_with("E13"));
        command(&mut app, &format!("w! {}", path.display()));
        assert!(!app.is_error);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn write_command_encoding() {
        let mut app = browser_with(rows(1));
        let path = std::env::temp_dir().join(format!("polydb-app-enc-{}.csv", std::process::id()));
        // ++enc 로 이번 저장만 바꾼다
        command(&mut app, &format!("w! ++enc=utf-8-bom {}", path.display()));
        assert!(!app.is_error, "{}", app.status);
        assert!(std::fs::read(&path).unwrap().starts_with(b"\xEF\xBB\xBFid,"));
        // 설정값(export_encoding)이 기본으로 쓰인다
        app.settings.export_encoding = "utf-8-bom".into();
        command(&mut app, &format!("w! {}", path.display()));
        assert!(std::fs::read(&path).unwrap().starts_with(b"\xEF\xBB\xBF"));
        command(&mut app, &format!("w! ++enc=klingon {}", path.display()));
        assert!(app.is_error && app.status.contains("klingon"), "{}", app.status);
        command(&mut app, "w ++enc=cp949");
        assert!(app.is_error && app.status.starts_with("사용법"), "{}", app.status);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn search_wraps_and_repeats() {
        let mut app = browser_with(QueryResult::Empty);
        typed(&mut app, "/user");
        app.on_key(code(KeyCode::Enter));
        assert_eq!(app.sidebar_state.selected(), Some(1));
        typed(&mut app, "n");
        assert_eq!(app.sidebar_state.selected(), Some(2));
        typed(&mut app, "n");
        assert_eq!(app.sidebar_state.selected(), Some(1));
        assert!(app.status.contains("BOTTOM"));
        typed(&mut app, "N");
        assert_eq!(app.sidebar_state.selected(), Some(2));
        typed(&mut app, "/zzz");
        app.on_key(code(KeyCode::Enter));
        assert!(app.status.starts_with("E486"));
    }

    #[test]
    fn tree_folding() {
        let docs = QueryResult::Documents(vec![
            json!({"_id": 1, "address": {"city": "Seoul", "geo": {"lat": 1}}}),
            json!({"_id": 2}),
        ]);
        let mut app = browser_with(docs);
        app.pane = Pane::Results;
        typed(&mut app, "l");
        assert_eq!(app.pane, Pane::Detail);
        assert_eq!(app.tree_lines().len(), 2);
        typed(&mut app, "jza");
        assert_eq!(app.tree_lines().len(), 4);
        typed(&mut app, "zR");
        assert_eq!(app.tree_lines().len(), 5);
        // h: 펼쳐진 줄이 아니면 부모로 이동
        typed(&mut app, "jj");
        assert_eq!(app.selected_tree_line().unwrap().key, "geo");
        typed(&mut app, "h");
        assert_eq!(app.tree_lines().len(), 4);
        typed(&mut app, "h");
        assert_eq!(app.selected_tree_line().unwrap().key, "address");
        typed(&mut app, "yy");
        assert!(app.register.contains("\"city\": \"Seoul\""));
        typed(&mut app, "zM");
        assert_eq!(app.tree_lines().len(), 2);
        // 다른 도큐먼트를 고르면 트리가 초기화된다
        app.on_key(code(KeyCode::Esc));
        typed(&mut app, "j");
        assert_eq!(app.doc_state.selected(), Some(1));
        assert_eq!(app.tree_lines().len(), 1);
    }

    #[test]
    fn window_navigation() {
        let mut app = browser_with(rows(1));
        app.on_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
        assert_eq!(app.pane, Pane::Results);
        app.on_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        typed(&mut app, "k");
        assert_eq!(app.pane, Pane::Query);
        app.on_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL));
        assert_eq!(app.pane, Pane::Sidebar);
    }

    #[test]
    fn stale_results_are_ignored() {
        let mut app = browser_with(QueryResult::Empty);
        app.seq = 5;
        app.handle_msg(Msg::Loaded {
            generation: app.generation,
            seq: 4,
            container: Some("x".into()),
            title: None,
            result: Ok(rows(1)),
        });
        assert!(matches!(app.result, QueryResult::Empty));
    }

    async fn connected(readonly: bool) -> App {
        let mut app = browser_with(QueryResult::Empty);
        let src = source::connect("sqlite://:memory:", crate::locale::Locale::default())
            .await
            .unwrap();
        src.execute(None, "CREATE TABLE t (id INTEGER); INSERT INTO t VALUES (1), (2)")
            .await
            .unwrap();
        app.source = Some(src);
        app.readonly = readonly;
        app.current = Some("t".into());
        app
    }

    async fn wait_result(app: &mut App) {
        for _ in 0..200 {
            app.drain_messages();
            if app.busy.is_none() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("query did not finish");
    }

    #[tokio::test]
    async fn readonly_blocks_writes() {
        let mut app = connected(true).await;
        app.query.set("DELETE FROM t WHERE id = 1");
        app.run_query();
        assert!(app.is_error && app.status.contains("읽기 전용"));
        assert!(app.busy.is_none());
        app.query.set("SELECT * FROM t");
        app.run_query();
        wait_result(&mut app).await;
        assert!(matches!(&app.result, QueryResult::Rows { rows, .. } if rows.len() == 2));
    }

    #[tokio::test]
    async fn dangerous_query_needs_confirmation() {
        let mut app = connected(false).await;
        app.query.set("DELETE FROM t");
        app.run_query();
        assert!(app.confirm.is_some() && app.busy.is_none());
        // y 이외의 키는 취소
        typed(&mut app, "n");
        assert!(app.confirm.is_none() && app.busy.is_none());
        app.run_query();
        typed(&mut app, "y");
        wait_result(&mut app).await;
        assert!(
            matches!(&app.result, QueryResult::Message(m) if m == "2 rows affected"),
            "{:?}",
            app.result
        );
    }

    #[tokio::test]
    async fn timeout_and_history() {
        let mut app = connected(false).await;
        app.settings.query_timeout_secs = 1;
        // 재귀 CTE 로 오래 걸리는 쿼리
        app.query
            .set("WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c");
        app.run_query();
        for _ in 0..400 {
            app.drain_messages();
            if app.busy.is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(app.is_error && app.status.contains("시간 초과"), "{}", app.status);
        assert_eq!(app.history.entries().len(), 1);
    }

    #[tokio::test]
    async fn describe_command() {
        let mut app = connected(false).await;
        command(&mut app, "desc");
        wait_result(&mut app).await;
        assert_eq!(app.result_title, "describe t");
        assert!(matches!(&app.result, QueryResult::Rows { rows, .. } if rows[0][0] == "id"));
    }
}
