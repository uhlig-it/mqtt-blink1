//! Platform-neutral access to the Blink1.
//!
//! The service only needs three things from the device: to be created, to be
//! counted, and to be written to. This module hides which USB stack provides
//! them: every platform except macOS talks libusb through `blinkrs`; macOS
//! uses hidapi, because libusb cannot capture the HID device without root.

#[cfg(not(target_os = "macos"))]
mod libusb;
#[cfg(target_os = "macos")]
mod macos;

#[cfg(not(target_os = "macos"))]
use libusb as imp;
#[cfg(target_os = "macos")]
use macos as imp;

/// An 8-bit RGB color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Color {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

/// A command written to the Blink1.
///
/// Only immediate color changes are used today; the enum mirrors the blink(1)
/// report shape so a fade can be added without changing the device API.
#[derive(Debug, Clone, Copy)]
pub enum Message {
    /// Set the LED to `color` immediately (the `'n'` report).
    Immediate(Color),
}

impl Message {
    /// The 8-byte feature report for this message.
    ///
    /// Byte 0 is the HID report ID (the blink(1) uses 1), byte 1 is the command
    /// (`'n'` for immediate), followed by r, g, b and three padding bytes.
    /// `blink1-tool` writes 9 bytes; the extra trailing byte is not part of the
    /// report this backend sends.
    pub fn buffer(&self) -> [u8; 8] {
        match self {
            Self::Immediate(color) => [0x01, b'n', color.r, color.g, color.b, 0x00, 0x00, 0x00],
        }
    }
}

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
