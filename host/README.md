# ZanshinDesk Host для Windows 0.7.0

Production-приложение для Windows (Rust + Tauri 2, WebView2) в `host/desktop/`:
привязка компьютера к аккаунту ZanshinDesk по одноразовому коду, отображение имени
компьютера и статуса «в сети», heartbeat через существующий WebSocket, переподключение
и отвязка. Сессия (адрес сервера, host-токен, ID и имя компьютера) хранится только в
**Windows Credential Manager** (через crate `keyring`, Windows native backend), не в
открытых файлах; токены не пишутся в логи. Удалённого доступа к экрану, ввода, передачи
файлов и других функций 0.7.0 нет.

## Состав

- `desktop/core/` — библиотека `zanshin-host-core`: протокол backend
  (`/api/v1/hosts/register`, `/api/v1/host/me`, `/api/v1/host/heartbeat`,
  `/api/v1/host/disconnect`, `/api/v1/host/ws`), HTTP/WS клиент, конечный автомат
  присутствия и хранилище сессии. 28 unit/integration-тестов, включая реальный
  WebSocket против локального mock-backend и roundtrip в Windows Credential Manager.
- `desktop/src-tauri/` — Tauri 2-оболочка: команды `get_status`, `pair`, `unpair`,
  события `host-status`, плагин `single-instance`, graceful `disconnect` при закрытии окна.
- `desktop/ui/` — интерфейс без npm-сборки (HTML/CSS/JS): тёмно-синий фон, сине-фиолетовые
  градиенты, Liquid Glass, экраны привязки, Online/Connecting/Reconnecting, ошибки хранилища,
  подтверждение отвязки.

## Сборка и проверка

```powershell
cd host/desktop/core
cargo fmt --check
cargo test

cd ../src-tauri
cargo fmt --check
cargo check
npx --yes @tauri-apps/cli@2 build
# NSIS-установщик: target/release/bundle/nsis/ZanshinDesk Host_0.7.0_x64-setup.exe
```

Требования: Rust stable (MSVC), Node.js (только для CLI-сборки Tauri), WebView2 Runtime
(в Windows 11 уже установлен). При первом запуске `tauri build` загружает NSIS-инструменты.

## Использование

1. Войдите в Android-приложение ZanshinDesk и нажмите «Добавить» — появится одноразовый
   код вида `K7M2-PQ9X` (действует 10 минут).
2. Запустите `ZanshinDesk Host`, укажите адрес сервера (по умолчанию
   `http://127.0.0.1:8080`), введите код, при желании измените имя компьютера и нажмите
   «Привязать компьютер».
3. После регистрации приложение подключится к `/api/v1/host/ws`, отправит heartbeat и
   покажет «В сети». Компьютер появится в списке устройств Android-приложения.
4. «Отвязать компьютер» вызывает `POST /api/v1/host/disconnect`, очищает локальную сессию
   и возвращает экран привязки. Закрытие окна корректно переводит компьютер в «Не в сети»,
   но сохраняет сессию для следующего запуска.
5. Если компьютер удалён из Android-приложения, сервер закрывает сокет и отклоняет токен:
   приложение очищает сессию и показывает «Компьютер отвязан от аккаунта».

---

# Диагностический Test Host CLI (`host/src/`)

> **Это НЕ production Windows Host и НЕ средство удалённого доступа.**
> Минимальный консольный клиент для проверки backend-контрактов: привязка по коду,
> heartbeat, статус Online/Offline и корректное отключение. Удалённого рабочего стола,
> видео, ввода и GUI здесь нет. Токен хранится в обычном JSON-файле (не для продакшена).

## Сборка

```bash
cd host
cargo build --release
# Windows: target\release\zanshin-test-host.exe
# Linux/macOS: target/release/zanshin-test-host
```

## Использование

1. Войдите в Android-приложение и нажмите «Добавить» — появится код вида `K7M2-PQ9X`
   (действует 10 минут, одноразовый).
2. Привяжите компьютер:

```bash
cargo run --release -- register \
  --server http://127.0.0.1:8080 \
  --code K7M2-PQ9X \
  --name "Домашний ПК"
# необязательно: --hostname MY-PC --token-file host-token.json
```

3. Запустите присутствие:

```bash
cargo run --release -- run --token-file host-token.json
# --ping-secs 3   — свой интервал ping (по умолчанию половина heartbeatIntervalSecs сервера)
# --once          — подтвердить подключение и выйти
```

В выводе появится `Online (computer ..., heartbeat interval 15s, offline after 45s).`
В Android-приложении компьютер станет «В сети». Нажмите `Ctrl+C` — клиент отправит
`POST /api/v1/host/disconnect` и компьютер станет «Не в сети». Если просто убить процесс,
соединение оборвётся и сервер переведёт компьютер в Offline по закрытию сокета; при
«зависшем» соединении без трафика это сделает sweeper через `HOST_OFFLINE_AFTER_SECS`.

4. Разовое отключение без запуска сокета:

```bash
cargo run --release -- disconnect --token-file host-token.json
```

`host-token.json` содержит bearer-токен Host. Не коммитьте его (файл в `.gitignore`).
При удалении компьютера в Android-приложении токен становится недействительным; для
повторной привязки получите новый код и выполните `register` (он перезапишет файл).

## Протокол

- `GET /api/v1/host/me` — проверка токена перед подключением (401 → токен отозван).
- `GET /api/v1/host/ws` (WebSocket, `Authorization: Bearer <hostToken>`):
  - сервер → `{"type":"connected","computerId","heartbeatIntervalSecs","offlineAfterSecs"}`;
  - сервер → `{"type":"ping","serverTime"}` каждые `heartbeatIntervalSecs`;
  - клиент → `{"type":"ping"}` периодически и в ответ на серверный ping;
  - сервер → `{"type":"pong","serverTime"}`.
- Обрыв сокета → переподключение с паузой 1→2→4→8→15 с; `--once` завершается после
  первого подтверждения.
- `POST /api/v1/host/disconnect` — штатное завершение (Offline).

Полное описание API и приёмов проверки — в [корневом README](../README.md).
