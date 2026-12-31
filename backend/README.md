# ZanshinDesk Backend 0.8.0

Rust/Axum/PostgreSQL backend ZanshinDesk: единый аккаунт, вход через Яндекс ID, GitHub,
одноразовый код на email и совместимый Google Sign-In, привязка компьютеров, статус
Online/Offline и **сигнализация WebRTC для удалённого рабочего стола** (0.8.0).
Полное описание архитектуры, API, настроек провайдеров и ограничений —
в [корневом README](../README.md).

## Сигнализация трансляции экрана (0.8.0)

Видео и ввод идут напрямую между Android и Windows Host через WebRTC (DTLS-SRTP;
P2P через STUN, при необходимости — через TURN). Backend **не видит и не хранит
видеокадры**: он только пересылает небольшие JSON-кадры SDP/ICE/состояния по двум
отдельным WebSocket-сокетам, чтобы не нагружать присутствие и список устройств.

| Socket | Аутентификация | Назначение |
|---|---|---|
| `GET /api/v1/host/stream/ws` | Host Bearer token | Host: `ready`, `viewer_joined`, `signal` (offer/ice), `peer_left` |
| `GET /api/v1/computers/{id}/stream/ws` | User access token, только владелец | Android: `session_created`, `answer`, `ice`, `stream_state`, `error`, `peer_left` |

- Один зритель на компьютер; при занятости — `{"type":"error","code":"busy"}`
  и закрытие `4009`, если Host не в сети — `4004`.
- Комнаты живут в памяти процесса (один экземпляр backend). Перезапуск backend
  рвёт сессии; клиенты автоматически переподключаются.
- Лимит сигнального кадра — 64 КБ. `stream_state`, `answer`, `ice`, `error`
  от Host проверяются по белому списку типов.
- При отвязке/замене Host-сокета зритель получает `peer_left` и код `4002`.

Настройка ICE-серверов (STUN/TURN) — переменные окружения `STUN_URLS`,
`TURN_URLS`, `TURN_USERNAME`, `TURN_CREDENTIAL` (см. `.env.example`). Без TURN
соединение работает в большинстве домашних сетей через STUN; для строгих NAT
нужен собственный TURN (например, coturn). Учётные данные TURN хранятся только
на backend и передаются участникам в `ready`/`session_created`.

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
  (`auth_identities`, `auth_oauth_flows`, `email_auth_challenges`, backfill Google-пользователей).

Обновление с 0.5.0: заменить бинарник/образ и перезапустить backend; существующие
пользователи, компьютеры, pairing-коды и refresh-сессии сохраняются.

## Проверка и тесты

```bash
cargo fmt --all -- --check
cargo check --all-targets --locked
cargo test --locked           # нужен DATABASE_URL с правом CREATEDB: #[sqlx::test] создаёт временные БД
```

Тесты не требуют интернета и реальных credentials: Яндекс и GitHub подменяются локальными
HTTP mock-серверами, SMTP — локальным TCP mock-сервером или in-memory `EmailSender`.
В 0.8.0 добавлены тесты потоковой сигнализации (WebSocket-хендшейк, `busy`,
`host_offline`, пересылка `offer`/`answer`/`ice`, `peer_left`, проверка владельца) и
разбор `STUN_URLS`/`TURN_URLS` в `config.rs`; всего 66 тестов.

## Docker

```bash
docker build -t zanshindesk-backend ./backend
docker run --rm -p 8080:8080 --env-file backend/.env zanshindesk-backend
```

PostgreSQL 17 и backend вместе — из корня репозитория: `docker compose up --build`
(см. `docker-compose.yml`).
