# 보안 정책

## 취약점 신고

보안 취약점을 발견하셨다면 **공개 이슈로 올리지 마시고**, GitHub의
[Private vulnerability reporting](https://github.com/seanlee0923/polydb-tui/security/advisories/new)으로
알려 주세요. 영업일 기준 7일 안에 답변드리겠습니다.

## 지원 버전

가장 최신 릴리스만 보안 수정을 받습니다.

## polydb-tui가 자격 증명을 다루는 방식

- **설정 파일**: `~/.config/polydb-tui/config.toml`. URL에 비밀번호를 직접 쓰는 대신
  `${ENV_VAR}` 문법을 쓰세요. 비밀번호가 직접 들어 있는데 다른 사용자도 읽을 수 있는
  파일이면, 시작할 때 경고를 출력합니다.
- **화면 표시**: 상태줄과 연결 목록에서 URL의 비밀번호는 항상 `***`로 가려집니다.
- **쿼리 히스토리**: `~/.local/state/polydb-tui/history`에 권한 `600`으로 저장됩니다.
  쿼리에 민감한 값을 넣는다면 `[settings] history = false`로 끌 수 있습니다.
- **네트워크**: TLS는 rustls로 처리합니다 (OpenSSL 의존성 없음).
  PostgreSQL은 `?sslmode=require`, MongoDB는 `?tls=true` 같은 URL 옵션으로 TLS를 켤 수 있습니다.
- **클립보드**: 복사(`yy` 등)는 OSC 52 터미널 시퀀스를 사용합니다.
  복사한 내용은 터미널 에뮬레이터를 거쳐 시스템 클립보드로 갑니다.
- **읽기 전용 모드**: `readonly = true` 연결과 `--readonly` 옵션은 실수를 막기 위한
  **클라이언트 측 안전장치**입니다. 쿼리를 보수적으로 분류해서 쓰기 쿼리를 막지만,
  DB 권한을 대신하지는 못합니다. 운영 DB에는 반드시 읽기 권한만 있는 DB 계정을 함께 쓰세요.
