# polydb-tui

**하나의 터미널 UI로 SQL과 NoSQL 데이터베이스를 vim처럼 탐색합니다.**

SQLite, PostgreSQL, MySQL, MariaDB, SQL Server, MongoDB, Redis를 같은 화면, 같은 키 조작으로 다룹니다.
테이블은 표로, 도큐먼트는 접고 펼 수 있는 JSON 트리로 보여 줍니다.

```
┌ Tables (3) ──────────────┐┌ SQL ─────────────────────────────────────────────────────┐
│  orders                  ││SELECT id, name, email FROM users WHERE age > 25          │
│> users                   │└──────────────────────────────────────────────────────────┘
│  wide                    │┌ Results users · 2/3 · col 2/3 name ─┐┌ Row ──────────────────┐
│                          ││  id  name  email                    ││  id   : 2              │
│                          ││  1   kim   kim@example.com          ││  name : lee            │
│                          ││> 2   lee   lee@example.com          ││  email: lee@example.com│
└──────────────────────────┘└─────────────────────────────────────┘└───────────────────────┘
 NORMAL  RO  postgres://me:***@db.internal/app                       limit 100 · timeout 60s
3 rows
```

## 특징

- **vim 키 조작**: Normal/Insert 모드, `hjkl`, `gg`/`G`, 숫자 접두사(`5j`), `Ctrl-d`/`Ctrl-u`,
  `:` 명령, `/` 검색과 `n`/`N`, `Ctrl-w` 창 이동, `yy` 복사, `za` 접기
- **여러 DB를 한 화면에서**: 테이블과 도큐먼트를 같은 방식으로 탐색
- **멈추지 않는 UI**: 모든 쿼리는 백그라운드에서 실행됩니다. `Esc`로 취소하고, 시간 제한이 있습니다.
- **안전장치**: 읽기 전용 연결, `DROP`·`TRUNCATE`·`WHERE` 없는 `DELETE`/`UPDATE`는 실행 전에 확인
- **결과 활용**: `:w result.csv`로 저장(CSV/TSV/JSON/JSONL), `yh`로 스프레드시트에 붙여넣기
- **구조 보기**: `:desc`로 테이블 컬럼 정보를 보고, MongoDB는 샘플에서 필드 타입을 추론
- **쿼리 히스토리**: `↑`/`↓`로 이전 쿼리 불러오기
- **단일 바이너리**: OpenSSL 없이 rustls로 TLS를 처리해서, 의존성 없이 복사만 하면 실행됩니다.

## 지원 데이터베이스

| DB | 연결 문자열 | 쿼리 입력 |
|---|---|---|
| SQLite | `./file.db`, `sqlite://./file.db` | SQL |
| PostgreSQL | `postgres://user:pw@host:5432/db` | SQL |
| MySQL | `mysql://user:pw@host:3306/db` | SQL |
| MariaDB | `mariadb://user:pw@host:3306/db` | SQL |
| SQL Server | `mssql://user:pw@host:1433/db?trust_cert=true` | T-SQL |
| MongoDB | `mongodb://host:27017/db`, `mongodb+srv://...` | `find` 필터 JSON (예: `{"age": {"$gt": 20}}`) |
| Redis | `redis://host:6379/0` | Redis 명령 (예: `HGETALL user:1`) |

## 설치

### 미리 빌드된 바이너리

[Releases](https://github.com/seanlee0923/polydb-tui/releases)에서 OS에 맞는 파일을 받아 압축을 풀고,
`PATH`에 있는 디렉터리에 넣으세요. Linux(x86_64, aarch64, musl), macOS(Intel, Apple Silicon), Windows를 지원합니다.

```bash
tar xzf polydb-tui-*-x86_64-unknown-linux-musl.tar.gz
sudo mv polydb-tui /usr/local/bin/
```

### cargo로 설치

```bash
cargo install --git https://github.com/seanlee0923/polydb-tui --locked
```

## 사용법

```bash
polydb-tui ./sample.db
polydb-tui 'postgres://me:${PGPASSWORD}@localhost/app'
polydb-tui --readonly mongodb://localhost:27017/app
polydb-tui                     # 설정 파일의 연결 목록에서 선택
```

연결 문자열의 `${VAR}`는 환경 변수 값으로 바뀝니다. 비밀번호가 셸 히스토리에 남지 않도록 이 방식을 권장합니다.

## 설정 파일

`~/.config/polydb-tui/config.toml`에 연결 목록을 저장해 두면, 시작할 때 고를 수 있습니다.
전체 예시는 [config.example.toml](config.example.toml)을 참고하세요.

```toml
[settings]
limit = 100
query_timeout_secs = 60
history = true
encoding = "utf-8"         # UTF-8이 아닌 텍스트를 읽을 인코딩 (예: cp949)
export_encoding = "utf-8"  # :w 로 저장하는 CSV/TSV 인코딩 (엑셀용: utf-8-bom)
timezone = "local"         # 시각 표시·DB 세션 시간대 (UTC, Asia/Seoul, +09:00 ...)

[[connections]]
name = "prod (읽기 전용)"
url = "postgres://readonly:${PROD_PG_PASSWORD}@db.internal/app?sslmode=require"
readonly = true
timezone = "UTC"           # 연결마다 encoding / timezone 을 따로 줄 수 있습니다
```

### 문자셋과 시간대

기본값은 UTF-8과 시스템 시간대이며, 위 설정으로 바꿀 수 있습니다.

- **문자셋**: PostgreSQL·MySQL·MariaDB는 서버가 DB 인코딩(EUC-KR 등)을 UTF-8로 바꿔서 보내고,
  SQL Server는 컬럼 콜레이션(`Korean_Wansung_CI_AS` 등)으로 디코딩하므로 따로 설정할 필요가 없습니다.
  `encoding`은 SQLite의 UTF-8이 아닌 TEXT와 Redis 값처럼 원본 바이트를 그대로 받는 경우에만 쓰입니다.
  BLOB·bytea 같은 바이너리 컬럼은 UTF-8일 때만 글자로, 아니면 `<binary N bytes>`로 보입니다.
- **시간대**: PostgreSQL `timestamptz`와 MongoDB 날짜는 `timezone`으로 바꿔 오프셋과 함께 보여 줍니다
  (`2024-01-02 03:04:05 +09:00`). PostgreSQL·MySQL은 세션 시간대도 맞추므로 `now()`, `NOW()`,
  MySQL `TIMESTAMP`도 같은 시간대로 나옵니다 (MySQL URL에 `?timezone=`을 직접 주면 그쪽이 우선).
  시간대가 없는 `timestamp`/`DATETIME`은 저장된 값 그대로, SQL Server `datetimeoffset`은 저장된 오프셋 그대로 보입니다.
- **내보내기**: `:w`의 CSV/TSV는 `export_encoding`으로 저장하고, `:w ++enc=cp949 out.csv`처럼 한 번만 바꿀 수 있습니다.
  JSON은 표준에 따라 항상 UTF-8입니다.

## 키 바인딩

실행 중에 `?`를 누르면 전체 목록이 나옵니다.

| 키 | 동작 |
|---|---|
| `j` `k` `gg` `G` `12G` `Ctrl-d` `Ctrl-u` | 위아래 이동 (`5j`처럼 숫자 접두사 가능) |
| `h` `l` `0` `$` | 테이블 컬럼 이동 (화면이 따라 스크롤) |
| `Enter` | 테이블 열기 · 행 상세 보기 · 도큐먼트 트리로 이동 |
| `Ctrl-h/j/k/l`, `Ctrl-w h/j/k/l`, `Tab` | 창 이동 |
| `i` `a` `I` `A` → `Enter` | 쿼리 입력 후 실행 (`Esc`로 Normal 모드) |
| `↑` `↓` / `Ctrl-p` `Ctrl-n` | 쿼리 히스토리 |
| `yy` / `yc` / `yh` | 행·도큐먼트·값 복사 / 셀 복사 / 결과 전체를 TSV로 복사 |
| `za` `zo` `zc` `zR` `zM` | 도큐먼트 트리 접기·펴기 |
| `/pattern` `n` `N` | 검색 |
| `D`, `:desc [table]` | 테이블 구조 보기 |
| `:e <name>` | 테이블/컬렉션 열기 (앞부분만 써도 됨) |
| `:w file.csv`, `:w! file.json` | 결과 저장 (`!`는 덮어쓰기, `:w ++enc=utf-8-bom file.csv`로 인코딩 지정) |
| `:conn [url]` | 연결 선택 화면 / URL로 바로 연결 |
| `:limit 500`, `:timeout 120` | 가져올 행 수 / 쿼리 시간 제한 변경 |
| `Esc` | 실행 중인 쿼리 취소 |
| `:q`, `q` | 종료 |

## 안전장치

- **읽기 전용 연결** (`readonly = true` 또는 `--readonly`): `INSERT`, `UPDATE`, `DELETE`, DDL,
  `SELECT ... INTO`, `EXPLAIN ANALYZE` 같은 쓰기 쿼리를 실행 전에 막습니다.
  Redis는 읽기 명령 허용 목록에 있는 명령만 실행할 수 있습니다.
- **위험한 쿼리 확인**: `DROP`, `TRUNCATE`, `WHERE` 없는 `DELETE`/`UPDATE`, `ALTER ... DROP`,
  `FLUSHALL` 등은 `y`를 눌러야 실행됩니다.
- **쿼리 시간 제한과 취소**: 기본 60초입니다. SQLite는 실행 중인 쿼리를 실제로 중단하고,
  나머지 DB는 연결을 끊어서 중단합니다.

> 읽기 전용 모드는 실수를 막는 클라이언트 측 장치입니다. 운영 DB에는 읽기 권한만 있는 계정을 함께 쓰세요.
> 자세한 내용은 [SECURITY.md](SECURITY.md)를 참고하세요.

## 클립보드

복사는 [OSC 52](https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h3-Operating-System-Commands)를
사용합니다. SSH 너머에서도 동작하며 Windows Terminal, iTerm2, kitty, WezTerm, Alacritty 등에서 지원됩니다.
tmux 안에서는 `~/.tmux.conf`에 다음 설정이 필요합니다.

```
set -g set-clipboard on
```

## 개발

```bash
cargo test                     # 단위 테스트 (DB 서버 불필요)
cargo clippy --all-targets
```

실제 DB를 대상으로 하는 통합 테스트는 [dev/README.md](dev/README.md)를 참고하세요.
`docker compose`로 모든 DB를 한 번에 띄울 수 있습니다. CI에서는 매 커밋마다 모든 DB를 대상으로 실행됩니다.

- 최소 Rust 버전(MSRV): `Cargo.toml`의 `rust-version`
- 릴리스: `Cargo.toml`의 버전과 같은 태그(`v0.1.0` 등)를 push하면 GitHub Actions가
  모든 플랫폼용 바이너리를 빌드해서 Releases에 올립니다.

### 구조

```
src/
├── main.rs        CLI 인자, 이벤트 루프
├── app.rs         앱 상태, vim 키 처리, 백그라운드 작업
├── ui.rs          ratatui 렌더링
├── input.rs       한 줄 편집기 (vim 모션)
├── tree.rs        JSON 트리 펼치기
├── safety.rs      읽기 전용/위험 쿼리 판별
├── history.rs     쿼리 히스토리
├── export.rs      CSV/JSON 내보내기
├── clipboard.rs   OSC 52 복사
├── config.rs      설정 파일
└── source/        DB별 구현 (DataSource trait)
    ├── sql.rs     SQLite / PostgreSQL / MySQL / MariaDB (sqlx)
    ├── mssql.rs   SQL Server (tiberius)
    ├── mongo.rs   MongoDB
    └── redis.rs   Redis
```

새 DB를 추가하려면 `DataSource` trait을 구현하고 `source::connect`에 연결 문자열 분기를 추가하면 됩니다.

## 라이선스

[Apache License 2.0](LICENSE)을 따릅니다.
