//! Окно настроек: контролы LED/раскладки/fps/гаммы/постобработки.
//!
//! Все контролы создаются один раз при первом открытии окна и затем
//! заполняются из текущих `Settings` (см. `app::open_settings`).

use objc2::rc::Retained;
use objc2::{sel, DefinedClass, MainThreadMarker, MainThreadOnly};

use objc2_app_kit::{
    NSBackingStoreType, NSButton, NSControlStateValueOff, NSControlStateValueOn, NSPopUpButton,
    NSSlider, NSStepper, NSTextField, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use quiklight_core::color::WireOrder;

use crate::app::AppDelegate;
use crate::ui::{checkbox, control_action, label, popup_row, slider_row, stepper_row};
/// Содержимое окна настроек (все контролы, заполняются при первом открытии).
pub(crate) struct SettingsPanel {
    pub(crate) window: Retained<NSWindow>,
    pub(crate) led_stepper: Retained<NSStepper>,
    pub(crate) led_field: Retained<NSTextField>,
    pub(crate) top_stepper: Retained<NSStepper>,
    pub(crate) top_field: Retained<NSTextField>,
    pub(crate) left_stepper: Retained<NSStepper>,
    pub(crate) left_field: Retained<NSTextField>,
    pub(crate) right_stepper: Retained<NSStepper>,
    pub(crate) right_field: Retained<NSTextField>,
    pub(crate) bottom_stepper: Retained<NSStepper>,
    pub(crate) bottom_field: Retained<NSTextField>,
    pub(crate) wire_order_popup: Retained<NSPopUpButton>,
    pub(crate) reversed_check: Retained<NSButton>,
    pub(crate) fps_slider: Retained<NSSlider>,
    pub(crate) fps_field: Retained<NSTextField>,
    pub(crate) gamma_slider: Retained<NSSlider>,
    pub(crate) gamma_field: Retained<NSTextField>,
    pub(crate) sat_slider: Retained<NSSlider>,
    pub(crate) sat_field: Retained<NSTextField>,
    pub(crate) smooth_check: Retained<NSButton>,
    pub(crate) lc_check: Retained<NSButton>,
    pub(crate) off_check: Retained<NSButton>,
}

impl AppDelegate {
    pub(crate) fn build_settings_panel(&self, mtm: MainThreadMarker) -> SettingsPanel {
        let content = NSView::new(mtm);
        content.setFrame(NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(400.0, 620.0),
        ));

        // Заголовок.
        content.addSubview(&label("Настройки QuikLight", 12.0, 586.0, 380.0, mtm));

        // Число LED (0 = авто — из устройства).
        content.addSubview(&label("Число LED (0 = авто)", 12.0, 554.0, 160.0, mtm));
        let (led_field, led_stepper) =
            stepper_row(&content, 1, 0.0, 0.0, 500.0, 160.0, 554.0, self, mtm);

        // Раскладка.
        content.addSubview(&label(
            "Раскладка (0 = авто 17/29/17)",
            12.0,
            520.0,
            300.0,
            mtm,
        ));
        let (top_field, top_stepper) =
            stepper_row(&content, 2, 29.0, 0.0, 200.0, 140.0, 488.0, self, mtm);
        let (left_field, left_stepper) =
            stepper_row(&content, 3, 17.0, 0.0, 200.0, 140.0, 456.0, self, mtm);
        let (right_field, right_stepper) =
            stepper_row(&content, 4, 17.0, 0.0, 200.0, 140.0, 424.0, self, mtm);
        let (bottom_field, bottom_stepper) =
            stepper_row(&content, 8, 0.0, 0.0, 200.0, 140.0, 392.0, self, mtm);
        // Пометки к степперам (над каждым рядом).
        for (title, y) in [
            ("Верх:", 488.0),
            ("Лево:", 456.0),
            ("Право:", 424.0),
            ("Низ:", 392.0),
        ] {
            content.addSubview(&label(title, 12.0, y + 4.0, 90.0, mtm));
        }

        // Калибровка ленты: порядок каналов, реверс и тест ориентации.
        content.addSubview(&label(
            "Калибровка ленты (тест: LED 1–5, затем стороны)",
            12.0,
            358.0,
            380.0,
            mtm,
        ));
        let wire_labels: Vec<&str> = WireOrder::ALL.iter().map(|o| o.label()).collect();
        let wire_order_popup = popup_row(&content, "Порядок каналов:", &wire_labels, 324.0, mtm);
        let reversed_check = checkbox(
            &content,
            "Реверс ленты (LED 1 с другого конца)",
            290.0,
            self,
            mtm,
        );

        let test_button = NSButton::new(mtm);
        test_button.setTitle(&NSString::from_str("Тест ориентации"));
        control_action(&test_button, self, sel!(runCalibrationTest:));
        test_button.setFrame(NSRect::new(
            NSPoint::new(12.0, 252.0),
            NSSize::new(178.0, 30.0),
        ));
        content.addSubview(&test_button);

        // FPS / гамма / насыщенность.
        let fps_row = slider_row(
            &content,
            5,
            "FPS (screen sync)",
            20.0,
            60.0,
            30.0,
            232.0,
            self,
            mtm,
        );
        let gamma_row = slider_row(&content, 6, "Гамма", 0.5, 2.5, 1.0, 198.0, self, mtm);
        let sat_row = slider_row(&content, 7, "Насыщенность", 0.0, 2.0, 1.0, 164.0, self, mtm);

        // Чекбоксы.
        let smooth_check = checkbox(&content, "Сглаживание кадров", 124.0, self, mtm);
        let lc_check = checkbox(&content, "Light compression", 94.0, self, mtm);
        let off_check = checkbox(&content, "Выключать LED при выходе", 64.0, self, mtm);

        // Кнопки.
        let apply = NSButton::new(mtm);
        apply.setTitle(&NSString::from_str("Применить и закрыть"));
        control_action(&apply, self, sel!(applySettings:));
        apply.setFrame(NSRect::new(
            NSPoint::new(210.0, 20.0),
            NSSize::new(178.0, 30.0),
        ));
        content.addSubview(&apply);

        let cancel = NSButton::new(mtm);
        cancel.setTitle(&NSString::from_str("Отмена"));
        control_action(&cancel, self, sel!(closeSettings:));
        cancel.setFrame(NSRect::new(
            NSPoint::new(12.0, 20.0),
            NSSize::new(178.0, 30.0),
        ));
        content.addSubview(&cancel);

        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(400.0, 620.0)),
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Miniaturizable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        window.setTitle(&NSString::from_str("Настройки QuikLight"));
        window.setContentView(Some(&content));
        // Окно держим сами в `SettingsPanel`; иначе закрытие крестиком
        // освобождает его, и повторное открытие падает на висячем указателе.
        unsafe { window.setReleasedWhenClosed(false) };

        SettingsPanel {
            window,
            led_stepper,
            led_field,
            top_stepper,
            top_field,
            left_stepper,
            left_field,
            right_stepper,
            right_field,
            bottom_stepper,
            bottom_field,
            wire_order_popup,
            reversed_check,
            fps_slider: fps_row.0,
            fps_field: fps_row.1,
            gamma_slider: gamma_row.0,
            gamma_field: gamma_row.1,
            sat_slider: sat_row.0,
            sat_field: sat_row.1,
            smooth_check,
            lc_check,
            off_check,
        }
    }

    /// Скрыть окно настроек.
    pub(crate) fn hide_settings_window(&self) {
        if let Some(panel) = self.ivars().settings_panel.borrow().as_ref() {
            panel.window.orderOut(None);
        }
    }

    /// Заполнить контролы текущими настройками (при открытии окна).
    pub(crate) fn refresh_settings_panel(&self, panel: &SettingsPanel) {
        let s = self.ivars().settings.get();
        panel.led_stepper.setDoubleValue(f64::from(s.led_count));
        panel.top_stepper.setDoubleValue(f64::from(s.layout.top));
        panel.left_stepper.setDoubleValue(f64::from(s.layout.left));
        panel
            .right_stepper
            .setDoubleValue(f64::from(s.layout.right));
        panel
            .bottom_stepper
            .setDoubleValue(f64::from(s.layout.bottom));
        panel
            .wire_order_popup
            .selectItemAtIndex(s.wire_order.index() as isize);
        panel.fps_slider.setDoubleValue(f64::from(s.fps));
        panel.gamma_slider.setDoubleValue(f64::from(s.gamma));
        panel.sat_slider.setDoubleValue(f64::from(s.saturation));
        panel.smooth_check.setState(if s.smoothing {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        panel.lc_check.setState(if s.light_compression {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        panel.reversed_check.setState(if s.reversed {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        panel.off_check.setState(if s.turn_off_on_exit {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        // Поля значений.
        panel
            .led_field
            .setStringValue(&NSString::from_str(&format!("{}", s.led_count)));
        panel
            .top_field
            .setStringValue(&NSString::from_str(&format!("{}", s.layout.top)));
        panel
            .left_field
            .setStringValue(&NSString::from_str(&format!("{}", s.layout.left)));
        panel
            .right_field
            .setStringValue(&NSString::from_str(&format!("{}", s.layout.right)));
        panel
            .bottom_field
            .setStringValue(&NSString::from_str(&format!("{}", s.layout.bottom)));
        panel
            .fps_field
            .setStringValue(&NSString::from_str(&format!("{}", s.fps)));
        panel
            .gamma_field
            .setStringValue(&NSString::from_str(&format!("{:.2}", s.gamma)));
        panel
            .sat_field
            .setStringValue(&NSString::from_str(&format!("{:.2}", s.saturation)));
    }
}
