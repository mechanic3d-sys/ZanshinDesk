# ZanshinDesk Backend 0.7.0

Rust/Axum/PostgreSQL backend ZanshinDesk: единый аккаунт, вход через Яндекс ID, GitHub,
одноразовый код на email и совместимый Google Sign-In, привязка компьютеров и статус
Online/Offline. Полное описание архитектуры, API, настроек провайдеров и ограничений —
в [корневом README](../README.md).

## Быстрый старт

```bash
cp .env.example .env          # заполните DATABASE_URL, JWT_SECRET, PAIRING_CODE_PEPPER
                              # и (опционально) YANDEX_*, GITHUB_*, SMTP_*, GOOGLE_CLIENT_ID
cargo run --release           # миграции применятся автоматически; адрес из BIND_ADDR
```

По умолчанию `BIND_ADDR=0.0.0.0:8080`. Проверка:

```bash
curl http://127.0.0.1:8080/healthz
curl http://127.0.0.1:8080/api/v1/auth/providers
```

## Переменные окружения

Обязательные: `DATABASE_URL`, `JWT_SECRET` (≥ 32 байт), `PAIRING_CODE_PEPPER` (≥ 16 байт).
Провайдеры включаются независимо:

- **Яндекс ID** — `YANDEX_CLIENT_ID`, `YANDEX_CLIENT_SECRET`, `YANDEX_REDIRECT_URI`
  (все три или ни одной).
- **GitHub** — `GITHUB_CLIENT_ID`, `GITHUB_CLIENT_SECRET`, `GITHUB_REDIRECT_URI`
  (все три или ни одной).
- **Email OTP** — `SMTP_HOST` и `SMTP_FROM` (плюс `SMTP_PORT`, `SMTP_TLS`,
  `SMTP_USERNAME`/`SMTP_PASSWORD`, если нужен AUTH). `SMTP_TLS=none` разрешён только для
  локальных хостов (`localhost`, `127.0.0.1`, `::1`, `mailpit`).
- **Google (совместимость 0.5.0)** — необязательный `GOOGLE_CLIENT_ID`.

Полный список с значениями по умолчанию — в `.env.example` и корневом README (раздел 6).
Секреты провайдеров и SMTP хранятся только в окружении backend и никогда не попадают в APK.

## Миграции

Применяются автоматически при старте (`sqlx::migrate!`):

- `migrations/20261229000001_init.sql` — схема 0.5.0;
- `migrations/20261230000001_multi_provider_auth.sql` — аддитивная миграция 0.6.0
  (`auth_identities`, `auth_oauth_flows`, `email_auth_challenges`, backfill Google-пользователей);
- `migrations/20261231000001_github_profile.sql` — аддитивная миграция 0.7.0
  (`users.github_login`, `auth_oauth_flows.result_provider_login`, `refresh_tokens.auth_provider`).
  В ответах `UserDto` появились `githubUsername` (GitHub login, только для GitHub) и
  `authProvider` — способ входа текущей сессии (`github` / `yandex` / `email` / `google`),
  который возвращает в том числе `GET /api/v1/auth/me`.

Обновление с 0.5.0/0.6.x: заменить бинарник/образ и перезапустить backend; существующие
пользователи, компьютеры, pairing-коды и refresh-сессии сохраняются. Для legacy refresh-токенов
`authProvider` определяется по первой привязанной identity.

## Проверка и тесты

```bash
cargo fmt --all -- --check
cargo check --all-targets --locked
cargo test --locked           # нужен DATABASE_URL с правом CREATEDB: #[sqlx::test] создаёт временные БД
```

Тесты не требуют интернета и реальных credentials: Яндекс и GitHub подменяются локальными
HTTP mock-серверами, SMTP — локальным TCP mock-сервером или in-memory `EmailSender`.
Наборы: `tests/api.rs` (6), `tests/google_verifier.rs` (3), `tests/email_smtp.rs` (4),
`tests/multi_provider.rs` (12) и 30 unit-тестов в `src/` — всего 55 тестов.

## Docker

```bash
docker build -t zanshindesk-backend ./backend
docker run --rm -p 8080:8080 --env-file backend/.env zanshindesk-backend
```

PostgreSQL 17 и backend вместе — из корня репозитория: `docker compose up --build`
(см. `docker-compose.yml`).
