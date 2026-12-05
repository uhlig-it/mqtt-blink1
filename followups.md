# Follow-ups: macOS hidapi backend

This work moved macOS device access from libusb to hidapi so the service runs as a normal user; Linux still uses libusb through `blinkrs`. The original plan lived in the now-deleted `blink1-hidapi-prototype` wtg workspace.

## Verified so far

- macOS: `27b8:01ed` enumerated; service starts unprivileged; color, blink, and replug all observed; Ctrl-C and SIGTERM turn the LED off.
- Linux: aarch64 (`pi5`) unprivileged libusb run with color, blink, and both shutdown signals observed; the armv7 musl binary runs on `shop`, which had no Blink1 attached.
- `cargo fmt --all --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test` (23 tests), `cargo audit`, both macOS release builds, and both Linux musl release targets pass.

## Remaining hardware checks

- [ ] Two Blink1s on macOS: one command should drive both, because `send` loops over every matching HID path.
- [ ] Root LaunchDaemon: run the hidapi backend as root from a LaunchDaemon with no login session and confirm there is no TCC/Input Monitoring prompt. If one appears, document it in the README instead of working around it.
- [ ] Real `shop` regression with a Blink1 attached: the armv7 binary runs, but the full device path was tested on aarch64 `pi5` because `shop` had no device.
- [ ] Validate the LaunchAgent and LaunchDaemon instructions in the README's macOS section.
- [ ] Confirm the 8-byte buffer (`[report id, 'n', r, g, b, ...]`) works on other blink(1) models; `blink1-tool` sends 9 bytes. A unit test pins byte 0 to report ID 1.

## Code follow-ups

- [x] Replaced `blinkrs::Message`/`Color` with `device::Message`/`device::Color`; `blinkrs` (and with it `rusb`/libusb) is now a non-macOS dependency, so the macOS build no longer compiles it.
- [ ] Reconsider the armv7 cross-toolchain workarounds in `.github/workflows/release.yml` and `improvements.md` §5.4. Still needed: the Linux armv7 target continues to link `blinkrs`/vendored libusb, which the macOS change does not affect.
- [x] Ctrl-C during a long blink: `handle_command` now uses `sleep_interruptible` and stops the remaining blink cycles when interrupted.
- [ ] `Blink1::new()` failure still prints `unable to find device` and exits 0 (pre-existing and deliberately out of scope).
- [ ] Enumeration runs before every command; fall back to refresh-on-failed-open if IOKit enumeration ever becomes noticeable.

## Notes for the next agent

- This work is merged into `main`; the original branch was `blink1-hidapi-prototype`.
- The libusb backend is `src/device/libusb.rs`; the hidapi backend is `src/device/macos.rs`.
- Hardware tests used a temporary anonymous mosquitto broker; on `pi5` the device node was made `0666` temporarily because no udev rule is installed there.
- Validation commands: `cargo fmt --all --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `cargo audit`.
