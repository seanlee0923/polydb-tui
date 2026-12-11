# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Terminal UI (ratatui) for browsing relational, document and key-value databases from one place.
- Backends behind a common `DataSource` trait:
  - SQLite (`./file.db`, `sqlite://path`, `sqlite://:memory:`)
  - PostgreSQL (`postgres://`, `postgresql://`)
  - MySQL and MariaDB (`mysql://`, `mariadb://`)
  - SQL Server (`mssql://`, `sqlserver://`, TLS via rustls, `?trust_cert=true`)
  - MongoDB (`mongodb://`, `mongodb+srv://`) with JSON / Extended JSON `find` filters
  - Redis (`redis://`) with raw commands and per-type views of keys
- Vim-style modal editing: Normal/Insert modes, counts (`5j`), `gg`/`G`, `Ctrl-d`/`Ctrl-u`,
  `:` commands, `/` search with `n`/`N`, `Ctrl-w`/`Ctrl-h/j/k/l` window moves, word motions and
  `x`/`D`/`C`/`dd`/`cc`/`dw`/`p` in the query line, `za`/`zo`/`zc`/`zR`/`zM` tree folding.
- Column cursor with horizontal scrolling for wide tables, and a row detail view (`Enter`).
- Foldable JSON tree for documents; Extended JSON values shown as `ObjectId(...)`, `Date(...)`.
- `:desc` / `D` shows table structure; MongoDB infers field types and presence from a sample.
- `:w file.csv|.tsv|.json|.jsonl` exports results (`:w!` to overwrite).
- `yy` / `yc` / `yh` copy rows, cells, documents, values or whole results via OSC 52.
- Query history (`↑`/`↓`, `Ctrl-p`/`Ctrl-n`) stored with mode 600; can be disabled.
- Safety: read-only connections (`readonly = true`, `--readonly`) block writing queries, and
  `DROP`, `TRUNCATE`, `DELETE`/`UPDATE` without `WHERE`, `FLUSHALL` etc. ask for confirmation.
- Queries run in background tasks with a timeout (`query_timeout_secs`, `:timeout`) and can be
  cancelled with `Esc`; cancelled SQLite queries are interrupted inside SQLite.
- Values that have no dedicated decoder (PostgreSQL interval, inet, arrays, enums, `infinity`;
  MySQL long `TIME`, `BIT`) are shown as the server's text representation instead of `<TYPE>`.
- Character set and time zone settings, with UTF-8 and the system time zone as defaults:
  `encoding` (for non-UTF-8 text such as CP949 SQLite files and Redis values), `export_encoding`
  (`utf-8-bom` for Excel, `cp949`, ...; `:w ++enc=...` for a single write) and `timezone`
  (`local`, `UTC`, `Asia/Seoul`, `+09:00`), each overridable per connection. PostgreSQL
  `timestamptz` and MongoDB dates are shown in that zone with an offset, and PostgreSQL/MySQL
  sessions use it so `now()` and MySQL `TIMESTAMP` match.
- Connection list in a config file (`~/.config/polydb-tui/config.toml`, `-c/--config`) with
  `${ENV_VAR}` expansion and a picker; passwords are masked everywhere in the UI.
- Live integration tests for every backend, enabled with `POLYDB_TEST_*_URL` environment variables.
- CI (fmt, clippy, tests on Linux/macOS/Windows, MSRV check, live database tests) and a release
  workflow that publishes binaries for Linux (glibc, musl, aarch64), macOS (x86_64, arm64) and
  Windows with SHA-256 checksums.
- `dev/compose.yml` with local PostgreSQL, MySQL, MariaDB, MongoDB, Redis and SQL Server plus
  demo seed data.
- Licensed under the Apache License 2.0.

[Unreleased]: https://github.com/seanlee0923/polydb-tui/commits/main
