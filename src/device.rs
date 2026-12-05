//! Platform-neutral access to the Blink1.
//!
//! The service only needs three things from the device: to be created, to be
//! counted, and to be written to. This module hides which USB stack provides
//! them; for now that is libusb through `blinkrs` everywhere.

use blinkrs::Message;

mod libusb;

use libusb as imp;

/// A device error with a message ready to be shown to the user.
#[derive(Debug)]
pub struct DeviceError(pub String);

impl std::fmt::Display for DeviceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DeviceError {}

/// Handle to the Blink1 devices attached to this machine.
pub struct Blink1(imp::Blink1);

impl Blink1 {
    pub fn new() -> Result<Self, DeviceError> {
        imp::Blink1::new().map(Self)
    }

    pub fn device_count(&self) -> Result<usize, DeviceError> {
        self.0.device_count()
    }

    /// Writes `msg` to every attached Blink1 and returns how many were written.
    pub fn send(&self, msg: Message) -> Result<usize, DeviceError> {
        self.0.send(msg)
    }
}
