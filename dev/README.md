# 로컬 개발용 DB

`dev/compose.yml`은 polydb-tui가 지원하는 DB를 한 번에 띄웁니다. 비밀번호는 모두
**개발 전용**이며 실제 환경에서 쓰면 안 됩니다.

| 서비스 | 이미지 | 호스트 포트 | 접속 정보 |
|---|---|---|---|
| PostgreSQL | `postgres:16` | 55432 | `polydb` / `polydb_dev_only`, DB `polydb_dev` |
| MySQL | `mysql:8.4` | 53306 | `root` / `polydb_dev_only`, DB `polydb_dev` |
| MariaDB | `mariadb:11` | 53307 | `root` / `polydb_dev_only`, DB `polydb_dev` |
| MongoDB | `mongo:7` | 57017 | 인증 없음, DB `polydb_dev` |
| Redis | `redis:7` | 56379 | 인증 없음 |
| SQL Server | `mssql/server:2022-latest` | 51433 | `sa` / `PolyDb_Dev_Only_1` |

## 시작 / 종료

```bash
docker compose -f dev/compose.yml up -d          # 전부
docker compose -f dev/compose.yml up -d postgres  # 하나만
docker compose -f dev/compose.yml ps              # health 상태 확인
docker compose -f dev/compose.yml down -v         # 종료 + 데이터 삭제
```

SQL Server는 메모리를 2GB 이상 쓰고, 처음 뜨는 데 20~30초 걸립니다. Apple Silicon에서는
`linux/amd64` 에뮬레이션으로 돌아갑니다.

## 데모 데이터

`dev/seed/`의 스크립트가 컨테이너를 **처음 만들 때** 각 이미지의 init 디렉터리
(`/docker-entrypoint-initdb.d`)로 마운트되어 실행됩니다.

- `seed/postgres/`: `users`, `orders`, `analytics.daily_sales` (view)
- `seed/mysql/`: MySQL과 MariaDB 공용. `users`, `orders`, `daily_sales` (view)
- `seed/mongo/`: `users`, `orders` 컬렉션 (중첩 객체, 배열, ObjectId, 날짜, Decimal128)

스크립트를 고친 뒤 다시 적용하려면 볼륨을 지우고 새로 만드세요: `down -v` 후 `up -d`.

```bash
cargo run -- postgres://polydb:polydb_dev_only@localhost:55432/polydb_dev
cargo run -- mysql://root:polydb_dev_only@127.0.0.1:53306/polydb_dev
cargo run -- mariadb://root:polydb_dev_only@127.0.0.1:53307/polydb_dev
cargo run -- mongodb://localhost:57017/polydb_dev
```

## 통합 테스트

실제 DB에 붙는 테스트는 아래 환경 변수가 있을 때만 돌고, 없으면 건너뜁니다 (그냥
`cargo test`는 DB 없이도 통과합니다). 테스트는 매번 고유한 이름의 테이블/컬렉션을 만들고
끝나면 지우므로 데모 데이터와 섞이지 않습니다.

```bash
export POLYDB_TEST_POSTGRES_URL=postgres://polydb:polydb_dev_only@localhost:55432/polydb_dev
export POLYDB_TEST_MYSQL_URL=mysql://root:polydb_dev_only@127.0.0.1:53306/polydb_dev
export POLYDB_TEST_MARIADB_URL=mariadb://root:polydb_dev_only@127.0.0.1:53307/polydb_dev
export POLYDB_TEST_MONGODB_URL=mongodb://localhost:57017/polydb_dev
export POLYDB_TEST_REDIS_URL=redis://localhost:56379/0
export POLYDB_TEST_MSSQL_URL='mssql://sa:PolyDb_Dev_Only_1@localhost:51433/master?trust_cert=true'

cargo test -- --nocapture          # 전부
cargo test live_postgres -- --nocapture   # 하나만
```

변수가 빠진 테스트는 `... 통합 테스트를 건너뜁니다` 메시지를 남기고 통과합니다
(`--nocapture`로 확인). CI(`.github/workflows/ci.yml`의 `integration` 작업)는 같은 DB를
서비스 컨테이너로 띄워서 이 테스트를 모두 돌립니다.
