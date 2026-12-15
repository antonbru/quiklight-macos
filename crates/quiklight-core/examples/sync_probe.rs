//! Диагностика SC-каналов screen sync на реальном железе (action 0x80).
//!
//! Отправляет на панель два градиентных SC-кадра подряд (проверка
//! многочанкового разбиения; число LED читается с устройства — у панели
//! владельца 51 LED: 153 байта payload → 3 HID-отчёта), затем гасит.
//!
//! Запуск: `cargo run -p quiklight-core --example sync_probe`
//!
//! Ожидание: лента показывает радужный градиент (первый кадр), затем инвертированный
//! (второй кадр), после чего гаснет.

use hidapi::HidApi;
use quiklight_core::color::hsv_to_rgb;
use quiklight_core::hid::device::Device;
use quiklight_core::hid::device_info::{parse_device_info, DEFAULT_LED_COUNT};
use quiklight_core::protocol::actions::read_device_info;

fn main() {
    let api = match HidApi::new() {
        Ok(api) => api,
        Err(e) => {
            eprintln!("sync_probe: ошибка HID API: {e}");
            std::process::exit(3);
        }
    };
    let mut dev = match Device::open_first(&api) {
        Ok(dev) => dev,
        Err(e) => {
            eprintln!("sync_probe: панель не найдена: {e}");
            std::process::exit(3);
        }
    };

    // Число LED — с устройства.
    let id = dev.next_session_id();
    let info = dev
        .write_with_response(&read_device_info(id))
        .ok()
        .and_then(|raw| Device::parse_rb_response(&raw).ok())
        .and_then(|frame| parse_device_info(&frame));
    let led_count = info
        .as_ref()
        .map(|i| i.led_count as usize)
        .filter(|n| *n > 0)
        .unwrap_or(DEFAULT_LED_COUNT as usize);
    println!(
        "sync_probe: LED = {led_count}, прошивка = {}",
        info.map(|i| i.firmware_string())
            .unwrap_or_else(|| "?".into())
    );

    // Градиент: цвет плавно идёт по кругу (красный → зелёный → синий → красный).
    let grad = |phase: f32| -> Vec<u8> {
        let mut payload = Vec::with_capacity(led_count * 3);
        for i in 0..led_count {
            let t = (i as f32 / led_count as f32 + phase) % 1.0;
            // HSV→RGB по сегментам (без библиотек): конвертируем h=t через 6-секторную формулу.
            let (r, g, b) = hsv_to_rgb(t * 360.0, 1.0, 1.0);
            payload.extend_from_slice(&[r, g, b]);
        }
        payload
    };

    let send = |dev: &mut Device, payload: &[u8]| dev.send_screen_sync(payload);

    // Кадр 1: градиент от красного.
    let p1 = grad(0.0);
    println!(
        "sync_probe: шлю SC-кадр 1 ({} байт payload, {} HID-отчётов)",
        p1.len(),
        frame_len(&p1).div_ceil(63)
    );
    // Без expect: при ошибке кадра гасим панель и выходим с кодом, а не падаем с паникой.
    let run = |dev: &mut Device| -> Result<(), String> {
        send(dev, &p1).map_err(|e| format!("кадр 1: {e}"))?;
        std::thread::sleep(std::time::Duration::from_secs(2));

        let p2 = grad(0.5);
        println!("sync_probe: шлю SC-кадр 2");
        send(dev, &p2).map_err(|e| format!("кадр 2: {e}"))?;

        std::thread::sleep(std::time::Duration::from_secs(2));
        Ok(())
    };
    if let Err(e) = run(&mut dev) {
        eprintln!("sync_probe: ошибка: {e}");
        let _ = dev.turn_off_all();
        std::process::exit(1);
    }

    // Гасим: 0x97 ×4 + чёрный (совместимость со старыми прошивками).
    if let Err(e) = dev.turn_off_all() {
        eprintln!("sync_probe: не удалось выключить: {e}");
        std::process::exit(1);
    }
    println!("sync_probe: готово, подсветка выключена");
}

/// Полная длина SC-кадра (для оценки числа HID-отчётов).
fn frame_len(payload: &[u8]) -> usize {
    6 + payload.len() + 1 // 'S' 'C' size(2) id action payload checksum
}
