//! hidapi backend for macOS.
//!
//! The Blink1 is a HID device, and macOS's IOHIDManager lets an ordinary user
//! open it. That avoids libusb, which may only detach the HID kernel driver as
//! root (or with a VM-specific entitlement). hidapi is target-gated in
//! `Cargo.toml`, so this module is the only place that needs it.

use super::DeviceError;
use blinkrs::Message;
use hidapi::HidApi;
use std::ffi::CString;
use std::sync::Mutex;

/// ThingM's USB vendor ID and the blink(1)'s product ID.
const VENDOR_ID: u16 = 0x27b8;
const PRODUCT_ID: u16 = 0x01ed;

pub struct Blink1 {
    api: Mutex<HidApi>,
}

impl Blink1 {
    pub fn new() -> Result<Self, DeviceError> {
        HidApi::new()
            .map(|api| Self {
                api: Mutex::new(api),
            })
            .map_err(|e| DeviceError(format!("unable to initialize hidapi: {e}")))
    }

    pub fn device_count(&self) -> Result<usize, DeviceError> {
        self.matching_paths().map(|paths| paths.len())
    }

    pub fn send(&self, msg: Message) -> Result<usize, DeviceError> {
        let paths = self.matching_paths()?;
        if paths.is_empty() {
            return Err(DeviceError("no Blink1 device found".into()));
        }

        // `blinkrs` sends this buffer with the report ID as the first byte;
        // hidapi expects exactly the same convention, so no translation is
        // needed.
        let buf = msg.buffer();
        let mut written = 0;
        for path in paths {
            // Like the libusb path, drive every attached Blink1.
            let api = self.api.lock().unwrap();
            let dev = api
                .open_path(&path)
                .map_err(|e| DeviceError(format!("unable to open the Blink1 device: {e}")))?;
            dev.send_feature_report(&buf)
                .map_err(|e| DeviceError(format!("unable to write to the Blink1 device: {e}")))?;
            written += 1;
        }
        Ok(written)
    }

    /// Paths of all matching HID devices.
    ///
    /// `HidApi` caches its device list at construction, so refresh on every
    /// call: commands are infrequent, and a replugged Blink1 must be picked up
    /// without restarting the service.
    fn matching_paths(&self) -> Result<Vec<CString>, DeviceError> {
        let mut api = self.api.lock().unwrap();
        api.refresh_devices()
            .map_err(|e| DeviceError(format!("unable to enumerate HID devices: {e}")))?;
        Ok(api
            .device_list()
            .filter(|d| d.vendor_id() == VENDOR_ID && d.product_id() == PRODUCT_ID)
            .map(|d| d.path().to_owned())
            .collect())
    }
}
