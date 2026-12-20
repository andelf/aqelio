//! Manual chord test: `cargo run -p aqelio-inject --example chord -- 'ctrl+shift+v'`
//! Sends the chord (arg, default ctrl+shift+v) to the currently focused window
//! via the virtual-keyboard path. Pair with a foot probe + grim.

use std::time::Duration;

fn main() -> anyhow::Result<()> {
    let chord = std::env::args().nth(1).unwrap_or_else(|| "ctrl+shift+v".into());
    println!("sending chord: {chord}");
    aqelio_inject::send_combo_direct(&chord)?;
    // give the compositor a beat to deliver before the process exits
    std::thread::sleep(Duration::from_millis(100));
    println!("sent");
    Ok(())
}
