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
//! Белый цвет инвариантен к перестановке каналов, а адрес шага — физический
//! номер LED, поэтому тест не применяет калибровку (`wire_order`/`reversed`):
//! он показывает железо как есть.
//!
//! Кадры теста — RB `setSectionLED` (вся лента чёрным + один LED), а не
//! SC-payload: RB не зависит от известного числа LED. Важно, когда
//! `readDeviceInfo` не ответил и эффективная раскладка уехала на фолбэк
//! (63 LED): SC-кадр чужой длины панель отбрасывает целиком (проверено на
//! железе, QUIK-6), а секции по номерам работают при любом числе LED.
//! Адрес в протоколе — `u8`, а 254 = «до конца ленты», поэтому шаги
//! ограничиваются LED 1..=254.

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

/// Последний 0-based индекс LED, адресуемый RB-секцией: номер LED — `u8`,
/// а 254 зарезервирован под «до конца ленты» (`LED_END`).
pub const MAX_LED_INDEX: usize = 253;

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
    for start in side_starts(layout)
        .into_iter()
        .filter(|&i| i <= MAX_LED_INDEX)
    {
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

/// Группы шага для `setSectionLED`: вся лента чёрным, затем целевой LED
/// своим цветом. Порядок групп в payload — как в примерах протокола
/// (сначала погасить, потом зажечь), одним кадром.
pub fn section_groups(step: &CalibrationStep) -> [(u8, u8, u8, u8, u8); 2] {
    debug_assert!(step.led_index <= MAX_LED_INDEX);
    let led = (step.led_index + 1).min(MAX_LED_INDEX + 1) as u8;
    [
        (1, 0, 0, 0, quiklight_core::protocol::actions::LED_END),
        (led, step.color.0, step.color.1, step.color.2, led),
    ]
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
    fn section_groups_black_all_then_one_led() {
        // Шаг LED index=2 (номер LED 3): сначала всё чёрным, потом один белый.
        let step = CalibrationStep {
            led_index: 2,
            color: (255, 255, 255),
            hold: SIDE_HOLD,
        };
        assert_eq!(
            section_groups(&step),
            [(1, 0, 0, 0, 254), (3, 255, 255, 255, 3)]
        );
    }

    #[test]
    fn steps_skip_sides_beyond_addressable_range() {
        // Ручная раскладка на 300 LED: начало правой стороны (индекс 300)
        // RB-секцией не адресовать — шаг пропускается, остальные на месте.
        let s = steps(&layout(0, 300, 10, 0));
        let indices: Vec<usize> = s.iter().map(|st| st.led_index).collect();
        assert_eq!(indices, vec![0, 1, 2, 3, 4, 0]);
    }
}
