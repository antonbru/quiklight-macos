//! Делегат приложения: состояние UI, действия меню, применение событий потока.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, SyncSender};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};

use objc2_app_kit::{
    NSApplication, NSButton, NSControlStateValueOff, NSControlStateValueOn, NSMenuItem, NSSlider,
    NSStatusBar, NSStatusItem, NSStepper, NSSwitch, NSTextField, NSVariableStatusItemLength,
    NSWorkspace, NSWorkspaceDidWakeNotification, NSWorkspaceWillSleepNotification,
};
use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString, NSTimer};

use crate::engine::{Command, Mode, WorkerEvent};
use crate::menu::{PRESET_COLORS, TAG_EFFECT_FIREPLACE, TAG_MODE_STATIC, TAG_MODE_SYNC};
use crate::settings::Settings;
use crate::settings_window::SettingsPanel;
use crate::ui::{color_circle_image, confirm_alert, show_alert, status_icon};
use crate::updater::{self, UpdateEvent};
/// Кнопка-кружок пресета палитры: цвет (R, G, B) + кнопка.
pub(crate) type PresetButton = (u8, u8, u8, Retained<NSButton>);

/// Ивар-хранилище делегата приложения.
pub(crate) struct AppIvars {
    /// Канал команд в фоновый поток.
    pub(crate) cmd: RefCell<SyncSender<Command>>,
    /// Канал событий из фонового потока (опрашивается таймером).
    pub(crate) events: RefCell<Receiver<WorkerEvent>>,

    // Текущее состояние UI.
    pub(crate) power: Cell<bool>,
    pub(crate) mode: Cell<Mode>,
    pub(crate) brightness: Cell<u8>,
    pub(crate) color: Cell<(u8, u8, u8)>,
    pub(crate) settings: Cell<Settings>,
    pub(crate) device_connected: Cell<bool>,
    pub(crate) device_info: RefCell<Option<quiklight_core::hid::device_info::DeviceInfo>>,

    // Хэндлы UI (заполняются в `build_ui`).
    pub(crate) status_item: RefCell<Option<Retained<NSStatusItem>>>,
    pub(crate) power_switch: RefCell<Option<Retained<NSSwitch>>>,
    pub(crate) mode_items: RefCell<Vec<(Mode, Retained<NSMenuItem>)>>,
    pub(crate) effects_menu_item: RefCell<Option<Retained<NSMenuItem>>>,
    pub(crate) effect_items: RefCell<Vec<(u8, u8, Retained<NSMenuItem>)>>,
    pub(crate) fireplace_item: RefCell<Option<Retained<NSMenuItem>>>,
    pub(crate) preset_items: RefCell<Vec<PresetButton>>,
    /// Пресет, вокруг которого сейчас нарисовано кольцо (`None` — без кольца).
    pub(crate) preset_ring: Cell<Option<(u8, u8, u8)>>,
    /// Пункт меню со слайдером яркости (view пересоздаётся при каждом открытии меню).
    pub(crate) brightness_item: RefCell<Option<Retained<NSMenuItem>>>,
    /// Токен `NSActivity` против App Nap: `Some`, пока идёт стриминг кадров
    /// (питание + Sync/Камин). См. `sync_streaming_activity`.
    pub(crate) streaming_activity: RefCell<Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>>,
    pub(crate) settings_panel: RefCell<Option<SettingsPanel>>,

    // Обновление приложения.
    /// Клон канала событий для потоков проверки/загрузки обновления.
    pub(crate) updater_events: RefCell<SyncSender<WorkerEvent>>,
    /// Пункт меню «Проверить обновление…».
    pub(crate) check_update_item: RefCell<Option<Retained<NSMenuItem>>>,
    /// Скачанный и проверенный бандл, готовый к подмене.
    pub(crate) staged_update: RefCell<Option<PathBuf>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "QuikLightAppDelegate"]
    #[ivars = AppIvars]
    pub(crate) struct AppDelegate;

    impl AppDelegate {
        // ── таймер: опрос событий потока ──
        #[unsafe(method(tick:))]
        fn tick(&self, _timer: &NSTimer) {
            // Сначала сливаем канал в Vec под коротким borrow и отпускаем его:
            // обработка событий может снова брать events.borrow_mut()
            // (shutdown_and_terminate ждёт Exited) — удержание borrow через
            // apply_event приводило к панике «already borrowed».
            let events: Vec<WorkerEvent> = {
                let rx = self.ivars().events.borrow_mut();
                rx.try_iter().collect()
            };
            for event in events {
                self.apply_event(event);
            }
        }

        // ── открытие меню: свежий слайдер яркости на каждую сессию ──
        // Стоковый NSSlider в пункте меню может перманентно терять
        // mouse-tracking в долгоживущем процессе (переоткрытие не лечит,
        // лечит только рестарт); новый экземпляр view на каждое открытие
        // гарантирует живой трекинг.
        #[unsafe(method(menuWillOpenNotification:))]
        fn menu_will_open_notification(&self, _note: &AnyObject) {
            let mtm = MainThreadMarker::new().unwrap();
            self.refresh_brightness_slider(mtm);
        }

        // ── сон/пробуждение системы (NSWorkspace) ──
        #[unsafe(method(systemWillSleep:))]
        fn system_will_sleep(&self, _note: &AnyObject) {
            self.send(Command::SystemWillSleep);
        }

        #[unsafe(method(systemDidWake:))]
        fn system_did_wake(&self, _note: &AnyObject) {
            self.send(Command::SystemDidWake);
        }

        // ── действия меню ──
        #[unsafe(method(togglePower:))]
        fn toggle_power(&self, _sender: &AnyObject) {
            let on = !self.ivars().power.get();
            self.ivars().power.set(on);
            if on && self.ivars().mode.get() == Mode::Off {
                self.ivars().mode.set(Mode::Static);
            }
            // Порядок важен: сначала режим (движок ещё выключен — только
            // запоминает), затем питание — режим применится ровно один раз.
            if on {
                self.send(Command::SetMode(self.ivars().mode.get()));
                self.send(Command::SetPower(true));
            } else {
                self.send(Command::SetPower(false));
            }
            self.update_ui();
        }

        #[unsafe(method(setMode:))]
        fn set_mode(&self, sender: &AnyObject) {
            let Some(item) = sender.downcast_ref::<NSMenuItem>() else { return };
            let mode = match item.tag() {
                TAG_MODE_STATIC => Mode::Static,
                TAG_MODE_SYNC => Mode::Sync,
                _ => return,
            };
            self.ivars().mode.set(mode);
            self.ivars().power.set(true);
            // Режим — до питания: применится ровно один раз.
            self.send(Command::SetMode(mode));
            self.send(Command::SetPower(true));
            self.update_ui();
        }

        #[unsafe(method(setEffect:))]
        fn set_effect(&self, sender: &AnyObject) {
            let Some(item) = sender.downcast_ref::<NSMenuItem>() else { return };
            let tag = item.tag();
            // tag = tipo*100 + index (200..206 — динамика, 300..306 — звук);
            // 900 — свой эффект «Камин».
            let mode = if tag == TAG_EFFECT_FIREPLACE {
                Mode::Fireplace
            } else {
                let (tipo, index) = ((tag / 100) as u8, (tag % 100) as u8);
                Mode::Effects(tipo, index)
            };
            self.ivars().mode.set(mode);
            self.ivars().power.set(true);
            // Режим — до питания: применится ровно один раз.
            self.send(Command::SetMode(mode));
            self.send(Command::SetPower(true));
            self.update_ui();
        }

        #[unsafe(method(setPresetColor:))]
        fn set_preset_color(&self, sender: &AnyObject) {
            // Сендер — кнопка-кружок в строке палитры (тег = индекс пресета).
            let idx = if let Some(btn) = sender.downcast_ref::<NSButton>() {
                btn.tag()
            } else if let Some(item) = sender.downcast_ref::<NSMenuItem>() {
                item.tag()
            } else {
                return;
            };
            let Some(&(_, r, g, b)) = PRESET_COLORS.get(idx as usize) else { return };
            self.ivars().color.set((r, g, b));
            self.ivars().mode.set(Mode::Static);
            self.ivars().power.set(true);
            // Цвет и режим — до питания: статика применится один раз новым цветом.
            self.send(Command::SetColor { r, g, b });
            self.send(Command::SetMode(Mode::Static));
            self.send(Command::SetPower(true));
            self.update_ui();
        }

        #[unsafe(method(brightnessChanged:))]
        fn brightness_changed(&self, sender: &AnyObject) {
            let Some(slider) = sender.downcast_ref::<NSSlider>() else {
                return;
            };
            let v = slider.doubleValue().round().clamp(0.0, 100.0) as u8;
            self.ivars().brightness.set(v);
            self.send(Command::SetBrightness(v));
            // Меню не обновляем: ползунок уже показывает значение, а перерисовка
            // пунктов меню прямо во время перетаскивания сбивает tracking слайдера.
        }

        // ── окно настроек ──
        #[unsafe(method(openSettings:))]
        fn open_settings(&self, _sender: &AnyObject) {
            let mtm = MainThreadMarker::new().unwrap();
            if self.ivars().settings_panel.borrow().is_none() {
                let panel = self.build_settings_panel(mtm);
                *self.ivars().settings_panel.borrow_mut() = Some(panel);
            }
            let panel_ref = self.ivars().settings_panel.borrow();
            if let Some(panel) = panel_ref.as_ref() {
                self.refresh_settings_panel(panel);
                panel.window.makeKeyAndOrderFront(Some(self));
                panel.window.center();
                NSApplication::sharedApplication(mtm).activate();
            }
        }

        #[unsafe(method(applySettings:))]
        fn apply_settings(&self, _sender: &AnyObject) {
            // Borrow панели отпускаем до возможного модального алерта.
            let settings = {
                let panel_ref = self.ivars().settings_panel.borrow();
                let Some(panel) = panel_ref.as_ref() else { return };
                self.settings_from_panel(panel)
            };
            if !self.settings_layout_valid(&settings) {
                return;
            }
            self.ivars().settings.set(settings);
            self.send(Command::SetSettings(settings));
            self.hide_settings_window();
            self.update_ui();
        }

        #[unsafe(method(runCalibrationTest:))]
        fn run_calibration_test(&self, _sender: &AnyObject) {
            // Тест работает по значениям панели как они есть сейчас:
            // применяем их в движок, но окно не закрываем (калибровка —
            // итеративный процесс: выбрал → протестировал → подправил).
            let settings = {
                let panel_ref = self.ivars().settings_panel.borrow();
                let Some(panel) = panel_ref.as_ref() else { return };
                self.settings_from_panel(panel)
            };
            if !self.settings_layout_valid(&settings) {
                return;
            }
            self.ivars().settings.set(settings);
            self.send(Command::SetSettings(settings));
            self.send(Command::RunCalibrationTest);
        }

        #[unsafe(method(closeSettings:))]
        fn close_settings(&self, _sender: &AnyObject) {
            self.hide_settings_window();
        }

        // ── контролы настроек: степперы и слайдеры обновляют поля ──
        #[unsafe(method(stepperChanged:))]
        fn stepper_changed(&self, sender: &AnyObject) {
            let Some(stepper) = sender.downcast_ref::<NSStepper>() else { return };
            let panel_ref = self.ivars().settings_panel.borrow();
            let Some(panel) = panel_ref.as_ref() else { return };
            let value = stepper.doubleValue().round();
            let field: &NSTextField = match stepper.tag() {
                1 => &panel.led_field,
                2 => &panel.top_field,
                3 => &panel.left_field,
                4 => &panel.right_field,
                8 => &panel.bottom_field,
                _ => return,
            };
            field.setStringValue(&NSString::from_str(&format!("{value:.0}")));
        }

        #[unsafe(method(sliderChanged:))]
        fn slider_changed(&self, sender: &AnyObject) {
            let Some(slider) = sender.downcast_ref::<NSSlider>() else { return };
            let panel_ref = self.ivars().settings_panel.borrow();
            let Some(panel) = panel_ref.as_ref() else { return };
            let value = slider.doubleValue();
            let (field, text): (&NSTextField, String) = match slider.tag() {
                5 => (&panel.fps_field, format!("{:.0}", value)),
                6 => (&panel.gamma_field, format!("{value:.2}")),
                7 => (&panel.sat_field, format!("{value:.2}")),
                _ => return,
            };
            field.setStringValue(&NSString::from_str(&text));
        }

        // ── обновление приложения ──
        #[unsafe(method(checkForUpdates:))]
        fn check_for_updates(&self, _sender: &AnyObject) {
            if self.update_busy() {
                return;
            }
            // Обновляемся только из бандла: подменять запущенный бинарник
            // из target/ бессмысленно, а helper-скрипт ждёт именно .app.
            if let Err(message) = updater::current_app() {
                show_alert("QuikLight", &message);
                return;
            }
            self.set_update_item("Проверка обновлений…", false);
            updater::spawn_check(self.ivars().updater_events.borrow().clone());
        }

        // ── выход ──
        #[unsafe(method(quit:))]
        fn quit(&self, _sender: &AnyObject) {
            self.shutdown_and_terminate();
        }
    }
);

impl AppDelegate {
    /// Конструктор: аллокация + инициализация ivars.
    pub(crate) fn new(mtm: MainThreadMarker, ivars: AppIvars) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ivars);
        unsafe { msg_send![super(this), init] }
    }

    /// Отправить команду в фоновый поток.
    fn send(&self, cmd: Command) {
        let _ = self.ivars().cmd.borrow().send(cmd);
    }

    /// Собрать `Settings` из текущих контролов панели (общий путь для
    /// «Применить» и «Тест ориентации»: тест смотрит на значения попапа).
    fn settings_from_panel(&self, panel: &SettingsPanel) -> Settings {
        let led = panel.led_stepper.doubleValue().round().clamp(0.0, 500.0) as u16;
        let top = panel.top_stepper.doubleValue().round().clamp(0.0, 200.0) as u16;
        let left = panel.left_stepper.doubleValue().round().clamp(0.0, 200.0) as u16;
        let right = panel.right_stepper.doubleValue().round().clamp(0.0, 200.0) as u16;
        let bottom = panel.bottom_stepper.doubleValue().round().clamp(0.0, 200.0) as u16;
        let fps = panel.fps_slider.doubleValue().round().clamp(20.0, 60.0) as u8;
        let gamma = panel.gamma_slider.doubleValue().clamp(0.5, 2.5) as f32;
        let saturation = panel.sat_slider.doubleValue().clamp(0.0, 2.0) as f32;
        let smoothing = panel.smooth_check.state() == NSControlStateValueOn;
        let light_compression = panel.lc_check.state() == NSControlStateValueOn;
        let turn_off_on_exit = panel.off_check.state() == NSControlStateValueOn;
        let reversed = panel.reversed_check.state() == NSControlStateValueOn;
        let wire_order = quiklight_core::color::WireOrder::ALL
            .get(panel.wire_order_popup.indexOfSelectedItem().max(0) as usize)
            .copied()
            .unwrap_or_default();

        Settings {
            led_count: led,
            layout: quiklight_core::sync::led_mapper::EdgeLayout {
                top,
                left,
                right,
                bottom,
            },
            fps,
            gamma,
            saturation,
            smoothing,
            light_compression,
            turn_off_on_exit,
            wire_order,
            reversed,
        }
    }

    /// Ручная раскладка обязана сходиться с эффективным числом LED:
    /// иначе SC-кадр уйдёт не той длины и часть ленты молча погаснет.
    /// При невалидности показывает алерт и возвращает `false`.
    fn settings_layout_valid(&self, settings: &Settings) -> bool {
        let device_led = self
            .ivars()
            .device_info
            .borrow()
            .as_ref()
            .map(|i| u16::from(i.led_count));
        if settings.layout_matches_led_count(device_led) {
            return true;
        }
        show_alert(
            "QuikLight",
            &format!(
                "Сумма ручной раскладки ({}) не совпадает с числом LED ({}).\n\n\
                 Исправьте раскладку по краям или число LED.",
                settings.layout.total(),
                settings.led_count_effective(device_led)
            ),
        );
        false
    }

    /// Держать/отпустить `NSActivity` против App Nap по текущему состоянию UI:
    /// пока идёт стриминг кадров (Sync/Камин), macOS не должна троттлить
    /// таймеры и фоновый поток. Вызывается из `update_ui`, куда сходятся
    /// все смены питания и режима.
    fn sync_streaming_activity(&self) {
        let streaming = streaming_needed(self.ivars().power.get(), self.ivars().mode.get());
        let mut token = self.ivars().streaming_activity.borrow_mut();
        if streaming && token.is_none() {
            let reason = NSString::from_str("QuikLight: стриминг кадров на панель");
            *token = Some(
                NSProcessInfo::processInfo().beginActivityWithOptions_reason(
                    NSActivityOptions::UserInitiatedAllowingIdleSystemSleep
                        | NSActivityOptions::LatencyCritical,
                    &reason,
                ),
            );
        } else if !streaming {
            if let Some(active) = token.take() {
                let process_info = NSProcessInfo::processInfo();
                // SAFETY: токен получен от beginActivityWithOptions_reason выше.
                unsafe { process_info.endActivity(&active) };
            }
        }
    }

    // ── обновление приложения ──

    /// Титул и доступность пункта «Проверить обновление…».
    fn set_update_item(&self, title: &str, enabled: bool) {
        if let Some(item) = self.ivars().check_update_item.borrow().as_ref() {
            item.setTitle(&NSString::from_str(title));
            item.setEnabled(enabled);
        }
    }

    /// Идёт проверка или загрузка: пункт меню заблокирован.
    fn update_busy(&self) -> bool {
        self.ivars()
            .check_update_item
            .borrow()
            .as_ref()
            .map(|item| !item.isEnabled())
            .unwrap_or(false)
    }

    /// Обработать событие потока обновления.
    fn handle_update(&self, event: UpdateEvent) {
        match event {
            UpdateEvent::CheckFinished(Ok(Some(manifest))) => {
                self.set_update_item("Проверить обновление…", true);
                let message = format!(
                    "Доступна версия {} (у вас {}).\n\n\
                     Установить сейчас? Приложение перезапустится.",
                    manifest.version,
                    updater::current_version()
                );
                if confirm_alert("QuikLight", &message, "Скачать и установить", "Позже")
                {
                    self.set_update_item("Скачивание обновления…", false);
                    updater::spawn_download(manifest, self.ivars().updater_events.borrow().clone());
                }
            }
            UpdateEvent::CheckFinished(Ok(None)) => {
                self.set_update_item("Проверить обновление…", true);
                show_alert(
                    "QuikLight",
                    &format!("У вас последняя версия: {}.", updater::current_version()),
                );
            }
            UpdateEvent::CheckFinished(Err(message)) => {
                self.set_update_item("Проверить обновление…", true);
                show_alert(
                    "QuikLight",
                    &format!("Не удалось проверить обновления.\n\n{message}"),
                );
            }
            UpdateEvent::Progress { received } => {
                self.set_update_item(
                    &format!(
                        "Скачивание обновления… {:.1} МБ",
                        received as f64 / (1024.0 * 1024.0)
                    ),
                    false,
                );
            }
            UpdateEvent::Ready { version, staged } => {
                self.set_update_item("Проверить обновление…", true);
                *self.ivars().staged_update.borrow_mut() = Some(staged);
                let message = format!(
                    "Обновление {version} скачано и проверено.\n\n\
                     Перезапустить QuikLight сейчас?"
                );
                if confirm_alert("QuikLight", &message, "Перезапустить", "Позже")
                {
                    self.install_staged_update();
                }
            }
            UpdateEvent::Failed(message) => {
                self.set_update_item("Проверить обновление…", true);
                show_alert(
                    "QuikLight",
                    &format!("Не удалось подготовить обновление.\n\n{message}"),
                );
            }
        }
    }

    /// Подменить бандл скачанным и завершить приложение.
    fn install_staged_update(&self) {
        let Some(staged) = self.ivars().staged_update.borrow_mut().take() else {
            return;
        };
        match updater::install_and_relaunch(&staged) {
            Ok(()) => self.shutdown_and_terminate(),
            Err(message) => show_alert(
                "QuikLight",
                &format!("Не удалось установить обновление.\n\n{message}"),
            ),
        }
    }

    /// Погасить LED (если настроено), дождаться движка и завершить приложение.
    fn shutdown_and_terminate(&self) {
        self.send(Command::Quit);
        // Ждём ack «поток завершился»: он гасит LED (если включена опция).
        // Шаг движка может блокироваться захватом экрана (таймауты 5–10 с в
        // ScreenCapturer), поэтому ждём с запасом; по истечении всё равно
        // завершаемся, чтобы не зависнуть навсегда.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(12);
        while std::time::Instant::now() < deadline {
            {
                let events = self.ivars().events.borrow_mut();
                if events.try_iter().any(|e| matches!(e, WorkerEvent::Exited)) {
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let mtm = MainThreadMarker::new().unwrap();
        NSApplication::sharedApplication(mtm).terminate(Some(self));
    }

    /// Применить событие от потока.
    fn apply_event(&self, event: WorkerEvent) {
        match event {
            WorkerEvent::DeviceChanged { connected, info } => {
                self.ivars().device_connected.set(connected);
                *self.ivars().device_info.borrow_mut() = info;
                self.update_ui();
            }
            WorkerEvent::ModeChanged(mode) => {
                self.ivars().mode.set(mode);
                self.update_ui();
            }
            WorkerEvent::Error(message) => {
                show_alert("QuikLight", &message);
            }
            WorkerEvent::Update(event) => {
                self.handle_update(event);
            }
            WorkerEvent::Exited => {
                // Поток завершился (при выходе) — UI больше ничего не делает.
            }
        }
    }

    /// Обновить меню и статус-бар под текущее состояние.
    fn update_ui(&self) {
        let mtm = MainThreadMarker::new().unwrap();
        let power = self.ivars().power.get();

        // Иконка в menu bar: template-изображение (меняется под тему macOS),
        // при выключенной подсветке — полупрозрачная.
        if let Some(status) = self.ivars().status_item.borrow().clone() {
            if let Some(button) = status.button(mtm) {
                if let Some(icon) = status_icon() {
                    button.setImage(Some(&icon));
                    button.setTitle(&NSString::from_str(""));
                } else {
                    // Фолбэк без .app-бандла (cargo run): старый глиф.
                    let title = if power { "◉" } else { "○" };
                    button.setTitle(&NSString::from_str(title));
                }
                button.setAlphaValue(if power { 1.0 } else { 0.35 });
            }
        }

        // Переключатель подсветки.
        if let Some(sw) = self.ivars().power_switch.borrow().clone() {
            sw.setState(if power {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
        }

        // Радио-пункты режимов.
        let mode = self.ivars().mode.get();
        for (m, item) in self.ivars().mode_items.borrow().iter() {
            item.setState(if *m == mode {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
        }
        // Пункт «Эффекты» (родитель подменю) — радио-пункт той же группы.
        if let Some(item) = self.ivars().effects_menu_item.borrow().clone() {
            let on = matches!(mode, Mode::Effects(..) | Mode::Fireplace);
            item.setState(if on {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
        }
        // Радио-пункты эффектов.
        if let Mode::Effects(tipo, index) = mode {
            for (t, i, item) in self.ivars().effect_items.borrow().iter() {
                item.setState(if *t == tipo && *i == index {
                    NSControlStateValueOn
                } else {
                    NSControlStateValueOff
                });
            }
        } else {
            for (_, _, item) in self.ivars().effect_items.borrow().iter() {
                item.setState(NSControlStateValueOff);
            }
        }
        // Пункт «Камин» — своё место в той же группе радио-пунктов.
        if let Some(item) = self.ivars().fireplace_item.borrow().clone() {
            item.setState(if mode == Mode::Fireplace {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
        }

        // Палитра: кольцо вокруг текущего пресета (только в режиме статичного цвета).
        // Картинки перерисовываем только при смене выбранного пресета, чтобы не
        // трогать пункты открытого меню без нужды.
        let cur = self.ivars().color.get();
        let ring = (power && mode == Mode::Static).then_some(cur);
        if self.ivars().preset_ring.get() != ring {
            self.ivars().preset_ring.set(ring);
            for (r, g, b, btn) in self.ivars().preset_items.borrow().iter() {
                let on = ring == Some((*r, *g, *b));
                btn.setImage(Some(&color_circle_image(*r, *g, *b, 16.0, on)));
            }
        }

        self.sync_streaming_activity();
    }

    /// Построить menu bar: статус-пункт + меню.
    pub(crate) fn build_ui(&self, mtm: MainThreadMarker) {
        let status_item =
            NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        status_item.setMenu(Some(&self.build_menu(mtm)));
        *self.ivars().status_item.borrow_mut() = Some(status_item);
        // Пересоздавать слайдер яркости перед каждым показом меню.
        let center = objc2_foundation::NSNotificationCenter::defaultCenter();
        let name = NSString::from_str("NSMenuWillOpenNotification");
        unsafe {
            center.addObserver_selector_name_object(
                self,
                sel!(menuWillOpenNotification:),
                Some(&name),
                None,
            );
        }
        // Сон/пробуждение системы: движок ставит стриминг на паузу и при
        // пробуждении переоткрывает панель с перечтением числа LED.
        let workspace_center = NSWorkspace::sharedWorkspace().notificationCenter();
        unsafe {
            workspace_center.addObserver_selector_name_object(
                self,
                sel!(systemWillSleep:),
                Some(NSWorkspaceWillSleepNotification),
                None,
            );
            workspace_center.addObserver_selector_name_object(
                self,
                sel!(systemDidWake:),
                Some(NSWorkspaceDidWakeNotification),
                None,
            );
        }
        self.update_ui();
    }
}

/// Нужна ли защита от App Nap: только пока фоновый поток непрерывно шлёт
/// кадры (Sync/Камин при включённом питании). В статике и аппаратных
/// эффектах шлёт сама панель — периодической работы у приложения нет.
fn streaming_needed(power: bool, mode: Mode) -> bool {
    power && matches!(mode, Mode::Sync | Mode::Fireplace)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_nap_assertion_only_while_streaming() {
        for mode in [Mode::Sync, Mode::Fireplace] {
            assert!(streaming_needed(true, mode), "{mode:?} при питании");
            assert!(!streaming_needed(false, mode), "{mode:?} без питания");
        }
        for mode in [Mode::Off, Mode::Static, Mode::Effects(2, 0)] {
            assert!(!streaming_needed(true, mode), "{mode:?} не стримит");
            assert!(!streaming_needed(false, mode), "{mode:?} не стримит");
        }
    }
}
