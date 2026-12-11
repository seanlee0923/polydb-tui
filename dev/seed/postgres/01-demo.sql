-- polydb-tui 데모 데이터 (PostgreSQL). 컨테이너를 처음 만들 때 한 번만 실행된다.

CREATE TABLE users (
    id         serial PRIMARY KEY,
    name       text        NOT NULL,
    email      varchar(64) UNIQUE,
    age        int2,
    active     bool        NOT NULL DEFAULT true,
    profile    jsonb,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE orders (
    id         uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id    int REFERENCES users (id),
    amount     numeric(10, 2) NOT NULL,
    status     text           NOT NULL,
    ordered_on date           NOT NULL,
    note       text
);

INSERT INTO users (name, email, age, active, profile) VALUES
    ('kim',  'kim@example.com',  28, true,  '{"city": "Seoul", "tags": ["admin", "dev"]}'),
    ('lee',  'lee@example.com',  34, true,  '{"city": "Busan", "tags": []}'),
    ('park', 'park@example.com', 41, false, NULL),
    ('choi', NULL,               25, true,  '{"city": "Incheon"}');

INSERT INTO orders (user_id, amount, status, ordered_on, note) VALUES
    (1, 12000.00, 'paid',     '2026-01-05', NULL),
    (1,  3500.50, 'refunded', '2026-02-11', '부분 환불'),
    (2, 99000.00, 'paid',     '2026-03-20', NULL),
    (4,   780.00, 'pending',  '2026-04-02', 'gift');

-- public 이외 스키마는 목록에 schema.table 로 보인다.
CREATE SCHEMA analytics;
CREATE VIEW analytics.daily_sales AS
    SELECT ordered_on, sum(amount) AS total, count(*) AS orders
    FROM orders WHERE status = 'paid' GROUP BY ordered_on;
