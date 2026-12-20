use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=src/shortcut_socket.c");
    println!("cargo:rerun-if-env-changed=CC");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");
    let (lua, cflags) = ["lua5.5", "lua5.4"]
        .into_iter()
        .find_map(|lua| {
            let flags = Command::new("pkg-config")
                .args(["--cflags", lua])
                .output()
                .expect("run pkg-config for Lua");
            flags.status.success().then_some((lua, flags.stdout))
        })
        .expect("install Lua 5.5 or 5.4 development files");
    println!("cargo:rustc-env=AQELIO_TEST_LUA={lua}");
    let module = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("aqelio-shortcuts.so");
    let status = Command::new(env::var_os("CC").unwrap_or_else(|| "cc".into()))
        .args(String::from_utf8(cflags).unwrap().split_whitespace())
        .args([
            "-O2",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-shared",
            "-fPIC",
            "src/shortcut_socket.c",
            "-o",
        ])
        .arg(module)
        .status()
        .expect("run C compiler for the Hyprland shortcut module");
    assert!(status.success(), "compile the Hyprland shortcut module");
}
