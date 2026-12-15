//! Фоновый поток приложения QuikLight: владеет устройством (HID) и выполняет
//! режимы — выключено / статичный цвет / эффекты / screen sync.
//!
//! Общение с UI — через каналы: `Command` (из UI) и `WorkerEvent` (в UI).
//! Поток не трогает AppKit: только HID + ScreenCaptureKit + чистая логика.

use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};
use std::time::{Duration, Instant};

use hidapi::HidApi;
use quiklight_core::color::calibrate_payload;
use quiklight_core::hid::device::{Device, DeviceError};
use quiklight_core::hid::device_info::DeviceInfo;
use quiklight_core::protocol::actions::{
    read_device_info, set_brightness, set_led_effect, set_section_led, LED_END,
};
use quiklight_core::sync::color_extractor::ColorExtractor;
use quiklight_core::sync::screen_capturer::{CaptureError, ScreenCapturer};

use crate::settings::Settings;
use crate::updater::UpdateEvent;

/// Режим работы подсветки.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Подсветка выключена.
    Off,
    /// Статичный цвет (последний выбранный).
    Static,
    /// Встроенный эффект (tipo, index).
    Effects(u8, u8),
    /// Screen sync: цвета краёв экрана.
    Sync,
    /// Свой эффект «Камин»: резко мерцающее пламя по нижней части ленты.
    Fireplace,
}

/// Команда из UI в поток.
#[derive(Debug, Clone, Copy)]
pub enum Command {
    /// Включить/выключить подсветку.
    SetPower(bool),
    /// Переключить режим.
    SetMode(Mode),
    /// Задать статичный цвет.
    SetColor { r: u8, g: u8, b: u8 },
    /// Задать яркость 0..100.
    SetBrightness(u8),
    /// Обновить настройки.
    SetSettings(Settings),
    /// Запустить тест ориентации ленты (калибровка, см. `effects::calibration`).
    RunCalibrationTest,
    /// Система уходит в сон: движок встаёт на паузу (LED не гасим).
    SystemWillSleep,
    /// Система проснулась: переоткрыть устройство, перечитать число LED
    /// и повторно применить режим.
    SystemDidWake,
    /// Завершить работу (при выходе погасить LED, если настроено).
    Quit,
}

/// Событие из потока в UI.
#[derive(Debug, Clone)]
pub enum WorkerEvent {
    /// Устройство подключено/отключено (+ информация, если есть).
    DeviceChanged {
        connected: bool,
        info: Option<DeviceInfo>,
    },
    /// Режим изменился (подтверждение).
    ModeChanged(Mode),
    /// Ошибка (например, нет разрешения «Запись экрана»).
    Error(String),
    /// Событие проверки/установки обновления (см. `updater`).
    Update(UpdateEvent),
    /// Поток завершился (после погашения LED при выходе).
    Exited,
}

/// Запустить фоновый поток.
pub fn spawn(
    cmd_rx: Receiver<Command>,
    events_tx: SyncSender<WorkerEvent>,
) -> std::thread::JoinHandle<()> {
    let guard_tx = events_tx.clone();
    std::thread::Builder::new()
        .name("quiklight-worker".into())
        .spawn(move || {
            // Паника в run не должна оставлять UI с молча мёртвыми тумблерами:
            // в норме Exited шлёт сам run, при панике — гарантируем его здесь.
            let result =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(cmd_rx, events_tx)));
            if result.is_err() {
                let _ = guard_tx.send(WorkerEvent::Exited);
            }
        })
        .expect("не удалось запустить поток")
}

/// Состояние потока.
struct State {
    settings: Settings,
    mode: Mode,
    power: bool,
    brightness: u8,
    color: (u8, u8, u8),
    device: Option<Device>,
    /// Число LED, прочитанное с устройства (для авто-режима настроек).
    device_led: Option<u16>,
    /// Момент, раньше которого не пытаемся переподключиться (анти-спам 1 р/с).
    reconnect_at: Instant,
    /// Момент включения режима «Камин» — от него идёт время анимации пламени.
    fireplace_start: Instant,
    capturer: Option<ScreenCapturer>,
    extractor: ColorExtractor,
    /// Система спит: шаги стриминга и опрос USB пропущены до пробуждения.
    suspended: bool,
    /// Режим нужно повторно применить после (пере)подключения панели:
    /// ставится при потере устройства и при пробуждении, снимается
    /// после успешного применения (или если режим самодостаточен).
    reapply_pending: bool,
    /// Ошибка screen sync уже показана пользователю (не спамить).
    sync_error_reported: bool,
    /// Момент, раньше которого не повторяем захват после ошибки (бэкофф ~1 с).
    capture_retry_at: Instant,
    /// Идёт тест ориентации ленты; пока активен, обычные режимы молчат.
    calibration: Option<CalibrationTest>,
}

/// Состояние идущего теста ориентации.
struct CalibrationTest {
    steps: Vec<crate::effects::calibration::CalibrationStep>,
    /// Индекс следующего шага к показу.
    index: usize,
    /// Момент, когда текущий шаг можно сменить.
    deadline: Instant,
}

fn run(cmd_rx: Receiver<Command>, events_tx: SyncSender<WorkerEvent>) {
    let mut state = State {
        settings: Settings::default(),
        mode: Mode::Off,
        power: false,
        brightness: 100,
        color: (255, 255, 255),
        device: None,
        device_led: None,
        reconnect_at: Instant::now(),
        fireplace_start: Instant::now(),
        capturer: None,
        extractor: ColorExtractor::new(Settings::default().postprocess()),
        suspended: false,
        reapply_pending: false,
        sync_error_reported: false,
        capture_retry_at: Instant::now(),
        calibration: None,
    };

    // Первичная проверка устройства.
    report_device(&mut state, &events_tx);

    loop {
        let msg = match frame_interval(&state) {
            Some(interval) => cmd_rx.recv_timeout(interval),
            None => match cmd_rx.recv() {
                Ok(cmd) => Ok(cmd),
                Err(_) => Err(RecvTimeoutError::Disconnected),
            },
        };

        match msg {
            Ok(cmd) => {
                if !handle_command(&mut state, cmd, &events_tx) {
                    break; // Quit
                }
                maybe_reapply(&mut state, &events_tx);
            }
            Err(RecvTimeoutError::Timeout) => {
                // Пока система спит, ничего не делаем: после пробуждения
                // придёт SystemDidWake и всё восстановит явно.
                if state.suspended {
                    continue;
                }
                // Таймаут в непрерывных режимах = пора слать следующий кадр,
                // но только при включённой подсветке: иначе после «Подсветка:
                // Выкл» (turn_off_all) очередной кадр снова зажжёт LED —
                // выключение в режимах Screen sync / Камин не работало бы.
                if state.calibration.is_some() {
                    // Тест ориентации в приоритете: Sync/Камин не перебивают шаги.
                    calibration_step(&mut state, &events_tx);
                } else if state.power && matches!(state.mode, Mode::Sync | Mode::Fireplace) {
                    match state.mode {
                        Mode::Sync => sync_step(&mut state, &events_tx),
                        Mode::Fireplace => fireplace_step(&mut state, &events_tx),
                        _ => unreachable!(),
                    }
                } else if state.device.is_none() {
                    // В статичных режимах поток спит на recv; пробуждаемся раз
                    // в секунду (frame_interval) и проверяем, не подключилась
                    // ли панель, — внутри device_or_reconnect троттлинг 1 р/с.
                    let _ = device_or_reconnect(&mut state, &events_tx);
                }
                maybe_reapply(&mut state, &events_tx);
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    // Выход: гасим подсветку, если так настроено.
    if state.settings.turn_off_on_exit {
        if let Some(device) = state.device.as_mut() {
            let _ = device.turn_off_all();
        }
    }
    // Сообщаем UI, что поток завершился (UI ждёт это перед выходом).
    let _ = events_tx.send(WorkerEvent::Exited);
}

/// Интервал кадра для непрерывных режимов (Sync / Fireplace). В остальных
/// режимах — опрос наличия устройства раз в секунду (иначе поток блокируется
/// в recv и подключение панели замечается лишь на следующей команде).
fn frame_interval(state: &State) -> Option<Duration> {
    // Тест ориентации тикает по дедлайну текущего шага.
    if let Some(cal) = state.calibration.as_ref() {
        return Some(cal.deadline.saturating_duration_since(Instant::now()));
    }
    match state.mode {
        Mode::Sync => Some(Duration::from_millis(state.settings.frame_interval_ms())),
        // Камин рисуем ~30 fps — достаточно для плавного мерцания без нагрузки.
        Mode::Fireplace => Some(Duration::from_millis(33)),
        _ => Some(Duration::from_secs(1)),
    }
}

/// Обработать команду. Возвращает `false`, если поток должен завершиться.
fn handle_command(state: &mut State, cmd: Command, events_tx: &SyncSender<WorkerEvent>) -> bool {
    match cmd {
        Command::Quit => return false,
        Command::SetPower(on) => {
            state.calibration = None;
            // Применяем режим только на переходе выкл→вкл: UI может прислать
            // SetPower(true) повторно (уже включён) — дубли кадров не нужны.
            let was_on = state.power;
            state.power = on;
            if on {
                if !was_on {
                    state.reapply_pending = false;
                    apply_mode(state, events_tx);
                }
            } else {
                turn_off_and_report(state, events_tx);
            }
        }
        Command::SetMode(mode) => {
            state.calibration = None;
            state.mode = mode;
            if state.power {
                state.reapply_pending = false;
                apply_mode(state, events_tx);
            }
            let _ = events_tx.send(WorkerEvent::ModeChanged(mode));
        }
        Command::SetColor { r, g, b } => {
            state.calibration = None;
            state.color = (r, g, b);
            if state.power && state.mode == Mode::Static {
                state.reapply_pending = false;
                apply_static(state, events_tx);
            }
        }
        Command::SetBrightness(v) => {
            state.calibration = None;
            state.brightness = v.min(100);
            let brightness = state.brightness;
            let static_mode = state.power && state.mode == Mode::Static;
            if let Some(device) = device_or_reconnect(state, events_tx) {
                let id = device.next_session_id();
                // Пишем без ожидания ответа: ответ на 0x87 нам не нужен, а
                // write_with_response блокирует поток на 200–700 мс на каждый
                // тик слайдера (очередь команд растягивается, а при отсутствии
                // ответа — ложный device_lost и переподключение).
                if let Err(e) = device.write_frame(&set_brightness(id, brightness)) {
                    device_lost(state, events_tx, &e);
                }
            }
            // Панель применяет яркость только при следующем рендере кадра,
            // поэтому после изменения яркости перерисовываем статичный цвет —
            // иначе яркость «проявляется» лишь при следующей смене цвета.
            if static_mode {
                apply_static(state, events_tx);
            }
        }
        Command::SetSettings(s) => {
            state.calibration = None;
            state.settings = s.sanitized();
            state.extractor.set_config(state.settings.postprocess());
            // В sync режиме пересоздаём захватчик под новый fps не нужно —
            // интервал берётся из настроек каждый кадр. Применяем режим заново.
            if state.power && state.mode == Mode::Sync {
                sync_step(state, events_tx);
            }
        }
        Command::RunCalibrationTest => {
            start_calibration(state, events_tx);
        }
        Command::SystemWillSleep => {
            state.calibration = None;
            // Скоро система заморозится: захватчик экрана всё равно умрёт
            // при сне, сбрасываем заранее. LED не гасим — при пробуждении
            // режим применится заново (см. SystemDidWake).
            state.suspended = true;
            state.capturer = None;
        }
        Command::SystemDidWake => {
            on_system_wake(state, events_tx);
        }
    }
    true
}

/// Обработать пробуждение системы. Дубли уведомлений (didWake приходит
/// не один раз) отсекаются флагом: без предшествующего сна делать нечего.
fn on_system_wake(state: &mut State, events_tx: &SyncSender<WorkerEvent>) {
    if !should_handle_wake(state.suspended) {
        return;
    }
    state.suspended = false;
    // Хэндл HID после сна — протухший: USB мог переинициализироваться,
    // а панель — сброситься. Открываем заново и перечитываем DeviceInfo,
    // иначе авто-раскладка навсегда останется на старом/фолбэкном числе LED.
    state.device = None;
    state.device_led = None;
    state.reconnect_at = Instant::now();
    state.capture_retry_at = Instant::now();
    state.sync_error_reported = false;
    state.capturer = None;
    // История сглаживания цветов — до сна, для первого кадра после пробуждения не нужна.
    state.extractor = ColorExtractor::new(state.settings.postprocess());
    if state.power && state.mode == Mode::Fireplace {
        state.fireplace_start = Instant::now();
    }
    state.reapply_pending = true;
    report_device(state, events_tx);
}

/// Пробуждение обрабатываем только после предшествующего сна.
fn should_handle_wake(suspended: bool) -> bool {
    suspended
}

/// Что делать с отложенным повторным применением режима.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingAction {
    /// Ждать: система спит или устройство ещё не переподключилось.
    Wait,
    /// Применить режим сейчас (Static/Effects после reconnect/wake).
    Apply,
    /// Сбросить: режим сам оживёт со стриминга (Sync/Камин) или выключен.
    Clear,
}

fn pending_action(
    power: bool,
    mode: Mode,
    suspended: bool,
    has_device: bool,
    pending: bool,
) -> PendingAction {
    if !pending {
        return PendingAction::Clear;
    }
    if suspended || !has_device {
        return PendingAction::Wait;
    }
    match (power, mode) {
        (true, Mode::Static) | (true, Mode::Effects(..)) => PendingAction::Apply,
        _ => PendingAction::Clear,
    }
}

/// Если панель (пере)подключилась и режим отложен — применить его:
/// статичный цвет и аппаратный эффект панель сама не восстановит,
/// а Sync/Камин и так пошлют следующий кадр по тику.
fn maybe_reapply(state: &mut State, events_tx: &SyncSender<WorkerEvent>) {
    // Во время теста ориентации отложенное применение режима не должно
    // перебивать его кадры (pending снимется/применится на финише теста).
    if state.calibration.is_some() {
        return;
    }
    match pending_action(
        state.power,
        state.mode,
        state.suspended,
        state.device.is_some(),
        state.reapply_pending,
    ) {
        PendingAction::Wait => {}
        PendingAction::Clear => state.reapply_pending = false,
        PendingAction::Apply => {
            state.reapply_pending = false;
            apply_mode(state, events_tx);
        }
    }
}

/// Применить текущий режим к устройству.
fn apply_mode(state: &mut State, events_tx: &SyncSender<WorkerEvent>) {
    match state.mode {
        Mode::Off => {}
        Mode::Static => apply_static(state, events_tx),
        Mode::Effects(tipo, index) => {
            if let Some(device) = device_or_reconnect(state, events_tx) {
                let id = device.next_session_id();
                let frame = set_led_effect(id, tipo, index);
                if let Err(e) = device.write_with_response(&frame) {
                    device_lost(state, events_tx, &e);
                }
            }
        }
        Mode::Sync => {
            // Захватчик создаётся при первом кадре (нужно разрешение экрана).
        }
        Mode::Fireplace => {
            // Перезапускаем анимацию с нуля; первый кадр придёт по таймеру.
            state.fireplace_start = Instant::now();
        }
    }
}

fn apply_static(state: &mut State, events_tx: &SyncSender<WorkerEvent>) {
    // Та же калибровка распиновки, что и у screen sync: иначе пресет
    // «красный» на GRB-панели светился бы зелёным (реверс на равномерном
    // цвете всей ленты не виден и не применяется).
    let (r, g, b) = state.settings.wire_order.apply(state.color);
    if let Some(device) = device_or_reconnect(state, events_tx) {
        let id = device.next_session_id();
        let frame = set_section_led(id, &[(1, r, g, b, LED_END)]);
        if let Err(e) = device.write_frame(&frame) {
            device_lost(state, events_tx, &e);
        }
    }
}

fn turn_off_and_report(state: &mut State, events_tx: &SyncSender<WorkerEvent>) {
    if let Some(device) = state.device.as_mut() {
        if let Err(e) = device.turn_off_all() {
            state.device = None;
            let _ = events_tx.send(WorkerEvent::DeviceChanged {
                connected: false,
                info: None,
            });
            let _ = events_tx.send(WorkerEvent::Error(format!("Устройство отключилось: {e}")));
        }
    }
}

/// Открыть устройство, если ещё не открыто; при успешном переподключении
/// сообщить в UI (анти-спам: попытки не чаще раза в секунду).
fn device_or_reconnect<'a>(
    state: &'a mut State,
    events_tx: &SyncSender<WorkerEvent>,
) -> Option<&'a mut Device> {
    if state.device.is_none() {
        if Instant::now() < state.reconnect_at {
            return None;
        }
        state.reconnect_at = Instant::now() + Duration::from_secs(1);
        let api = HidApi::new().ok()?;
        let device = match Device::open_first(&api) {
            Ok(device) => device,
            Err(_) => return None,
        };
        state.device = Some(device);

        // Свежеподключённая панель: перечитываем DeviceInfo (число LED может
        // отличаться, если панель заменили) и возвращаем яркость — иначе
        // после переподключения панель жила бы со старыми параметрами.
        let mut refreshed: Option<Option<DeviceInfo>> = None;
        let mut lost: Option<DeviceError> = None;
        if let Some(dev) = state.device.as_mut() {
            let info = read_device_info_of(dev);
            let id = dev.next_session_id();
            if let Err(e) = dev.write_frame(&set_brightness(id, state.brightness)) {
                lost = Some(e);
            }
            refreshed = Some(info);
        }
        if let Some(e) = lost {
            device_lost(state, events_tx, &e);
            return None;
        }
        if let Some(info) = refreshed {
            state.device_led = info.as_ref().map(|i| u16::from(i.led_count));
            let _ = events_tx.send(WorkerEvent::DeviceChanged {
                connected: true,
                info,
            });
        }
    }
    state.device.as_mut()
}

/// Прочитать DeviceInfo с уже открытого устройства (None при любой ошибке).
fn read_device_info_of(device: &mut Device) -> Option<DeviceInfo> {
    let id = device.next_session_id();
    device
        .write_with_response(&read_device_info(id))
        .ok()
        .and_then(|raw| Device::parse_rb_response(&raw).ok())
        .and_then(|frame| quiklight_core::hid::device_info::parse_device_info(&frame))
}

/// Устройство перестало отвечать: закрыть дескриптор и сообщить в UI.
fn device_lost(state: &mut State, events_tx: &SyncSender<WorkerEvent>, error: &DeviceError) {
    state.device = None;
    // После переподключения режим применится заново (maybe_reapply).
    state.reapply_pending = true;
    let _ = events_tx.send(WorkerEvent::DeviceChanged {
        connected: false,
        info: None,
    });
    let _ = events_tx.send(WorkerEvent::Error(format!(
        "Устройство отключилось: {error}"
    )));
}

/// Прочитать информацию об устройстве и сообщить о подключении.
fn report_device(state: &mut State, events_tx: &SyncSender<WorkerEvent>) {
    match device_or_reconnect(state, events_tx) {
        Some(device) => {
            let info = read_device_info_of(device);
            // Запоминаем фактическое число LED — для авто-раскладки screen sync.
            state.device_led = info.as_ref().map(|i| u16::from(i.led_count));
            let _ = events_tx.send(WorkerEvent::DeviceChanged {
                connected: true,
                info,
            });
        }
        None => {
            let _ = events_tx.send(WorkerEvent::DeviceChanged {
                connected: false,
                info: None,
            });
        }
    }
}

/// Сообщение об ошибке screen sync. К ошибкам ScreenCaptureKit (обычно это
/// разрешение «Запись экрана») добавляем конкретные шаги — иначе пользователь
/// видит только код ошибки и не понимает, что делать.
fn sync_error_message(prefix: &str, e: &CaptureError) -> String {
    let hint = match e {
        CaptureError::ScreenCapture(_) => "\n\nРазрешение «Запись экрана» не подхватилось:\n\
            • Системные настройки → Конфиденциальность и безопасность → «Запись экрана и системного звука» (macOS 14: «Запись экрана»);\n\
            • включён должен быть именно QuikLight — удалите старые записи QuikLight и включите заново;\n\
            • полностью закройте приложение (Cmd+Q) и запустите снова — разрешение применяется только к новому процессу;\n\
            • запускайте собранный QuikLight.app (open), а не бинарник из target/;\n\
            • после пересборки (cargo build / build_app.sh) разрешение нужно выдавать заново: ad-hoc подпись меняет «личность» приложения, и macOS считает его новым."
            .to_string(),
        _ => String::new(),
    };
    format!("{prefix}: {e}{hint}")
}

/// Один шаг screen sync: захват → извлечение цветов → отправка SC-кадра.
fn sync_step(state: &mut State, events_tx: &SyncSender<WorkerEvent>) {
    // Бэкофф после ошибок захвата: не долбить ScreenCaptureKit каждый тик.
    if Instant::now() < state.capture_retry_at {
        return;
    }
    // Панель отключена — кадр захватывать нечего гонять впустую.
    if device_or_reconnect(state, events_tx).is_none() {
        return;
    }

    // Захватчик создаётся лениво — ScreenCaptureKit может требовать разрешение.
    if state.capturer.is_none() {
        match ScreenCapturer::new() {
            Ok(capturer) => {
                state.capturer = Some(capturer);
                state.sync_error_reported = false;
            }
            Err(e) => {
                state.capture_retry_at = Instant::now() + Duration::from_secs(1);
                if !state.sync_error_reported {
                    state.sync_error_reported = true;
                    let _ = events_tx.send(WorkerEvent::Error(sync_error_message(
                        "Screen sync недоступен",
                        &e,
                    )));
                }
                return;
            }
        }
    }

    let Some(capturer) = state.capturer.as_ref() else {
        return;
    };
    let frame = match capturer.capture_frame() {
        Ok(frame) => frame,
        Err(e) => {
            // Захватчик мог привязаться к отключённому дисплею — сбрасываем
            // его, следующая попытка создаст новый, и ставим бэкофф.
            state.capturer = None;
            state.capture_retry_at = Instant::now() + Duration::from_secs(1);
            if !state.sync_error_reported {
                state.sync_error_reported = true;
                let _ = events_tx.send(WorkerEvent::Error(sync_error_message(
                    "Ошибка захвата экрана",
                    &e,
                )));
            }
            return;
        }
    };
    state.sync_error_reported = false;

    let layout = state.settings.layout_effective(state.device_led);
    let colors =
        state
            .extractor
            .extract(&frame.data, frame.pitch, frame.width, frame.height, &layout);

    // SC-кадр: action 128, payload — цвета RGB подряд.
    let mut payload = Vec::with_capacity(colors.len() * 3);
    for (r, g, b) in colors {
        payload.extend_from_slice(&[r, g, b]);
    }

    if let Some(device) = device_or_reconnect(state, events_tx) {
        if let Err(e) = device.send_screen_sync(&payload) {
            device_lost(state, events_tx, &e);
        }
    }
}

/// Один шаг «камина»: сгенерировать пламя по ленте и отправить SC-кадр.
///
/// Пламя живёт у нижней части ленты (нижние углы и нижняя половина боковых
/// краёв): ядро — ярко-оранжевое, к верху переходит в красный и гаснет.
/// Мерцание — резкие скачки (несколько раз в секунду) с общей «групповой»
/// составляющей: соседние LED вспыхивают и гаснут языками, как живой огонь.
fn fireplace_step(state: &mut State, events_tx: &SyncSender<WorkerEvent>) {
    let layout = state.settings.layout_effective(state.device_led);
    if layout.total() == 0 {
        return;
    }
    let t = state.fireplace_start.elapsed().as_secs_f64();
    let raw = crate::effects::fireplace::payload(&layout, t);
    // Распиновка та же, что у screen sync: перестановка каналов + реверс.
    let payload = calibrate_payload(&raw, state.settings.wire_order, state.settings.reversed);

    if let Some(device) = device_or_reconnect(state, events_tx) {
        if let Err(e) = device.send_screen_sync(&payload) {
            device_lost(state, events_tx, &e);
        }
    }
}

/// Запустить тест ориентации по текущей эффективной раскладке и отправить
/// первый шаг сразу (дальше — по таймауту в `run`).
fn start_calibration(state: &mut State, events_tx: &SyncSender<WorkerEvent>) {
    // Сначала устройство: свежеоткрытая панель обновит `device_led`, и авто-
    // раскладка не уедет на фолбэк DEFAULT_LED_COUNT.
    if device_or_reconnect(state, events_tx).is_none() {
        let _ = events_tx.send(WorkerEvent::Error(
            "Тест ориентации недоступен: панель не подключена.".to_string(),
        ));
        return;
    }
    let layout = state.settings.layout_effective(state.device_led);
    let steps = crate::effects::calibration::steps(&layout);
    if steps.is_empty() {
        let _ = events_tx.send(WorkerEvent::Error(
            "Тест ориентации недоступен: раскладка ленты пуста (0 LED).".to_string(),
        ));
        return;
    }
    state.reapply_pending = false;
    state.calibration = Some(CalibrationTest {
        steps,
        index: 0,
        deadline: Instant::now(),
    });
    calibration_step(state, events_tx);
}

/// Один шаг теста ориентации: показать очередной LED, если его время пришло.
/// По завершении восстановить прежний режим (или погасить ленту, если
/// подсветка была выключена).
fn calibration_step(state: &mut State, events_tx: &SyncSender<WorkerEvent>) {
    let Some(cal) = state.calibration.as_ref() else {
        return;
    };
    if Instant::now() < cal.deadline {
        return;
    }
    if cal.index >= cal.steps.len() {
        finish_calibration(state, events_tx);
        return;
    }
    let step = cal.steps[cal.index];
    // RB-секции, а не SC-payload: шаг не зависит от известного числа LED
    // (SC-кадр чужой длины панель отбрасывает целиком — см. calibration.rs).
    let groups = crate::effects::calibration::section_groups(&step);

    // `Err(None)` — устройства нет (переподключение в троттлинге/нет панели),
    // `Err(Some(e))` — запись упала. Borrow устройства отпускаем до `device_lost`.
    let sent: Result<(), Option<DeviceError>> =
        if let Some(device) = device_or_reconnect(state, events_tx) {
            let id = device.next_session_id();
            let frame = set_section_led(id, &groups);
            device.write_frame(&frame).map_err(Some)
        } else {
            Err(None)
        };
    match sent {
        Err(None) => {
            state.calibration = None;
            let _ = events_tx.send(WorkerEvent::Error(
                "Тест ориентации прерван: панель отключилась.".to_string(),
            ));
            return;
        }
        Err(Some(e)) => {
            state.calibration = None;
            device_lost(state, events_tx, &e);
            return;
        }
        Ok(()) => {}
    }
    if let Some(cal) = state.calibration.as_mut() {
        cal.index += 1;
        cal.deadline = Instant::now() + step.hold;
    }
}

/// Завершить тест: вернуть прежний режим, а если подсветка выключена
/// (тест запускали из настроек) — погасить ленту, чтобы маркер не остался.
fn finish_calibration(state: &mut State, events_tx: &SyncSender<WorkerEvent>) {
    state.calibration = None;
    state.reapply_pending = false;
    if state.power && state.mode != Mode::Off {
        apply_mode(state, events_tx);
        return;
    }
    let mut off_error: Option<DeviceError> = None;
    if let Some(device) = state.device.as_mut() {
        if let Err(e) = device.turn_off_all() {
            off_error = Some(e);
        }
    }
    if let Some(e) = off_error {
        device_lost(state, events_tx, &e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_handled_only_after_sleep() {
        assert!(should_handle_wake(true));
        // Дубли уведомлений о пробуждении отсекаются: второй didWake подряд
        // приходит, когда система уже не спит.
        assert!(!should_handle_wake(false));
    }

    #[test]
    fn pending_reapply_applies_static_and_effects() {
        for mode in [Mode::Static, Mode::Effects(2, 0)] {
            assert_eq!(
                pending_action(true, mode, false, true, true),
                PendingAction::Apply,
                "{mode:?} должен применяться заново после reconnect/wake"
            );
        }
    }

    #[test]
    fn pending_reapply_clears_for_streaming_and_off() {
        // Sync/Камин оживут сами со следующего кадра, Off применять нечего.
        for (power, mode) in [
            (true, Mode::Sync),
            (true, Mode::Fireplace),
            (false, Mode::Static),
            (false, Mode::Off),
            (true, Mode::Off),
        ] {
            assert_eq!(
                pending_action(power, mode, false, true, true),
                PendingAction::Clear,
                "power={power} mode={mode:?}"
            );
        }
        assert_eq!(
            pending_action(true, Mode::Static, false, true, false),
            PendingAction::Clear
        );
    }

    #[test]
    fn pending_reapply_waits_for_device_and_wake() {
        // Устройства ещё нет (USB не вернулся после сна) — ждём поллинг.
        assert_eq!(
            pending_action(true, Mode::Static, false, false, true),
            PendingAction::Wait
        );
        // Система ещё спит — не применяем.
        assert_eq!(
            pending_action(true, Mode::Static, true, true, true),
            PendingAction::Wait
        );
    }
}
