//! Тест ориентации ленты: последовательность кадров калибровки.
//!
//! Чистая математика без AppKit/HID, как у «Камина»: раскладка → шаги теста,
//! движок (`engine`) лишь показывает их по одному на панель.
//!
//! Фазы:
//! 1. LED 1..=5 белым по очереди (600 мс каждый, итого ~3 с) — показывает,
//!    где физическое начало ленты и куда она идёт дальше.
//! 2. Первый LED каждой стороны белым (800 мс) — сверка с раскладкой:
//!    лево = LED 1, верх = 1+left, право = 1+left+top, низ = …+right.
//!
//! Белый цвет инвариантен к перестановке каналов, а индекс в payload —
//! физический номер LED, поэтому тест не применяет калибровку
//! (`wire_order`/`reversed`): он показывает железо как есть.

use std::time::Duration;

use quiklight_core::color::Rgb;
use quiklight_core::sync::led_mapper::EdgeLayout;

/// Один шаг теста: зажечь LED с индексом 0-based и подержать его.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CalibrationStep {
    /// Индекс LED в порядке проводов, 0-based (protocol-нумерация — плюс 1).
    pub led_index: usize,
    /// Цвет подсветки шага.
    pub color: Rgb,
    /// Сколько держать шаг.
    pub hold: Duration,
}

/// Длительность шага фазы «первые пять LED».
pub const FIRST_LEDS_HOLD: Duration = Duration::from_millis(600);
/// Длительность шага фазы «начало каждой стороны».
pub const SIDE_HOLD: Duration = Duration::from_millis(800);

/// Шаги теста для раскладки: LED 1–5, затем первый LED каждой стороны
/// с ненулевой длиной. Пустая раскладка → пустой список.
pub fn steps(layout: &EdgeLayout) -> Vec<CalibrationStep> {
    let total = layout.total() as usize;
    if total == 0 {
        return Vec::new();
    }
    let white: Rgb = (255, 255, 255);
    let mut out = Vec::new();
    for i in 0..total.min(5) {
        out.push(CalibrationStep {
            led_index: i,
            color: white,
            hold: FIRST_LEDS_HOLD,
        });
    }
    for start in side_starts(layout) {
        out.push(CalibrationStep {
            led_index: start,
            color: white,
            hold: SIDE_HOLD,
        });
    }
    out
}

/// Индексы первых LED каждой стороны в порядке проводов:
/// лево → верх → право → низ, только стороны с длиной > 0.
pub fn side_starts(layout: &EdgeLayout) -> Vec<usize> {
    let mut out = Vec::new();
    let mut at = 0usize;
    for count in [layout.left, layout.top, layout.right, layout.bottom] {
        if count > 0 {
            out.push(at);
            at += count as usize;
        }
    }
    out
}

/// Payload шага: вся лента чёрная, кроме целевого LED.
// Как SC-payload (`[R,G,B, ...]`), адрес — индекс тройки, поэтому шаг
// работает при любом числе LED (RB setSectionLED ограничен адресом u8).
pub fn frame_payload(total: usize, step: &CalibrationStep) -> Vec<u8> {
    let mut payload = vec![0u8; total.saturating_mul(3)];
    if let Some(triple) = payload.get_mut(step.led_index * 3..step.led_index * 3 + 3) {
        triple.copy_from_slice(&[step.color.0, step.color.1, step.color.2]);
    }
    payload
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(left: u16, top: u16, right: u16, bottom: u16) -> EdgeLayout {
        EdgeLayout {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn steps_first_five_then_sides_without_bottom() {
        // Эталон 51 LED: 14/23/14, без низа.
        let s = steps(&layout(14, 23, 14, 0));
        let indices: Vec<usize> = s.iter().map(|st| st.led_index).collect();
        // Фаза 1: LED 1-5 (индексы 0..4). Фаза 2: начала сторон 0, 14, 37.
        assert_eq!(indices, vec![0, 1, 2, 3, 4, 0, 14, 37]);
        assert!(s[..5].iter().all(|st| st.hold == FIRST_LEDS_HOLD));
        assert!(s[5..].iter().all(|st| st.hold == SIDE_HOLD));
        assert!(s.iter().all(|st| st.color == (255, 255, 255)));
    }

    #[test]
    fn steps_include_bottom_when_present() {
        let s = steps(&layout(2, 3, 2, 4));
        let indices: Vec<usize> = s.iter().map(|st| st.led_index).collect();
        assert_eq!(indices, vec![0, 1, 2, 3, 4, 0, 2, 5, 7]);
    }

    #[test]
    fn steps_short_strip_and_empty() {
        // Меньше пяти LED: фаза 1 ограничена длиной ленты.
        let s = steps(&layout(1, 1, 1, 0));
        let indices: Vec<usize> = s.iter().map(|st| st.led_index).collect();
        assert_eq!(indices, vec![0, 1, 2, 0, 1, 2]);
        assert!(steps(&layout(0, 0, 0, 0)).is_empty());
        assert!(side_starts(&layout(0, 5, 0, 0)) == vec![0]);
    }

    #[test]
    fn frame_payload_lights_only_one_led() {
        let step = CalibrationStep {
            led_index: 2,
            color: (255, 255, 255),
            hold: SIDE_HOLD,
        };
        let payload = frame_payload(4, &step);
        assert_eq!(payload, vec![0, 0, 0, 0, 0, 0, 255, 255, 255, 0, 0, 0]);
        // Индекс за пределами ленты не паникует.
        let far = CalibrationStep {
            led_index: 99,
            ..step
        };
        assert_eq!(frame_payload(2, &far), vec![0u8; 6]);
    }
}
