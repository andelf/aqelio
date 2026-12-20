//! Direct `zwp_virtual_keyboard` chord injection.
//!
//! Why this exists: `wtype` uploads a synthetic keymap whose keysyms for
//! modifier keys (Control_L, Shift_L, …) are never bound with `modifier_map`,
//! so on any compositor that derives modifier state from xkb key events
//! (Hyprland/Sway/wlroots) its `-M`/`-m` flags produce *modifierless* key
//! presses — `ctrl+shift+v` used to type a bare `v` into the focused window.
//! (The `modifiers()` mask request it sends is ignored for key translation.)
//!
//! We upload a minimal but CORRECT keymap — each modifier key is declared with
//! `modifier_map Control { … }` etc. — and then send real key down/up events
//! with raw evdev keycodes (the compositor applies the xkb +8 offset). No
//! root, no uinput, no external binary.

use std::io::Write; use std::os::fd::AsFd;
use std::os::unix::fs::OpenOptionsExt;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};

use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1;
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1;

/// (wtype-style name, xkb keysym, evdev code from linux/input-event-codes.h)
const MOD_KEYS: &[(&str, &str, u32)] = &[
    ("ctrl", "Control_L", 29),
    ("control", "Control_L", 29),
    ("shift", "Shift_L", 42),
    ("alt", "Alt_L", 56),
    ("super", "Super_L", 125),
    ("logo", "Super_L", 125),
];

/// Keysym name → evdev code, for everything a paste/edit chord may need.
const NAMED_KEYS: &[(&str, u32)] = &[
    ("a", 30), ("b", 48), ("c", 46), ("d", 32), ("e", 18), ("f", 33), ("g", 34), ("h", 35),
    ("i", 23), ("j", 36), ("k", 37), ("l", 38), ("m", 50), ("n", 49), ("o", 24), ("p", 25),
    ("q", 16), ("r", 19), ("s", 31), ("t", 20), ("u", 22), ("v", 47), ("w", 17), ("x", 45),
    ("y", 21), ("z", 44),
    ("1", 2), ("2", 3), ("3", 4), ("4", 5), ("5", 6), ("6", 7), ("7", 8), ("9", 10), ("0", 11),
    ("escape", 1), ("tab", 15), ("space", 57), ("return", 36), ("enter", 36), ("backspace", 14),
    ("insert", 110), ("delete", 111), ("home", 102), ("end", 107), ("pageup", 104),
    ("pagedown", 109), ("minus", 12), ("equal", 13), ("comma", 51), ("period", 52),
    ("f1", 59), ("f2", 60), ("f3", 61), ("f4", 62), ("f5", 63), ("f6", 64), ("f7", 65),
    ("f8", 66), ("f9", 67), ("f10", 68), ("f11", 87), ("f12", 88),
];

#[derive(Default)]
struct Ctx {
    seat: Option<WlSeat>,
    manager: Option<ZwpVirtualKeyboardManagerV1>,
    seat_version: u32,
    manager_version: u32,
}

impl Dispatch<WlRegistry, ()> for Ctx {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Ctx>,
    ) {
        let wl_registry::Event::Global { name, interface, version } = event else { return };
        if interface == "wl_seat" && state.seat.is_none() {
            // wtype-compatible: seat bound at v<=7. Binding v8+ makes Hyprland
                // reject create_virtual_keyboard ("no memory").
                state.seat = Some(registry.bind::<WlSeat, (), Ctx>(name, version.min(7), qh, ()));
            state.seat_version = version;
        } else if interface == "zwp_virtual_keyboard_manager_v1" && state.manager.is_none() {
            state.manager =
                Some(registry.bind::<ZwpVirtualKeyboardManagerV1, (), Ctx>(name, version, qh, ()));
            state.manager_version = version;
        }
    }
}

impl Dispatch<WlSeat, ()> for Ctx {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Ctx>,
    ) {
    }
}

impl Dispatch<ZwpVirtualKeyboardManagerV1, ()> for Ctx {
    fn event(
        _: &mut Self,
        _: &ZwpVirtualKeyboardManagerV1,
        _: <ZwpVirtualKeyboardManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Ctx>,
    ) {
    }
}

impl Dispatch<ZwpVirtualKeyboardV1, ()> for Ctx {
    fn event(
        _: &mut Self,
        _: &ZwpVirtualKeyboardV1,
        _: <ZwpVirtualKeyboardV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Ctx>,
    ) {
    }
}

/// Minimal keymap for a chord: dense slot keycodes (xkbcommon's strict TEXT_V2
/// parse — used by Hyprland — rejects sparse keymaps with a huge `maximum`),
/// one keysym per slot, real `modifier_map`s, types/compat included from the
/// system rules (resolved by the *compositor's* xkb). Key events carry the
/// SLOT index (the compositor adds the xkb +8 offset); the slot's keysym is
/// what the app sees, so the physical evdev meaning of a code is irrelevant.
fn keymap_text(entries: &[&str]) -> String {
    use std::fmt::Write as _;
    let mut s = String::new();
    s.push_str("xkb_keymap {\nxkb_keycodes \"(unnamed)\" {\nminimum = 8;\n");
    let _ = writeln!(s, "maximum = {};", entries.len() + 8 + 1);
    for i in 0..entries.len() {
        let _ = writeln!(s, "<K{}> = {};", i + 1, i + 8 + 1);
    }
    s.push_str("};\nxkb_types \"(unnamed)\" { include \"complete\" };\n");
    s.push_str("xkb_compatibility \"(unnamed)\" { include \"complete\" };\n");
    s.push_str("xkb_symbols \"(unnamed)\" {\n");
    for (i, keysym) in entries.iter().enumerate() {
        let _ = writeln!(s, "key <K{}> {{[ {keysym} ]}};", i + 1);
    }
    for (i, keysym) in entries.iter().enumerate() {
        let map = match *keysym {
            "Control_L" => Some("Control"),
            "Shift_L" => Some("Shift"),
            "Alt_L" => Some("Mod1"),
            "Super_L" => Some("Mod4"),
            _ => None,
        };
        if let Some(m) = map {
            let _ = writeln!(s, "modifier_map {m} {{ <K{}> }};", i + 1);
        }
    }
    s.push_str("};\n};\n");
    s
}

fn sleep_ms(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// Monotonic milliseconds (CLOCK_MONOTONIC base, same as wtype sends).
/// wl_keyboard timestamps: the compositor keys its input pipeline off these;
/// time==0 events are dropped by Hyprland.
fn now_ms() -> u32 {
    let up = std::fs::read_to_string("/proc/uptime").unwrap_or_default();
    let secs: f64 = up.split_whitespace().next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
    (secs * 1000.0) as u32
}

/// Connect to the compositor and bind the seat + virtual-keyboard manager.
fn connect() -> Result<(Connection, EventQueue<Ctx>, Ctx, QueueHandle<Ctx>)> {
    let conn = Connection::connect_to_env().context("virtual-keyboard: wayland connect")?;
    let mut queue: EventQueue<Ctx> = conn.new_event_queue();
    let qh: QueueHandle<Ctx> = queue.handle().clone();
    let mut state = Ctx::default();
    let _registry = conn.display().get_registry(&qh, ());
    queue.roundtrip(&mut state).context("virtual-keyboard: registry roundtrip")?;
    if state.seat.is_none() {
        bail!("virtual-keyboard: no wl_seat global");
    }
    if state.manager.is_none() {
        bail!("virtual-keyboard: compositor lacks zwp_virtual_keyboard_manager_v1");
    }
    Ok((conn, queue, state, qh))
}

/// True when the compositor exposes the virtual-keyboard manager (capability
/// probe for `doctor`; connects, inspects globals, disconnects).
pub fn virtual_keyboard_available() -> bool {
    connect().is_ok()
}

/// Press `mods` (in order), tap `key`, release `mods` (reverse order) — all as
/// real key events on a virtual keyboard, so the focused app sees a genuine
/// chord. Modifier names follow parse_chord: ctrl/alt/shift/super.
pub fn send_chord_wayland(mods: &[String], key: &str) -> Result<()> {
    let key = key.to_lowercase();
    let mut mod_entries: Vec<(&'static str, u32)> = Vec::new();
    for m in mods {
        let Some((_, sym, evdev)) = MOD_KEYS.iter().find(|(n, _, _)| *n == m.as_str()) else {
            bail!("virtual-keyboard: unknown modifier '{m}'");
        };
        if !mod_entries.iter().any(|(_, c)| *c == *evdev) {
            mod_entries.push((sym, *evdev));
        }
    }
    let Some((ksym, _kev)) = NAMED_KEYS.iter().find(|(n, _)| *n == key).copied() else {
        bail!("virtual-keyboard: unsupported key '{key}' (extend NAMED_KEYS)");
    };

    let (conn, mut queue, mut state, qh) = connect()?;
    let seat = state.seat.take().expect("checked in connect");
    let manager = state.manager.take().expect("checked in connect");

    // Keymap: modifiers + the target key, in dense slots 1..n.
    let mut entries: Vec<&str> = mod_entries.iter().map(|(s, _)| *s).collect();
    let key_slot = entries.len() + 1; // slot of the target key
    let symbol = match ksym {
        "escape" => "Escape".into(), "tab" => "Tab".into(),
        "return" | "enter" => "Return".into(), "backspace" => "BackSpace".into(),
        "insert" => "Insert".into(), "delete" => "Delete".into(),
        "home" => "Home".into(), "end" => "End".into(),
        "pageup" => "Page_Up".into(), "pagedown" => "Page_Down".into(),
        name if name.starts_with('f') && name.len() > 1 => name.to_ascii_uppercase(),
        name => name.to_owned(),
    };
    entries.push(&symbol);
    let text = keymap_text(&entries);
    let path = format!("/tmp/aqelio-vk-{}.xkb", std::process::id());
    // MUST be readable: the fd travels to the compositor via SCM_RIGHTS and
    // is mmap(PROT_READ)'d there — a write-only fd makes the server kill the
    // connection ("no memory" = post_no_memory on mmap EACCES).
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)
        .context("virtual-keyboard: keymap tmpfile")?;
    let _ = std::fs::remove_file(&path); // fd stays valid
    // xkb mmaps the buffer and expects it NUL-terminated (wtype does the same).
    file.write_all(text.as_bytes()).context("virtual-keyboard: keymap write")?;
    file.write_all(&[0u8])?;
    file.flush()?;

    if std::env::var_os("AQELIO_VK_DUMP").is_some() {
        let _ = std::fs::write("/tmp/aqelio-vk-dump.xkb", &text);
    }
    let vk = manager.create_virtual_keyboard(&seat, &qh, ());
    vk.keymap(1 /* WL_KEYBOARD_KEYMAP_FORMAT_XKB_V1 */, file.as_fd(), (text.len() + 1) as u32);
    // Like wtype: force the compositor to ingest the keymap before any keys.
    queue.roundtrip(&mut state).context("virtual-keyboard: keymap roundtrip")?;

    // Keep the modifier map and protocol mask in agreement for compositors
    // that use either source of state for virtual keyboards.
    let mut mask = 0;
    for (index, (symbol, _)) in mod_entries.iter().enumerate() {
        vk.key(now_ms(), (index + 1) as u32, 1);
        mask |= match *symbol {
            "Shift_L" => 1,
            "Control_L" => 4,
            "Alt_L" => 8,
            "Super_L" => 64,
            _ => 0,
        };
    }
    vk.modifiers(mask, 0, 0, 0);
    conn.flush().context("virtual-keyboard: send modifiers")?;
    sleep_ms(30);
    vk.key(now_ms(), key_slot as u32, 1);
    conn.flush().context("virtual-keyboard: send key down")?;
    sleep_ms(25);
    vk.key(now_ms(), key_slot as u32, 0);
    for slot in (1..=mod_entries.len()).rev() {
        vk.key(now_ms(), slot as u32, 0);
    }
    vk.modifiers(0, 0, 0, 0);
    queue.roundtrip(&mut state).context("virtual-keyboard: send key up")?;
    vk.destroy();
    conn.flush().context("virtual-keyboard: flush")?;
    drop(seat);
    drop(manager);
    Ok(())
}
