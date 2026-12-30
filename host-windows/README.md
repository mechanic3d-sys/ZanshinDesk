# ZanshinDesk Host (Windows), 0.7.0

Привязка компьютера по одноразовому коду и статус «В сети» / «Не в сети».
Трансляции экрана, управления и передачи файлов нет.

## Сборка

Нужны Rust (stable, MSVC), Visual Studio Build Tools и WebView2 (есть в Windows 11).

    cd host-windows/src-tauri
    cargo install tauri-cli --version "^2" --locked
    cargo tauri build

Или скачайте артефакт `ZanshinDesk-Host-windows` из GitHub Actions.
После первой успешной сборки закоммитьте `Cargo.lock`.

## Как работает

- Вход на ПК: одноразовый код из Android. Пароль и OAuth на компьютере не нужны.
- Токен Host хранится в диспетчере учётных данных Windows.
- Адрес сервера: только `https://`; `http://` допускается для localhost.
- Присутствие: `/api/v1/host/ws`. Закрытие окна завершает Host, и ПК уходит в офлайн.
- Отвязка: `DELETE /api/v1/host/me` (новый endpoint в backend 0.7.0).
- Автозапуска и значка в трее пока нет.
