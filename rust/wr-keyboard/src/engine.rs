//! Background thread that owns the USB devices: applies settings, streams
//! Linked frames and keeps a status snapshot for the UI.
//!
//! Who uses it: the window (while it is open) and the monitor's keyboard job (while the window is
//! closed) each call [`start`], which spawns one thread named `hid-engine`. Only one program may
//! drive the devices at a time; the monitor's "keyboard" control command hands them over.
//!
//! How it talks to the rest of the program:
//!
//! * In: [`Command`]s over an `mpsc` channel ([`EngineHandle::send`]). Commands never block the
//!   caller; the engine works through every queued command at the start of each loop.
//! * Out: a [`Status`] snapshot behind an `Arc<Mutex<..>>` that the UI reads whenever it likes,
//!   plus a `repaint` callback the engine calls after changing it, so the UI knows to redraw.
//!   The lock is only held for short copies, never while talking to USB.
//!
//! The loop (see `Engine::run`), every 33 ms while the PC draws the lights, else every 50 ms:
//!
//! 1. handle queued commands (a [`Command::Shutdown`] or a dropped handle ends the thread);
//! 2. if a device is missing, scan USB for it, at most every 2.5 s (unplugging is noticed when a
//!    message to the device fails; see `Engine::fail`);
//! 3. draw and send one frame if the audio show or a Linked (PC-drawn) effect is running;
//! 4. while the devices are joined, line up their effect clocks every 10 s;
//! 5. once a second, read each device's INFO and STATE into the status snapshot.
//!
//! Everything that talks to a device blocks this thread (up to 250 ms per answer), which is why it
//! has a thread of its own: the window never waits on USB. Any device error is treated as an
//! unplug: the device is dropped from `open` and found again by the next scan.
//!
//! When the engine stops (window closed, `Shutdown`), it turns host mode off so both devices go
//! back to their own saved effects.

use crate::audio::{AudioColors, AudioLook, AudioShow, KeyReact};
use crate::audio_src::Listener;
use crate::battery::{self, BatteryLook, Charge};
use crate::device::{self, Device, Found};
use crate::effects::{EffectParams, Renderer, Rgb};
use crate::keycodes::{KeyWrite, Keymap};
use crate::layout::{CombinedLayout, MacropadSide, Point};
use crate::lightshow::{LightShow, Lights};
use crate::protocol::{self as proto, DeviceInfo, DeviceKind, LedPoint, LightState};
use crate::sim::SimPort;
use hidapi::HidApi;
use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Loop period while the PC is drawing (Linked effects or the audio show): about 30 frames a
/// second, enough for smooth motion within the USB message budget (16 reports per frame).
const FRAME_INTERVAL: Duration = Duration::from_millis(33); // ~30 fps
/// Loop period otherwise: commands are picked up within 50 ms, so sliders feel immediate.
const IDLE_INTERVAL: Duration = Duration::from_millis(50);
/// How often the status snapshot is re-read from the devices (INFO + STATE), in case the user
/// changed something on the device itself (Fn + Esc, lighting keys).
const REFRESH_INTERVAL: Duration = Duration::from_millis(1000);
/// How often to look for a missing device. Scanning enumerates every HID device, so not too often.
const SCAN_INTERVAL: Duration = Duration::from_millis(2500);
/// How often joined devices get their effect clocks lined up again.
const CLOCK_SYNC_INTERVAL: Duration = Duration::from_secs(10);
/// How often the macropad's battery picture is redrawn: often enough for the charging pulse to look
/// smooth, well inside the firmware's 3 second host mode fallback, and only 3 small messages a frame.
const BATTERY_INTERVAL: Duration = Duration::from_millis(100);
/// How often the light show reads the macropad's layer, to sweep across when it changes.
const LAYER_READ_INTERVAL: Duration = Duration::from_millis(150);
/// How often the battery itself is asked for its charge while charging (the picture follows the
/// charge closely then). Unplugged the charge falls slowly, so it is asked every 30 seconds. Either
/// way it is only Windows' own stored figure (GetSystemPowerStatus), which doesn't wake the battery.
const BATTERY_READ_INTERVAL: Duration = Duration::from_secs(5);
const BATTERY_READ_INTERVAL_UNPLUGGED: Duration = Duration::from_secs(30);
/// Unchanged battery pictures are not sent again, except this often, so the macropad doesn't fall
/// back to its own effect (its host mode gives up after 3 seconds without a frame).
const BATTERY_KEEP_ALIVE: Duration = Duration::from_secs(1);

/// A request to the engine thread, sent with [`EngineHandle::send`]. Commands for a device that is
/// not connected are quietly ignored. Failures show up in [`Status::message`].
#[derive(Debug)]
pub enum Command {
    /// Built-in effect settings for one device. `save` = write to EEPROM.
    SetState {
        kind: DeviceKind,
        state: LightState,
        save: bool,
    },
    /// Hotkey lock on every connected device.
    SetHotkeyLock(bool),
    /// Macropad layer: 0 = MIDI, 1 = numpad.
    SetLayer(u8),
    /// Keyboard Fn lock: true = the top row sends F1-F12 (media keys with Fn), false = media keys
    /// (F1-F12 with Fn). The same as pressing Fn + Esc; the keyboard remembers it.
    SetFnLock(bool),
    /// Some = PC renders this effect on both devices, None = back to built-in effects.
    SetLinked(Option<EffectParams>),
    SetSide(MacropadSide),
    /// Restart a device into flashing mode (works on stock firmware too).
    /// `by_app`: the app copies the firmware on itself (Firmware page "Update firmware").
    Bootloader(DeviceKind, bool),
    /// Joined surface: Some((x_start, x_end)) per device, None = separate.
    /// While joined, the effect clocks are kept in step.
    SetSpan {
        keyboard: Option<(u8, u8)>,
        macropad: Option<(u8, u8)>,
    },
    /// Painted keys for one device (one entry per LED). `save` = keep after unplugging.
    SetPaint {
        kind: DeviceKind,
        leds: Vec<proto::Paint>,
        mode: proto::PaintMode,
        save: bool,
    },
    /// LED current and color gains. `save` = keep after a restart.
    SetLedCal {
        kind: DeviceKind,
        cal: proto::LedCal,
        save: bool,
    },
    /// Audio mode: Some = draw this audio show on both devices, None = stop.
    SetAudio(Option<AudioSettings>),
    /// Change keys in a device's keymap (saved on the device right away).
    SetKeys {
        kind: DeviceKind,
        writes: Vec<KeyWrite>,
    },
    /// Macropad corner combos (saved on the macropad).
    SetCombos(proto::Combos),
    /// The keyboard's F12 shortcuts on or off (saved on the keyboard).
    SetShortcuts(bool),
    /// The macropad shows the battery charge in this look (Off = its normal lighting). While it does,
    /// the PC draws the macropad and Linked effects and the audio show only draw the keyboard.
    SetBattery(BatteryLook),
    /// How bright the battery picture is (1..=255), whatever the macropad's brightness and LED power.
    SetBatteryBrightness(u8),
    /// Battery saving: show the lights at this percentage of the user's own brightness (100 = as set,
    /// 0 = off). Done with the LED colour gains (like "LED power"), so the look, painted keys and the
    /// PC's frames are never touched. Nothing is saved on the devices; the user's own gains come back
    /// at 100 or when the engine stops.
    SetSaving(u8),
    /// Midi Fighter style light shows on the macropad (Macropad page). While one is on (see
    /// [`LightShow::is_on`]) the PC draws the macropad, as for the battery picture, which it replaces.
    SetLights(LightShow),
    /// Look for devices now instead of waiting for the next scan.
    Rescan,
    /// Give the lights back to the devices and end the thread (see [`EngineHandle::shutdown`]).
    Shutdown,
}

/// Everything the audio show needs; the window builds it from the Audio page and settings.
#[derive(Clone, PartialEq, Debug)]
pub struct AudioSettings {
    /// Which show to draw.
    pub look: AudioLook,
    /// 1..10, 5 = normal.
    pub sensitivity: u8,
    /// Listen to a microphone instead of what the PC plays.
    pub microphone: bool,
    /// Which microphone ("" = the default one).
    pub device: String,
    /// The palette the show is drawn in.
    pub colors: AudioColors,
    /// How key presses show on top of the show.
    pub keys: KeyReact,
}

impl AudioSettings {
    /// Starts listening as these settings say. `demo` uses made-up music instead of real sound.
    /// The error is a sentence for the Audio page (no sound device, capture failed...).
    fn listener(&self, demo: bool) -> Result<Listener, String> {
        Listener::start(demo, self.sensitivity, self.microphone, &self.device)
    }
}

/// A running audio show: the settings it started with, what it listens to, the show's state, and
/// when the last frame was drawn (to work out the time step).
struct AudioRun {
    settings: AudioSettings,
    listener: Listener,
    show: AudioShow,
    last: Instant,
}

/// What the UI knows about one connected device running our firmware, refreshed about once a
/// second. Cloned out of the engine, so the UI can keep it as long as it likes.
#[derive(Clone)]
pub struct DeviceStatus {
    /// The latest INFO answer (Fn lock / layer, hotkey lock, LED count, firmware build).
    pub info: DeviceInfo,
    /// The device's own effect settings, as read back (shows the host effect while the PC draws).
    pub state: LightState,
    /// The device says the PC is drawing its lights.
    pub streaming: bool,
    /// LED positions, used to match keys to LEDs.
    pub leds: Vec<LedPoint>,
    /// What each key sends; None if it could not be read.
    pub keymap: Option<Keymap>,
    /// Macropad corner combos; None on the keyboard and on older macropad firmware.
    pub combos: Option<proto::Combos>,
    /// LED calibration; None on older firmware.
    pub led_cal: Option<proto::LedCal>,
    /// Keyboard F12 shortcuts on/off; None on the macropad and older firmware.
    pub shortcuts: Option<bool>,
    /// The painted keys the device had when it was found (one entry per LED), None if it couldn't
    /// say. The Lighting page shows them when it has no painting of its own for the device.
    pub saved_paint: Option<Vec<proto::Paint>>,
    /// USB serial number, used to remember each keyboard's type (clear / black / white keycaps).
    pub serial: Option<String>,
}

/// One device's place in the status: missing, wrong firmware, or ready.
#[derive(Clone, Default)]
pub enum Slot {
    /// Not plugged in (or not found yet).
    #[default]
    Missing,
    /// Found, but it is not running the f16custom firmware.
    Stock,
    Ready(DeviceStatus),
}

/// The engine's snapshot for the UI. Written only by the engine thread, read by anyone holding
/// [`EngineHandle::status`]. Keep reads short: the engine waits for the lock.
#[derive(Clone, Default)]
pub struct Status {
    pub keyboard: Slot,
    pub macropad: Slot,
    /// A Linked (PC-drawn) effect is running. False while the audio show runs.
    pub linked: bool,
    /// Linked mode preview: LED position + color.
    pub preview: Vec<(Point, Rgb)>,
    /// Width and height of the combined layout, in key units (see [`CombinedLayout`]).
    pub layout_size: (f32, f32),
    /// Frames actually sent per second in Linked mode (measured, updated once a second).
    pub fps: f32,
    /// The last thing worth telling the user (saved, disconnected, could not update...). Stays
    /// until replaced.
    pub message: Option<String>,
    /// A Framework numpad is plugged in.
    pub numpad: bool,
    /// Audio mode is drawing.
    pub audio: bool,
    /// What audio mode listens to, or why it can't.
    /// Name of the sound device being listened to.
    pub audio_device: Option<String>,
    /// Why the audio show can't hear anything, if it can't.
    pub audio_problem: Option<String>,
    /// How loud the sound is right now (0..1), for the meter on the Audio page.
    pub audio_level: f32,
    /// Audio mode's last frame per device (LED order): [keyboard, macropad].
    pub audio_colors: [Vec<Rgb>; 2],
    /// The macropad's own PC-drawn picture (LED order): the battery charge or the light show, else empty.
    pub battery_colors: Vec<Rgb>,
    /// The battery charge last read, while the macropad shows it.
    pub battery: Option<Charge>,
}

impl Status {
    /// The slot of one device.
    pub fn slot(&self, kind: DeviceKind) -> &Slot {
        match kind {
            DeviceKind::Keyboard => &self.keyboard,
            DeviceKind::Macropad => &self.macropad,
        }
    }
    /// The slot of one device, for changing.
    pub fn slot_mut(&mut self, kind: DeviceKind) -> &mut Slot {
        match kind {
            DeviceKind::Keyboard => &mut self.keyboard,
            DeviceKind::Macropad => &mut self.macropad,
        }
    }
}

/// One device the engine has open, plus what it read from it when it was found. `keymap`,
/// `combos`, `led_cal` and `shortcuts` are the engine's copies, updated after each successful
/// write so the status doesn't need to re-read them from the device.
struct Open {
    dev: Device,
    /// Its painted keys are switched off for now (see `Engine::sync_paint`).
    paint_hidden: bool,
    info: DeviceInfo,
    leds: Vec<LedPoint>,
    keymap: Option<Keymap>,
    combos: Option<proto::Combos>,
    led_cal: Option<proto::LedCal>,
    shortcuts: Option<bool>,
    /// The painted keys it had when it was found (see `DeviceStatus::saved_paint`).
    saved_paint: Option<Vec<proto::Paint>>,
    /// Its brightness (0..=255) as last read; the device dims the PC's frames by it.
    val: u8,
    /// Battery saving has dimmed it (its gains on the device are lower than `led_cal`, which stays
    /// the user's own).
    dimmed: bool,
    /// The lighting state last written to the detailed log (only changes are logged).
    logged_state: Option<String>,
}

/// What [`start`] returns: the way in (commands) and the way out (status). Dropping it shuts the
/// engine down and waits for its thread to finish.
pub struct EngineHandle {
    /// Command channel into the engine thread.
    pub tx: Sender<Command>,
    /// The engine's status snapshot, shared with the engine thread.
    pub status: Arc<Mutex<Status>>,
    /// The engine thread; taken (set to None) once it has been joined.
    thread: Option<JoinHandle<()>>,
}

impl EngineHandle {
    /// Queues a command. Never blocks. If the engine thread has already ended the command is
    /// dropped silently (nothing could act on it anyway).
    pub fn send(&self, c: Command) {
        let _ = self.tx.send(c);
    }

    /// Restores the built-in effects and stops the thread.
    /// Blocks until the thread has finished its last messages to the devices (normally a few
    /// milliseconds). Safe to call more than once.
    pub fn shutdown(&mut self) {
        // The send fails only if the thread already ended; then there is nothing to stop.
        let _ = self.tx.send(Command::Shutdown);
        if let Some(t) = self.thread.take() {
            // A panic on the engine thread shows up here as Err; there is nothing useful to do with it
            // while closing, so it is ignored.
            let _ = t.join();
        }
    }
}

impl Drop for EngineHandle {
    // Runs when the window closes: hands the lights back to the devices' saved effects.
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// `demo = true` uses the built-in simulator instead of USB devices.
///
/// Spawns the `hid-engine` thread and returns at once; devices are found on its first loop.
/// `repaint` is called from the engine thread whenever [`Status`] changed, so it must only
/// schedule a redraw (for example post to the UI's event loop), not draw itself.
/// Panics only if the operating system can't create a thread.
pub fn start(repaint: impl Fn() + Send + 'static, demo: bool) -> EngineHandle {
    let (tx, rx) = mpsc::channel();
    let status = Arc::new(Mutex::new(Status::default()));
    let st = status.clone();
    let thread = thread::Builder::new()
        .name("hid-engine".into())
        .spawn(move || Engine::new(rx, st, Box::new(repaint), demo).run())
        .expect("spawn engine thread");
    EngineHandle { tx, status, thread: Some(thread) }
}

/// Pretend devices for `--demo`. WHITE_RABBIT_FAKE_KEYBOARD=old pretends the keyboard has firmware
/// from before Fn lock could be set from the app.
/// Built fresh each time a scan finds them missing; `skip` leaves out the ones already open.
fn demo_devices(skip: &[DeviceKind]) -> Vec<Found> {
    let old = std::env::var("WHITE_RABBIT_FAKE_KEYBOARD").is_ok_and(|v| v == "old");
    let keyboard = if old { SimPort::keyboard_without_fn_lock() } else { SimPort::keyboard() };
    [(DeviceKind::Keyboard, keyboard), (DeviceKind::Macropad, SimPort::macropad())]
        .into_iter()
        .filter(|(kind, _)| !skip.contains(kind))
        // WHITE_RABBIT_FAKE_KEYBOARD=keyboard: the pretend keyboard without the macropad (screenshots)
        .filter(|(kind, _)| {
            *kind == DeviceKind::Keyboard || std::env::var("WHITE_RABBIT_FAKE_KEYBOARD").as_deref() != Ok("keyboard")
        })
        .map(|(kind, port)| device::identify(Device::new(kind, Box::new(port))))
        .collect()
}

/// The engine's state, owned by the `hid-engine` thread (nothing else can see it).
struct Engine {
    /// Commands from the UI.
    rx: Receiver<Command>,
    /// The snapshot shared with the UI.
    status: Arc<Mutex<Status>>,
    /// Tells the UI to redraw after the status changed.
    repaint: Box<dyn Fn() + Send>,
    /// hidapi context; None in demo mode or if USB HID access could not start.
    api: Option<HidApi>,
    /// Use the simulator (and pretend music) instead of real devices.
    demo: bool,
    /// Devices open and running our firmware. A BTreeMap so the keyboard (0) always goes first.
    open: BTreeMap<u8, Open>, // key: 0 keyboard, 1 macropad
    /// Devices found on the last scan that run other firmware.
    stock: Vec<DeviceKind>,
    /// Both devices are set to one joined surface (their effect clocks are kept in step).
    joined: bool,
    /// When the effect clocks were last sent.
    last_clock_sync: Instant,
    /// Zero point of the shared effect clock (engine start).
    t0_clock: Instant,
    /// The Linked effect being drawn, if any.
    linked: Option<EffectParams>,
    /// The audio show being drawn, if any. At most one of `linked` and `audio` is set.
    audio: Option<AudioRun>,
    /// Draws the Linked effects and keeps their ripples.
    renderer: Renderer,
    /// Which side of the keyboard the macropad is on (for the combined layout).
    side: MacropadSide,
    /// Both devices' LED positions in one space, in key units.
    layout: CombinedLayout,
    /// Start of the current Linked effect (its time 0).
    t0: Instant,
    /// When USB was last scanned; None = scan on the next loop.
    last_scan: Option<Instant>,
    /// When the status was last read from the devices.
    last_refresh: Instant,
    /// Frames sent since `fps_timer`, for the fps figure.
    frames: u32,
    fps_timer: Instant,
    /// The macropad's battery look (Off = not showing the battery).
    battery: BatteryLook,
    /// The battery picture's brightness (see `Command::SetBatteryBrightness`).
    battery_bright: u8,
    /// The charge last read, and when; None = read on the next battery frame.
    charge: Option<Charge>,
    charge_read: Option<Instant>,
    /// When the last battery frame was sent.
    battery_frame: Instant,
    /// The battery picture last sent to the macropad, and when (unchanged pictures aren't resent).
    battery_sent: (Vec<[u8; 3]>, Instant),
    /// The charge last written to the log (only changes are logged).
    charge_logged: Option<Option<Charge>>,
    /// Battery saving's brightness, in percent of the user's own (100 = as set, 0 = off).
    saving: u8,
    /// Corner combos: when the last retry was, and how many were made, for a macropad whose first
    /// read failed (so the Macropad page's switch doesn't stay greyed out for good).
    combos_retry: (Instant, u8),
    /// The macropad's light show, while one is on.
    lights: Option<Lights>,
    /// When the last light show frame was sent.
    lights_frame: Instant,
    /// The macropad layer last seen by the light show (for the layer wipe), and when it was read.
    lights_layer: (Option<u8>, Instant),
}

/// The calibration that shows a device at `percent` of its own (`own`) brightness, or None at 100.
///
/// The LED driver's current goes down first, as far as the device's own default current: that
/// dims every LED evenly and keeps the colours exactly, however dim the look is. Only what is left
/// comes off the colour gains. Gains alone (the first try) turned Callum's keyboard red: his look is
/// orange at brightness 19 with the current at 255, and taking a share off such small numbers
/// leaves the red and loses the green, painted keys included. Below the default current the chip
/// drives the LED groups unevenly (see `cal_to_device` in the window), so it never goes below that.
/// Gains below 1 would mean "full" to the firmware, so 1 is the lowest; "off" (0) also turns the
/// current right down, which leaves the LEDs dark.
fn saving_cal(own: proto::LedCal, percent: u8) -> Option<proto::LedCal> {
    if percent >= 100 {
        return None;
    }
    if percent == 0 {
        return Some(proto::LedCal { current: 1, gains: [1, 1, 1], ..own });
    }
    let want = own.current as f32 * percent as f32 / 100.0;
    let floor = if own.default_current == 0 { own.current } else { own.current.min(own.default_current) };
    let current = (want.round() as u8).max(floor).max(1);
    // The current alone reaches it (to the nearest step): the gains stay as they are
    let rest = if current as f32 <= want.round() { 1.0 } else { want / current as f32 };
    let gains = own.gains.map(|g| ((g as f32 * rest).round() as u8).max(1));
    Some(proto::LedCal { current, gains, ..own })
}

/// Battery saving's note of what it sent: `keyboard-dim.txt` in White Rabbit's settings folder, one
/// line per dimmed device: "<kind> <own current> <own r g b> <sent current> <sent r g b>".
///
/// The dimmed gains live only in the device's memory, so a device that is opened again while dimmed
/// (Windows woke its USB after the lock screen, or the window took over from the tray) reads back
/// the dimmed values. Without this note they would be taken for the user's own brightness and
/// "restored" later, leaving the lights dark or dim for good. Both programs (tray and window) use it.
fn dim_file() -> Option<std::path::PathBuf> {
    crate::settings::config_dir().map(|d| d.join("WhiteRabbit").join("keyboard-dim.txt"))
}

fn kind_word(kind: DeviceKind) -> &'static str {
    match kind {
        DeviceKind::Keyboard => "keyboard",
        DeviceKind::Macropad => "macropad",
    }
}

/// Parses the note's lines into (kind word, own, sent); bad lines are skipped.
fn parse_dim_note(text: &str) -> Vec<(String, [u8; 4], [u8; 4])> {
    text.lines()
        .filter_map(|line| {
            let mut w = line.split_whitespace();
            let kind = w.next()?.to_string();
            let n: Vec<u8> = w.map(|x| x.parse().ok()).collect::<Option<Vec<u8>>>()?;
            (n.len() == 8).then(|| (kind, [n[0], n[1], n[2], n[3]], [n[4], n[5], n[6], n[7]]))
        })
        .collect()
}

fn cal_words(c: &proto::LedCal) -> [u8; 4] {
    [c.current, c.gains[0], c.gains[1], c.gains[2]]
}

/// What the note says `kind`'s own calibration is, if `read` (just read from the device) is exactly
/// what Battery saving sent it.
fn own_from_note(text: &str, kind: DeviceKind, read: proto::LedCal) -> Option<proto::LedCal> {
    parse_dim_note(text)
        .into_iter()
        .find(|(k, _, sent)| k == kind_word(kind) && *sent == cal_words(&read))
        .map(|(_, own, _)| proto::LedCal { current: own[0], gains: [own[1], own[2], own[3]], ..read })
}

/// The note with `kind`'s line replaced by (own, sent), or removed when None.
fn update_dim_note(text: &str, kind: DeviceKind, entry: Option<(proto::LedCal, proto::LedCal)>) -> String {
    let mut out = String::new();
    for (k, own, sent) in parse_dim_note(text) {
        if k != kind_word(kind) {
            out += &format!(
                "{k} {} {} {} {} {} {} {} {}\n",
                own[0], own[1], own[2], own[3], sent[0], sent[1], sent[2], sent[3]
            );
        }
    }
    if let Some((own, sent)) = entry {
        let (o, s) = (cal_words(&own), cal_words(&sent));
        out +=
            &format!("{} {} {} {} {} {} {} {} {}\n", kind_word(kind), o[0], o[1], o[2], o[3], s[0], s[1], s[2], s[3]);
    }
    out
}

/// A command for the detailed log, with the long lists (painted keys, key maps) shortened.
fn describe_command(c: &Command) -> String {
    match c {
        Command::SetPaint { kind, leds, mode, save } => {
            let painted = leds.iter().filter(|l| l.is_some()).count();
            format!("SetPaint {{ kind: {kind:?}, painted keys: {painted}, mode: {mode:?}, save: {save} }}")
        }
        Command::SetKeys { .. } => "SetKeys (key map)".into(),
        other => {
            let mut text = format!("{other:?}");
            text.truncate(400);
            text
        }
    }
}

/// The key of a device in `Engine::open`.
fn key(kind: DeviceKind) -> u8 {
    match kind {
        DeviceKind::Keyboard => 0,
        DeviceKind::Macropad => 1,
    }
}

impl Engine {
    /// Runs on the engine thread. If hidapi can't start, the engine still runs (it just never finds
    /// anything) and the reason is shown in the status.
    fn new(rx: Receiver<Command>, status: Arc<Mutex<Status>>, repaint: Box<dyn Fn() + Send>, demo: bool) -> Self {
        // No hidapi in demo mode: the simulator stands in for USB.
        let api = match if demo { None } else { Some(HidApi::new()) } {
            None => None,
            Some(Ok(a)) => Some(a),
            Some(Err(e)) => {
                status.lock().unwrap().message = Some(format!("Could not start USB HID access: {e}"));
                None
            }
        };
        Self {
            rx,
            status,
            repaint,
            api,
            demo,
            open: BTreeMap::new(),
            stock: Vec::new(),
            joined: false,
            last_clock_sync: Instant::now(),
            t0_clock: Instant::now(),
            linked: None,
            audio: None,
            renderer: Renderer::default(),
            side: MacropadSide::default(),
            layout: CombinedLayout::default(),
            t0: Instant::now(),
            last_scan: None,
            last_refresh: Instant::now(),
            frames: 0,
            fps_timer: Instant::now(),
            battery: BatteryLook::Off,
            battery_bright: 255,
            charge: None,
            charge_read: None,
            battery_frame: Instant::now(),
            battery_sent: (Vec::new(), Instant::now()),
            charge_logged: None,
            combos_retry: (Instant::now(), 0),
            saving: 100,
            lights: None,
            lights_frame: Instant::now(),
            lights_layer: (None, Instant::now()),
        }
    }

    /// Shows `m` in the status and asks the UI to redraw.
    fn set_message(&self, m: impl Into<String>) {
        self.status.lock().unwrap().message = Some(m.into());
        (self.repaint)();
    }

    /// The engine's main loop (see the file header). Returns, ending the thread, on `Shutdown` or
    /// when every [`EngineHandle`] sender has been dropped.
    fn run(mut self) {
        loop {
            let tick = Instant::now();
            // Step 1: drain every queued command without blocking (try_recv), so a burst of slider
            // changes is applied in one loop rather than one per 50 ms.
            loop {
                match self.rx.try_recv() {
                    Ok(Command::Shutdown) | Err(TryRecvError::Disconnected) => {
                        // The user's own brightness back before letting go, so nothing stays dimmed.
                        self.saving = 100;
                        self.apply_saving();
                        self.set_lights(LightShow::default());
                        self.set_battery(BatteryLook::Off);
                        self.stop_audio();
                        self.stop_linked();
                        self.sync_paint();
                        return;
                    }
                    Ok(c) => {
                        wr_core::detail!("Keyboard engine: {}", describe_command(&c));
                        self.handle(c)
                    }
                    Err(TryRecvError::Empty) => break,
                }
            }

            // Step 2: scan only while a device is missing, and not more often than SCAN_INTERVAL.
            // `last_scan == None` (start, or after Rescan) scans straight away.
            let all_ready = self.open.len() == 2;
            if !all_ready && self.last_scan.is_none_or(|t| t.elapsed() >= SCAN_INTERVAL) {
                self.scan();
            }
            // Step 2b: painted keys step aside while the audio show or the battery picture draws.
            self.sync_paint();
            // Step 3: the audio show wins over a Linked effect (starting one stops the other anyway).
            if self.audio.is_some() {
                self.render_audio();
            } else if self.linked.is_some() {
                self.render_frame();
            }
            // Step 3b: the battery charge on the macropad, about ten times a second.
            if self.shows_battery() && self.battery_frame.elapsed() >= BATTERY_INTERVAL {
                self.render_battery();
            }
            // Step 3c: or the light show, about 30 times a second so key presses show at once.
            // (Battery saving "off": only a dark frame now and then, to keep the macropad in host mode.)
            let lights_every = if self.saving == 0 { BATTERY_KEEP_ALIVE } else { FRAME_INTERVAL };
            if self.shows_lights() && self.lights_frame.elapsed() >= lights_every {
                self.render_lights();
            }
            // Step 4: keep joined effects in step (device clocks drift apart slowly).
            if self.joined && self.last_clock_sync.elapsed() >= CLOCK_SYNC_INTERVAL {
                self.sync_clocks();
            }
            // Step 5: re-read the devices for the status (and notice an unplug even when idle).
            if self.last_refresh.elapsed() >= REFRESH_INTERVAL {
                self.refresh();
            }

            // Sleep for whatever is left of this loop's period. If the work took longer than the period
            // (slow USB), go round again at once rather than falling further behind.
            let interval = if self.linked.is_some() || self.audio.is_some() || (self.shows_lights() && self.saving > 0)
            {
                FRAME_INTERVAL
            } else {
                IDLE_INTERVAL
            };
            if let Some(rest) = interval.checked_sub(tick.elapsed()) {
                thread::sleep(rest);
            }
        }
    }

    /// Carries out one command. Every device write goes through `transact` (wait for the answer);
    /// any error marks that device as gone (`fail`).
    fn handle(&mut self, c: Command) {
        match c {
            Command::SetState { kind, state, save } => {
                if let Some(o) = self.open.get(&key(kind)) {
                    // Validate the effect id first (no message is sent for a bad one), then send and wait.
                    let res = proto::set_state(&state, save, o.info.effect_count)
                        .map_err(device::DeviceError::from)
                        .and_then(|r| o.dev.transact(&r));
                    // Choosing a firmware effect takes the device out of host mode, which silently
                    // stopped the battery picture when the Lighting page sent the macropad its look.
                    // If the PC is still drawing this device, put it straight back into host mode:
                    // the new look is kept for when the PC stops.
                    let res = res.and_then(|_| {
                        if self.pc_draws(kind) {
                            o.dev.transact(&proto::set_host_mode(true))?;
                        }
                        Ok(())
                    });
                    match res {
                        Ok(_) => {
                            if save {
                                self.set_message(format!("{} settings saved to the device.", kind.name()));
                            }
                        }
                        Err(e) => self.fail(kind, e),
                    }
                }
            }
            Command::SetHotkeyLock(on) => {
                // Collect the kinds first: `fail` needs `&mut self`, which can't happen while
                // iterating `open`.
                let kinds: Vec<DeviceKind> = self.open.values().map(|o| o.dev.kind).collect();
                for kind in kinds {
                    let r = self.open[&key(kind)].dev.transact(&proto::set_hotkey_lock(on));
                    if let Err(e) = r {
                        self.fail(kind, e);
                    }
                }
                self.refresh();
            }
            Command::SetLayer(layer) => {
                if let Some(o) = self.open.get(&key(DeviceKind::Macropad)) {
                    if let Err(e) = o.dev.transact(&proto::set_layer(layer)) {
                        self.fail(DeviceKind::Macropad, e);
                    }
                    self.refresh();
                    // The light show sweeps across when the layer changes (`render_lights` sees it too,
                    // but only a few frames later)
                    if let Some(l) = self.lights.as_mut() {
                        if self.lights_layer.0 != Some(layer) {
                            l.wipe(self.t0_clock.elapsed().as_secs_f32());
                            self.lights_layer = (Some(layer), Instant::now());
                        }
                    }
                }
            }
            Command::SetFnLock(on) => {
                if let Some(o) = self.open.get_mut(&key(DeviceKind::Keyboard)) {
                    match device::set_fn_lock(&o.dev, o.keymap.as_mut(), on) {
                        // The firmware is too old to set Fn lock, or it didn't stick.
                        Ok(r) if !r.took => self.set_message(
                            "The keyboard didn't change its top row. Update the keyboard firmware on the Firmware page, then try again.",
                        ),
                        Ok(r) if r.fixed_keys > 0 => self.set_message(format!(
                            "Top row set. {} top-row key{} had the shortcut and the F-key the wrong way round, so they were put back.",
                            r.fixed_keys,
                            if r.fixed_keys == 1 { "" } else { "s" }
                        )),
                        Ok(_) => {}
                        Err(e) => {
                            self.fail(DeviceKind::Keyboard, e);
                            return;
                        }
                    }
                    self.refresh();
                }
            }
            // Already running: only restart the listener when what it listens to changed (restarting
            // drops a moment of sound); the look, colors and key style just change in place.
            Command::SetAudio(Some(settings)) => match self.audio.as_mut() {
                Some(run) => {
                    if run.settings.sensitivity != settings.sensitivity
                        || run.settings.microphone != settings.microphone
                        || run.settings.device != settings.device
                    {
                        run.listener = match settings.listener(self.demo) {
                            Ok(l) => l,
                            Err(e) => {
                                self.audio_failed(e);
                                return;
                            }
                        };
                    }
                    run.show.look = settings.look;
                    run.show.colors = settings.colors;
                    run.show.keys = settings.keys;
                    run.settings = settings;
                }
                // Not running yet: start listening first, and only take over the lights if that worked.
                None => match settings.listener(self.demo) {
                    Ok(listener) => {
                        // Linked and audio both use host mode; stop the Linked effect so only one draws.
                        self.stop_linked();
                        let mut show = AudioShow::new(settings.look);
                        show.colors = settings.colors;
                        show.keys = settings.keys;
                        self.audio = Some(AudioRun { settings, listener, show, last: Instant::now() });
                        self.start_linked();
                        let mut st = self.status.lock().unwrap();
                        // start_linked() set `linked` for the status; for the audio show the UI
                        // shows "audio" instead.
                        st.linked = false;
                        st.audio = true;
                        st.audio_problem = None;
                    }
                    Err(e) => self.audio_failed(e),
                },
            },
            Command::SetAudio(None) => self.stop_audio(),
            Command::SetLinked(Some(params)) => {
                // Switching to a Linked effect ends the audio show (host mode is turned off and on again).
                self.stop_audio();
                self.renderer.params = params;
                // Already drawing: just swap the parameters, the next frame uses them.
                if self.linked.is_none() {
                    self.linked = Some(params);
                    self.start_linked();
                } else {
                    self.linked = Some(params);
                }
            }
            Command::SetLinked(None) => self.stop_linked(),
            Command::SetSide(side) => {
                self.side = side;
                self.rebuild_layout();
            }
            Command::SetSpan { keyboard, macropad } => {
                // Joined only when both get a slice; a device that isn't joined gets its full 0..=224 back.
                self.joined = keyboard.is_some() && macropad.is_some();
                for (kind, span) in [(DeviceKind::Keyboard, keyboard), (DeviceKind::Macropad, macropad)] {
                    if let Some(o) = self.open.get(&key(kind)) {
                        let (x0, x1) = span.unwrap_or((0, 224));
                        if let Err(e) = o.dev.transact(&proto::set_span(span.is_some(), x0, x1)) {
                            self.fail(kind, e);
                        }
                    }
                }
                self.sync_clocks();
            }
            Command::SetPaint { kind, leds, mode, save } => {
                if let Some(o) = self.open.get_mut(&key(kind)) {
                    // New painting shows straight away; `sync_paint` hides it again on its next
                    // round if the audio show or the battery picture is drawing.
                    o.paint_hidden = false;
                    // All paint messages, then the mode, then (optionally) save, sent back to back.
                    let mut msgs = proto::encode_paint(&leds);
                    msgs.push(proto::paint_ctrl(mode.op()));
                    if save {
                        msgs.push(proto::paint_ctrl(proto::PaintOp::Save));
                    }
                    if let Err(e) = o.dev.transact_many(&msgs) {
                        self.fail(kind, e);
                    }
                }
            }
            Command::SetKeys { kind, writes } => {
                if let Some(o) = self.open.get_mut(&key(kind)) {
                    let reqs: Vec<_> =
                        writes.iter().map(|&(l, r, c, code)| proto::set_keycode(l, r, c, code)).collect();
                    match o.dev.transact_many(&reqs) {
                        // Mirror the writes in the engine's keymap copy so the UI sees them
                        // without a re-read.
                        Ok(()) => {
                            if let Some(km) = o.keymap.as_mut() {
                                km.apply(&writes);
                            }
                            self.refresh();
                        }
                        Err(e) => self.fail(kind, e),
                    }
                }
            }
            Command::SetLedCal { kind, cal, save } => {
                if let Some(o) = self.open.get_mut(&key(kind)) {
                    match o.dev.transact(&proto::set_led_cal(&cal, save)) {
                        Ok(_) => {
                            o.led_cal = Some(cal);
                            // The user's new calibration, dimmed again while Battery saving is on
                            o.dimmed = false;
                            if self.saving < 100 {
                                self.apply_saving();
                            }
                        }
                        Err(e) => self.fail(kind, e),
                    }
                }
            }
            Command::SetShortcuts(on) => {
                if let Some(o) = self.open.get_mut(&key(DeviceKind::Keyboard)) {
                    match o.dev.transact(&proto::set_shortcuts(on)) {
                        Ok(_) => {
                            o.shortcuts = Some(on);
                            self.refresh();
                        }
                        Err(e) => self.fail(DeviceKind::Keyboard, e),
                    }
                }
            }
            Command::SetCombos(c) => {
                if let Some(o) = self.open.get_mut(&key(DeviceKind::Macropad)) {
                    match o.dev.transact(&proto::set_combos(&c)) {
                        Ok(_) => {
                            o.combos = Some(c);
                            self.refresh();
                        }
                        Err(e) => self.fail(DeviceKind::Macropad, e),
                    }
                }
            }
            Command::SetBattery(look) => self.set_battery(look),
            Command::SetSaving(percent) => {
                let percent = percent.min(100);
                if percent != self.saving {
                    self.saving = percent;
                    self.apply_saving();
                }
            }
            Command::SetLights(show) => self.set_lights(show),
            Command::SetBatteryBrightness(b) => {
                self.battery_bright = b.max(1);
                if self.shows_battery() {
                    self.render_battery();
                }
            }
            Command::Rescan => {
                self.last_scan = None;
            }
            Command::Bootloader(kind, by_app) => {
                // The device resets into its bootloader and disappears from USB, so stop using it now. If it
                // isn't open (stock firmware), open its raw interface just for this one message.
                let sent = match self.open.remove(&key(kind)) {
                    Some(o) => o.dev.send(&proto::bootloader_request()).is_ok(),
                    None => self
                        .api
                        .as_mut()
                        .and_then(|api| device::open_raw(api, kind))
                        .is_some_and(|d| d.send(&proto::bootloader_request()).is_ok()),
                };
                self.rebuild_layout();
                self.set_message(if sent && by_app {
                    format!("Updating the {} firmware…", kind.name().to_lowercase())
                } else if sent {
                    format!(
                        "{} restarted into flashing mode: drag the .uf2 file onto the new RPI-RP2 drive.",
                        kind.name()
                    )
                } else {
                    format!("Could not reach the {}.", kind.name())
                });
                // It will show up again as a new device once the new firmware starts.
                self.stock.retain(|k| *k != kind);
                self.refresh();
            }
            Command::Shutdown => unreachable!(),
        }
    }

    /// Sends the same clock to both devices back to back so joined effects line up.
    ///
    /// The two clock messages are sent without waiting in between, so they reach the devices within
    /// a fraction of a millisecond of each other. Their echoes are then cleared out by a STATE round
    /// trip per device: `recv_matching` skips the stale clock answers until the STATE answer comes.
    /// Errors are ignored; the next refresh notices an unplugged device.
    fn sync_clocks(&mut self) {
        self.last_clock_sync = Instant::now();
        // Milliseconds since the engine started; the `as u32` wraps after 49 days, which the firmware
        // copes with like its own timer wrapping.
        let ms = self.t0_clock.elapsed().as_millis() as u32;
        let msg = proto::set_clock(ms);
        for o in self.open.values() {
            let _ = o.dev.send(&msg);
        }
        for o in self.open.values() {
            let _ = o.dev.transact(&proto::state_request());
        }
    }

    /// Looks for devices that are not open yet and opens the ones running our firmware, reading
    /// their keymap, LED calibration and (per device) shortcuts or combos. Blocks this thread for
    /// the round trips (about 40 for the keyboard's keymap).
    fn scan(&mut self) {
        self.last_scan = Some(Instant::now());
        let skip: Vec<DeviceKind> = self.open.values().map(|o| o.dev.kind).collect();
        let found = if self.demo {
            demo_devices(&skip)
        } else if let Some(api) = self.api.as_mut() {
            let found = device::scan(api, &skip);
            self.status.lock().unwrap().numpad = device::numpad_present(api);
            found
        } else {
            return;
        };
        let mut stock = Vec::new();
        let mut added = false;
        for f in found {
            match f {
                Found::Ready(dev, info, leds) => {
                    let kind = dev.kind;
                    // A device plugged in while the PC is drawing joins in straight away.
                    // Errors are ignored here: if it fails, the first frame sent to it fails
                    // too and `fail` handles it.
                    if self.linked.is_some()
                        || self.audio.is_some()
                        || (kind == DeviceKind::Macropad && self.pad_drawn())
                    {
                        let _ = dev.transact(&proto::set_host_mode(true));
                    }
                    // These extras are optional: None when the firmware is too old or a read fails.
                    let keymap = dev.keymap().ok();
                    let mut led_cal = dev.led_cal().ok().flatten();
                    // Still dimmed by Battery saving from before (see `dim_file`): its own values are in the note.
                    let mut dimmed = false;
                    if let (Some(read), false) = (led_cal, self.demo) {
                        let note = dim_file().and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
                        if let Some(own) = own_from_note(&note, kind, read) {
                            wr_core::info!(
                                "{} is still dimmed by Battery saving; using its own brightness",
                                kind.name()
                            );
                            led_cal = Some(own);
                            dimmed = true;
                        }
                    }
                    let shortcuts = if kind == DeviceKind::Keyboard { dev.shortcuts().ok().flatten() } else { None };
                    let combos_read = if kind == DeviceKind::Macropad { Some(dev.combos()) } else { None };
                    // One line per device in the log, so a diagnostics file shows which firmware it
                    // runs and whether the optional extras answered.
                    let combos_note = match &combos_read {
                        None => String::new(),
                        Some(Ok(Some(c))) => {
                            format!(", corner combos read (top corners show the layer: {})", c.corner_lights)
                        }
                        Some(Ok(None)) => ", no corner combos (firmware from before 2026-11-20)".into(),
                        Some(Err(e)) => format!(", reading the corner combos failed: {e}"),
                    };
                    wr_core::info!(
                        "{} found: firmware {}{}{}",
                        match kind {
                            DeviceKind::Keyboard => "Keyboard",
                            DeviceKind::Macropad => "Macropad",
                        },
                        info.build.describe(),
                        if keymap.is_some() { "" } else { ", keymap read failed" },
                        combos_note
                    );
                    // Painting saved inside the device lights its keys on top of every effect (and
                    // at boot), even when the Lighting page shows none, so log what it holds.
                    let saved_paint = match dev.paint(leds.len()) {
                        Ok(p) => {
                            wr_core::info!("{} saved painting: {}", kind.name(), describe_paint(p.as_deref(), &leds));
                            p
                        }
                        Err(e) => {
                            wr_core::warn!("{}: reading its painted keys failed: {e}", kind.name());
                            None
                        }
                    };
                    let combos = combos_read.and_then(|r| r.ok().flatten());
                    self.open.insert(
                        key(kind),
                        Open {
                            dev,
                            paint_hidden: false,
                            info,
                            leds,
                            keymap,
                            combos,
                            led_cal,
                            shortcuts,
                            saved_paint,
                            val: 255,
                            dimmed,
                            logged_state: None,
                        },
                    );
                    added = true;
                }
                Found::Stock(kind) => stock.push(kind),
            }
        }
        // Replaces the list: a stock device that was unplugged is no longer reported.
        self.stock = stock;
        if added {
            self.rebuild_layout();
            // A device plugged in while Battery saving dims the others is dimmed too, and one found
            // still dimmed from before gets its own brightness back.
            if self.saving < 100 || self.open.values().any(|o| o.dimmed) {
                self.apply_saving();
            }
        }
        self.refresh();
    }

    /// Recomputes the combined LED layout after a device came or went or the macropad changed sides.
    fn rebuild_layout(&mut self) {
        let kb = self.open.get(&0).map(|o| o.leds.as_slice()).unwrap_or(&[]);
        let pad = self.open.get(&1).map(|o| o.leds.as_slice()).unwrap_or(&[]);
        self.layout = CombinedLayout::new(kb, pad, self.side);
        self.status.lock().unwrap().layout_size = (self.layout.width, self.layout.height);
    }

    /// Something went wrong talking to a device: assume it was unplugged.
    /// Closes the device (dropping it closes the USB handle) so the next scan can find it again.
    fn fail(&mut self, kind: DeviceKind, e: device::DeviceError) {
        wr_core::warn!("{} stopped answering: {e}; looking for it again", kind.name());
        self.open.remove(&key(kind));
        self.rebuild_layout();
        self.status.lock().unwrap().message = Some(format!("{} disconnected: {e}", kind.name()));
        self.refresh();
    }

    /// Reads the macropad's corner combos again if the read when it was found failed: up to five
    /// more tries, five seconds apart. Each result goes to the log.
    fn retry_combos(&mut self) {
        let Some(o) = self.open.get_mut(&key(DeviceKind::Macropad)) else {
            self.combos_retry = (Instant::now(), 0);
            return;
        };
        let (last, tries) = self.combos_retry;
        if o.combos.is_some() || tries >= 5 || last.elapsed() < Duration::from_secs(5) {
            return;
        }
        self.combos_retry = (Instant::now(), tries + 1);
        match o.dev.combos() {
            Ok(Some(c)) => {
                wr_core::info!(
                    "Macropad corner combos read on try {} (top corners show the layer: {})",
                    tries + 2,
                    c.corner_lights
                );
                o.combos = Some(c);
            }
            Ok(None) => {
                wr_core::info!("Macropad: no corner combos (firmware from before 2026-11-20)");
                self.combos_retry.1 = 5;
            }
            Err(e) => wr_core::warn!("Macropad: reading the corner combos failed again: {e}"),
        }
    }

    /// Re-reads INFO and STATE from every open device and publishes a fresh [`Status`]. Also records
    /// which devices are missing or on stock firmware. Calls `repaint`.
    fn refresh(&mut self) {
        self.last_refresh = Instant::now();
        self.retry_combos();
        let kinds: Vec<DeviceKind> = self.open.values().map(|o| o.dev.kind).collect();
        let mut updates = Vec::new();
        for kind in kinds {
            let o = &self.open[&key(kind)];
            // Two round trips per device: INFO (Fn lock, hotkey lock...) and STATE (effect settings).
            let res = o.dev.info().and_then(|info| {
                let p = o.dev.transact(&proto::state_request())?;
                Ok((info, proto::parse_state(&p)))
            });
            match res {
                Ok((info, (state, streaming))) => {
                    let o = self.open.get_mut(&key(kind)).unwrap();
                    if wr_core::log::detailed() {
                        let seen = format!("{state:?}, PC streaming {streaming}");
                        if o.logged_state.as_deref() != Some(seen.as_str()) {
                            wr_core::detail!("{} reports {seen}", kind.name());
                            o.logged_state = Some(seen);
                        }
                    }
                    o.info = info.clone();
                    o.val = state.val;
                    updates.push((
                        kind,
                        Slot::Ready(DeviceStatus {
                            info,
                            state,
                            streaming,
                            leds: o.leds.clone(),
                            keymap: o.keymap.clone(),
                            combos: o.combos,
                            led_cal: o.led_cal,
                            shortcuts: o.shortcuts,
                            saved_paint: o.saved_paint.clone(),
                            serial: o.dev.serial.clone(),
                        }),
                    ));
                }
                Err(e) => {
                    self.fail(kind, e);
                    return; // fail() refreshes again
                }
            }
        }
        {
            let mut st = self.status.lock().unwrap();
            // Publish everything under one short lock, after all USB traffic is done: first mark every
            // device missing or stock, then fill in the ready ones. A poisoned lock (a UI thread panicked
            // while holding it) panics here too; the app is going down anyway.
            for kind in [DeviceKind::Keyboard, DeviceKind::Macropad] {
                *st.slot_mut(kind) = if self.stock.contains(&kind) { Slot::Stock } else { Slot::Missing };
            }
            for (kind, slot) in updates {
                *st.slot_mut(kind) = slot;
            }
            st.linked = self.linked.is_some();
        }
        (self.repaint)();
    }

    /// The audio show could not start listening: show why and leave it off.
    fn audio_failed(&mut self, e: String) {
        let mut st = self.status.lock().unwrap();
        st.audio = false;
        st.audio_problem = Some(format!("Can't listen to the sound: {e}"));
        drop(st);
        (self.repaint)();
    }

    /// Stops the audio show (if running) and gives the lights back to the devices' own effects.
    fn stop_audio(&mut self) {
        if self.audio.take().is_none() {
            return;
        }
        for o in self.open.values() {
            // The macropad stays in host mode while it shows the battery.
            if o.dev.kind == DeviceKind::Macropad && self.pad_drawn() {
                continue;
            }
            // Best effort: a device that fails here falls back by itself within a few seconds.
            let _ = o.dev.transact(&proto::set_host_mode(false));
        }
        let mut st = self.status.lock().unwrap();
        st.audio = false;
        st.audio_colors = Default::default();
        st.audio_level = 0.0;
        drop(st);
        (self.repaint)();
    }

    /// One audio mode frame: listen, update the show, draw it on both devices.
    fn render_audio(&mut self) {
        // Key presses since the last frame, for the key reactions on top of the show
        let mut presses = Vec::new();
        // Only poll for key presses when the show uses them: it costs a round trip per device.
        if self.audio.as_ref().is_some_and(|r| r.show.keys != KeyReact::Off || r.show.look == AudioLook::Typing) {
            // Not the macropad while it has its own picture: its presses belong to the light show.
            let kinds = self.drawn_kinds();
            for kind in kinds {
                match self.open[&key(kind)].dev.transact(&proto::key_events_request()) {
                    Ok(p) => presses
                        .extend(proto::parse_key_events(&p).into_iter().filter_map(|led| self.layout.led(kind, led))),
                    Err(e) => {
                        self.fail(kind, e);
                        return;
                    }
                }
            }
        }
        let Some(run) = self.audio.as_mut() else {
            return;
        };
        for at in presses {
            run.show.press(at);
        }
        // Seconds since the last frame, clamped so a stall (slow USB, a suspended PC) doesn't make the
        // show jump, and a zero step can't divide anything by zero.
        let dt = run.last.elapsed().as_secs_f32().clamp(0.001, 0.2);
        run.last = Instant::now();
        let bands = run.listener.bands(dt);
        run.show.update(&bands, dt);
        // Average band level, 0..1, for the meter on the Audio page.
        let level = bands.iter().sum::<f32>() / bands.len().max(1) as f32;
        let (device, problem) = (run.listener.device(), run.listener.problem());
        let battery_on = self.battery != BatteryLook::Off || self.lights.is_some();
        let kinds: Vec<DeviceKind> =
            self.open.values().map(|o| o.dev.kind).filter(|k| *k != DeviceKind::Macropad || !battery_on).collect();
        let mut colors_out: [Vec<Rgb>; 2] = Default::default();
        for &kind in &kinds {
            let points = self.layout.points(kind).to_vec();
            // Both devices are drawn from one show on the combined layout, so a ring or bar runs on
            // across the gap between them.
            let colors = run.show.render(&points, self.layout.width, self.layout.height);
            let msgs = proto::encode_frame(&colors);
            colors_out[key(kind) as usize] = colors;
            if let Err(e) = self.open[&key(kind)].dev.transact_many(&msgs) {
                self.fail(kind, e);
                return;
            }
        }
        let mut st = self.status.lock().unwrap();
        st.audio_colors = colors_out;
        st.audio_level = level;
        st.audio_device = device;
        st.audio_problem = problem;
        drop(st);
        (self.repaint)();
    }

    /// Switches every open device to host mode so it shows the PC's frames. Used by both Linked
    /// effects and the audio show (the devices can't tell them apart).
    fn start_linked(&mut self) {
        // Linked effects are drawn from time 0 at each start.
        self.t0 = Instant::now();
        let kinds: Vec<DeviceKind> = self.open.values().map(|o| o.dev.kind).collect();
        for kind in kinds {
            let o = &self.open[&key(kind)];
            // throw away key presses from before Linked mode started
            let _ = o.dev.transact(&proto::key_events_request());
            if let Err(e) = o.dev.transact(&proto::set_host_mode(true)) {
                self.fail(kind, e);
            }
        }
        self.status.lock().unwrap().linked = true;
    }

    /// Stops a Linked effect (if running): host mode off, preview cleared.
    fn stop_linked(&mut self) {
        if self.linked.take().is_none() {
            return;
        }
        for o in self.open.values() {
            // The macropad stays in host mode while it shows the battery.
            if o.dev.kind == DeviceKind::Macropad && self.pad_drawn() {
                continue;
            }
            let _ = o.dev.transact(&proto::set_host_mode(false));
        }
        let mut st = self.status.lock().unwrap();
        st.linked = false;
        st.preview.clear();
        st.fps = 0.0;
        drop(st);
        (self.repaint)();
    }

    /// The open devices that Linked effects and the audio show draw: all of them, except the macropad
    /// while it shows the battery or a light show.
    fn drawn_kinds(&self) -> Vec<DeviceKind> {
        self.open.values().map(|o| o.dev.kind).filter(|k| *k != DeviceKind::Macropad || !self.pad_drawn()).collect()
    }

    /// Painted keys (Lighting page) are drawn by the device on top of everything, the PC's frames
    /// included, so painted keys stayed lit through the audio show and covered the battery picture
    /// (Callum's red top corners). While the audio show runs, or the macropad shows the battery, the
    /// device's painting is switched off (Clear only changes its working copy) and afterwards
    /// reloaded from what it has saved. Linked effects keep the painting, as before.
    /// Called every loop; sends something only when a device's state has to change.
    fn sync_paint(&mut self) {
        let audio = self.audio.is_some();
        let battery = self.pad_drawn();
        let mut failed = None;
        for o in self.open.values_mut() {
            let hide = audio || (o.dev.kind == DeviceKind::Macropad && battery);
            if hide == o.paint_hidden {
                continue;
            }
            let op = if hide { proto::PaintOp::Clear } else { proto::PaintOp::Reload };
            match o.dev.transact(&proto::paint_ctrl(op)) {
                Ok(_) => o.paint_hidden = hide,
                Err(e) => {
                    failed = Some((o.dev.kind, e));
                    break;
                }
            }
        }
        if let Some((kind, e)) = failed {
            self.fail(kind, e);
        }
    }

    /// The PC is drawing this device right now (audio show, Linked effect, or the battery picture on
    /// the macropad), so it has to stay in host mode.
    fn pc_draws(&self, kind: DeviceKind) -> bool {
        self.audio.is_some()
            || (self.linked.is_some() && (kind == DeviceKind::Keyboard || !self.pad_drawn()))
            || (kind == DeviceKind::Macropad && self.pad_drawn())
    }

    /// The macropad is open and shows the battery.
    fn shows_battery(&self) -> bool {
        self.battery != BatteryLook::Off && self.lights.is_none() && self.open.contains_key(&key(DeviceKind::Macropad))
    }

    /// The macropad is open and shows a light show.
    fn shows_lights(&self) -> bool {
        self.lights.is_some() && self.open.contains_key(&key(DeviceKind::Macropad))
    }

    /// The PC draws the macropad on its own (the battery picture or a light show), so Linked effects
    /// and the audio show leave it out.
    fn pad_drawn(&self) -> bool {
        self.battery != BatteryLook::Off || self.lights.is_some()
    }

    /// Battery saving: dims every open device to `self.saving` percent of its own brightness (0 =
    /// off), or at 100 gives each its own calibration back. It lowers the LED current, then the colour gains (see `saving_cal`), which the
    /// firmware applies last to every LED (effects, painted keys and the PC's frames alike), so the
    /// look and the painting are never changed. Nothing is saved on the devices. A device on firmware
    /// without LED calibration is left as it is.
    fn apply_saving(&mut self) {
        let kinds: Vec<DeviceKind> = self.open.values().map(|o| o.dev.kind).collect();
        for kind in kinds {
            let saving = self.saving;
            let o = self.open.get_mut(&key(kind)).unwrap();
            let Some(own) = o.led_cal else {
                wr_core::detail!(
                    "Battery saving: {} has no LED calibration (older firmware), so it can't be dimmed",
                    kind.name()
                );
                continue;
            };
            let cal = match saving_cal(own, saving) {
                Some(cal) => cal,
                None if o.dimmed => own,
                None => continue,
            };
            o.dimmed = saving < 100;
            wr_core::detail!("Battery saving: {} at {saving}%: own {own:?}, sending {cal:?}", kind.name());
            match o.dev.transact(&proto::set_led_cal(&cal, false)) {
                Ok(_) => {
                    if !self.demo {
                        if let Some(f) = dim_file() {
                            let note = std::fs::read_to_string(&f).unwrap_or_default();
                            let entry = (saving < 100).then_some((own, cal));
                            let _ = std::fs::write(&f, update_dim_note(&note, kind, entry));
                        }
                    }
                }
                Err(e) => self.fail(kind, e),
            }
        }
    }

    /// Starts, changes or stops the battery picture on the macropad.
    ///
    /// On: the macropad goes into host mode and gets its first frame at once. Off: it goes back to
    /// its own effect, unless a Linked effect or the audio show is running, which draw it again from
    /// their next frame (it is already in host mode).
    fn set_battery(&mut self, look: BatteryLook) {
        let was = self.battery;
        self.battery = look;
        if was == look {
            return;
        }
        wr_core::info!("Macropad battery picture: {}", look.key());
        self.charge_logged = None;
        if let Some(o) = self.open.get(&key(DeviceKind::Macropad)) {
            let host =
                look != BatteryLook::Off || self.lights.is_some() || self.linked.is_some() || self.audio.is_some();
            if was == BatteryLook::Off || !host {
                if let Err(e) = o.dev.transact(&proto::set_host_mode(host)) {
                    self.fail(DeviceKind::Macropad, e);
                    return;
                }
            }
        }
        if look == BatteryLook::Off {
            let mut st = self.status.lock().unwrap();
            st.battery_colors.clear();
            st.battery = None;
            drop(st);
            (self.repaint)();
        } else if self.shows_battery() {
            // (Not while a light show draws the macropad: it comes back when the show stops.)
            self.charge_read = None;
            self.battery_sent.0.clear();
            self.render_battery();
        }
    }

    /// Starts, changes or stops the light show on the macropad. Works like [`Self::set_battery`]:
    /// on, the macropad goes into host mode; off, it goes back to its own effect (or to the battery
    /// picture, a Linked effect or the audio show, whichever still draws it).
    fn set_lights(&mut self, show: LightShow) {
        let was = self.lights.is_some();
        let on = show.is_on();
        match (&mut self.lights, on) {
            (Some(l), true) => {
                l.set(show);
                return;
            }
            (None, false) => return,
            _ => {}
        }
        wr_core::info!(
            "Macropad light show: {}",
            if on {
                format!("idle {}, press {}, {} color(s)", show.idle.key(), show.press.key(), show.count)
            } else {
                "off".into()
            }
        );
        self.lights = on.then(|| Lights::new(show));
        self.lights_layer = (None, Instant::now());
        if let Some(o) = self.open.get(&key(DeviceKind::Macropad)) {
            if on {
                // Throw away presses from before the show started
                let _ = o.dev.transact(&proto::key_events_request());
            }
            let host = on || self.battery != BatteryLook::Off || self.linked.is_some() || self.audio.is_some();
            if !was || !host {
                if let Err(e) = o.dev.transact(&proto::set_host_mode(host)) {
                    self.fail(DeviceKind::Macropad, e);
                    return;
                }
            }
        }
        if on {
            self.render_lights();
        } else {
            self.status.lock().unwrap().battery_colors.clear();
            (self.repaint)();
            // Back to the battery picture straight away, if it is on (sent even if it looks the same
            // as the last battery frame, since the show has been drawn over it since)
            if self.shows_battery() {
                self.battery_sent.0.clear();
                self.charge_read = None;
                self.render_battery();
            }
        }
    }

    /// One light show frame: collect the macropad's key presses (and, for the wipe, a layer change),
    /// draw and send. Key presses come from the firmware's queue over the lighting interface; reading
    /// it doesn't touch the MIDI notes the keys send.
    fn render_lights(&mut self) {
        self.lights_frame = Instant::now();
        let t = self.t0_clock.elapsed().as_secs_f32();
        let Some(o) = self.open.get(&key(DeviceKind::Macropad)) else {
            return;
        };
        // Battery saving has turned the lights off (locked, or away): send it dark, as the battery
        // picture does, and leave the key presses alone until it comes back.
        if self.saving == 0 {
            let dark = vec![[0, 0, 0]; o.leds.len()];
            if let Err(e) = o.dev.transact_many(&proto::encode_frame(&dark)) {
                self.fail(DeviceKind::Macropad, e);
            }
            return;
        }
        let presses = match o.dev.transact(&proto::key_events_request()) {
            Ok(p) => proto::parse_key_events(&p),
            Err(e) => {
                self.fail(DeviceKind::Macropad, e);
                return;
            }
        };
        // The layer, a few times a second, only for the wipe (the corner combo changes it on the pad)
        let wipe_on = self.lights.as_ref().is_some_and(|l| l.show().wipe);
        let mut new_layer = None;
        if wipe_on && self.lights_layer.1.elapsed() >= LAYER_READ_INTERVAL {
            match o.dev.transact(&proto::layer_request()) {
                Ok(p) if p[0] <= 1 => new_layer = Some(p[0]),
                Ok(_) => {}
                Err(e) => {
                    self.fail(DeviceKind::Macropad, e);
                    return;
                }
            }
            self.lights_layer.1 = Instant::now();
        }
        let cells = battery::grid(&o.leds);
        let leds = o.leds.clone();
        let Some(lights) = self.lights.as_mut() else {
            return;
        };
        for led in presses {
            if let Some(&(c, r)) = cells.get(led as usize) {
                lights.press(c as f32, r as f32, t);
            }
        }
        if let Some(layer) = new_layer {
            // The first reading only sets where we start from
            if self.lights_layer.0.is_some_and(|was| was != layer) {
                lights.wipe(t);
            }
            self.lights_layer.0 = Some(layer);
        }
        let colors = lights.render(&leds, t);
        if let Err(e) = self.open[&key(DeviceKind::Macropad)].dev.transact_many(&proto::encode_frame(&colors)) {
            self.fail(DeviceKind::Macropad, e);
            return;
        }
        self.status.lock().unwrap().battery_colors = colors;
        (self.repaint)();
    }

    /// One battery frame on the macropad: reads the charge every few seconds, draws the look and
    /// sends it. Without a battery (a desktop PC) the picture shows an empty battery.
    fn render_battery(&mut self) {
        self.battery_frame = Instant::now();
        let t = self.t0_clock.elapsed().as_secs_f32();
        if self.demo {
            self.charge = Some(battery::demo(t));
        } else if self.charge_read.is_none_or(|r| {
            let every = match self.charge {
                Some(c) if !c.charging => BATTERY_READ_INTERVAL_UNPLUGGED,
                _ => BATTERY_READ_INTERVAL,
            };
            r.elapsed() >= every
        }) {
            self.charge = battery::read();
            self.charge_read = Some(Instant::now());
            // Log the first reading and every change of 5% or more, or of charging / no battery.
            let changed = match (self.charge_logged, self.charge) {
                (Some(Some(a)), Some(b)) => a.charging != b.charging || a.percent.abs_diff(b.percent) >= 5,
                (Some(None), None) => false,
                _ => true,
            };
            if changed {
                match self.charge {
                    Some(c) => wr_core::info!(
                        "Battery for the macropad: {}%{}",
                        c.percent,
                        if c.charging { ", charging" } else { "" }
                    ),
                    None => wr_core::warn!("Battery for the macropad: Windows gives no battery reading"),
                }
                self.charge_logged = Some(self.charge);
            }
        }
        let Some(o) = self.open.get(&key(DeviceKind::Macropad)) else {
            return;
        };
        let charge = self.charge.unwrap_or(Charge { percent: 0, charging: false });
        let colors = battery::render(self.battery, &o.leds, charge, t);
        // The window's picture shows the colors as drawn; the macropad gets them at the chosen brightness.
        // Battery saving dims it with the device's gains like everything else; "off" sends it dark.
        let sent = if self.saving == 0 {
            vec![[0, 0, 0]; colors.len()]
        } else {
            battery::at_brightness(&colors, self.battery_bright, o.val, o.led_cal.map(|c| c.gains))
        };
        // Only a changed picture goes over USB (a steady picture is sent once a second to keep the
        // macropad in host mode): no traffic ten times a second for a picture that doesn't move.
        if sent != self.battery_sent.0 || self.battery_sent.1.elapsed() >= BATTERY_KEEP_ALIVE {
            if let Err(e) = o.dev.transact_many(&proto::encode_frame(&sent)) {
                self.fail(DeviceKind::Macropad, e);
                return;
            }
            self.battery_sent = (sent, Instant::now());
        }
        let mut st = self.status.lock().unwrap();
        st.battery_colors = colors;
        st.battery = self.charge;
        drop(st);
        (self.repaint)();
    }

    /// One Linked frame: collect key presses (for ripples), draw every LED at the current time,
    /// send the frame to each device and publish the preview and fps.
    fn render_frame(&mut self) {
        let t = self.t0.elapsed().as_secs_f32();
        let kinds = self.drawn_kinds();

        // Key presses -> ripples
        for &kind in &kinds {
            let o = &self.open[&key(kind)];
            match o.dev.transact(&proto::key_events_request()) {
                Ok(p) => {
                    for led in proto::parse_key_events(&p) {
                        if let Some(pt) = self.layout.led(kind, led) {
                            self.renderer.add_ripple(pt, t);
                        }
                    }
                }
                Err(e) => {
                    self.fail(kind, e);
                    return;
                }
            }
        }

        // Forget ripples that have faded, then draw each device's LEDs at their combined-layout spots.
        self.renderer.prune(t);
        let mut preview = Vec::new();
        for &kind in &kinds {
            let points = self.layout.points(kind).to_vec();
            let colors = self.renderer.render(&points, t, self.layout.width);
            preview.extend(points.iter().copied().zip(colors.iter().copied()));
            let msgs = proto::encode_frame(&colors);
            if let Err(e) = self.open[&key(kind)].dev.transact_many(&msgs) {
                self.fail(kind, e);
                return;
            }
        }

        self.frames += 1;
        let mut st = self.status.lock().unwrap();
        st.preview = preview;
        // Frames per second, averaged over about one second.
        if self.fps_timer.elapsed() >= Duration::from_secs(1) {
            st.fps = self.frames as f32 / self.fps_timer.elapsed().as_secs_f32();
            self.frames = 0;
            self.fps_timer = Instant::now();
        }
        drop(st);
        (self.repaint)();
    }
}

/// The log text for a device's painted keys: "none", or how many and, for each, the LED number,
/// its place (x, y in QMK's 0..224 x 0..64 space, y grows downwards) and its hue and saturation.
fn describe_paint(paint: Option<&[proto::Paint]>, leds: &[LedPoint]) -> String {
    let Some(paint) = paint else {
        return "the firmware can't say".into();
    };
    let keys: Vec<String> = paint
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let (h, s) = (*p)?;
            let at = leds.get(i).map(|l| format!(" at ({}, {})", l.x, l.y)).unwrap_or_default();
            Some(format!("LED {i}{at} hue {h} sat {s}"))
        })
        .collect();
    if keys.is_empty() {
        "none".into()
    } else {
        format!("{} painted: {}", keys.len(), keys.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The log line names each painted LED with its place, so a diagnostics file shows stray
    /// painting saved on a device.
    #[test]
    fn saved_painting_log_text() {
        let leds = [LedPoint { x: 0, y: 64, flags: 4 }, LedPoint { x: 75, y: 64, flags: 4 }];
        assert_eq!(describe_paint(Some(&[None, None]), &leds), "none");
        assert_eq!(describe_paint(None, &leds), "the firmware can't say");
        assert_eq!(describe_paint(Some(&[Some((0, 255)), None]), &leds), "1 painted: LED 0 at (0, 64) hue 0 sat 255");
    }
    use crate::keycodes::{Board, KC_F1};
    use std::time::Duration;

    /// Polls the engine's status every 20 ms until `f` is true; panics after 10 s with `what`.
    fn wait_for(h: &EngineHandle, what: &str, f: impl Fn(&Status) -> bool) {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(10) {
            if f(&h.status.lock().unwrap()) {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("timed out waiting for {what}");
    }

    /// The keyboard's status, if it is connected and ready.
    fn keyboard(s: &Status) -> Option<&DeviceStatus> {
        match &s.keyboard {
            Slot::Ready(d) => Some(d),
            _ => None,
        }
    }

    /// The Top row setting through the real engine, on the pretend keyboard: back and forth
    /// many times, and once with the top row scrambled first.
    #[test]
    fn top_row_setting_through_the_engine() {
        let mut h = start(|| {}, true);
        wait_for(&h, "the keyboard", |s| keyboard(s).is_some());
        for i in 0..50 {
            let on = i % 2 == 0;
            h.send(Command::SetFnLock(on));
            wait_for(&h, "Fn lock", |s| keyboard(s).and_then(|d| d.info.layer) == Some(on as u8));
        }
        // Swap F1's two jobs on the keyboard, as a mixed-up keymap would have them
        let (r, c) = Board::Keyboard.matrix()[1];
        let mute = Board::Keyboard.default_code(0, 1);
        h.send(Command::SetKeys {
            kind: DeviceKind::Keyboard,
            writes: vec![(0, r, c, KC_F1), (1, r, c, mute), (2, r, c, mute), (3, r, c, KC_F1)],
        });
        wait_for(&h, "the scramble", |s| {
            keyboard(s).and_then(|d| d.keymap.as_ref()).is_some_and(|k| k.layers[0][1] == KC_F1)
        });
        h.send(Command::SetFnLock(false));
        wait_for(&h, "the fix", |s| {
            keyboard(s).is_some_and(|d| {
                d.info.layer == Some(0)
                    && d.keymap.as_ref().is_some_and(|k| k.layers[0][1] == mute && k.layers[1][1] == KC_F1)
            })
        });
        assert!(h.status.lock().unwrap().message.as_deref().unwrap_or("").contains("put back"));
        h.shutdown();
    }

    /// The macropad's status, if it is connected and ready.
    fn macropad(s: &Status) -> Option<&DeviceStatus> {
        match &s.macropad {
            Slot::Ready(d) => Some(d),
            _ => None,
        }
    }

    /// The battery on the macropad: the macropad is drawn by the PC while a Linked effect still draws
    /// the keyboard, and turning it off hands the macropad back to the Linked effect.
    #[test]
    fn the_macropad_shows_the_battery_beside_a_linked_effect() {
        let mut h = start(|| {}, true);
        wait_for(&h, "both devices", |s| keyboard(s).is_some() && macropad(s).is_some());
        h.send(Command::SetBattery(BatteryLook::Shape));
        wait_for(&h, "the battery picture", |s| s.battery_colors.len() == 24 && s.battery.is_some());
        wait_for(&h, "the macropad in host mode", |s| macropad(s).is_some_and(|d| d.streaming));
        // A Linked effect now draws only the keyboard
        h.send(Command::SetLinked(Some(EffectParams::default())));
        wait_for(&h, "the keyboard drawn", |s| keyboard(s).is_some_and(|d| d.streaming));
        assert!(h.status.lock().unwrap().preview.len() < 100, "the preview has no macropad keys");
        // Stopping the Linked effect leaves the macropad showing the battery
        h.send(Command::SetLinked(None));
        wait_for(&h, "the keyboard back on its own effect", |s| keyboard(s).is_some_and(|d| !d.streaming));
        thread::sleep(Duration::from_millis(300));
        assert!(macropad(&h.status.lock().unwrap()).is_some_and(|d| d.streaming), "still drawing the battery");
        // Off: the macropad goes back to its own effect
        h.send(Command::SetBattery(BatteryLook::Off));
        wait_for(&h, "the macropad back on its own effect", |s| {
            s.battery_colors.is_empty() && macropad(s).is_some_and(|d| !d.streaming)
        });
        h.shutdown();
    }

    /// Sending the macropad a firmware look (the Lighting page does this) while it shows the battery
    /// keeps it in host mode, so the battery picture carries on.
    #[test]
    fn the_battery_survives_the_lighting_page() {
        let mut h = start(|| {}, true);
        wait_for(&h, "both devices", |s| keyboard(s).is_some() && macropad(s).is_some());
        h.send(Command::SetBattery(BatteryLook::BarGraph));
        wait_for(&h, "the macropad in host mode", |s| macropad(s).is_some_and(|d| d.streaming));
        h.send(Command::SetState { kind: DeviceKind::Macropad, state: proto::LightState::default(), save: false });
        // The status is read from the devices once a second
        thread::sleep(Duration::from_millis(1500));
        assert!(macropad(&h.status.lock().unwrap()).is_some_and(|d| d.streaming), "still drawing the battery");
        h.shutdown();
    }

    /// With the battery on the macropad, a look sent to the keyboard (Lighting page sliders) still
    /// reaches the keyboard.
    #[test]
    fn keyboard_looks_still_apply_with_the_battery_on() {
        let mut h = start(|| {}, true);
        wait_for(&h, "both devices", |s| keyboard(s).is_some() && macropad(s).is_some());
        h.send(Command::SetBattery(BatteryLook::Shape));
        wait_for(&h, "the macropad in host mode", |s| macropad(s).is_some_and(|d| d.streaming));
        let state = proto::LightState { val: 77, ..Default::default() };
        h.send(Command::SetState { kind: DeviceKind::Keyboard, state, save: false });
        wait_for(&h, "the keyboard's new brightness", |s| keyboard(s).is_some_and(|d| d.state.val == 77));
        h.shutdown();
    }

    /// Battery saving dims with the LED gains only: the gains go down evenly (never to 0, which the
    /// firmware reads as full), "off" also turns the current down, and the look is never touched.
    #[test]
    fn a_device_found_still_dimmed_gets_its_own_brightness_back() {
        let own = proto::LedCal { current: 0x80, gains: [255, 200, 100], default_current: 0x80 };
        let sent = saving_cal(own, 0).unwrap();
        let note = update_dim_note("", DeviceKind::Keyboard, Some((own, sent)));
        let note = update_dim_note(&note, DeviceKind::Macropad, Some((own, saving_cal(own, 50).unwrap())));
        assert_eq!(own_from_note(&note, DeviceKind::Keyboard, sent), Some(own));
        // Not what was sent (the device restarted, or the user changed it): the device's own values.
        assert_eq!(own_from_note(&note, DeviceKind::Keyboard, own), None);
        let note = update_dim_note(&note, DeviceKind::Keyboard, None);
        assert_eq!(own_from_note(&note, DeviceKind::Keyboard, sent), None);
        assert!(own_from_note(&note, DeviceKind::Macropad, saving_cal(own, 50).unwrap()).is_some());
    }

    #[test]
    fn battery_saving_lowers_the_current_first() {
        let own = proto::LedCal { current: 0x80, gains: [255, 200, 100], default_current: 0x80 };
        assert_eq!(saving_cal(own, 100), None);
        // Already at its default current: only the gains can go down
        assert_eq!(saving_cal(own, 50).unwrap().gains, [128, 100, 50]);
        assert_eq!(saving_cal(own, 50).unwrap().current, 0x80);
        let off = saving_cal(own, 0).unwrap();
        assert_eq!((off.gains, off.current), ([1, 1, 1], 1));
        // Callum's keyboard: current 255 over a default of 104. Half is the current alone, so the
        // colours stay exactly as they are.
        let kb = proto::LedCal { current: 255, gains: [255, 255, 255], default_current: 104 };
        assert_eq!(saving_cal(kb, 50).map(|c| (c.current, c.gains)), Some((128, [255, 255, 255])));
        assert_eq!(saving_cal(kb, 90).map(|c| (c.current, c.gains)), Some((230, [255, 255, 255])));
        // 10%: the current stops at 104 and the gains take the rest (25.5 / 104 of full)
        assert_eq!(saving_cal(kb, 10).map(|c| (c.current, c.gains)), Some((104, [63, 63, 63])));
        let mut h = start(|| {}, true);
        wait_for(&h, "both devices", |s| keyboard(s).is_some() && macropad(s).is_some());
        let state = proto::LightState { val: 200, ..Default::default() };
        h.send(Command::SetState { kind: DeviceKind::Keyboard, state, save: false });
        wait_for(&h, "the keyboard at 200", |s| keyboard(s).is_some_and(|d| d.state.val == 200));
        h.send(Command::SetSaving(0));
        std::thread::sleep(Duration::from_millis(1200));
        h.send(Command::SetSaving(100));
        std::thread::sleep(Duration::from_millis(1200));
        let st = h.status.lock().unwrap();
        let d = keyboard(&st).unwrap();
        assert_eq!((d.state.mode, d.state.val), (state.mode, 200), "the look is untouched");
        drop(st);
        h.shutdown();
    }

    /// A light show draws the macropad from its key presses (the pretend macropad "types"), beside a
    /// Linked effect on the keyboard, and wins over the battery picture until it is turned off.
    #[test]
    fn the_light_show_draws_the_macropad() {
        use crate::lightshow::{IdleShow, LightShow, PressLook};
        let mut h = start(|| {}, true);
        wait_for(&h, "both devices", |s| keyboard(s).is_some() && macropad(s).is_some());
        h.send(Command::SetBattery(BatteryLook::Shape));
        wait_for(&h, "the battery picture", |s| s.battery.is_some());
        let show = LightShow { idle: IdleShow::Off, press: PressLook::LightUp, ..Default::default() };
        h.send(Command::SetLights(show));
        h.send(Command::SetLinked(Some(EffectParams::default())));
        wait_for(&h, "the keyboard drawn", |s| keyboard(s).is_some_and(|d| d.streaming));
        // Dark until the pretend macropad presses a key, then that key lights up (and the battery
        // picture, never dark at the top of a shape, is gone)
        wait_for(&h, "a key press lit", |s| {
            s.battery_colors.len() == 24 && s.battery_colors.iter().filter(|c| c.iter().any(|&v| v > 0)).count() == 1
        });
        assert!(macropad(&h.status.lock().unwrap()).is_some_and(|d| d.streaming));
        // Off: the battery picture comes back
        h.send(Command::SetLights(LightShow::default()));
        wait_for(&h, "the battery picture back", |s| {
            s.battery_colors.len() == 24 && s.battery_colors.iter().filter(|c| c.iter().any(|&v| v > 0)).count() > 4
        });
        h.send(Command::SetBattery(BatteryLook::Off));
        h.send(Command::SetLinked(None));
        wait_for(&h, "the macropad back on its own effect", |s| macropad(s).is_some_and(|d| !d.streaming));
        h.shutdown();
    }
}
