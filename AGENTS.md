# Egoist Battery

Нативное Windows-приложение на **Rust + Direct2D / DirectWrite**. Модульная структура:
- `crates/battery-core`: чистые модели, парсеры протоколов (AirPods BLE, Logitech HID++, PlayStation, вендоры), конфиг и геометрия раскладки без зависимостей от ОС.
- `crates/battery-win`: Windows-драйверы (Win32 HID Overlapped I/O, Logitech HID++ с кэшем фич, WinRT BLE watcher + HFP fallback, Bluetooth PnP, DualSense/DualShock 4, WGI/XInput), автозапуск и логирование.
- `crates/battery-app`: нативный виджет в панели задач (`Shell_TrayWnd`), dark-glass hover-тултип и минималистичный flyout-попап в стиле Egoist.

## Команды

- Тесты ядра и рабочего пространства: `cargo test --workspace`
- Линтер: `cargo clippy --workspace --all-targets -- -D warnings`
- Проверка качества Rust (Deslop Please): `deslop-please --json`
- Релизная сборка: `cargo build --release --workspace`
- Локальная установка: `powershell -NoProfile -ExecutionPolicy Bypass -File ./scripts/Install.ps1`

## Правила работы с оборудованием

Аппаратные источники использовать только для чтения состояния:
- Для Logitech HID++ разрешены только GET-запросы имени, доступных фич и заряда; SET, сопряжение и изменение настроек запрещены.
- Не притворяться, что 10%-шаг (AirPods, DualSense) или кэшированный уровень из сна — точный живой 1%-замер; показывать честную метку источника и давности.
