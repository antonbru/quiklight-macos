# AGENTS.md — QuikLight (macOS)

Нативное menu bar приложение для USB LED-панели Robobloq QuikLight / Feelin Light Q1
(`1A86:FE07`). Rust workspace: `quiklight-core` (протокол, HID, захват экрана),
`quiklight-app` (AppKit через `objc2`), `hidprobe` (CLI-диагностика). Edition 2021;
статичные режимы — macOS 13+, screen sync — macOS 14+ (`SCScreenshotManager`).

## Карта документов

| Документ | Что там | Когда читать |
|---|---|---|
| `docs/PROTOCOL.md` | Канон протокола: RB/SC-кадры, action-коды, HID-передача, hex-векторы, подводные камни | Перед любой правкой `quiklight-core/src/{protocol,hid}` — целиком |
| `docs/ARCHITECTURE.md` | Крейты, модули, поток данных UI ↔ engine | Перед правкой структуры, добавлением режима/эффекта/настройки |
| `README.md` | Сборка, запуск, разрешение «Запись экрана», CLI | Пользовательские инструкции и troubleshooting |
| `docs/DECISIONS.md` | Журнал архитектурных решений (ADR) и открытые вопросы | Перед сменой стека или подхода |
| `docs/REFERENCES.md` | Внешние open-source реализации (SyncRGB и др.) | Справочник по логике, не источник истины |
| `docs/ICON_TZ.md` | ТЗ на иконки — **архив, выполнено** | Не обновлять |
| `.clinerules/CLINE.md` | Правила для Cline (фазы, история проекта) | Только при работе как Cline |

## Команды

```bash
./scripts/build_app.sh --release [--sign "Имя"]   # → target/release/QuikLight.app
./scripts/build_icons.sh                          # иконки menu bar из assets/icons/menubar.svg
open target/release/QuikLight.app                 # запускать бандл, не сырой бинарник
./scripts/release.sh --sign "QuikLight Dev"       # zip + latest.json + GitHub Release
cargo fmt --all
cargo clippy --workspace --all-targets            # должен быть чист
cargo test --workspace                            # юнит-тесты, железо не требуется
cargo test -p quiklight-core packet::             # один модуль
```

В `build_app.sh` режим — **первый** аргумент (`--release` / `--debug` /
`--skip-sign`, взаимоисключающие), `--sign` — вторым.

Железо (панель подключена, официальный SyncLight закрыт):

```bash
cargo run -p hidprobe -- info|color R G B|brightness N|off|effect T I|speed N
cargo run -p quiklight-core --example sync_probe   # проверка SC-канала
```

## Жёсткие инварианты

- HID — только **interface 0**; interface 1 (keyboard) молча игнорирует команды.
- Кадр пишется целиком: чанки одного кадра не перемежаются (сериализация через `&mut Device`).
- Выключение: `0x97` ×4 с интервалом 20 мс, затем чёрный `[1,0,0,0,254]`.
- LED нумеруются **с 1**, `254` = «до конца ленты».
- Скорость эффектов инвертируется: на устройство уходит `100 - slider`.
- Число LED берётся из `readDeviceInfo`; `DEFAULT_LED_COUNT = 63` — фолбэк, у панели
  владельца 51 LED (авто-раскладка — пропорции эталона 17/29/17, т.е. 14/23/14).
- Лицензия — MIT: файл `LICENSE` в корне и поле `license` в `[workspace.package]`
  (крейты наследуют через `license.workspace = true`).
- Версия — одна на всё: `[workspace.package]` в `Cargo.toml`; `build_app.sh`
  вписывает её в Info.plist, `release.sh` — в `latest.json`.
- Иконка menu bar — template (только чёрный + альфа): мастер
  `assets/icons/menubar.svg`, растры — только через `scripts/build_icons.sh`.
- Обновление ставится только из `.app`: до подмены проверяются sha256 из
  манифеста, `codesign` с пином Authority (текущий сертификат или релизный
  «QuikLight Dev»; ad-hoc staged отклоняется), `CFBundleIdentifier`, версия
  и `min_macos`/`LSMinimumSystemVersion` (fail-closed); устройство не трогается.
- Правка протокола = правка `docs/PROTOCOL.md` + hex-векторов в тестах.

## Куда добавлять код

- **Команда протокола** → `crates/quiklight-core/src/protocol/actions.rs` +
  типизированный билдер + тест с hex.
- **Программный эффект** → `crates/quiklight-app/src/effects/` + вариант
  `engine::Mode` (`crates/quiklight-app/src/engine.rs`) + пункт меню в
  `crates/quiklight-app/src/menu.rs`.
- **Настройка** → поле в `crates/quiklight-app/src/settings.rs` + контрол в
  `crates/quiklight-app/src/settings_window.rs` + проброс через
  `Command::SetSettings`.
- **Поле манифеста обновления** → `crates/quiklight-app/src/updater.rs`
  (разбор и валидация) + `scripts/release.sh` (запись в `latest.json`) +
  таблица в `docs/ARCHITECTURE.md`.
- Подробности — в `docs/ARCHITECTURE.md`, раздел «Как расширять».

## Правила

- Никаких тяжёлых зависимостей (Electron/Tauri/Flutter) и BLE/клавиатурных протоколов.
- Тесты inline (`#[cfg(test)] mod tests`), без железа; `cargo fmt` перед коммитом.
- Документация, комментарии и UI-строки — на русском.
- Не коммитить `target/`, `*.app`, `.reasonix/`.
- Если код расходится с `docs/PROTOCOL.md` — сначала проверь код (протокол верифицирован
  тремя реализациями), затем фиксируй расхождение в документации.

## Рабочий процесс (ветки и pull request)

Прямые коммиты в `main` запрещены — все изменения идут через ветку и PR:

1. **Создать ветку** от актуального `main`:
   `git switch main && git pull --ff-only && git switch -c <тип>/<короткое-описание>`
   (префиксы: `fix/`, `feat/`, `docs/`, `chore/`).
2. **Внести изменения и закоммитить** — логическими коммитами по смыслу;
   перед коммитом: `cargo fmt --all`, тесты и clippy должны быть чисты.
3. **Открыть pull request** в `main`: заголовок — суть изменения, тело —
   что и зачем сделано и как проверено (для правок протокола — hex-векторы
   и сверка с `docs/PROTOCOL.md`).
4. **Обсудить и отревьюить**: ревьюер проверяет diff и прогоны тестов;
   замечания исправляются коммитами в ту же ветку. Без ревью PR не сливать.
5. **Слить (merge) PR в `main`** — merge-коммитом после зелёного ревью.
6. **Удалить ветку** локально и на remote
   (`git push origin --delete <ветка>`, `git branch -d <ветка>` после
   подтягивания `main`) и убедиться, что дерево чисто.

## Подводные камни

- **ad-hoc подпись ломает TCC**: разрешение «Запись экрана» привязано к подписи
  (см. README и `scripts/build_app.sh`).
- Официальный SyncLight пишет в то же HID-устройство — закрывать его.
- Настройки не персистятся: живут в памяти процесса (`Settings` — `Copy`), файла нет.
- `hidprobe info` печатает `device_id`, `UUID`, число LED и прошивку — не «MAC».
