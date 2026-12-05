//! libusb backend through `blinkrs`, used on every platform except macOS.
//!
//! `blinkrs` formats device errors so poorly (its `Display` impl prints
//! `{ }`) that the debug representation is the only usable one; keep it so the
//! user still sees e.g. `DeviceListError(Access)`.

use super::{DeviceError, Message};
use blinkrs::{Blinkers, Message as BlinkrsMessage};

pub struct Blink1(Blinkers);

impl Blink1 {
    pub fn new() -> Result<Self, DeviceError> {
        Blinkers::new()
            .map(Self)
            .map_err(|e| DeviceError(format!("{e:?}")))
    }

    pub fn device_count(&self) -> Result<usize, DeviceError> {
        self.0
            .device_count()
            .map_err(|e| DeviceError(format!("{e:?}")))
    }

    pub fn send(&self, msg: Message) -> Result<usize, DeviceError> {
        self.0
            .send(into_blinkrs(msg))
            .map_err(|e| DeviceError(format!("{e:?}")))
    }
}

fn into_blinkrs(msg: Message) -> BlinkrsMessage {
    match msg {
        Message::Immediate(color) => {
            BlinkrsMessage::Immediate(blinkrs::Color::Three(color.r, color.g, color.b), None)
        }
    }
}
