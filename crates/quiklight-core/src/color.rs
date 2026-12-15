//! Общие цветовые утилиты: тип [`Rgb`] и конверсии цветовых пространств.
//!
//! Модуль не зависит от HID/UI — используется и ядром (`sync`), и примерами
//! (`examples/sync_probe.rs`), чтобы формулы цвета жили в одном месте.

/// Цвет в sRGB: каналы `(R, G, B)`, каждый 0..=255.
pub type Rgb = (u8, u8, u8);

/// HSV → RGB.
///
/// - `h` — тон в градусах; значение вне `0..360` берётся по модулю;
/// - `s` — насыщенность `0.0..=1.0`;
/// - `v` — значение (яркость) `0.0..=1.0`.
pub fn hsv_to_rgb(h: f32, s: f32, v: f32) -> Rgb {
    // Санитизация входа: не-конечные значения не должны давать мусорные сектора/каналы.
    let h = if h.is_finite() {
        h.rem_euclid(360.0)
    } else {
        0.0
    };
    let s = if s.is_finite() {
        s.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let v = if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h / 60.0) as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let ch = |v: f32| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    (ch(r), ch(g), ch(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hsv_primaries() {
        assert_eq!(hsv_to_rgb(0.0, 1.0, 1.0), (255, 0, 0));
        assert_eq!(hsv_to_rgb(120.0, 1.0, 1.0), (0, 255, 0));
        assert_eq!(hsv_to_rgb(240.0, 1.0, 1.0), (0, 0, 255));
    }

    #[test]
    fn hsv_zero_saturation_is_gray() {
        assert_eq!(hsv_to_rgb(200.0, 0.0, 0.5), (128, 128, 128));
    }

    #[test]
    fn hsv_fractional_negative_hue_sector() {
        // -60.5° ≡ 299.5° — сектор 4, а не красный (старый `h as i32` trunc'ил к -60 → сектор 5/0).
        assert_eq!(hsv_to_rgb(-60.5, 1.0, 1.0), hsv_to_rgb(299.5, 1.0, 1.0));
    }

    #[test]
    fn hsv_non_finite_and_out_of_range_sanitized() {
        assert_eq!(hsv_to_rgb(f32::NAN, 1.0, 1.0), (255, 0, 0));
        assert_eq!(hsv_to_rgb(0.0, f32::NAN, 1.0), (255, 255, 255));
        assert_eq!(hsv_to_rgb(0.0, 2.0, 2.0), (255, 0, 0));
    }

    #[test]
    fn hsv_wraps_hue() {
        assert_eq!(hsv_to_rgb(360.0, 1.0, 1.0), hsv_to_rgb(0.0, 1.0, 1.0));
        assert_eq!(hsv_to_rgb(-120.0, 1.0, 1.0), hsv_to_rgb(240.0, 1.0, 1.0));
    }
}
