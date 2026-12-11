-- polydb-tui 데모 데이터 (MySQL / MariaDB 공용). 컨테이너를 처음 만들 때 한 번만 실행된다.
-- MYSQL_DATABASE / MARIADB_DATABASE (polydb_dev) 안에서 실행된다.

SET NAMES utf8mb4;

CREATE TABLE users (
    id         INT UNSIGNED AUTO_INCREMENT PRIMARY KEY,
    name       VARCHAR(32)  NOT NULL,
    email      VARCHAR(64)  UNIQUE,
    age        TINYINT UNSIGNED,
    active     BOOLEAN      NOT NULL DEFAULT TRUE,
    profile    JSON,
    created_at DATETIME     NOT NULL DEFAULT CURRENT_TIMESTAMP
) DEFAULT CHARSET = utf8mb4;

CREATE TABLE orders (
    id         BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY,
    user_id    INT UNSIGNED,
    amount     DECIMAL(10, 2) NOT NULL,
    status     ENUM('pending', 'paid', 'refunded') NOT NULL,
    ordered_on DATE           NOT NULL,
    note       TEXT,
    FOREIGN KEY (user_id) REFERENCES users (id)
) DEFAULT CHARSET = utf8mb4;

INSERT INTO users (name, email, age, active, profile) VALUES
    ('kim',  'kim@example.com',  28, TRUE,  '{"city": "Seoul", "tags": ["admin", "dev"]}'),
    ('lee',  'lee@example.com',  34, TRUE,  '{"city": "Busan", "tags": []}'),
    ('park', 'park@example.com', 41, FALSE, NULL),
    ('choi', NULL,               25, TRUE,  '{"city": "Incheon"}');

INSERT INTO orders (user_id, amount, status, ordered_on, note) VALUES
    (1, 12000.00, 'paid',     '2026-01-05', NULL),
    (1,  3500.50, 'refunded', '2026-02-11', '부분 환불'),
    (2, 99000.00, 'paid',     '2026-03-20', NULL),
    (4,   780.00, 'pending',  '2026-04-02', 'gift');

CREATE VIEW daily_sales AS
    SELECT ordered_on, SUM(amount) AS total, COUNT(*) AS orders
    FROM orders WHERE status = 'paid' GROUP BY ordered_on;
