# ZanshinDesk 0.7.0 — GitHub-профиль в Android и Windows Host

Версия 0.7.0 добавляет к мультипровайдерному аккаунту 0.6.x две вещи:

- **Android:** реальный GitHub-профиль (аватар, отображаемое имя, `@username`) через
  существующую сессию и `GET /api/v1/auth/me`, асинхронную загрузку и кэш аватара,
  маленький бейдж GitHub поверх аватара только для сессий, вошедших через GitHub, и
  обновлённую страницу аккаунта (имя, `@username`, email, источник входа, «Выйти»).
- **Windows:** настоящее приложение **ZanshinDesk Host** (Rust + Tauri 2, `host/desktop/`):
  привязка по одноразовому коду из Android через существующий `/api/v1/hosts/register`,
  хранение сессии в Windows Credential Manager, WebSocket-присутствие и heartbeat,
  статусы «В сети» / «Подключение…» / «Переподключение…», отвязка компьютера.
- **Backend:** аддитивная миграция `20261231000001_github_profile.sql`; `UserDto` получил
  `githubUsername` и `authProvider`; `/auth/me` возвращает способ входа текущей сессии.

```
Android Client  <── HTTPS / WSS ──>  Backend (Rust, Axum)  <── HTTPS / WSS ──>  Windows Host
  source/ZanshinDesk                  │  PostgreSQL + SQLx                          host/desktop/ (Tauri 2)
  Compose UI 0.7.0 +                  │  Yandex ID / GitHub / SMTP / Google         core/ (Rust) + ui/
  OAuth via Custom Tabs               ▼
  + Email OTP UI                     Yandex ID, GitHub, SMTP-сервер
```

Состав репозитория:

| Папка | Назначение |
|---|---|
| `source/ZanshinDesk` | Android-приложение (Compose, Kotlin 2.0.21, AGP 8.7.3, версия **0.7.0 / versionCode 8**) |
| `backend` | Rust backend: Axum 0.8, Tokio, PostgreSQL, SQLx 0.8, Serde, JWT + refresh-сессии, OAuth 2.0 (PKCE), SMTP |
| `host/desktop` | **ZanshinDesk Host для Windows 0.7.0**: Rust core + Tauri 2 оболочка + HTML/CSS/JS UI |
| `host` (корень) | Диагностический Test Host CLI (`host/src/`) — оставлен без изменений для проверки контрактов |
| `.github/workflows/apk.yml` | JVM unit-тесты (`testDebugUnitTest`) и сборка Debug APK (Java 17, Gradle 8.9, artifact `ZanshinDesk-debug`) |
| `.github/workflows/backend.yml` | CI backend: `cargo fmt`, `cargo check`, `cargo test` с PostgreSQL 17 |
| `.github/workflows/host.yml` | CI Windows Host: `cargo fmt --check`, `cargo check`, `cargo test` для `host/desktop/core` и Tauri-оболочки, сборка приложения |

> **Честно о проверке.** В среде разработки реально запускались:
> backend — `cargo fmt --all -- --check`, `cargo check --all-targets --locked --offline`,
> `cargo test --locked --offline` с настоящим PostgreSQL 17: **55 тестов пройдено, 0 упало**
> (30 unit + 6 API + 3 Google verifier + 4 SMTP + 12 multi-provider), включая миграцию
> реальной схемы 0.5.0 → 0.6.0 и OAuth-потоки против локальных mock-серверов Яндекса/GitHub;
> Android — `gradle testDebugUnitTest --no-daemon`: **23 теста пройдено, 0 упало**
> (`ApiWebSocketTest` 8, `AvatarCacheTest` 8, `ProfileTest` 7); `gradle assembleDebug` —
> **BUILD SUCCESSFUL**; Windows Host core — `cargo test` в `host/desktop/core`: **28 тестов
> пройдено, 0 упало** (включая WebSocket против mock-backend и roundtrip в Windows
> Credential Manager); Tauri-оболочка — `cargo check` успешно; `npx @tauri-apps/cli@2 build`
> в `host/desktop/src-tauri` — **успешно**: собраны `zanshindesk-host.exe` (release) и
> NSIS-установщик `ZanshinDesk Host_0.7.0_x64-setup.exe` (≈ 2,95 МиБ). Собранный exe запущен
> локально, окно «ZanshinDesk Host» открылось и закрылось штатно (код выхода 0, без падения).
>
> **Что НЕ проверялось живьём:** реальный вход через настоящие Яндекс ID и GitHub, реальная
> доставка письма через настоящий SMTP, работа Android на физическом устройстве/эмуляторе
> (реальный аватар GitHub, бейдж, deep link, Custom Tabs), живая связка Android ↔ backend ↔
> Windows Host. Для этого нужны собственные OAuth-приложения, SMTP-доступ и устройство —
> в среде разработки их нет. Все перечисленные потоки проверены только на mock-серверах и
> unit/integration-тестами; GitHub Actions workflows написаны, но в GitHub не запускались.

---

## 0.7.0 — что нового

### Android

- `User` расширен полями `githubUsername: String?` и `authProvider: String?` (со значениями
  по умолчанию `null`, чтобы старые сохранённые сессии читались без ошибок).
- `BackendApi.me()` — `GET /api/v1/auth/me`; `AuthRepository.updateProfile(user)` обновляет
  профиль в текущей сессии без перевыпуска/потери токенов; `MainViewModel.refreshProfile()`
  вызывается при смене аккаунта и после успешной привязки GitHub, отменяется при выходе.
- Аватар: `AvatarCache.kt` (чистый JVM: только `https://`, SHA-256 ключ кэша, проверка
  сигнатуры изображения, лимит размера) + `AvatarLoader.kt` (`LruCache` в памяти + диск в
  `cacheDir/avatars`, асинхронная загрузка, плейсхолдер при ошибке). Новых зависимостей нет
  (Coil не используется).
- `Components.kt`: `Avatar(size, user, ...)` с кликабельным аватаром и `GitHubBadge` — маленький
  бейдж `GH` в правом нижнем углу аватара, не закрывающий фото. Показывается **только** при
  `user.authProvider == "github"`, не для `githubUsername != null` и не для Яндекс/Email/Google.
- `Screens.kt`: страница аккаунта показывает аватар, отображаемое имя, `@username`, email,
  «Вход через …» с бейджем провайдера и кнопку «Выйти». Вход через Яндекс, GitHub и почту
  остаётся основным; Google-совместимость 0.5.0 не удалена. Client Secret GitHub в APK не
  хранится; токены не логируются.
- `versionCode = 8`, `versionName = "0.7.0"`. Новые тесты: `ProfileTest.kt` (7) и
  `AvatarCacheTest.kt` (8).

### Backend

- Миграция `backend/migrations/20261231000001_github_profile.sql` (только добавление):
  `users.github_login`, `auth_oauth_flows.result_provider_login`, `refresh_tokens.auth_provider`.
- GitHub OAuth сохраняет `login` в `users.github_login`; повторный вход обновляет имя/аватар.
  При привязке GitHub к существующему аккаунту уже установленный аватар не перезаписывается.
- `authProvider` в `UserDto` и `/auth/me` — способ входа текущей сессии (`github` / `yandex`
  / `email` / `google`); для legacy refresh-токенов определяется по первой привязанной identity.
- Публичные контракты 0.5.0/0.6.x не сломаны; все прежние тесты и 12 multi-provider тестов
  обновлены/проходят.

### Windows Host (`host/desktop/`)

- `core/` — библиотека `zanshin-host-core` 0.7.0: только существующие endpoint-ы
  `/api/v1/hosts/register`, `/api/v1/host/me`, `/api/v1/host/heartbeat`,
  `/api/v1/host/disconnect`, `/api/v1/host/ws`. Одноразовый код проверяется локально
  (алфавит backend) и окончательно — сервером.
- WebSocket: ping каждые `max(1, heartbeatIntervalSecs/2)` и сразу в ответ на серверный `ping`;
  при обрыве сокета — REST `heartbeat {online:false}`, затем переподключение с паузой
  1→2→4→8→15 с. Отклонённый токен (401/403/404/`host_not_found`) очищает хранилище и
  переводит приложение в «Компьютер отвязан от аккаунта»; удаление компьютера в Android
  приводит к тому же через закрытие сокета сервером.
- Сессия хранится одним JSON-блоком в **Windows Credential Manager** (service
  `ZanshinDesk.Host`, account `paired-session`, crate `keyring` с `windows-native`), без
  открытых файлов токенов; `Debug` для сессии редактирует токен. Секреты не пишутся в логи.
- `src-tauri/` — Tauri 2.13: команды `get_status`, `pair`, `unpair`, события `host-status`,
  `single-instance` (повторный запуск фокусирует окно), graceful `/host/disconnect` при
  закрытии окна, CSP, capability `core:default`.
- `ui/` — тёмно-синий фон, сине-фиолетовые градиенты, Liquid Glass карточки, мягкое свечение
  и плавные анимации: экран привязки (код, имя ПК, адрес сервера), экраны подключения
  (Online / Connecting / Reconnecting с таймером и попыткой), ошибка хранилища, диалог
  подтверждения отвязки, тост ошибок.

---

## 1. Что нового в 0.6.0

### Backend

- **Единый аккаунт ZanshinDesk и таблица `auth_identities`.** Один `user_id` может иметь
  несколько способов входа (`yandex`, `github`, `email`, `google`). Уникальность:
  `UNIQUE(provider, provider_subject)` — одна внешняя личность принадлежит ровно одному
  аккаунту; `UNIQUE(user_id, provider)` — у аккаунта не больше одного способа каждого типа.
- **Яндекс ID: OAuth 2.0 Authorization Code Flow + PKCE (S256).** `state` и `code_verifier`
  генерируются и хранятся на сервере; обмен `code` на токен и запрос профиля (`login.yandex.ru/info`)
  выполняет только backend. Стабильный `id` Яндекса — `provider_subject`; email/имя/аватар
  берутся из профиля. Секрет приложения (`YANDEX_CLIENT_SECRET`) никогда не покидает backend.
- **GitHub: OAuth Authorization Code Flow.** `state` (CSRF), обмен кода на сервере,
  `GET /user` + `GET /user/emails`. `provider_subject` — стабильный числовой `id` GitHub
  (не email и не login); email выбирается только среди **подтверждённых** (`verified=true`,
  приоритет `primary`). Скоуп `read:user user:email`.
- **Email OTP.** Двухшаговый вход: `POST /auth/email/request` → письмо с 6-значным кодом →
  `POST /auth/email/verify` → сессия. Код генерируется CSPRNG, хранится только как
  **keyed HMAC-SHA256** (`PAIRING_CODE_PEPPER`, привязка к purpose/email/коду), живёт
  `EMAIL_CODE_TTL_SECS` (600 с), одноразовый, с лимитом попыток (`EMAIL_CODE_MAX_ATTEMPTS`=5),
  cooldown (`EMAIL_CODE_COOLDOWN_SECS`=60 с), лимитом на email (`EMAIL_CODES_PER_EMAIL`=5 за
  15 минут) и per-IP лимитами (`email-request` 10/мин, `email-verify` 30/мин). Код никогда не
  возвращается в HTTP-ответе и не пишется в логи. Новый код инвалидирует предыдущие активные.
- **SMTP.** Абстракция `EmailSender` + встроенный асинхронный SMTP-клиент (`email_sender.rs`,
  без `lettre`): `STARTTLS` (587), implicit TLS (465), AUTH PLAIN при заданных
  `SMTP_USERNAME`/`SMTP_PASSWORD`. Режим `SMTP_TLS=none` разрешён **только** для локальных
  хостов (`localhost`, `127.0.0.1`, `::1`, `mailpit`) — production-хост с `none` отклоняется
  при старте. Если SMTP не настроен, используется `UnavailableEmailSender`: backend честно
  отвечает `503 email_delivery_unavailable`, а не имитирует отправку.
- **Backend-mediated OAuth для Android.** Приложение не получает и не хранит токены
  Яндекса/GitHub. После callback backend редиректит (HTTP 303) на
  `zanshindesk://auth/callback?ticket=<одноразовый>&mode=login|link` (или `error=access_denied`).
  Приложение обменивает `ticket` на `POST /api/v1/auth/oauth/exchange` (вход) или
  `POST /api/v1/auth/link/oauth/exchange` (привязка). Ticket живёт `AUTH_EXCHANGE_TTL_SECS`
  (120 с), одноразовый, хранится только как SHA-256, привязан к `clientNonce` (SHA-256),
  который генерирует приложение при старте потока (64 hex-символа) и повторяет при обмене.
- **Привязка и отвязка способов входа.** `GET /api/v1/auth/identities`,
  `POST /api/v1/auth/identities/{provider}/unlink` с `{ "confirm": true }`. Отвязать
  последний способ нельзя (`409 last_login_method`). Привязка чужой identity к своему
  аккаунту запрещена (`409 identity_belongs_to_other_account` / `email_belongs_to_other_account`).
- **Никакого автоматического объединения аккаунтов по email.** Аккаунт ищется только по
  `(provider, provider_subject)`. Совпадение email с другим аккаунтом не сливает аккаунты;
  вход через новый провайдер с тем же email создаёт отдельный аккаунт, а привязка этого
  способа к уже существующему аккаунту требует активной аутентифицированной сессии.
- **Единая сессия для всех провайдеров.** Все способы входа выдают одинаковый
  `AuthResponse`: HS256 access JWT + вращаемый opaque refresh token. Rotating refresh,
  обнаружение replay с отзывом family, logout и `/auth/me` работают одинаково независимо от
  того, каким провайдером получена сессия.
- **Миграция 0.5.0 → 0.6.0 без потерь.** `users.google_sub` становится nullable; все
  legacy-пользователи Google копируются в `auth_identities` (`provider='google'`,
  `provider_subject=google_sub`, `email_verified=TRUE`), их `user_id`, компьютеры,
  host-credentials, pairing-коды и активные refresh-сессии не меняются. Повторный вход через
  Google находит тот же аккаунт.
- **Google остаётся опциональным.** `GOOGLE_CLIENT_ID` больше не обязателен. Если он задан,
  `POST /api/v1/auth/google` и прежний Android Credential Manager продолжают работать.
- **Rate limiting** (in-memory, по IP): OAuth start/callback 60/мин, OAuth exchange /
  identities / unlink 60/мин, email request 10/мин (+ per-email 5/15 мин и cooldown),
  email verify 30/мин, прежние лимиты pairing/API сохранены.

### Android

- **Account screen (Liquid Glass сохранён).** Для гостя: «Продолжить с Яндексом»,
  «Продолжить с GitHub», «Войти по электронной почте»; кнопка Google показывается только если
  APK собран с `ZANSHIN_GOOGLE_WEB_CLIENT_ID`. Если провайдер не настроен на сервере,
  кнопка показывает подпись «Не настроен на сервере» / «Отправка писем не настроена на сервере».
- **OAuth в системном браузере (Custom Tabs), не WebView.** `MainActivity` (`singleTask`)
  ловит deep link `zanshindesk://auth/callback`, проверяет схему/хост/путь, очищает `intent.data`
  от повторной обработки и передаёт URI в `MainViewModel.handleOAuthRedirect`.
  ViewModel сверяет `mode`, срок `expiresAt`, наличие `ticket`/`error`, `clientNonce` исходного
  потока и выполняет обмен. Поддерживаются: отмена пользователем в браузере (`access_denied`),
  истечение времени, отсутствие браузера, сетевые ошибки при обмене (кнопка «Повторить»),
  истёкшая сессия, повторные интенты.
- **Email OTP: два шага в одном Glass-диалоге.** Ввод адреса → «Получить код» → ввод
  6-значного кода (цифровая клавиатура, `ImeAction.Done`) → «Войти»/«Привязать почту».
  Таймер повторной отправки берётся из `resendAfterSecs` ответа сервера; кнопка «Отправить код
  ещё раз» заблокирована до конца таймера. Ошибки (неверный код с числом оставшихся попыток,
  истёкший/использованный код, лимит попыток, cooldown, rate limit, недоступность почты, сеть)
  показываются текстом ответа backend. Есть «Изменить адрес» и «Отмена».
- **Управление способами входа после входа.** Реальный список `GET /auth/identities` с
  бейджами провайдеров, email и статусом подтверждения. Для непривязанных и настроенных на
  сервере провайдеров — кнопки «Привязать Яндекс», «Привязать GitHub», «Привязать почту»
  (те же OAuth/email-потоки в режиме `link`). Отвязка — только через подтверждающий диалог
  `UnlinkConfirmDialog`; при единственном способе кнопка «Отвязать» неактивна, сервер
  дополнительно возвращает `409 last_login_method`. Ошибки привязки (конфликт владения,
  истёкшая сессия) показываются баннером; список обновляется.
- **Сохранены** `EncryptedSessionStore` (Android Keystore + `EncryptedSharedPreferences`),
  single-flight refresh при 401/4001, смена аккаунта со сбросом устройств/диалогов,
  дизайн-система (`GlassCard`, `GlassButton`, `GlassActionButton`, `ProviderBadge`,
  `AnimatedBackground`, нижняя навигация Devices/Account).

---

## 2. Архитектура Backend

Стек: Rust 2021, Axum 0.8.9, Tokio, PostgreSQL 14+ (проверено на 17), SQLx 0.8.6
(`runtime-tokio-rustls`, `postgres`, `migrate`), Serde, `jsonwebtoken` 9, `reqwest` 0.12
(rustls), `tower-http`, `tokio-tungstenite` (dev/тесты и `host/`), `rustls` 0.23 +
`tokio-rustls` 0.26 + `webpki-roots` 1 (SMTP TLS).

| Модуль | Ответственность |
|---|---|
| `main.rs` | Точка входа: `.env`, `tracing`, конфиг, БД, миграции, sweeper, HTTP-сервер, graceful shutdown, логирование доступности провайдеров (без секретов) |
| `lib.rs` | `AppState`, `build_router`, `/healthz`, rate-limit middleware, сборка `YandexOAuthProvider` / `GithubOAuthProvider` / `EmailSender` по конфигу |
| `config.rs` | Строгая загрузка и валидация env: секреты, TTL, OAuth-группы (все 3 переменные или ни одной), SMTP-правила, запрет `SMTP_TLS=none` для нелокальных хостов |
| `error.rs` | `AppError`, единый конверт ошибок, `ApiJson<T>` |
| `models.rs` | DTO запросов/ответов в camelCase; метки времени — Unix epoch миллисекунды |
| `security.rs` | JWT access, opaque refresh/host токены, SHA-256, HMAC pairing-кодов, PKCE S256, 6-значные email-коды и их keyed HMAC |
| `google.rs` | `GoogleTokenVerifier` (trait) и `GoogleJwksVerifier` (RS256, JWKS-кэш, issuer/audience/exp, `email_verified`) — без изменений с 0.5.0 |
| `oauth.rs` | `OAuthProvider` trait, `YandexOAuthProvider`, `GithubOAuthProvider`: authorize URL с PKCE, серверный обмен кода, нормализация профиля |
| `oauth_routes.rs` | `/auth/{yandex,github}/start|callback`, `/auth/oauth/exchange`, `/auth/link/oauth/exchange`, `/auth/identities`, `/auth/identities/{provider}/unlink`, `/auth/providers` |
| `email_sender.rs` | `EmailSender` trait, `SmtpEmailSender` (EHLO/STARTTLS/implicit TLS/AUTH PLAIN/MAIL/RCPT/DATA, MIME с base64), `UnavailableEmailSender` |
| `email_auth.rs` | `/auth/email/request`, `/auth/email/verify`: cooldown, квоты, HMAC-проверка, попытки, атомарное погашение |
| `validation.rs` | Валидация id/токенов, pairing-кода, hostname, platform, имени, email, 6-значного кода, exchange ticket |
| `auth.rs` | `require_user`, `/auth/google`, `/auth/refresh`, `/auth/logout`, `/auth/me`, `issue_session`, `load_identities`, `AuthMode` |
| `db.rs` | Все SQL-запросы и транзакции (включая `consume_oauth_flow`, `complete_oauth_login`, `complete_oauth_link_flow`, `consume_login_ticket`, `complete_link_ticket`, `consume_email_challenge`, `link_identity`, `delete_identity`); сырой SQL без compile-time макросов |
| `devices.rs`, `hosts.rs`, `hub.rs`, `maintenance.rs`, `rate_limit.rs` | Компьютеры, pairing-коды, host presence WebSocket, sweeper, sliding-window лимитер — без изменений контрактов с 0.5.0 |

### 2.1. OAuth-поток (Яндекс ID / GitHub)

```
Android                      Backend                                  Провайдер (Яндекс / GitHub)
  | POST /auth/{p}/start      |                                           |
  | {mode, clientNonce} ----->| создать flow: state, PKCE verifier,       |
  |                           | SHA256(state), SHA256(clientNonce), TTL   |
  |<-- authorizationUrl ------| (clientNonce в URL не попадает)           |
  | открыть в Custom Tabs --->|                                           |
  |                           |<---- GET /auth/{p}/callback?code&state ---|
  |                           | атомарно погасить state (одноразово)      |
  |                           | POST token endpoint (client_secret) ----->|
  |                           | GET профиль / emails -------------------->|
  |                           | login: найти/создать users + identity     |
  |                           | link:  проверить владельца, привязать     |
  |                           | выпустить ticket (SHA-256 в БД, TTL)      |
  |<-- 303 zanshindesk://auth/callback?ticket=...&mode=... ---------------|
  | POST /auth/oauth/exchange |                                           |
  | {ticket, clientNonce} --->| проверить hash(ticket), hash(nonce), TTL, |
  |                           | одноразовость; погасить; выдать сессию    |
  |<-- AuthResponse ----------| (для link — IdentitiesResponse)           |
```

- `state` хранится только как SHA-256, погашается атомарно (`UPDATE ... RETURNING`), повторное
  использование даёт `400 invalid_oauth_state`.
- PKCE `code_challenge_method=S256`; `code_verifier` хранится на сервере до обмена.
- Ошибка/отказ пользователя у провайдера: после проверки state возвращается
  `zanshindesk://auth/callback?error=access_denied&mode=...`; текст ошибки провайдера не
  отражается (только санитизируется в лог).
- Одноразовый ticket нельзя обменять дважды или без исходного `clientNonce`
  (`400 invalid_exchange_ticket`), после `AUTH_EXCHANGE_TTL_SECS` — тоже.
- Для `mode=link` старт и обмен требуют действующий access token. На этапе callback
  владелец уже определён из `link_user_id`; на этапе exchange сессия проверяется повторно.
- Принадлежность identity другому аккаунту → `409 identity_belongs_to_other_account`,
  повторная привязка того же провайдера → `409 provider_already_linked`.
- Яндекс: `default_email` или первый из `emails`; аватар — `avatars.yandex.net/get-yapic/...`
  (если `is_avatar_empty != true`). GitHub: `id` → `provider_subject`, email только из
  `/user/emails` с `verified=true` (приоритет `primary`).

### 2.2. Email OTP

1. `POST /api/v1/auth/email/request {email, mode?}`. Backend нормализует email, проверяет
   доступность `EmailSender` (иначе `503 email_delivery_unavailable`), для `mode=link` —
   сессию и отсутствие конфликтов (`409 email_already_linked` / `email_belongs_to_other_account`).
2. Проверяется cooldown `EMAIL_CODE_COOLDOWN_SECS` для `(email, purpose, user)` — при
   нарушении `429 email_code_cooldown` с текстом «через N с». Затем per-email квота
   `EMAIL_CODES_PER_EMAIL` за 15 минут (ключ — SHA-256 email) и per-IP лимит 10/мин.
3. Генерируется 6-значный код (`OsRng`), считается `HMAC-SHA256(pepper, purpose|email|code)`.
   В `email_auth_challenges` пишется только хеш, `expires_at`, `max_attempts`; предыдущие
   активные челленджи того же `(email, purpose, user)` инвалидируются. Письмо отправляется
   через `EmailSender`; при ошибке отправки челлендж сразу помечается истёкшим (недоставленный
   код нельзя использовать). Ответ: `{"status":"sent","expiresAt":...,"resendAfterSecs":60}`.
4. `POST /api/v1/auth/email/verify {email, code, mode?}`. В транзакции под блокировкой строки
   проверяются: срок (`410 email_code_expired`), использование (`410 email_code_used`),
   число попыток (`429 email_attempt_limit_exceeded`), совпадение HMAC (`400 invalid_email_code`
   с числом оставшихся попыток; при превышении — `429`), отсутствие кода
   (`400 email_code_not_found`). Успех атомарно помечает код использованным.
5. `mode=login`: `login_or_register_email` находит или создаёт аккаунт с identity
   `provider='email', provider_subject=нормализованный email` и выдаёт сессию.
   `mode=link`: привязывает email к текущему `user_id` (конфликт с чужим аккаунтом → `409`).
6. Ошибки `invalid_email_code`, `email_code_expired`, `email_code_used`,
   `email_attempt_limit_exceeded`, `email_code_not_found`, `email_code_cooldown`, `rate_limited`
   отличаются кодом, чтобы Android показывал понятное сообщение.

### 2.3. Сессии, refresh rotation, logout

Без изменений с 0.5.0, но теперь применимо ко всем провайдерам:

1. `issue_session` создаёт `family_id`, случайный refresh token (хранится только SHA-256) и
   access JWT (`sub=user_id`, `sid=family_id`, `iss`, `aud`, `iat`, `exp`).
2. `require_user` проверяет JWT и наличие неотозванной/неистёкшей family в `refresh_tokens`.
3. `/auth/refresh` под `FOR UPDATE` ротирует токен; повторное использование старого токена
   отзывает всю family (`401 refresh_token_reused`).
4. `/auth/logout` отзывает family (`204`), `/auth/me` возвращает `UserDto`.

### 2.4. Pairing code → регистрация Host (0.5.0, без изменений)

1. `POST /api/v1/pairing-codes` → `XXXX-XXXX` (8 символов из 32-символьного алфавита) и
   `expiresAt`; в БД только HMAC-SHA256 с `PAIRING_CODE_PEPPER`, предыдущий активный код
   вытесняется.
2. Host: `POST /api/v1/pairing-codes/validate` (не раскрывает владельца) и
   `POST /api/v1/hosts/register` с кодом, hostname, platform, name?, publicKey?.
3. В транзакции: `SELECT ... FOR UPDATE`, проверка TTL/использования, лимит устройств,
   создание `computers` + `host_credentials` (SHA-256 host token), `used_at=now()`.
4. Host получает `hostToken` один раз; далее `Authorization: Bearer <hostToken>`.

### 2.5. Presence Online / Offline (0.5.0, без изменений)

- Источник истины — PostgreSQL (`computers.is_online`, `last_seen_at`, `last_connected_at`).
- Host WS `/api/v1/host/ws`: подключение → Online + `connected`; сервер шлёт
  `{"type":"ping"}` каждые `HOST_HEARTBEAT_INTERVAL_SECS`; любой полученный трафик обновляет
  `last_seen_at`. Sweeper (`HOST_SWEEP_INTERVAL_SECS`) переводит в Offline после
  `HOST_OFFLINE_AFTER_SECS` тишины. Обрыв TCP/close/ошибка переводят в Offline, только если
  это соединение всё ещё текущее. `/host/disconnect` или `{"online":false}` — Offline + kick.
- Android WS `/api/v1/devices/ws`: полный JSON-массив `Computer` при подключении и после
  каждого изменения; при истечении access/отзыве family — close `4001`, клиент обновляет
  сессию и переподключается. REST `/host/me`, `/host/heartbeat` доступны для простых Host.

### 2.6. Безопасность

- Секреты (`JWT_SECRET`, `PAIRING_CODE_PEPPER`, `YANDEX_CLIENT_SECRET`,
  `GITHUB_CLIENT_SECRET`, `SMTP_PASSWORD`, `DATABASE_URL`) — только в окружении backend.
  В APK их нет: `BuildConfig` содержит лишь публичные `BACKEND_BASE_URL` и (опционально)
  `GOOGLE_WEB_CLIENT_ID`.
- В БД не хранятся открытые коды/токены: refresh/host токены — SHA-256, pairing-коды —
  HMAC, email-коды — keyed HMAC, OAuth state/ticket/clientNonce — SHA-256, `code_verifier`
  и `redirect_uri` — только на время flow. Поля `client_secret`, `access_token` провайдера,
  `SMTP_PASSWORD` не логируются и не возвращаются.
- Android хранит сессию в `EncryptedSharedPreferences` (AES-256-GCM, ключ в Android Keystore);
  `allowBackup=false`; debug разрешает cleartext только для локальной отладки, release — нет.
- Rate limiting in-memory по IP + отдельные per-email квоты; лимит тела запроса 32 КБ;
  строгая валидация всех входных строк; единый конверт ошибок без внутренних деталей.
- Миграция аддитивная: 0.5.0 данные не удаляются и не переписываются.

---

## 3. Схема базы данных

Миграции применяются автоматически при старте backend (`sqlx::migrate!`):

- `backend/migrations/20261229000001_init.sql` — схема 0.5.0
- `backend/migrations/20261230000001_multi_provider_auth.sql` — 0.6.0

Базовые таблицы 0.5.0 (без изменений): `users` (теперь `google_sub` nullable), `computers`,
`host_credentials`, `pairing_codes`, `refresh_tokens`.

Новые таблицы 0.6.0:

```
auth_identities
  id UUID PK
  user_id UUID NOT NULL FK -> users(id) ON DELETE CASCADE
  provider TEXT NOT NULL CHECK (provider IN ('google','yandex','github','email'))
  provider_subject TEXT NOT NULL   -- Google sub / Yandex id / GitHub numeric id / email
  provider_email TEXT NULL
  email_verified BOOLEAN NOT NULL DEFAULT FALSE
  created_at, updated_at TIMESTAMPTZ NOT NULL
  UNIQUE (provider, provider_subject)
  UNIQUE (user_id, provider)
  INDEX (user_id), INDEX (provider, provider_email) WHERE provider_email IS NOT NULL

auth_oauth_flows
  id UUID PK
  provider TEXT CHECK (provider IN ('yandex','github'))
  mode TEXT CHECK (mode IN ('login','link'))
  state_hash TEXT UNIQUE NOT NULL         -- SHA-256(state)
  code_verifier TEXT NOT NULL             -- PKCE, только на время flow
  redirect_uri TEXT NOT NULL
  client_nonce_hash TEXT NULL             -- SHA-256(clientNonce) приложения
  link_user_id UUID NULL FK -> users(id) ON DELETE CASCADE
  created_at, expires_at TIMESTAMPTZ NOT NULL
  consumed_at TIMESTAMPTZ NULL
  exchange_ticket_hash TEXT UNIQUE NULL    -- SHA-256(одноразовый ticket)
  exchange_ticket_expires_at TIMESTAMPTZ NULL
  ticket_consumed_at TIMESTAMPTZ NULL
  result_user_id UUID NULL FK -> users(id) ON DELETE CASCADE
  result_provider_subject, result_provider_email, result_name, result_picture_url TEXT NULL
  result_email_verified BOOLEAN NULL
  CHECK: (mode='login' AND link_user_id IS NULL) OR (mode='link' AND link_user_id IS NOT NULL)

email_auth_challenges
  id UUID PK
  email TEXT NOT NULL
  purpose TEXT NOT NULL DEFAULT 'login' CHECK (purpose IN ('login','link'))
  user_id UUID NULL FK -> users(id) ON DELETE CASCADE
  code_hash TEXT NOT NULL                 -- HMAC-SHA256(pepper, purpose|email|code)
  expires_at TIMESTAMPTZ NOT NULL
  attempts INTEGER NOT NULL DEFAULT 0
  max_attempts INTEGER NOT NULL CHECK (max_attempts >= 1)
  consumed_at TIMESTAMPTZ NULL
  created_at TIMESTAMPTZ NOT NULL
  CHECK: (purpose='login' AND user_id IS NULL) OR (purpose='link' AND user_id IS NOT NULL)
  INDEX (email, purpose, created_at DESC), INDEX (user_id, created_at DESC) WHERE user_id IS NOT NULL
```

Backfill миграции: для каждой строки `users` с `google_sub IS NOT NULL` создаётся
`auth_identities` (`id = md5('google:'||google_sub)::uuid`, `provider='google'`,
`provider_subject=google_sub`, `provider_email=email`, `email_verified=TRUE`). `user_id` и все
связанные строки не меняются; `ON CONFLICT (provider, provider_subject) DO NOTHING`.

---

## 4. API

Базовый путь `/api/v1`, JSON, поля camelCase, метки времени — миллисекунды Unix epoch.
Аутентификация — `Authorization: Bearer <accessToken>`. Единый формат ошибки:

```json
{ "error": { "code": "invalid_email_code", "message": "Неверный код из письма. Осталось попыток: 4." } }
```

### 4.1. Сводная таблица эндпоинтов

| Метод и путь | Доступ | Назначение |
|---|---|---|
| `GET /healthz` | публично | Проверка процесса и БД |
| `GET /api/v1/auth/providers` | публично | Какие способы входа настроены: `{yandex, github, email, google}` |
| `POST /api/v1/auth/{yandex\|github}/start` | публично (`login`) / access token (`link`) | Создать OAuth-flow, вернуть `authorizationUrl` + `expiresAt` |
| `GET /api/v1/auth/{yandex\|github}/callback` | публично (вызывает браузер) | Проверить state, обменять код, выпустить ticket, `303` на `zanshindesk://auth/callback` |
| `POST /api/v1/auth/oauth/exchange` | публично (ticket + clientNonce) | Обменять ticket входа на `AuthResponse` |
| `POST /api/v1/auth/link/oauth/exchange` | access token | Обменять ticket привязки на `IdentitiesResponse` |
| `POST /api/v1/auth/email/request` | публично (`login`) / access token (`link`) | Отправить 6-значный код на email |
| `POST /api/v1/auth/email/verify` | публично (`login`) / access token (`link`) | Проверить код → `AuthResponse` или `IdentitiesResponse` |
| `POST /api/v1/auth/google` | публично | Совместимость 0.5.0: Google ID Token → `AuthResponse` |
| `POST /api/v1/auth/refresh` | публично (refresh token) | Ротация refresh + новый access |
| `POST /api/v1/auth/logout` | публично (refresh token) | Отзыв family сессии |
| `GET /api/v1/auth/me` | access token | Текущий пользователь |
| `GET /api/v1/auth/identities` | access token | Связанные способы входа |
| `POST /api/v1/auth/identities/{provider}/unlink` | access token | Отвязать способ (`{"confirm":true}`) |
| `GET /api/v1/computers` | access token | Только свои компьютеры |
| `DELETE /api/v1/computers/{id}` | access token | Удалить свой компьютер |
| `POST /api/v1/pairing-codes` | access token | Создать код привязки |
| `POST /api/v1/pairing-codes/validate` | публично | Проверить код |
| `POST /api/v1/hosts/register` | публично (pairing code) | Привязать Host |
| `GET /api/v1/host/me`, `POST /api/v1/host/heartbeat`, `POST /api/v1/host/disconnect` | host token | Host REST |
| `GET /api/v1/devices/ws` | access token (WS) | Поток списков устройств |
| `GET /api/v1/host/ws` | host token (WS) | Presence-канал Host |

Rate limit по IP (`RATE_LIMIT_ENABLED=true`): `/auth/google`, `/auth/refresh` — 60/мин;
`/auth/{yandex,github}/start|callback` — 60/мин; `/auth/oauth/exchange`,
`/auth/link/oauth/exchange`, `/auth/identities`, `/auth/identities/{p}/unlink` — 60/мин;
`/auth/email/request` — 10/мин (+ cooldown и 5/15 мин на email); `/auth/email/verify` — 30/мин;
`/pairing-codes/validate` и `/hosts/register` — 20/10 мин; `POST /pairing-codes` — 30/час;
остальные — 600/мин. `/healthz` не ограничивается. Превышение: `429 rate_limited`.

### 4.2. Доступность провайдеров

```http
GET /api/v1/auth/providers
```
```json
{ "yandex": true, "github": false, "email": true, "google": false }
```
`yandex`/`github` — заданы ли все три переменные; `email` — настроен ли SMTP; `google` —
задан ли `GOOGLE_CLIENT_ID`.

### 4.3. OAuth: start / callback / exchange

```http
POST /api/v1/auth/yandex/start        (или /github/start)
Content-Type: application/json
Authorization: Bearer <accessToken>   (только для mode="link")

{ "mode": "login", "clientNonce": "64-hex-или-16..128-символов-A-Za-z0-9-_. " }
```
`mode` по умолчанию `login`. `clientNonce` необязателен; если передан — должен быть длиной
16…128 из `[A-Za-z0-9-_.]` (иначе `400 invalid_client_nonce`) и будет обязателен при обмене.
Ответ `200 OK`:
```json
{ "authorizationUrl": "https://oauth.yandex.ru/authorize?...&state=...&code_challenge=...&code_challenge_method=S256", "expiresAt": 1798573400000 }
```
Ошибки: `503 oauth_not_configured`, `401 authentication_required` (link без сессии),
`409 provider_already_linked`, `429 rate_limited`.

Callback вызывается браузером (не приложением):
```http
GET /api/v1/auth/yandex/callback?code=...&state=...
```
Успех: `303 See Other` → `Location: zanshindesk://auth/callback?ticket=<одноразовый>&mode=login|link`.
Отказ пользователя: `303` → `zanshindesk://auth/callback?error=access_denied&mode=...`.
Неверный/просроченный/повторный `state`: `400 invalid_oauth_state`. Ошибка обмена у
провайдера: `502 oauth_exchange_failed`. Неизвестный `provider` в пути → `404`.

```http
POST /api/v1/auth/oauth/exchange
Content-Type: application/json

{ "ticket": "<из deep link>", "clientNonce": "<тот же, что при start>" }
```
Ответ `200 OK` — `AuthResponse` (как в 4.6). Ошибки: `400 invalid_exchange_ticket`
(неизвестный, использованный, просроченный ticket или несовпадение clientNonce),
`400 invalid_client_nonce`.

```http
POST /api/v1/auth/link/oauth/exchange
Authorization: Bearer <accessToken>
Content-Type: application/json

{ "ticket": "...", "clientNonce": "..." }
```
Ответ `200 OK` — `{"identities":[...]}`. Ошибки: `400 invalid_exchange_ticket`,
`409 identity_belongs_to_other_account`, `409 provider_already_linked`, `401 ...`.

### 4.4. Email OTP

```http
POST /api/v1/auth/email/request
Content-Type: application/json
Authorization: Bearer <accessToken>   (только для mode="link")

{ "email": "user@example.com", "mode": "login" }
```
Ответ `200 OK`:
```json
{ "status": "sent", "expiresAt": 1798573400000, "resendAfterSecs": 60 }
```
Код в ответе отсутствует. Ошибки: `400 invalid_email`, `503 email_delivery_unavailable`,
`429 email_code_cooldown` (текст содержит, через сколько секунд можно повторить),
`429 rate_limited` (per-IP или per-email), `409 email_already_linked` /
`409 email_belongs_to_other_account` (link), `502 email_delivery_failed` (SMTP недоступен
или отклонил отправку; недоверенный код сразу инвалидируется). `400 invalid_mode`.

```http
POST /api/v1/auth/email/verify
Content-Type: application/json
Authorization: Bearer <accessToken>   (только для mode="link")

{ "email": "user@example.com", "code": "123456", "mode": "login" }
```
`mode=login` → `200 OK` + `AuthResponse`. `mode=link` → `200 OK` + `{"identities":[...]}`.
Ошибки: `400 invalid_email_code` (с числом оставшихся попыток), `410 email_code_expired`,
`410 email_code_used`, `400 email_code_not_found`, `429 email_attempt_limit_exceeded`,
`429 rate_limited`, `409 email_belongs_to_other_account` / `409 email_already_linked` (link).

### 4.5. Связанные способы входа

```http
GET /api/v1/auth/identities
Authorization: Bearer <accessToken>
```
```json
{
  "identities": [
    { "provider": "yandex", "email": "user@yandex.ru", "emailVerified": true,
      "createdAt": 1798560000000, "updatedAt": 1798560000000 },
    { "provider": "email", "email": "user@example.com", "emailVerified": true,
      "createdAt": 1798560100000, "updatedAt": 1798560100000 }
  ]
}
```
`email` может быть `null` (например, GitHub без подтверждённого email), `emailVerified`
показывает, подтверждён ли email провайдером.

```http
POST /api/v1/auth/identities/{provider}/unlink
Authorization: Bearer <accessToken>
Content-Type: application/json

{ "confirm": true }
```
`provider` ∈ `yandex | github | email | google`. Ответ `200 OK` — обновлённый
`{"identities":[...]}`. Ошибки: `400 confirmation_required` (без `confirm:true`),
`404 identity_not_found`, `409 last_login_method` (последний способ отвязать нельзя).

### 4.6. Сессия (совместимо с 0.5.0)

```http
POST /api/v1/auth/google
{ "idToken": "<Google ID Token>" }
```
→ `200 OK` `AuthResponse` (только если `GOOGLE_CLIENT_ID` задан). Ошибки: `400/401
invalid_google_token`, `401 google_token_expired`, `403 google_email_not_verified`,
`503 google_keys_unavailable` / `google_not_configured`.

`AuthResponse`:
```json
{
  "accessToken": "<HS256 JWT>",
  "accessExpiresAt": 1798573100000,
  "refreshToken": "<случайный opaque токен>",
  "refreshExpiresAt": 1801165100000,
  "user": { "id": "uuid", "name": "Имя", "email": "user@example.com", "picture": "https://..." }
}
```

- `POST /api/v1/auth/refresh {refreshToken}` → новый `AuthResponse`; ошибки
  `401 refresh_token_reused` (family отозвана), `401 session_expired`.
- `POST /api/v1/auth/logout {refreshToken}` → `204`.
- `GET /api/v1/auth/me` → `UserDto`.
- Ошибки access-токена: `401 missing_authorization`, `invalid_authorization`, `invalid_token`,
  `session_expired`, `session_revoked`.

### 4.7. Компьютеры, pairing, Host, WebSocket

Контракты не изменились с 0.5.0:

- `GET /api/v1/computers` → массив `Computer` только своих устройств; `DELETE
  /api/v1/computers/{id}` → `204` (чужой/несуществующий → `404 device_not_found`).
- `POST /api/v1/pairing-codes` → `201 {code, expiresAt}`; `POST /api/v1/pairing-codes/validate
  {code}` → `{valid, expiresAt}`; `POST /api/v1/hosts/register {pairingCode, hostname,
  platform, name?, publicKey?}` → `201 {computer, hostToken, hostId}` (ошибки
  `409 pairing_code_used`, `410 pairing_code_expired`, `409 device_limit_reached` и др.).
- Host: `GET /api/v1/host/me`, `POST /api/v1/host/heartbeat {online?}`, `POST
  /api/v1/host/disconnect`, WS `/api/v1/host/ws` (сообщения `connected`, `ping`, `pong`,
  `error`; клиент отвечает `{"type":"ping"}` или WS Pong).
- Android WS `/api/v1/devices/ws` → текстовый JSON-массив `Computer` при подключении и
  изменениях; close `4001` при истечении/отзыве сессии, `1001` при остановке сервера.

---

## 5. Настройка провайдеров (для владельца проекта)

Секреты провайдеров хранятся **только** в окружении backend (`.env` на сервере, Docker
secret, GitHub Secrets для деплоя). В Android-приложение и в репозиторий они не попадают.
Все три провайдера независимы: можно включить один, два или все.

### 5.1. Яндекс ID

1. Откройте https://oauth.yandex.ru/ и создайте приложение («Для чего вам приложение» —
   «Веб-сервисы» / вход через Яндекс).
2. В настройках приложения:
   - **Redirect URI**: `https://<ваш-backend-домен>/api/v1/auth/yandex/callback`.
     Для локальной отладки через туннель — `https://<туннель>/api/v1/auth/yandex/callback`
     (Яндекс требует https; точный URI должен совпадать посимвольно).
   - **Data access / Доступ к данным**: включите доступ к email и логину/имени/аватару
     (`login:email`, `login:info`; при создании приложения выдайте доступ к «Email-адресу
     пользователя» и основной информации профиля).
3. Скопируйте **Client ID** и **Client secret**.
4. В `backend/.env`:
   ```env
   YANDEX_CLIENT_ID=ваш-client-id
   YANDEX_CLIENT_SECRET=ваш-client-secret
   YANDEX_REDIRECT_URI=https://<ваш-backend-домен>/api/v1/auth/yandex/callback
   ```
5. Перезапустите backend. `GET /api/v1/auth/providers` должен вернуть `"yandex": true`.
6. Эндпоинты провайдера: `https://oauth.yandex.ru/authorize`, `https://oauth.yandex.ru/token`,
   `https://login.yandex.ru/info` (переопределяются `YANDEX_*_BASE_URL` только для mock-тестов).

### 5.2. GitHub OAuth

1. Откройте https://github.com/settings/developers → **OAuth Apps** → **New OAuth App**
   (или создайте организационное приложение).
2. Заполните:
   - **Application name**: `ZanshinDesk` (любое).
   - **Homepage URL**: адрес проекта/сайта (не используется для callback).
   - **Authorization callback URL**: `https://<ваш-backend-домен>/api/v1/auth/github/callback`
     — должен совпадать с `GITHUB_REDIRECT_URI` посимвольно.
3. Создайте приложение и сгенерируйте **Client secret** (показывается один раз).
4. В `backend/.env`:
   ```env
   GITHUB_CLIENT_ID=ваш-client-id
   GITHUB_CLIENT_SECRET=ваш-client-secret
   GITHUB_REDIRECT_URI=https://<ваш-backend-домен>/api/v1/auth/github/callback
   ```
5. Перезапустите backend. `GET /api/v1/auth/providers` → `"github": true`.
6. Скоуп `read:user user:email`; API: `https://github.com/login/oauth/authorize`,
   `https://github.com/login/oauth/access_token`, `https://api.github.com/user`,
   `https://api.github.com/user/emails` (переопределяются `GITHUB_*_BASE_URL` только для тестов).
7. Приложение запрашивает email только из `/user/emails` с `verified=true`; пользователи без
   подтверждённого email всё равно входят (identity по числовому `id`), но `email` будет `null`.

### 5.3. SMTP для Email OTP

1. Возьмите SMTP-доступ у почтового провайдера или собственного сервера. Типичные варианты:
   - **Production**: `SMTP_HOST=smtp.ваш-домен`, `SMTP_PORT=587`, `SMTP_TLS=starttls`,
     `SMTP_USERNAME` + `SMTP_PASSWORD` (или relay без AUTH, если он доверяет IP backend).
   - **Implicit TLS**: `SMTP_PORT=465`, `SMTP_TLS=implicit`.
   - **Локальная разработка**: [Mailpit](https://mailpit.axllent.org/) (`docker run -d -p 1025:1025 -p 8025:8025 axllent/mailpit`),
     `SMTP_HOST=127.0.0.1`, `SMTP_PORT=1025`, `SMTP_TLS=none`, `SMTP_FROM=ZanshinDesk <no-reply@localhost>`,
     `SMTP_USERNAME=`/`SMTP_PASSWORD=` не задаются. Письма видны на http://127.0.0.1:8025.
2. В `backend/.env`:
   ```env
   SMTP_HOST=smtp.example.com
   SMTP_PORT=587
   SMTP_TLS=starttls
   SMTP_USERNAME=no-reply@example.com
   SMTP_PASSWORD=пароль-или-app-password
   SMTP_FROM=ZanshinDesk <no-reply@example.com>
   ```
3. Требования backend: `SMTP_HOST` и `SMTP_FROM` обязательны вместе; `SMTP_USERNAME` и
   `SMTP_PASSWORD` — либо оба, либо ни одного; `SMTP_FROM` — валидный адрес
   (`user@example.com` или `Display Name <user@example.com>`); `SMTP_TLS=none` допускается
   только для `localhost`/`127.0.0.1`/`::1`/`mailpit` — иначе backend не запустится.
4. Перезапустите backend. `GET /api/v1/auth/providers` → `"email": true`; проверьте доставку,
   запросив код в приложении/через curl.
5. Если SMTP не настроен, `email: false`, а `/auth/email/request` возвращает
   `503 email_delivery_unavailable`; приложение показывает «Отправка писем не настроена на сервере».

### 5.4. Google (необязательно, совместимость с 0.5.0)

- Backend: `GOOGLE_CLIENT_ID=<Web Client ID>` (можно несколько через запятую).
- Android: соберите APK с `ZANSHIN_GOOGLE_WEB_CLIENT_ID=<Web Client ID>` (или
  `-PZANSHIN_GOOGLE_WEB_CLIENT_ID=...`), и создайте Android OAuth client для package
  `com.zanshin.desk` с SHA-1 debug/release keystore. Без переменной кнопка Google скрыта.
- Существующие аккаунты Google из 0.5.0 после миграции продолжают входить и видят свои
  компьютеры; в списке способов входа у них отображается Google.

### 5.5. Deep link и адреса backend

- `AUTH_APP_REDIRECT_URI` по умолчанию `zanshindesk://auth/callback`; менять не нужно, он
  зашит в intent-filter Android. В redirect попадает только одноразовый ticket/error/mode.
- Мобильное приложение обращается к backend по `ZANSHIN_BACKEND_URL` (сборка APK). OAuth
  callback провайдера идёт на **backend** (`https://<домен>/api/v1/auth/<provider>/callback`),
  поэтому backend должен быть доступен из браузера по HTTPS.
- Для эмулятора Android: `ZANSHIN_BACKEND_URL=http://10.0.2.2:8080` (debug cleartext).
  Для реального устройства — LAN-адрес или HTTPS-домен; провайдеры OAuth требуют HTTPS
  для callback, поэтому на устройстве нужен публичный HTTPS reverse proxy (nginx/Caddy/
  Cloudflare Tunnel) перед backend.

---

## 6. Переменные окружения Backend

| Переменная | Обязательна | По умолчанию | Описание |
|---|---|---|---|
| `DATABASE_URL` | **да** | — | PostgreSQL URL |
| `JWT_SECRET` | **да** | — | Секрет HS256 access JWT, ≥ 32 байт |
| `PAIRING_CODE_PEPPER` | **да** | — | Pepper для HMAC pairing- и email-кодов, ≥ 16 байт |
| `GOOGLE_CLIENT_ID` | нет | пусто | Web Client ID(ы) Google через запятую; пусто — Google выключен |
| `YANDEX_CLIENT_ID` | нет* | — | Client ID приложения Яндекс ID |
| `YANDEX_CLIENT_SECRET` | нет* | — | Client secret Яндекса (секрет) |
| `YANDEX_REDIRECT_URI` | нет* | — | `https://<backend>/api/v1/auth/yandex/callback` |
| `GITHUB_CLIENT_ID` | нет* | — | Client ID GitHub OAuth App |
| `GITHUB_CLIENT_SECRET` | нет* | — | Client secret GitHub (секрет) |
| `GITHUB_REDIRECT_URI` | нет* | — | `https://<backend>/api/v1/auth/github/callback` |
| `SMTP_HOST` | нет† | — | SMTP-сервер |
| `SMTP_PORT` | нет | `587` | Порт SMTP (1…65535) |
| `SMTP_USERNAME` | нет | — | Логин SMTP (вместе с паролем) |
| `SMTP_PASSWORD` | нет | — | Пароль SMTP (секрет; вместе с логином) |
| `SMTP_FROM` | нет† | — | Адрес отправителя (`a@b` или `Name <a@b>`) |
| `SMTP_TLS` | нет | `starttls` | `starttls` \| `implicit` \| `none` (только localhost/127.0.0.1/::1/mailpit) |
| `AUTH_APP_REDIRECT_URI` | нет | `zanshindesk://auth/callback` | Deep link приложения для ticket |
| `OAUTH_FLOW_TTL_SECS` | нет | `600` | Время жизни OAuth-flow (60…3600) |
| `AUTH_EXCHANGE_TTL_SECS` | нет | `120` | Время жизни one-time ticket (30…900) |
| `EMAIL_CODE_TTL_SECS` | нет | `600` | Время жизни email-кода (60…3600) |
| `EMAIL_CODE_COOLDOWN_SECS` | нет | `60` | Пауза между запросами кода на тот же email/purpose (0…3600) |
| `EMAIL_CODE_MAX_ATTEMPTS` | нет | `5` | Попыток ввода кода до блокировки (1…20) |
| `EMAIL_CODES_PER_EMAIL` | нет | `5` | Кодов на один email за 15 минут (1…100) |
| `BIND_ADDR` | нет | `0.0.0.0:8080` | Адрес прослушивания |
| `DATABASE_MAX_CONNECTIONS` | нет | `10` | Пул SQLx (1…100) |
| `ACCESS_TOKEN_TTL_SECS` | нет | `900` | Время жизни access JWT (60…86400) |
| `REFRESH_TOKEN_TTL_SECS` | нет | `2592000` | Время жизни refresh token (3600…31536000) |
| `PAIRING_CODE_TTL_SECS` | нет | `600` | Время жизни кода привязки (60…3600) |
| `HOST_OFFLINE_AFTER_SECS` | нет | `45` | Тишина Host до Offline (5…3600) |
| `HOST_SWEEP_INTERVAL_SECS` | нет | `10` | Период sweeper (1…`HOST_OFFLINE_AFTER_SECS`) |
| `HOST_HEARTBEAT_INTERVAL_SECS` | нет | `15` | Период ping-проб Host (1…`HOST_OFFLINE_AFTER_SECS`) |
| `MAX_DEVICES_PER_USER` | нет | `50` | Лимит компьютеров на аккаунт (1…1000) |
| `RATE_LIMIT_ENABLED` | нет | `true` | In-memory rate limiting |
| `GOOGLE_JWKS_URI` | нет | Google certs URL | JWKS Google; `http` только для локальных тестов |
| `YANDEX_OAUTH_BASE_URL` | нет | `https://oauth.yandex.ru` | Переопределение для mock-тестов |
| `YANDEX_LOGIN_BASE_URL` | нет | `https://login.yandex.ru` | Переопределение для mock-тестов |
| `GITHUB_OAUTH_BASE_URL` | нет | `https://github.com` | Переопределение для mock-тестов |
| `GITHUB_API_BASE_URL` | нет | `https://api.github.com` | Переопределение для mock-тестов |
| `RUST_LOG` | нет | `zanshin_backend=info,tower_http=info` | Фильтр логов |

\* Для OAuth-группы нужно задать **все три** переменные или ни одной; частичная группа —
ошибка запуска. † Для SMTP нужны `SMTP_HOST` и `SMTP_FROM`; без них email OTP выключен.

Переменные сборки Android (не секреты; Gradle properties `-P...` или env):

| Переменная | По умолчанию | Описание |
|---|---|---|
| `ZANSHIN_BACKEND_URL` | `http://10.0.2.2:8080` | Базовый URL backend |
| `ZANSHIN_GOOGLE_WEB_CLIENT_ID` | пусто | Web Client ID для legacy Google Sign-In |

---

## 7. Запуск Backend

### 7.1. Требования

- Rust stable (edition 2021).
- PostgreSQL 14+ (проверено на 17).
- Docker Compose — опционально.

### 7.2. PostgreSQL

```sql
CREATE ROLE zanshin LOGIN PASSWORD 'change-me';
CREATE DATABASE zanshin OWNER zanshin;
```
`DATABASE_URL=postgres://zanshin:change-me@127.0.0.1:5432/zanshin`.

Docker Compose (из корня репозитория):
```bash
cp backend/.env.example backend/.env   # заполните DATABASE_URL, JWT_SECRET, PAIRING_CODE_PEPPER и нужные провайдеры
export POSTGRES_PASSWORD='change-me'
docker compose up --build
```
`docker-compose.yml` поднимает `postgres:17` и backend на `http://localhost:8080`
(`DATABASE_URL` внутри контейнера переопределяется на `db:5432`).

Миграции применяются автоматически при старте backend. Обновление с 0.5.0: достаточно
заменить бинарник/образ и перезапустить — миграция `20261230000001_multi_provider_auth.sql`
применится к существующей БД, данные 0.5.0 сохранятся.

### 7.3. Конфигурация и запуск

```bash
cp backend/.env.example backend/.env
# отредактируйте backend/.env
openssl rand -hex 32   # JWT_SECRET
openssl rand -hex 32   # PAIRING_CODE_PEPPER (другой!)
cd backend
cargo run --release
curl http://127.0.0.1:8080/healthz
curl http://127.0.0.1:8080/api/v1/auth/providers
```
`dotenvy` читает `.env` из рабочей директории; переменные окружения процесса имеют приоритет.
При старте backend пишет в лог только факт доступности провайдеров (configured/not configured),
без секретов.

### 7.4. Локальная проверка без реальных аккаунтов

- `cargo test --locked` требует PostgreSQL с правом `CREATEDB` (`DATABASE_URL`); каждая
  `#[sqlx::test]` создаёт временную БД. Тесты не используют интернет: Yandex/GitHub
  подменяются локальными HTTP mock-серверами (`YANDEX_*_BASE_URL`, `GITHUB_*_BASE_URL`),
  SMTP — локальным TCP mock-сервером / in-memory `EmailSender`.
- Для ручной проверки OAuth: задайте `YANDEX_*_BASE_URL` / `GITHUB_*_BASE_URL` на локальный
  mock или используйте настоящие приложения Яндекса/GitHub с HTTPS-туннелем.
- Для ручной проверки Email: Mailpit с `SMTP_TLS=none` на `127.0.0.1:1025`.

### 7.5. Production-замечания

- Backend обязан быть доступен по HTTPS: OAuth callback-URL провайдеров, redirect на
  `zanshindesk://` и HTTPS/WSS для Android. Поставьте reverse proxy (nginx/Caddy/Traefik)
  с TLS перед `127.0.0.1:8080`.
- Rate limiter и `HostHub` — in-memory одного процесса; для нескольких инстансов нужен
  внешний лимитер/брокер (вне объёма 0.6.0).
- `SMTP_TLS=starttls` или `implicit` обязательны для production; `none` отклоняется.

---

## 8. Android 0.6.1

### 8.0. Исправление WebSocket в 0.6.1

- `Api.kt` — `HttpTransport.url()` корректно отделяет query-часть и сохраняет её через
  `encodedQuery()`; `HttpTransport.wsUrl(path)` больше не выставляет `ws`/`wss` в `HttpUrl`,
  а возвращает `http`/`https` URL для OkHttp WebSocket API (TLS для `https` даёт WSS).
  Публичная сигнатура `wsUrl(path)` не изменилась.
- `BackendApi.updates()` — после `CancellationException` перехватываются
  `AccessTokenRejectedException`, `IOException` и прочие `Exception` (например, ошибка
  создания сокета), после чего выполняется переподключение с паузой 1→2→4→8→15 с.
  Ошибка сокета не вызывает `signOut`, не очищает `SessionStore` и не отменяет OAuth-сессию.
- `openUpdatesSocket()` — без изменений контракта: URL `/api/v1/devices/ws`, заголовок
  `Authorization: Bearer <accessToken>`, JSON-массив `Computer`; отмена коллектора
  закрывает сокет через `socket.cancel()` в `awaitClose`.
- `Computers.kt` — `observeUpdates()` перехватывает неожиданные `Exception` (кроме
  `CancellationException`), не роняет `viewModelScope` и не стирает уже загруженный список.
- `ApiWebSocketTest.kt` (новый) — 8 JVM unit-тестов: HTTP→http, HTTPS→https, путь/порт/query,
  `Authorization`, реальное WebSocket-подключение через MockWebServer, переподключение после
  HTTP 503, сохранение OAuth-сессии при сбое сокета, отмена корутины и закрытие сокета,
  устойчивость `ComputerRepository`.
- `app/build.gradle.kts` — `versionCode = 7`, `versionName = "0.6.1"`,
  `testImplementation` JUnit 4.13.2 и OkHttp MockWebServer 4.12.0.

### 8.1. Изменения 0.6.0

- `AuthFlows.kt` (новый): `AuthMode`, `PendingOAuth`, `ProvidersState`, `IdentitiesState`,
  `AuthNotice`, `EmailFlowState` (EnterEmail/EnterCode), `UnlinkDialogState`, `providerTitle`,
  `generateClientNonce()` (32 случайных байта → 64 hex), `newFlowId()`.
- `Auth.kt`: `AuthProviders`, `OAuthStartResponse`, `EmailRequestResponse`, `AuthIdentity`;
  `AuthRepository.adoptSession(AuthResponse)` и `clearError()`; Google Credential Manager и
  `EncryptedSessionStore` сохранены без изменений.
- `Api.kt`: `AuthRemote.providers()`, `oauthStart(provider, mode, clientNonce)`,
  `oauthExchange(ticket, clientNonce)`, `emailRequest`, `emailVerifyLogin`;
  `BackendApi.identities()`, `unlinkIdentity(provider)`, `oauthLinkStart`,
  `oauthLinkExchange`, `requestEmailLinkCode`, `verifyEmailLink`; прежние методы и
  `authorizedExecute` с single-flight refresh не изменены.
- `MainViewModel.kt`: состояния `providers`, `identities`, `authNotice`, `oauthStarting`,
  `pendingOAuth`, `oauthExchanging`, `emailFlow`, `unlinkDialog`; `startOAuth(provider, mode)`,
  `handleOAuthRedirect(uri)`, `retryOAuthExchange()`, `openPendingOAuthInBrowser()`,
  `cancelPendingOAuth()`, `onOAuthBrowserLaunchFailed()`; email-flow (`openEmailFlow`,
  `updateEmailInput`, `submitEmailRequest`, `updateEmailCode`, `submitEmailVerify`,
  `resendEmailCode`, `backToEmailStep`, `cancelEmailFlow`); `requestUnlink`,
  `confirmUnlink`, `cancelUnlinkDialog`, `refreshIdentities`; при смене пользователя
  отменяются OAuth/email/диалоги и загружается новый список способов.
- `MainActivity.kt`: `MainViewModel` через `ViewModelProvider`; `onCreate`/`onNewIntent`
  вызывают `handleAuthIntent` (проверка `ACTION_VIEW` + `zanshindesk://auth/callback`,
  `intent.data = null` от повторной обработки); Custom Tabs через `CustomTabsIntent.Builder`
  (fallback `ACTION_VIEW`, без WebView); при отсутствии браузера —
  `onOAuthBrowserLaunchFailed()`.
- `Screens.kt`: `AccountScreen(vm)` — гостевой блок с кнопками «Продолжить с Яндексом»,
  «Продолжить с GitHub», «Войти по электронной почте» (+ «Продолжить с Google», если задан
  `ZANSHIN_GOOGLE_WEB_CLIENT_ID`), подписи о ненастроенных провайдерах, карточка ожидания
  OAuth, баннер уведомлений; для вошедшего — `IdentitiesState` (Loading/Error/Loaded),
  карточки способов входа с `ProviderBadge`, статусом подтверждения и датой, кнопка
  «Отвязать» (неактивна при единственном способе), блок «Добавить способ входа» для
  непривязанных и настроенных провайдеров, кнопка «Управление аккаунтом Google» при
  наличии Google, «Выйти».
- `Dialogs.kt`: `GlassTextField`, `EmailAuthDialog` (2 шага, автофокус, таймер повторной
  отправки, ошибки/уведомления, «Изменить адрес»), `UnlinkConfirmDialog` (подтверждение,
  ошибка, «Отвязываем…»); `GlassDialog` получил вертикальный скролл и общую обёртку.
- `Components.kt`: `GlassButton` с `loading`, `GlassActionButton` (бейдж провайдера,
  заголовок, подпись, стрелка), `ProviderBadge`/`providerBadge`/`providerBadgeColors`;
  `AccountHeader` показывает email/имя или «Вход не выполнен» вместо «Google-аккаунт не подключён».
- `HomeContent.kt`: подсказка входа обновлена на «Яндекс, GitHub или почту».
- `AndroidManifest.xml`: `MainActivity` `launchMode="singleTask"`, intent-filter
  `VIEW/DEFAULT/BROWSABLE` для `zanshindesk://auth/callback`.
- `app/build.gradle.kts`: `versionCode = 7`, `versionName = "0.6.1"`,
  `androidx.browser:browser:1.8.0`, тестовые зависимости JUnit/MockWebServer;
  `ZANSHIN_BACKEND_URL`/`ZANSHIN_GOOGLE_WEB_CLIENT_ID` сохранены.

### 8.2. Поведение при сбоях и граничные случаи

- **Отмена в браузере** (`error=access_denied`): pending-поток закрывается, показывается
  «Вход через … отменён.» (или «Привязка … отменена.»).
- **Истёк `expiresAt` или просроченный/повторный deep link**: «Время на вход истекло.
  Начните заново.» / «Ссылка входа устарела…»; pending очищается.
- **Нет сети при обмене ticket**: pending сохраняет ticket, показывается кнопка «Повторить»
  (`retryOAuthExchange`), ticket остаётся одноразовым на сервере (TTL 120 с).
- **`invalid_exchange_ticket`**: «Ссылка входа устарела или уже использована. Начните заново.»
- **Сессия истекла во время привязки** (`SessionExpiredException`): pending закрывается,
  сообщение «Сессия истекла. Войдите снова.», сессия сбрасывается `AuthRepository`.
- **Браузера нет**: `onOAuthBrowserLaunchFailed` → «Не удалось открыть системный браузер…».
- **Email**: пустой email/неполный код валидируются локально; ошибки сервера показываются
  текстом (`invalid_email_code` с остатком попыток, `email_code_expired`, `email_code_used`,
  `email_attempt_limit_exceeded`, `email_code_cooldown`, `rate_limited`,
  `email_delivery_unavailable`, `email_delivery_failed`); сеть — `friendlyNetworkMessage`.
  Конфликты привязки (`email_already_linked`, `email_belongs_to_other_account`) закрывают
  диалог и показывают баннер + обновляют список способов.
- **Отвязка**: при `409 last_login_method` или сетевой ошибке диалог остаётся открытым с
  ошибкой, кнопка снова активна.
- **Повторный `onNewIntent` с тем же URI**: игнорируется (`lastHandledRedirect`).
- **Процесс убит, пока пользователь в браузере**: pending-поток хранится только в памяти
  ViewModel, поэтому после холодного старта deep link даст «Ссылка входа устарела. Начните
  вход заново.» — нужно повторить вход.
- **Сбой WebSocket-подключения** (HTTP 503, обрыв, ошибка handshake, сетевая ошибка):
  `updates()` переподключается с нарастающей паузой, не роняет приложение и не отменяет
  успешную OAuth-сессию; уже загруженный список устройств остаётся в UI.
- **Отмена корутины** (уход с экрана, смена аккаунта): `callbackFlow` закрывает сокет через
  `socket.cancel()` в `awaitClose`, `CancellationException` пробрасывается и не приводит
  к переподключению.
- **Прежние механизмы 0.5.0** (single-flight refresh при 401/4001, смена аккаунта,
  WebSocket-переподключение, очистка сессии) работают без изменений.

### 8.3. Сборка Android локально

```bash
cd source/ZanshinDesk
gradle testDebugUnitTest --stacktrace --no-daemon
gradle assembleDebug \
  -PZANSHIN_BACKEND_URL=http://10.0.2.2:8080 \
  -PZANSHIN_GOOGLE_WEB_CLIENT_ID=<опционально>
# APK: app/build/outputs/apk/debug/app-debug.apk
```
Локально использованы Gradle 8.9, JDK 21, Android SDK 35; проект также поддерживает JDK 17
(используется в CI). Для реального устройства в той же Wi-Fi сети укажите LAN-адрес backend
(`http://192.168.x.x:8080`, debug разрешает cleartext), но OAuth-провайдеры требуют HTTPS
callback на backend — используйте туннель/reverse proxy с TLS. Release-сборка требует HTTPS/WSS.

---

## 9. Windows Host (`host/desktop/`)

Production-приложение **ZanshinDesk Host** для Windows: Rust (`zanshin-host-core` 0.7.0) +
Tauri 2.13 (WebView2), UI на HTML/CSS/JS без npm-сборки. Использует **только** существующие
endpoint-ы backend: `POST /api/v1/hosts/register`, `GET /api/v1/host/me`,
`POST /api/v1/host/heartbeat`, `POST /api/v1/host/disconnect`, `GET /api/v1/host/ws`.

- **Привязка:** одноразовый код из Android (формат `XXXX-XXXX`, алфавит backend), необязательное
  имя компьютера, адрес сервера. Код проверяется локально и окончательно сервером; повторно
  использованный/просроченный код возвращает ошибку backend, которая показывается в UI.
- **Сессия:** `{server, hostToken, computerId, computerName, hostname, pairedAtMs}` одним
  JSON-блоком в Windows Credential Manager (`ZanshinDesk.Host` / `paired-session`, crate
  `keyring` 3.6.3, `windows-native`). Открытых файлов токенов нет; `Debug` сессии скрывает
  токен; логи не содержат токенов/кодов.
- **Присутствие:** после `connected` с сервера — статус Online; ping каждые
  `max(1, heartbeatIntervalSecs/2)` с и ответ сразу на серверный `ping`; таймаут тишины
  `max(offlineAfterSecs, 2*interval, 10)`. При обрыве сокета — REST `heartbeat {online:false}`,
  затем переподключение 1→2→4→8→15 с. Закрытие окна отправляет `/host/disconnect` и сохраняет
  сессию; следующий запуск сам восстанавливает присутствие.
- **Отвязка:** кнопка «Отвязать компьютер» с подтверждением — `disconnect`, очистка хранилища,
  возврат к экрану привязки. Если компьютер удалён в Android-приложении или токен отклонён
  сервером, приложение очищает сессию и показывает «Компьютер отвязан от аккаунта».
- **Интерфейс:** тёмно-синий фон, сине-фиолетовые градиенты, Liquid Glass, мягкое свечение,
  плавные анимации; экраны привязки, Online/Connecting/Reconnecting, ошибки хранилища, диалог
  подтверждения. Никакого стриминга, ввода, передачи файлов и лишних настроек.
- **Сборка:** `npx --yes @tauri-apps/cli@2 build` в `host/desktop/src-tauri` (нужны Rust MSVC,
  Node.js, WebView2). Локально собраны `target/release/zanshindesk-host.exe` и установщик
  `target/release/bundle/nsis/ZanshinDesk Host_0.7.0_x64-setup.exe`; установщик не подписан
  (SmartScreen может показать предупреждение).
- Диагностический CLI `host/src/` (`register`, `run`, `disconnect`) сохранён без изменений;
  подробности — в `host/README.md`.

---

## 10. GitHub Actions

### 10.1. `apk.yml`

- `ubuntu-latest`, Java 17 (Temurin), Gradle 8.9 (`gradle/actions/setup-gradle@v4`).
- `gradle testDebugUnitTest --stacktrace --no-daemon`, затем
  `gradle assembleDebug --stacktrace --no-daemon` в `source/ZanshinDesk`.
- Артефакт `ZanshinDesk-debug`:
  `source/ZanshinDesk/app/build/outputs/apk/debug/app-debug.apk`, `if-no-files-found: error`.
- Необязательные repository **Variables** (Settings → Secrets and variables → Actions →
  Variables): `ZANSHIN_BACKEND_URL`, `ZANSHIN_GOOGLE_WEB_CLIENT_ID`. Это публичные
  build-time значения, не секреты; в логи не выводятся.
- Секреты Яндекса, GitHub и SMTP в сборке APK **не нужны и не используются**.
- Как получить APK: сделать push в подключённый репозиторий или запустить workflow вручную
  (Actions → apk → Run workflow), затем скачать артефакт `ZanshinDesk-debug` на странице
  запуска. Для входа через Яндекс/GitHub APK не требует переменных — достаточно, чтобы
  backend был настроен и доступен по HTTPS.

### 10.2. `backend.yml`

- `ubuntu-latest`, сервис `postgres:17` с healthcheck.
- `dtolnay/rust-toolchain@stable` (rustfmt), кэш `Swatinem/rust-cache@v2`.
- В `backend/`: `cargo fmt --all -- --check`, `cargo check --all-targets --locked`,
  `cargo test --locked`.
- В `host/` (диагностический CLI): `cargo fmt --all -- --check`, `cargo check --locked`.
- В `env` только публичные тестовые значения (`DATABASE_URL` к сервису, тестовые
  `JWT_SECRET`, `PAIRING_CODE_PEPPER`, `GOOGLE_CLIENT_ID`); реальные секреты провайдеров
  для тестов не требуются — все OAuth/SMTP-тесты используют локальные mock-серверы.
- Реальные секреты для деплоя (`YANDEX_CLIENT_SECRET`, `GITHUB_CLIENT_SECRET`,
  `SMTP_PASSWORD`, `JWT_SECRET`, `PAIRING_CODE_PEPPER`) храните только в GitHub **Secrets**
  (или secret-хранилище платформы), никогда — в Variables, файлах репозитория или логах.

### 10.3. `host.yml`

- `windows-latest`, Rust stable (MSVC, rustfmt), кэш `Swatinem/rust-cache@v2`.
- `host/desktop/core`: `cargo fmt --check`, `cargo test --locked` (28 тестов, включая
  WebSocket против mock-backend и roundtrip в Windows Credential Manager).
- `host/desktop/src-tauri`: `cargo fmt --check`, `cargo check --locked`, `cargo test --locked`.
- Сборка Tauri-приложения и NSIS-установщика: `npx --yes @tauri-apps/cli@2 build`.
- Артефакт `ZanshinDesk-Host-windows`: `host/desktop/src-tauri/target/release/bundle/nsis/*.exe`
  (и сам `.exe`, если сборка бандла не удалась, шаг не маскируется).
- Секреты не требуются: сборка не подписывает установщик и не обращается к backend.

---

## 11. Проверка и тесты

### Что реально запускалось

| Проверка | Результат |
|---|---|
| PostgreSQL 17.12 portable, `127.0.0.1:55432` | Использован для `cargo test` |
| `cargo fmt --all -- --check` (backend, host CLI) | Пройдено |
| `cargo check --all-targets --locked --offline` (backend) | Пройдено |
| `cargo test --locked --offline` (backend, реальный `DATABASE_URL`) | **55 тестов пройдено, 0 упало** |
| `cargo check --locked` (host CLI) | Пройдено, CLI не изменялся |
| `cargo test` (host/desktop/core) | **28 тестов пройдено, 0 упало** |
| `cargo fmt --check`, `cargo check --locked`, `cargo test --locked` (host/desktop/src-tauri) | Пройдено |
| `npx @tauri-apps/cli@2 build` (host/desktop/src-tauri, release) | **Успешно**: `zanshindesk-host.exe` + `ZanshinDesk Host_0.7.0_x64-setup.exe` (NSIS, 2,95 МиБ) |
| Запуск release-exe без backend | Окно открылось, закрытие штатное, exit code 0; реальная привязка не проверялась |
| `gradle testDebugUnitTest --no-daemon` (Android JVM) | **23 теста пройдено, 0 упало** (`ApiWebSocketTest` 8, `AvatarCacheTest` 8, `ProfileTest` 7) |
| `gradle assembleDebug --no-daemon` (Gradle 8.9, JDK 21, Android SDK) | **BUILD SUCCESSFUL**, Debug APK собран |
| Реальные входы Яндекс/GitHub, реальный SMTP, Android на устройстве | **Не проверялись** (нет credentials/устройства) |
| Живая связка Android ↔ backend ↔ Windows Host | **Не проверялась** (только mock-backend в тестах) |
| GitHub Actions workflows | **Не запускались** в GitHub |

### Состав 55 тестов backend

- **30 unit-тестов** (`src/**`): конфигурация (обязательные переменные, короткие секреты,
  OAuth-группы, SMTP-правила и запрет `none` для production, дефолты), JWT, pairing-коды,
  PKCE/security, модели, Google verifier (разбор `Cache-Control`, `email_verified`),
  rate limiter, валидация.
- **6 `tests/api.rs`** (реальный PostgreSQL 17, Axum, HTTP/WS): refresh rotation/replay/logout;
  изоляция компьютеров и удаление; pairing-коды (одноразовость, TTL, HMAC, вытеснение);
  host WS presence Online/Offline/disconnect/reconnect; stale sweeper; rate limit подбора кода.
- **3 `tests/google_verifier.rs`**: RS256 на локальном JWKS, audience/issuer/expiry/kid,
  `email_verified`, несколько audience, мусор.
- **4 `tests/email_smtp.rs`** (реальный локальный mock SMTP TCP-сервер): AUTH PLAIN и
  отправка письма с base64-кодом; ошибка AUTH → общий `502` без утечки секретов;
  обязательный STARTTLS без fallback на plaintext; connection refused → ошибка доставки.
- **12 `tests/multi_provider.rs`** (реальный PostgreSQL + mock HTTP-серверы Яндекса/GitHub,
  in-memory `EmailSender`):
  1. `yandex_oauth_login_pkce_state_replay_and_repeat_login` — Яндекс-вход с PKCE,
     проверка `code_challenge`, одноразовость state (повтор → `400`), истечение state,
     повторный вход тем же Яндексом → тот же `user_id`, ticket с неверным `clientNonce`
     отклоняется, `error=access_denied` → redirect с `error`.
  2. `github_oauth_login_verified_email_stable_id_and_bad_tokens` — GitHub-вход, email из
     `/user/emails` только verified (приоритет primary), `provider_subject` = числовой `id`,
     невалидный/отклонённый токен → `502`, отсутствие verified email не ломает вход.
  3. `email_otp_login_request_verify_wrong_code_replay_and_resend` — запрос кода, неверный
     код с остатком попыток, успешный вход, повторное использование кода (`410`), cooldown
     при повторном запросе, повторный вход тем же email → тот же аккаунт.
  4. `email_otp_reports_unavailable_without_fake_delivery` — без SMTP: `503
     email_delivery_unavailable`, код не сохраняется как валидный.
  5. `email_otp_delivery_failure_invalidates_code_and_allows_retry` — ошибка отправки → код
     сразу недействителен, можно запросить снова после настройки.
  6. `email_otp_expiry_attempt_limit_and_per_email_rate_limit` — истечение кода, лимит
     попыток (`429 email_attempt_limit_exceeded`), per-email квота запросов.
  7. `email_request_is_rate_limited_per_ip` — per-IP лимит запросов кода.
  8. `linking_methods_unlink_rules_and_refusal_of_email_based_auto_merge` — привязка
     Яндекса/GitHub/email к аккаунту, отказ привязки identity чужого аккаунта (`409`),
     запрет отвязки последнего способа (`409 last_login_method`), отказ автоматического
     объединения по совпадению email (создаётся отдельный аккаунт), успешная отвязка при
     наличии второго способа.
  9. `refresh_rotation_and_logout_work_after_logins_via_different_providers` — refresh
     rotation, replay-детект и logout для сессий, полученных через разных провайдеров.
  10. `google_login_still_works_and_uses_the_same_account_model` — Google-совместимость и
      единая модель аккаунта.
  11. `oauth_start_is_rate_limited_per_ip` — rate limit OAuth start.
  12. `migration_060_preserves_legacy_google_users_devices_and_sessions` — применение
      миграции к реальной схеме 0.5.0: legacy пользователь Google, его компьютер,
      host-credential, pairing-код и refresh-сессия сохранены; создана identity `google`;
      повторный Google-вход находит тот же `user_id`.

### Android-тесты 0.7.0 (новые)

- **`ProfileTest.kt` (7):** декодирование GitHub-профиля (`githubUsername`, `authProvider`,
  аватар); загрузка legacy-сессии без новых полей без бейджа; бейдж зависит только от
  `authProvider == "github"`, а не от привязанного GitHub; нормализация `githubHandle` и
  отклонение небезопасных значений; `profileDisplayName` (имя → `@login` → email → заглушка);
  `BackendApi.me()` вызывает `GET /api/v1/auth/me` с Bearer и разбирает профиль;
  `updateProfile` заменяет пользователя, сохраняет токены и игнорирует чужой `userId`.
- **`AvatarCacheTest.kt` (8):** только `https://` URL; стабильный SHA-256 ключ кэша, разный
  для разных URL; распознавание сигнатур распространённых форматов и отклонение HTML;
  однократная загрузка с последующим ответом из дискового кэша; `null` без кэширования при
  HTTP-ошибке, HTML или превышении размера; отказ от сети для неподдерживаемого URL;
  замена повреждённой записи кэша свежей загрузкой; сетевая ошибка возвращает `null` и не
  создаёт файл кэша.

### Состав 8 Android-тестов (0.6.1)

`ApiWebSocketTest.kt` (JVM unit-тесты, JUnit 4 + OkHttp MockWebServer):

1. `wsUrl_httpBase_usesHttpSchemeAndPreservesPathQueryAndPort` — HTTP base даёт `http`-URL
   (не `ws`), сохраняет путь, порт и query-параметры (включая percent-encoding).
2. `wsUrl_httpsBase_usesHttpsSchemeAndPreservesPathQueryAndPort` — HTTPS base даёт `https`-URL
   (не `wss`), сохраняет путь, порт и query.
3. `wsUrl_acceptsAuthorizationHeaderAndKeepsQuery` — из `wsUrl` собирается `Request` с
   `Authorization: Bearer ...`, путь и query на месте.
4. `updates_connectsOverWebSocket_emitsDevicesAndCancelsSocket` — реальное WebSocket-соединение
   через MockWebServer, проверка пути `/api/v1/devices/ws` и заголовка Authorization, приём
   JSON-списка устройств; отмена `first()` закрывает сокет.
5. `updates_reconnectsAfterHandshakeFailure_andRepeatsAuthHeader` — первый handshake получает
   HTTP 503, после паузы 1 с открывается второй сокет; оба запроса идут на
   `/api/v1/devices/ws` с тем же `Authorization`, список устройств доставляется.
6. `websocketFailure_doesNotCancelOAuthSession_and_cancelStopsReconnect` — после успешного
   `adoptSession` сбой WebSocket (503) не сбрасывает `AuthState.SignedIn` и `SessionStore`;
   отмена коллектора останавливает переподключения.
7. `cancellingUpdates_closesOpenWebSocketAndDoesNotReconnect` — отмена корутины при открытом
   сокете завершается быстро, сервер видит закрытие, новых подключений нет.
8. `computerRepository_observeUpdates_doesNotPropagateUnexpectedFailure` — неожиданное
   `IllegalStateException` из `updates()` не всплывает из `observeUpdates()` и не стирает
   уже загруженный список устройств.

### Что НЕ проверено

- Настоящие Яндекс ID и GitHub: не создавались OAuth-приложения и не выполнялся живой
  вход; протокол проверен только против mock-серверов в тестах. Возможны отличия реальных
  ответов провайдеров (например, набор полей профиля Яндекса, требования к scope/приложению).
- Реальная доставка письма через настоящий SMTP-сервер: проверен только собственный
  SMTP-клиент против локального mock-сервера (AUTH PLAIN, DATA, STARTTLS-обязательность,
  ошибки); поведение конкретного провайдера (rate limits, TLS-сертификаты, app passwords)
  не проверялось.
- Android-приложение на устройстве/эмуляторе: Custom Tabs, deep link, экран входа/привязки,
  email-диалог и реальный WebSocket до backend — проверены компиляцией (`assembleDebug`) и
  JVM-тестами (`testDebugUnitTest`); UI-тестов и live-прогона на устройстве нет.
- GitHub Actions не запускались на GitHub.

---

## 12. Что реально работает и что осталось

### Реализовано и проверено тестами/сборкой

- Backend 0.7.0: единая модель аккаунта `users + auth_identities`; аддитивные миграции
  0.5.0 → 0.6.0 → 0.7.0 без потери пользователей/компьютеров/сессий; прежние API сохранены.
- Яндекс ID OAuth 2.0 (PKCE, state, серверный обмен, профиль), GitHub OAuth (state, серверный
  обмен, `/user`, `/user/emails`, verified email, числовой id, `login` → `github_login`),
  Email OTP (SMTP, TTL, попытки, cooldown, лимиты), привязка/отвязка способов входа,
  единые сессии JWT + rotating refresh, Google-совместимость 0.5.0 — проверено тестами на
  mock-серверах и реальном PostgreSQL 17.
- `UserDto.githubUsername`, `UserDto.authProvider` и `GET /api/v1/auth/me`; `authProvider`
  фиксируется в refresh-сессии и определяется для legacy-токенов.
- Android 0.7.0: реальный GitHub-профиль через существующую сессию, асинхронный аватар с
  memory/disk-кэшем и плейсхолдером, бейдж `GH` только для GitHub-сессии, страница аккаунта
  (аватар, имя, `@username`, email, источник входа, «Выйти»), кликабельный аватар; 23 JVM-теста
  и Debug APK собираются; дизайн 0.6.x сохранён.
- Windows Host 0.7.0 (`host/desktop/`): Rust core (pairing, Windows Credential Manager,
  WebSocket presence, heartbeat, reconnect backoff, unlink, graceful shutdown) + Tauri 2
  оболочка + Liquid Glass UI; 28 тестов core, `cargo check` Tauri, release-сборка/установщик
  (см. раздел 11).
- `host/` (диагностический CLI) и прежние API устройств/pairing/presence не сломаны.
- Workflows `apk.yml`, `backend.yml`, `host.yml`, `.env.example`, `docker-compose.yml`, README.

### Требует ваших внешних данных (не может быть проверено здесь)

- Создание OAuth-приложений Яндекс ID и GitHub, получение Client ID/Secret, регистрация
  HTTPS callback-URL, заполнение `backend/.env`.
- SMTP-доступ (хост, порт, логин, пароль, отправитель).
- HTTPS-домен/туннель для backend, чтобы провайдеры приняли callback.
- Устройство/эмулятор Android и Windows-учётка с реальным backend для живой проверки входа,
  аватара, pairing, списка устройств и Online/Offline.

### Не реализовано в 0.7.0 (вне объёма)

- Удалённое управление/стриминг экрана, WebRTC, передача файлов, push-уведомления,
  горизонтальное масштабирование (in-memory Hub/rate limiter), веб-кабинет, 2FA,
  Android instrumented/UI-тесты, подпись установщика Windows.

---

## 13. Новые и изменённые файлы

### 0.7.0

Новые:

- `backend/migrations/20261231000001_github_profile.sql`
- `source/ZanshinDesk/app/src/main/java/com/zanshin/desk/Profile.kt`
- `source/ZanshinDesk/app/src/main/java/com/zanshin/desk/AvatarCache.kt`
- `source/ZanshinDesk/app/src/main/java/com/zanshin/desk/AvatarLoader.kt`
- `source/ZanshinDesk/app/src/test/java/com/zanshin/desk/ProfileTest.kt`
- `source/ZanshinDesk/app/src/test/java/com/zanshin/desk/AvatarCacheTest.kt`
- `host/desktop/core/Cargo.toml`, `host/desktop/core/Cargo.lock`,
  `host/desktop/core/src/{lib,error,protocol,storage,client,engine}.rs`
- `host/desktop/src-tauri/Cargo.toml`, `host/desktop/src-tauri/Cargo.lock`,
  `host/desktop/src-tauri/build.rs`, `host/desktop/src-tauri/src/{main,lib}.rs`
- `host/desktop/src-tauri/tauri.conf.json`, `host/desktop/src-tauri/capabilities/default.json`
- `host/desktop/src-tauri/icons/{32x32.png,128x128.png,128x128@2x.png,icon.ico}`
- `host/desktop/ui/{index.html,styles.css,app.js}`
- `.github/workflows/host.yml`

Изменённые:

- `backend/Cargo.toml`, `backend/Cargo.lock` (0.7.0), `backend/src/{db,models,auth,oauth,oauth_routes,email_auth,google,main}.rs`,
  `backend/tests/multi_provider.rs`, `backend/README.md`
- `source/ZanshinDesk/app/build.gradle.kts` (0.7.0 / versionCode 8),
  `source/ZanshinDesk/app/src/main/java/com/zanshin/desk/{Auth,Api,MainViewModel,Components,Screens}.kt`
- `host/README.md`, `README.md`, `docker-compose.yml`

### 0.6.1

Новые:

- `source/ZanshinDesk/app/src/test/java/com/zanshin/desk/ApiWebSocketTest.kt` — 8 JVM-тестов
  URL/WebSocket/переподключения/отмены/OAuth-сессии.

Изменённые:

- `source/ZanshinDesk/app/src/main/java/com/zanshin/desk/Api.kt` — `HttpTransport.url()`
  (query), `HttpTransport.wsUrl()` (http/https вместо ws/wss), `BackendApi.updates()`
  (перехват не-cancellation ошибок сокета без отмены сессии).
- `source/ZanshinDesk/app/src/main/java/com/zanshin/desk/Computers.kt` — `observeUpdates()`
  не пробрасывает неожиданные `Exception` и сохраняет загруженный список.
- `source/ZanshinDesk/app/build.gradle.kts` — версия 0.6.1 / versionCode 7, JUnit 4 и
  OkHttp MockWebServer для тестов.
- `backend/Cargo.toml`, `backend/Cargo.lock`, `backend/src/{main,oauth,google}.rs` — только
  версия пакета/User-Agent 0.6.1; логика и API не менялись.
- `backend/README.md`, `.github/workflows/apk.yml` (шаг `testDebugUnitTest`),
  `.github/workflows/backend.yml`, `docker-compose.yml`, `README.md`.

### 0.6.0

Новые:

- `backend/src/oauth.rs` — провайдеры Яндекс ID и GitHub (PKCE, обмен кода, профиль)
- `backend/src/oauth_routes.rs` — start/callback/exchange, identities, unlink, providers
- `backend/src/email_auth.rs` — email OTP request/verify
- `backend/src/email_sender.rs` — `EmailSender`, SMTP-клиент, `UnavailableEmailSender`
- `backend/migrations/20261230000001_multi_provider_auth.sql`
- `backend/tests/multi_provider.rs`, `backend/tests/email_smtp.rs`
- `source/ZanshinDesk/app/src/main/java/com/zanshin/desk/AuthFlows.kt`

Изменённые:

- `backend/Cargo.toml`, `backend/Cargo.lock` (версия 0.6.0; `rustls`, `tokio-rustls`,
  `webpki-roots`; без `lettre`)
- `backend/src/{config,lib,main,models,security,validation,db,auth}.rs`
- `backend/.env.example`, `backend/README.md`
- `source/ZanshinDesk/app/build.gradle.kts` (0.6.0 / versionCode 6, `androidx.browser:browser`)
- `source/ZanshinDesk/app/src/main/AndroidManifest.xml` (`singleTask`, deep link)
- `source/ZanshinDesk/app/src/main/java/com/zanshin/desk/{Api,Auth,MainViewModel,MainActivity,Screens,Dialogs,Components,HomeContent}.kt`
- `.github/workflows/backend.yml`, `.github/workflows/apk.yml`
- `docker-compose.yml`, `README.md`

Не изменялись в 0.6.0: `host/`, `Background.kt`, `Computers.kt`, `Remote.kt`,
`backend/src/{devices,hosts,hub,maintenance,rate_limit,google,error}.rs`,
`backend/src/google.rs`, `backend/migrations/20261229000001_init.sql`.
