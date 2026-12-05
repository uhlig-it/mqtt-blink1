use clap::Parser;
use device::{Blink1, Color, Message};
use mqtt::sync_channel::RecvTimeoutError;
use mqtt::QOS_0;
use paho_mqtt as mqtt;
use serde_json::Result as SerdeJsonResult;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::{env, process, thread, time::Duration};
use url::Url;

pub mod blink1;
pub mod device;

// Keep alive interval for the client session
const MQTT_KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(20);

// Duration that needs to elapse before an attempt to reconnect will be made
const MQTT_RECONNECT_INTERVAL: Duration = Duration::from_millis(1000);

// Upper bound for the exponential reconnect backoff (§2.2)
const MQTT_RECONNECT_MAX_INTERVAL: Duration = Duration::from_secs(64);

// How often the message loop wakes up to notice a Ctrl-C.
const SHUTDOWN_POLL_INTERVAL: Duration = Duration::from_millis(200);

#[derive(Parser, Debug)]
#[clap(
    author,
    version,
    about,
    help_template = "\
{before-help}{name} v.{version}

{about-with-newline}
{usage-heading} {usage}

{all-args}{after-help}

Author: {author-with-newline}
"
)]
pub struct Args {
    /// Topic where the device expects commands on
    #[arg(short('t'), long, default_value = "werkstatt/blink1/cmnd")]
    command_topic: String,

    /// Topic where the device publishes status changes on
    #[arg(short('s'), long, default_value = "werkstatt/blink1/status")]
    status_topic: String,

    /// MQTT client ID; defaults to "mqtt-blink1-<broker host>"
    #[arg(long)]
    client_id: Option<String>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let options: Args = Args::parse();

    let blink1: Blink1 = match Blink1::new() {
        Ok(b) => b,
        Err(_e) => {
            println!("unable to find device");
            return Ok(());
        }
    };

    // `Blink1::new()` only sets up the USB backend; it never touches the
    // device. Probe it here so that a missing udev rule (or an unplugged
    // device) fails loudly at startup instead of silently on the first command.
    if let Err(e) = probe_device(&blink1) {
        eprintln!("Error: {e}");
        eprintln!("{}", device_access_hint());
        process::exit(1);
    }

    // SIGINT must run the cleanup at the end of main (turn the LED off and
    // disconnect) instead of terminating the process immediately. The handler
    // only sets a flag; the message loop polls it.
    let interrupted = Arc::new(AtomicBool::new(false));
    {
        let interrupted = Arc::clone(&interrupted);
        if let Err(e) = ctrlc::set_handler(move || interrupted.store(true, Ordering::SeqCst)) {
            eprintln!("Error installing the interrupt handler: {e}");
            process::exit(1);
        }
    }

    // $MQTT_URL is deliberately read directly — it must not be exposed on the
    // CLI (flag or positional): a URL may carry user:pass credentials.
    let urlstr = env::var("MQTT_URL").unwrap_or_else(|_| {
        eprintln!("Error: $MQTT_URL not set");
        process::exit(1);
    });

    let url = Url::parse(&urlstr).unwrap_or_else(|e| {
        if urlstr.is_empty() {
            eprintln!("Error: $MQTT_URL not set");
        } else {
            eprintln!("Error: unable to parse the $MQTT_URL: {:?}", e);
        }
        process::exit(1);
    });

    // Preserve the scheme and the explicit port from $MQTT_URL (§3.1): the
    // old code silently dropped both and always connected to tcp://1883.
    // TLS schemes fail loudly instead of downgrading to cleartext — the `ssl`
    // feature is not compiled in, so the connection could never work anyway.
    let scheme = url.scheme();
    let transport = match scheme {
        "mqtt" | "tcp" => "tcp",
        "ws" => "ws",
        "wss" => "wss",
        "mqtts" | "ssl" | "tls" => {
            // TLS is not compiled in and is out of scope for this pass;
            // revisit this arm when TLS is added.
            eprintln!("Error in $MQTT_URL: scheme '{scheme}' requires TLS, which is not enabled");
            process::exit(1);
        }
        other => {
            eprintln!("Unsupported scheme in $MQTT_URL: {other}");
            process::exit(1);
        }
    };

    let host = match url.host_str() {
        Some(h) => h,
        None => {
            eprintln!("Error in $MQTT_URL: no host given");
            process::exit(1);
        }
    };

    // `url.host_str()` returns IPv6 literals without brackets; paho needs
    // them re-bracketed in the URI.
    let host_uri = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let server_uri = match url.port() {
        Some(port) => format!("{transport}://{host_uri}:{port}"),
        None => format!("{transport}://{host_uri}"),
    };

    // A per-broker client ID instead of the constant program name: the old
    // ID made every instance kick the others off the broker (§3.3).
    let client_id = match options.client_id {
        Some(id) => id,
        None => default_client_id(host),
    };

    let create_options = mqtt::CreateOptionsBuilder::new()
        .server_uri(server_uri)
        .client_id(client_id)
        .finalize();

    let mut conn_opts = mqtt::ConnectOptionsBuilder::new();
    conn_opts.keep_alive_interval(MQTT_KEEP_ALIVE_INTERVAL);

    match url.username().len() {
        0 => {}
        _ => {
            eprintln!("Setting username to {}", url.username());
            conn_opts.user_name(url.username());
        }
    }

    if let Some(password) = url.password() {
        eprintln!("Setting password (masked)");
        conn_opts.password(password);
    }

    let client = mqtt::Client::new(create_options).unwrap_or_else(|e| {
        eprintln!("Error creating the client: {:?}", e);
        process::exit(1);
    });

    let rx = client.start_consuming();

    match client.connect(conn_opts.finalize()) {
        Ok(rsp) => {
            if let Some(conn_rsp) = rsp.connect_response() {
                eprintln!(
                    "Connected to: '{}' with MQTT version {}",
                    conn_rsp.server_uri, conn_rsp.mqtt_version
                );
            }

            // Subscribe unconditionally: every connect creates a fresh
            // session (clean_session defaults to true), so the previous
            // subscription is gone — even on reconnect (§2.1).
            if !subscribe_command_topic(&client, &options.command_topic) {
                client.disconnect(None).unwrap();
                process::exit(1);
            }
        }
        Err(e) => {
            eprintln!("Error connecting to the broker: {:?}", e);
            process::exit(1);
        }
    }

    loop {
        if interrupted.load(Ordering::SeqCst) {
            break;
        }

        // A bounded wait (instead of `rx.iter()`) lets a Ctrl-C reach the
        // cleanup below; commands themselves are still handled synchronously.
        match rx.recv_timeout(SHUTDOWN_POLL_INTERVAL) {
            Ok(Some(msg)) => {
                let payload_str = msg.payload_str();

                let result: SerdeJsonResult<blink1::Command> = serde_json::from_str(&payload_str);

                match result {
                    Ok(cmd) => {
                        // Errors from the USB device or the status publish are
                        // logged and the loop continues instead of aborting the
                        // service (§2.3).
                        if let Err(e) = handle_command(
                            &|m| blink1.send(m).map(|_| ()).map_err(|e| e.to_string()),
                            &|topic, color| publish_status(&client, topic, color),
                            &options.status_topic,
                            &cmd,
                            &interrupted,
                        ) {
                            eprintln!("{e}");
                        }
                    }
                    Err(e) => {
                        eprintln!("Unable to parse message '{}': {}", payload_str, e);
                    }
                }
            }
            // The connection ended (cleanly or not); §2.2's reconnect loop
            // takes over unless a Ctrl-C asked us to stop.
            Ok(None) => {
                if interrupted.load(Ordering::SeqCst) {
                    break;
                }
                reconnect_forever(&client, &options.command_topic, &interrupted);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    // The message stream ends when the connection is lost or the user pressed
    // Ctrl-C. In both cases, turn the LED off and disconnect (§3.4). Collapsed
    // from two dead blocks; log failed calls instead of panicking.
    if client.is_connected() {
        println!("\nDisconnecting...");
        if let Err(e) = client.unsubscribe(&options.command_topic) {
            eprintln!(
                "Error unsubscribing from '{}': {e:?}",
                options.command_topic
            );
        }
        if let Err(e) = client.disconnect(None) {
            eprintln!("Error disconnecting: {e:?}");
        }
    }

    println!("Cleaning up...");
    blink1.send(Message::Immediate(Color::new(0, 0, 0)))?;
    client.stop_consuming();

    Ok(())
}

/// Remediation hint for a failed device probe.
///
/// The permission model differs per platform: Linux needs the udev rule from the
/// deployment, macOS goes through hidapi as the logged-in user, and other
/// platforms fall back to a generic USB-access hint.
fn device_access_hint() -> &'static str {
    if cfg!(target_os = "macos") {
        "macOS has no udev rules: check that the Blink1 is plugged in and that this user may access HID devices. Accessing the Blink1 does not require root."
    } else if cfg!(target_os = "linux") {
        "Check that /etc/udev/rules.d/51-blink1.rules is installed and that the device node is accessible."
    } else {
        "Check that this user is allowed to access the Blink1's USB device."
    }
}

/// Verifies at startup that the Blink1 is present and accessible.
///
/// `Blink1::new()` only sets up the USB backend and never touches the device,
/// so without this probe a missing udev rule (or an unplugged device) would go
/// unnoticed until the first command arrives — possibly hours later.
/// Enumeration alone is not enough: libusb lists devices without opening them,
/// so it succeeds even without permission to use the device. A no-op write is
/// what actually exercises access (and resets the LED to off).
fn probe_device(blink1: &Blink1) -> Result<(), String> {
    match blink1.device_count() {
        Ok(0) => Err("no Blink1 device found".to_string()),
        Ok(_) => blink1
            .send(Message::Immediate(Color::new(0, 0, 0)))
            .map(|_| ())
            .map_err(|e| format!("unable to access the Blink1 device: {e}")),
        Err(e) => Err(format!("unable to enumerate USB devices: {e}")),
    }
}

/// Reconnects forever with capped exponential backoff (§2.2). On success,
/// re-subscribes — the broker drops the subscription when the connection
/// ends (§2.1) — and returns so the message loop can resume. Returns early if
/// `interrupted` is set, so a Ctrl-C also works while the broker is down.
fn reconnect_forever(cli: &mqtt::Client, topic: &str, interrupted: &AtomicBool) {
    for delay in ReconnectSchedule::new(MQTT_RECONNECT_INTERVAL, MQTT_RECONNECT_MAX_INTERVAL) {
        if sleep_interruptible(delay, interrupted) {
            return;
        }
        if cli.reconnect().is_ok() {
            eprintln!("Successfully reconnected");
            subscribe_command_topic(cli, topic);
            return;
        }
        eprintln!("Reconnect failed; retrying in {delay:?}");
    }
}

/// Sleeps for `total`, waking every 100 ms so that a Ctrl-C does not have to
/// wait out the full reconnect backoff. Returns true if interrupted.
fn sleep_interruptible(total: Duration, interrupted: &AtomicBool) -> bool {
    const STEP: Duration = Duration::from_millis(100);
    let mut remaining = total;
    while remaining > Duration::ZERO {
        if interrupted.load(Ordering::SeqCst) {
            return true;
        }
        let step = remaining.min(STEP);
        thread::sleep(step);
        remaining -= step;
    }
    interrupted.load(Ordering::SeqCst)
}

/// Subscribes to `topic` with QOS_0. Returns true on success. Called after
/// every successful (re)connect: with `clean_session` (the default) the
/// broker drops the subscription when the connection ends, so a reconnect
/// would otherwise leave the service connected but deaf (§2.1).
fn subscribe_command_topic(cli: &mqtt::Client, topic: &str) -> bool {
    match cli.subscribe(topic, QOS_0) {
        Ok(_) => {
            eprintln!("Subscribed to '{topic}'");
            true
        }
        Err(e) => {
            eprintln!("Error subscribing to '{topic}': {e:?}");
            false
        }
    }
}

/// Infinite iterator of reconnect delays: starts at `initial` and doubles on
/// every step up to `max`, then stays at `max` forever. The service must
/// never stop retrying — the old `try_reconnect` gave up after 12 tries
/// (§2.2).
struct ReconnectSchedule {
    delay: Duration,
    max: Duration,
}

impl ReconnectSchedule {
    fn new(initial: Duration, max: Duration) -> Self {
        Self {
            delay: std::cmp::min(initial, max),
            max,
        }
    }
}

impl Iterator for ReconnectSchedule {
    type Item = Duration;

    fn next(&mut self) -> Option<Duration> {
        let current = self.delay;
        self.delay = std::cmp::min(self.delay * 2, self.max);
        Some(current)
    }
}

/// Executes a parsed `Command`. USB (`send`) errors are returned to the
/// caller, which logs them and continues — they must never abort the service
/// or leave the blink loop running blindly (§2.3). Status-publish errors are
/// logged inside `publish_status` and ignored (§4.5). If the USB write itself
/// failed, the LED's actual color is unknown; the next command will reset it.
///
/// A blink's pauses are interruptible: once `interrupted` is set, the remaining
/// cycles are skipped so Ctrl-C does not have to wait out a long blink. The
/// caller's cleanup then turns the LED off.
fn handle_command(
    send: &dyn Fn(Message) -> Result<(), String>,
    publish: &dyn Fn(&str, &blink1::Color),
    status_topic: &str,
    cmd: &blink1::Command,
    interrupted: &AtomicBool,
) -> Result<(), String> {
    let neutral = Color::new(0, 0, 0);
    let neutral_c = blink1::Color { r: 0, g: 0, b: 0 };

    match cmd {
        blink1::Command::Blink { blink } => {
            // Reject out-of-range parameters instead of executing them
            // (§3.2): the caller logs the error and ignores the message.
            blink.validate()?;

            let interval = Duration::from_millis(blink.interval_ms);
            let color = Color::new(blink.color.r, blink.color.g, blink.color.b);

            for _ in 0..blink.count {
                if interrupted.load(Ordering::SeqCst) {
                    return Ok(());
                }
                send(Message::Immediate(color))
                    .map_err(|e| format!("Error sending blink color: {e}"))?;
                publish(status_topic, &blink.color);
                if sleep_interruptible(interval, interrupted) {
                    return Ok(());
                }
                send(Message::Immediate(neutral))
                    .map_err(|e| format!("Error sending neutral color: {e}"))?;
                publish(status_topic, &neutral_c);
                if sleep_interruptible(interval, interrupted) {
                    return Ok(());
                }
            }
            Ok(())
        }
        blink1::Command::Color { color } => {
            send(Message::Immediate(Color::new(color.r, color.g, color.b)))
                .map_err(|e| format!("Error sending color: {e}"))?;

            publish(status_topic, color);
            Ok(())
        }
    }
}

/// Derives the default MQTT client ID from the broker host (§3.3), truncated
/// to the MQTT 3.1.1 23-char client-ID limit.
fn default_client_id(host: &str) -> String {
    const PREFIX: &str = "mqtt-blink1-";
    const MAX_LEN: usize = 23;

    let mut id = String::with_capacity(PREFIX.len() + host.len().min(MAX_LEN - PREFIX.len()));
    id.push_str(PREFIX);
    for ch in host.chars() {
        if id.len() + ch.len_utf8() > MAX_LEN {
            break;
        }
        id.push(ch);
    }
    id
}

/// Publishes the current color as a retained status message (§4.5, §4.6):
/// late subscribers and Home Assistant integrations (README TODO) see the
/// current color immediately. Errors are logged and ignored — they must not
/// abort the service (§2.3).
fn publish_status(client: &mqtt::Client, topic: &str, color: &blink1::Color) {
    match serde_json::to_string(&color) {
        Ok(m) => {
            let msg = mqtt::MessageBuilder::new()
                .topic(topic)
                .payload(m)
                .retained(true)
                .finalize();

            if let Err(e) = client.publish(msg) {
                eprintln!("Error publishing status: {e}");
            }
        }
        Err(e) => eprintln!("Error serializing status: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    // --- §2.2: reconnect forever with capped exponential backoff ---

    #[test]
    fn reconnect_schedule_starts_at_initial_delay() {
        let mut schedule = ReconnectSchedule::new(Duration::from_secs(1), Duration::from_secs(64));

        assert_eq!(schedule.next(), Some(Duration::from_secs(1)));
    }

    #[test]
    fn reconnect_schedule_doubles_until_cap() {
        let mut schedule =
            ReconnectSchedule::new(Duration::from_millis(500), Duration::from_secs(4));

        assert_eq!(schedule.next(), Some(Duration::from_millis(500)));
        assert_eq!(schedule.next(), Some(Duration::from_secs(1)));
        assert_eq!(schedule.next(), Some(Duration::from_secs(2)));
        assert_eq!(schedule.next(), Some(Duration::from_secs(4)));
        // Capped: never exceeds the maximum, no matter how long it runs. The
        // old `try_reconnect` gave up after 12 attempts instead.
        assert_eq!(schedule.next(), Some(Duration::from_secs(4)));
        assert_eq!(schedule.next(), Some(Duration::from_secs(4)));
    }

    #[test]
    fn reconnect_schedule_never_exceeds_cap() {
        let schedule = ReconnectSchedule::new(MQTT_RECONNECT_INTERVAL, MQTT_RECONNECT_MAX_INTERVAL);

        let delays: Vec<Duration> = schedule.take(100).collect();

        assert_eq!(delays[0], MQTT_RECONNECT_INTERVAL);
        assert_eq!(delays[6], MQTT_RECONNECT_MAX_INTERVAL);
        assert!(delays.iter().all(|d| *d <= MQTT_RECONNECT_MAX_INTERVAL));
        // It is infinite: the service must never stop retrying.
        assert_eq!(delays.len(), 100);
    }

    #[test]
    fn sleep_interruptible_stops_when_already_interrupted() {
        let interrupted = AtomicBool::new(true);

        // The full backoff must not be waited out on Ctrl-C.
        assert!(sleep_interruptible(Duration::from_secs(64), &interrupted));
    }

    #[test]
    fn sleep_interruptible_completes_when_not_interrupted() {
        let interrupted = AtomicBool::new(false);

        assert!(!sleep_interruptible(Duration::ZERO, &interrupted));
    }

    // --- §2.1: re-subscribe after every successful (re)connect ---

    #[test]
    fn subscribe_command_topic_fails_without_connection() {
        let client = mqtt::Client::new(
            mqtt::CreateOptionsBuilder::new()
                .server_uri("tcp://127.0.0.1:1")
                .client_id("unittest")
                .finalize(),
        )
        .unwrap();

        // An unconnected client cannot subscribe: the helper must report the
        // failure instead of panicking or exiting the process.
        assert!(!subscribe_command_topic(&client, "unittest/topic"));
    }

    // --- §3.2: blink parameter caps ---

    #[test]
    fn handle_command_blink_rejects_out_of_range_parameters() {
        let calls = RefCell::new(0u32);
        let send = |_: Message| -> Result<(), String> {
            *calls.borrow_mut() += 1;
            Ok(())
        };
        let publish = |_: &str, _: &blink1::Color| {};

        let cmd = blink1::Command::Blink {
            blink: blink1::Blink {
                interval_ms: 0,   // below MIN_BLINK_INTERVAL_MS
                count: 1_000_000, // above MAX_BLINK_COUNT
                color: blink1::Color { r: 1, g: 1, b: 1 },
            },
        };

        let interrupted = AtomicBool::new(false);
        let result = handle_command(&send, &publish, "t", &cmd, &interrupted);
        // A rejected blink must not execute at all (§3.2): the error is
        // logged by the caller and the message is ignored.
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("maximum"));
        assert_eq!(*calls.borrow(), 0);
    }

    // --- hidapi: the buffer's first byte is the HID report ID ---

    #[test]
    fn message_buffer_starts_with_hid_report_id() {
        // hidapi's send_feature_report requires byte 0 to carry the report ID;
        // our buffer uses report 1 and the `'n'` immediate command.
        let buf = Message::Immediate(Color::new(1, 2, 3)).buffer();

        assert_eq!(buf[0], 1);
        assert_eq!(buf[1], b'n');
        assert_eq!(&buf[2..5], &[1, 2, 3]);
    }

    // --- §3.3: unique client ID ---

    #[test]
    fn default_client_id_uses_broker_host() {
        assert_eq!(default_client_id("shop"), "mqtt-blink1-shop");
    }

    #[test]
    fn default_client_id_truncates_to_mqtt_limit() {
        // MQTT 3.1.1 caps client IDs at 23 chars; the prefix takes 12.
        let id = default_client_id("a-very-long-host-name.example.org");

        assert_eq!(id.len(), 23);
        assert!(id.starts_with("mqtt-blink1-"));
    }

    #[test]
    fn default_client_id_handles_ipv6_hosts() {
        assert_eq!(default_client_id("::1"), "mqtt-blink1-::1");
    }

    // --- §2.3: USB/status-publish errors must not abort the service ---

    #[test]
    fn handle_command_color_sends_and_publishes() {
        let sent: RefCell<Vec<Color>> = RefCell::new(Vec::new());
        let send = |msg: Message| -> Result<(), String> {
            match msg {
                Message::Immediate(color) => {
                    sent.borrow_mut().push(color);
                    Ok(())
                }
            }
        };
        let published: RefCell<Vec<(String, u8)>> = RefCell::new(Vec::new());
        let publish = |topic: &str, color: &blink1::Color| {
            published.borrow_mut().push((topic.to_string(), color.b));
        };

        let cmd = blink1::Command::Color {
            color: blink1::Color {
                r: 10,
                g: 20,
                b: 30,
            },
        };

        let interrupted = AtomicBool::new(false);
        assert!(handle_command(
            &send,
            &publish,
            "werkstatt/blink1/status",
            &cmd,
            &interrupted
        )
        .is_ok());
        assert_eq!(sent.borrow().as_slice(), &[Color::new(10, 20, 30)]);
        assert_eq!(
            published.borrow().as_slice(),
            &[("werkstatt/blink1/status".to_string(), 30u8)]
        );
    }

    #[test]
    fn handle_command_color_returns_err_on_send_failure() {
        let send = |_: Message| -> Result<(), String> { Err("usb gone".to_string()) };
        let publish = |_: &str, _: &blink1::Color| {};

        let cmd = blink1::Command::Color {
            color: blink1::Color {
                r: 10,
                g: 20,
                b: 30,
            },
        };

        let interrupted = AtomicBool::new(false);
        let result = handle_command(&send, &publish, "t", &cmd, &interrupted);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("usb gone"));
    }

    #[test]
    fn publish_status_logs_and_ignores_publish_errors() {
        let client = mqtt::Client::new(
            mqtt::CreateOptionsBuilder::new()
                .server_uri("tcp://127.0.0.1:1")
                .client_id("unittest")
                .finalize(),
        )
        .unwrap();

        // An unconnected client cannot publish: publish_status must log the
        // failure and return — like §2.3, a publish error must not abort the
        // service (§4.5).
        publish_status(
            &client,
            "unittest/status",
            &blink1::Color { r: 1, g: 2, b: 3 },
        );
    }

    #[test]
    fn handle_command_blink_publishes_per_half_cycle() {
        let sent: RefCell<Vec<Color>> = RefCell::new(Vec::new());
        let send = |msg: Message| -> Result<(), String> {
            match msg {
                Message::Immediate(color) => {
                    sent.borrow_mut().push(color);
                    Ok(())
                }
            }
        };
        let published: RefCell<Vec<(String, u8)>> = RefCell::new(Vec::new());
        let publish = |topic: &str, color: &blink1::Color| {
            published.borrow_mut().push((topic.to_string(), color.b));
        };

        let cmd = blink1::Command::Blink {
            blink: blink1::Blink {
                interval_ms: 10, // at MIN_BLINK_INTERVAL_MS (§3.2)
                count: 2,
                color: blink1::Color { r: 1, g: 2, b: 3 },
            },
        };

        let interrupted = AtomicBool::new(false);
        assert!(handle_command(
            &send,
            &publish,
            "werkstatt/blink1/status",
            &cmd,
            &interrupted
        )
        .is_ok());
        // count=2 blinks: color, neutral, color, neutral
        assert_eq!(
            sent.borrow().as_slice(),
            &[
                Color::new(1, 2, 3),
                Color::new(0, 0, 0),
                Color::new(1, 2, 3),
                Color::new(0, 0, 0),
            ]
        );
        assert_eq!(
            published.borrow().as_slice(),
            &[
                ("werkstatt/blink1/status".to_string(), 3u8),
                ("werkstatt/blink1/status".to_string(), 0u8),
                ("werkstatt/blink1/status".to_string(), 3u8),
                ("werkstatt/blink1/status".to_string(), 0u8),
            ]
        );
    }

    #[test]
    fn handle_command_blink_stops_on_send_failure() {
        let calls = RefCell::new(0u32);
        let send = |_: Message| -> Result<(), String> {
            *calls.borrow_mut() += 1;
            Err("usb gone".to_string())
        };
        let publish = |_: &str, _: &blink1::Color| {};

        let cmd = blink1::Command::Blink {
            blink: blink1::Blink {
                interval_ms: 10, // at MIN_BLINK_INTERVAL_MS (§3.2)
                count: 100,      // at MAX_BLINK_COUNT (§3.2)
                color: blink1::Color { r: 1, g: 1, b: 1 },
            },
        };

        let interrupted = AtomicBool::new(false);
        let result = handle_command(&send, &publish, "t", &cmd, &interrupted);
        // A dead USB device must stop this command, not the whole service:
        // the error is returned to the caller instead of being propagated.
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("usb gone"));
        assert_eq!(*calls.borrow(), 1);
    }

    #[test]
    fn handle_command_blink_stops_early_when_interrupted() {
        let interrupted = AtomicBool::new(false);
        let calls = RefCell::new(0u32);
        let send = |_: Message| -> Result<(), String> {
            *calls.borrow_mut() += 1;
            // Ctrl-C arrives while the first half-cycle is being sent; the
            // following pause must return immediately instead of sleeping.
            interrupted.store(true, Ordering::SeqCst);
            Ok(())
        };
        let publish = |_: &str, _: &blink1::Color| {};

        let cmd = blink1::Command::Blink {
            blink: blink1::Blink {
                interval_ms: 10_000,
                count: 100,
                color: blink1::Color { r: 1, g: 1, b: 1 },
            },
        };

        assert!(handle_command(&send, &publish, "t", &cmd, &interrupted).is_ok());
        // Only the color, not the neutral half-cycle or a later blink, is sent.
        assert_eq!(*calls.borrow(), 1);
    }
}
