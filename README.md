# Egoist Battery

Минималистичный нативный монитор заряда беспроводных устройств для Windows 10 и Windows 11, написанный на **Rust** (`Win32 + Direct2D + DirectWrite`).

[![Windows build](https://github.com/egoist-ai1/egoist-battery/actions/workflows/build.yml/badge.svg)](https://github.com/egoist-ai1/egoist-battery/actions/workflows/build.yml)

## Возможности

- **Виджет в панели задач:** компактно отображает заряд ваших устройств прямо слева от системного трея с векторными иконками, цветовой индикацией (лайм при зарядке, красный при ≤ 15%) и автоматической подстройкой под тему и DPI.
- **Умный ховер-тултип:** заменяет стандартную обрезающуюся подсказку Windows на аккуратную dark-glass карточку, которая всегда удерживается в границах экрана.
- **Минималистичное меню по клику:** вся информация сразу на одном экране — уровень заряда, шкала, напряжение (`мВ`), транспорт, свежесть показаний, переключение видимости в 1 клик, режим **Панель задач / Трей** и **Автозапуск**.
- **Поддержка AirPods и Beats без потери данных о кейсе:** фоновый WinRT BLE-сканер декодирует отдельные заряды **Л / П / Кейс**, хранит закрытый кейс до 60 минут с честной пометкой давности и автоматически страхуется через Windows HFP.
- **Широкая поддержка периферии:**
  - **Logitech HID++ 1.0/2.0** (Lightspeed, Bolt, Unifying, USB/BT, гарнитуры) с кэшем фич, дочитыванием `мВ` (`0x1001`) и сохранением показаний во время сна мыши;
  - **BLE GATT Battery Service (`0x180F` / `0x2A19`)** — прямое чтение точного 1%-заряда у подключённых Bluetooth LE устройств (с бережным 60-секундным циклом некэшируемого опроса);
  - **Apple AirPods / Beats** (`Passive` BLE Proximity push + HFP) с мгновенным определением смены Л↔П, открытия кейса и сохранением кэша кейса при ротации BLE-адреса (аппаратный шаг Apple BLE на Windows 11 — 10%, маркируется честно);
  - **Sony DualSense / DualSense Edge / DualShock 4** (USB и Bluetooth) и **Sony INZONE H9 II / H5**;
  - **Razer, SteelSeries, Corsair, HyperX, Kysona / ATK / VXE / Pulsar / Hitscan / G-Wolves, LAMZU, Rongyuan (Attack Shark / Ajazz), AULA (F75/F87/F99), Keychron** (+ опциональный мост к `headsetcontrol.exe`, если он лежит рядом);
  - **Xbox** (`Windows.Gaming.Input` и `XInput`) и стандартные Bluetooth / HID Battery устройства.
- **Честная точность:** ступенчатые источники (шаг 10% у AirPods/DualSense или оценка по напряжению) честно помечаются в карточке, без подмены точности. Настройки оборудования не изменяются (только чтение).

## Быстрая установка

Скачайте или соберите `EgoistBattery.exe` и установите для текущего пользователя (права администратора не нужны):

```powershell
cargo build --release --workspace
powershell -NoProfile -ExecutionPolicy Bypass -File ./scripts/Install.ps1
```

Программа установится в `%LOCALAPPDATA%\Programs\EgoistBattery`, добавит ярлык в меню «Пуск» и пропишется в автозапуск текущего пользователя. Настройки и лог хранятся в `%LOCALAPPDATA%\EgoistBattery`.

Для удаления используйте `Uninstall.ps1` из папки установки или списка установленных приложений Windows.

## Команды CLI и разработка

```powershell
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo build --release --workspace

# Проверка подключённых устройств в терминале:
.\target\release\EgoistBattery.exe --list
.\target\release\EgoistBattery.exe --dump
.\target\release\EgoistBattery.exe --quit
```
