//! Byte-for-byte replication of what `wtype x` does on the wire, using the
//! same wayland-protocols-misc bindings as keyinject — bisect experiment:
//! if this works and send_chord_wayland fails, the bug is in our call pattern;
//! if both fail, something about our process/connection state.


use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::fs::OpenOptionsExt;
use std::time::Duration;

use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};

use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1;
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1;

struct S;
impl Dispatch<WlRegistry, GlobalListContents> for S {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlSeat, ()> for S {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: <WlSeat as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<ZwpVirtualKeyboardManagerV1, ()> for S {
    fn event(
        _: &mut Self,
        _: &ZwpVirtualKeyboardManagerV1,
        _: <ZwpVirtualKeyboardManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<ZwpVirtualKeyboardV1, ()> for S {
    fn event(
        _: &mut Self,
        _: &ZwpVirtualKeyboardV1,
        _: <ZwpVirtualKeyboardV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

fn main() {
    let conn = Connection::connect_to_env().unwrap();
    let (globals, mut queue) = registry_queue_init::<S>(&conn).unwrap();
    let qh = queue.handle();

    let seat: WlSeat = globals.bind(&qh, 1..=7, ()).unwrap(); // wtype binds seat version ≤7
    let mgr: ZwpVirtualKeyboardManagerV1 = globals.bind(&qh, 1..=1, ()).unwrap();

    let keymap = "xkb_keymap {\n\
xkb_keycodes \"(unnamed)\" {\nminimum = 8;\nmaximum = 10;\n<K1> = 9;\n};\n\
xkb_types \"(unnamed)\" { include \"complete\" };\n\
xkb_compatibility \"(unnamed)\" { include \"complete\" };\n\
xkb_symbols \"(unnamed)\" {\nkey <K1> {[ x ]};\n};\n};\n\0";
    eprintln!("keymap bytes: {}", keymap.len());

    let mut f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).mode(0o600).open("/tmp/wtype-clone-xkb").unwrap();
    std::fs::remove_file("/tmp/wtype-clone-xkb").unwrap();
    f.write_all(keymap.as_bytes()).unwrap();
    f.flush().unwrap();

    let vk: ZwpVirtualKeyboardV1 = mgr.create_virtual_keyboard(&seat, &qh, ());
    vk.keymap(1, f.as_fd(), keymap.len() as u32);
    vk.key(0, 1, 1);
    vk.key(0, 1, 0);
    queue.roundtrip(&mut S).ok();
    vk.destroy();
    conn.flush().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    println!("wtype-clone sent x");
}
