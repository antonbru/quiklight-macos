//! # quiklight-core
//!
//! Библиотека протокола и HID-транспорта для LED-панели Robobloq QuikLight
//! (Feelin Light Q1, USB-версия, VID `0x1A86`, PID `0xFE07`).
//!
//! Без UI: протокол (`protocol`), работа с устройством (`hid`) и захват
//! экрана для screen sync (`sync`).
//! Полное описание протокола — в `docs/PROTOCOL.md` (корень репозитория).

pub mod color;
pub mod hid;
pub mod protocol;
pub mod sync;
