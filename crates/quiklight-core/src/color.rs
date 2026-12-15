//! Общие цветовые утилиты: тип [`Rgb`] и конверсии цветовых пространств.
//!
//! Модуль не зависит от HID/UI — используется и ядром (`sync`), и примерами
//! (`examples/sync_probe.rs`), чтобы формулы цвета жили в одном месте.

/// Цвет в sRGB: каналы `(R, G, B)`, каждый 0..=255.
pub type Rgb = (u8, u8, u8);

/// Порядок каналов на проводе: строка из букв — порядок, в котором хост шлёт
/// байты, а кристалл LED раскладывает их по своим элементам.
///
/// Пример: у ленты с распиновкой GRB первый байт зажигает зелёный элемент,
/// поэтому логический красный `(255, 0, 0)` нужно отправить как `(0, 255, 0)`.
/// Дефолт `Rgb` — как шлёт официальный SyncLight и любая панель без калибровки.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WireOrder {
    #[default]
    Rgb,
    Rbg,
    Grb,
    Gbr,
    Brg,
    Bgr,
}

impl WireOrder {
    /// Все порядки в порядке попапа настроек.
    pub const ALL: [Self; 6] = [
        Self::Rgb,
        Self::Rbg,
        Self::Grb,
        Self::Gbr,
        Self::Brg,
        Self::Bgr,
    ];

    /// Подпись для UI (строка байт на проводе).
    pub fn label(self) -> &'static str {
        match self {
            Self::Rgb => "RGB",
            Self::Rbg => "RBG",
            Self::Grb => "GRB",
            Self::Gbr => "GBR",
            Self::Brg => "BRG",
            Self::Bgr => "BGR",
        }
    }

    /// Индекс в [`Self::ALL`] (для попапа настроек).
    pub fn index(self) -> usize {
        match self {
            Self::Rgb => 0,
            Self::Rbg => 1,
            Self::Grb => 2,
            Self::Gbr => 3,
            Self::Brg => 4,
            Self::Bgr => 5,
        }
    }

    /// Логический цвет → байты в порядке на проводе.
    pub fn apply(self, c: Rgb) -> Rgb {
        let (r, g, b) = c;
        match self {
            Self::Rgb => (r, g, b),
            Self::Rbg => (r, b, g),
            Self::Grb => (g, r, b),
            Self::Gbr => (g, b, r),
            Self::Brg => (b, r, g),
            Self::Bgr => (b, g, r),
        }
    }
}

/// Калибровка ленты на векторе цветов: перестановка каналов каждого LED
/// и (если `reversed`) разворот направления — LED 1 получает цвет последнего
/// логического LED. Применяется последним шагом перед отправкой на панель.
pub fn calibrate_colors(colors: &[Rgb], order: WireOrder, reversed: bool) -> Vec<Rgb> {
    if reversed {
        colors.iter().rev().map(|c| order.apply(*c)).collect()
    } else {
        colors.iter().map(|c| order.apply(*c)).collect()
    }
}

/// Калибровка готового payload `[R,G,B, R,G,B, ...]`: перестановка троек
/// и разворот порядка троек. Хвост неполной тройки (в наших payload не бывает)
/// копируется как есть.
pub fn calibrate_payload(payload: &[u8], order: WireOrder, reversed: bool) -> Vec<u8> {
    let triples: Vec<&[u8]> = payload.chunks_exact(3).collect();
    let mut out = Vec::with_capacity(payload.len());
    let emit = |triple: &[u8], out: &mut Vec<u8>| {
        let c = order.apply((triple[0], triple[1], triple[2]));
        out.extend_from_slice(&[c.0, c.1, c.2]);
    };
    if reversed {
        for triple in triples.iter().rev() {
            emit(triple, &mut out);
        }
    } else {
        for triple in &triples {
            emit(triple, &mut out);
        }
    }
    out.extend_from_slice(payload.get(triples.len() * 3..).unwrap_or(&[]));
    out
}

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
    fn wire_order_all_permutations() {
        // (10,20,30) = (R,G,B): каждая строка — байты на проводе.
        let c = (10, 20, 30);
        assert_eq!(WireOrder::Rgb.apply(c), (10, 20, 30));
        assert_eq!(WireOrder::Rbg.apply(c), (10, 30, 20));
        assert_eq!(WireOrder::Grb.apply(c), (20, 10, 30));
        assert_eq!(WireOrder::Gbr.apply(c), (20, 30, 10));
        assert_eq!(WireOrder::Brg.apply(c), (30, 10, 20));
        assert_eq!(WireOrder::Bgr.apply(c), (30, 20, 10));
        // Красный на GRB-панели: первый байт = зелёный элемент → (0,255,0).
        assert_eq!(WireOrder::Grb.apply((255, 0, 0)), (0, 255, 0));
        // Белый инвариантен при любой перестановке (тест ориентации на нём).
        for o in WireOrder::ALL {
            assert_eq!(o.apply((255, 255, 255)), (255, 255, 255));
        }
        assert_eq!(WireOrder::default(), WireOrder::Rgb);
        assert_eq!(WireOrder::Grb.index(), 2);
        assert_eq!(WireOrder::ALL[WireOrder::Bgr.index()], WireOrder::Bgr);
        assert_eq!(WireOrder::Bgr.label(), "BGR");
    }

    #[test]
    fn calibrate_colors_reverses_and_permutes() {
        let colors = [(10, 20, 30), (1, 2, 3)];
        assert_eq!(
            calibrate_colors(&colors, WireOrder::Rgb, false),
            vec![(10, 20, 30), (1, 2, 3)]
        );
        // Реверс: LED 1 получает цвет последнего, каналы переставлены.
        assert_eq!(
            calibrate_colors(&colors, WireOrder::Grb, true),
            vec![(2, 1, 3), (20, 10, 30)]
        );
    }

    #[test]
    fn calibrate_payload_swaps_triples() {
        let payload = [10, 20, 30, 1, 2, 3];
        assert_eq!(
            calibrate_payload(&payload, WireOrder::Rgb, true),
            vec![1, 2, 3, 10, 20, 30]
        );
        assert_eq!(
            calibrate_payload(&payload, WireOrder::Bgr, false),
            vec![30, 20, 10, 3, 2, 1]
        );
        assert_eq!(
            calibrate_payload(&[], WireOrder::Grb, true),
            Vec::<u8>::new()
        );
    }

    #[test]
    fn hsv_wraps_hue() {
        assert_eq!(hsv_to_rgb(360.0, 1.0, 1.0), hsv_to_rgb(0.0, 1.0, 1.0));
        assert_eq!(hsv_to_rgb(-120.0, 1.0, 1.0), hsv_to_rgb(240.0, 1.0, 1.0));
    }
}
