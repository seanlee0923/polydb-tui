# polydb-tui

RDB(SQLite)와 도큐먼트 DB(MongoDB)를 하나의 터미널 UI에서 탐색하는 Rust 토이 프로젝트입니다.

```
┌ Tables ──────────┐┌ SQL (Enter: 실행) ─────────────────────────┐
│  orders          ││SELECT name, age FROM users WHERE age > 25 │
│> users           │└───────────────────────────────────────────┘
│                  │┌ Results: users ───────────────────────────┐
│                  ││  name  age                                │
│                  ││> kim   28                                 │
│                  ││  lee   34                                 │
└──────────────────┘└───────────────────────────────────────────┘
```

## 지원하는 DB

| DB | 연결 문자열 | 쿼리 입력 |
|---|---|---|
| SQLite | `./file.db` 또는 `sqlite://./file.db` | SQL |
| MongoDB | `mongodb://host:27017/dbname` | `find` 필터 JSON (예: `{"age": {"$gt": 20}}`) |

MongoDB 결과는 왼쪽에 도큐먼트 목록, 오른쪽에 선택한 도큐먼트의 JSON으로 표시됩니다.

## 실행

```bash
cargo run -- ./sample.db
cargo run -- mongodb://localhost:27017/mydb
```

## 키 바인딩

| 키 | 동작 |
|---|---|
| `Tab` | 포커스 이동 (목록 → 쿼리 → 결과) |
| `j`/`k`, `↑`/`↓` | 이동 |
| `Enter` | 테이블/컬렉션 열기, 쿼리 실행 |
| `/` 또는 `i` | 쿼리 입력 |
| `Ctrl+U` | 쿼리 입력창 비우기 |
| `Esc` | 쿼리 입력 종료 |
| `J`/`K`, `PgDn`/`PgUp` | 도큐먼트 상세 스크롤 |
| `r` | 목록 새로고침 |
| `q`, `Ctrl+C` | 종료 |

## 구조

```
src/
├── main.rs          # 진입점, 이벤트 루프
├── app.rs           # 앱 상태와 키 처리
├── ui.rs            # ratatui 렌더링
└── source/
    ├── mod.rs       # DataSource trait, QueryResult
    ├── sqlite.rs    # SQLite 구현 (rusqlite)
    └── mongo.rs     # MongoDB 구현 (mongodb 공식 드라이버)
```

새 DB를 추가하려면 `DataSource` trait을 구현하고 `source::connect`에 연결 문자열 분기를 추가하면 됩니다.

## 로드맵

- [ ] PostgreSQL / MySQL 지원 (`sqlx`)
- [ ] 연결 설정 파일 (`config.toml`, gitignore 처리됨)
- [ ] 도큐먼트 트리 뷰 (필드 접기/펴기)
- [ ] 넓은 테이블 가로 스크롤
- [ ] 쿼리 실행 중 UI가 멈추지 않도록 백그라운드 실행
