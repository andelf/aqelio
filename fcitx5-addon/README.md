# aqelio-fcitx5

> Status: **compiles cleanly** (fcitx5 5.1.24 headers need C++20; use
> `scripts/build-fcitx5-addon.sh`, g++ + pkg-config, no cmake/ECM needed).
> **Known issue on this machine (2026-12-19): loading ANY out-of-tree addon
> from a user dir (incl. a 20-line no-op addon) SIGSEGVs fcitx5 5.1.24 inside
> `InputMethodManager::load` (garbage `InputMethodEntry` this-ptr) — likely a
> packaging/RTTI issue with the Arch fcitx5 build + GCC 16, not addon code
> (ELF deps/exports match the official clipboard addon; the addon's own
> constructor succeeds). Do NOT enable until investigated: it crash-loops the
> input method. The Rust side is fully wired (`inject.method=fcitx5` →
> `fcitx5_commit()` → clipboard fallback), so this channel is simply dormant.

A small fcitx5 addon giving aqelio a **direct text-commit channel**: the
daemon writes `{"text":"…"}\n` to
`$XDG_RUNTIME_DIR/aqelio/fcitx5.sock`, the addon commits the text into the
last-focused input context (proper CJK commit — no clipboard round-trip, no
keystrokes, input-method state untouched) and answers `ok\n`.
The daemon falls back to clipboard+paste whenever the socket is missing or
answers an error, so nothing breaks if you don't build this.

## Build (Arch Linux)

```sh
sudo pacman -S --needed fcitx5 extra-cmake-modules cmake make
cmake -B build -DCMAKE_BUILD_TYPE=Release
cmake --build build
```

> Note: on Arch the fcitx5 package ships the headers and CMake config
> (`/usr/lib/cmake/Fcitx5Core`). On other distros install `libfcitx5-dev`
> / `fcitx5-devel` + `extra-cmake-modules`.

## Install

```sh
sudo cmake --install build
# per-user instead:
#   install -Dm644 build/src/libaqelio-fcitx5.so ~/.local/share/fcitx5/addon/aqelio-fcitx5.so  # path per your FCITX_INSTALL_ADDONDIR
#   install -Dm644 build/aqelio-fcitx5.conf ~/.local/share/fcitx5/addon/aqelio-fcitx5.conf     # actually pkgdata/addon/
```

Then enable the addon (`fcitx5-configtool` → Addons → "Aqelio Commit") and
**restart fcitx5**:

```sh
fcitx5 -r -d   # replaces the running instance; your typing continues
```

⚠️ Restarting fcitx5 briefly interrupts input in every window — do it when you
expect it, not as part of an unattended install.

Finally tell aqelio to prefer this channel:

```sh
aqelio settings set inject.method '"fcitx5"'
```

Verify:

```sh
ls -l "$XDG_RUNTIME_DIR/aqelio/fcitx5.sock"   # exists once fcitx5 loaded the addon
echo '{"text":"测试提交"}' | socat - UNIX-CONNECT:"$XDG_RUNTIME_DIR/aqelio/fcitx5.sock"
# → ok  (and 测试提交 appears in the focused text field)
```

## Files

| path | role |
|---|---|
| `src/aqelio.{h,cpp}` | addon: socket listener on the fcitx5 event loop, JSON line parse, `InputContext::commitString` |
| `src/factory.cpp` | `AddonFactory` + `FCITX_ADDON_FACTORY` export |
| `aqelio-fcitx5.conf.in` | addon metadata (`Library=aqelio-fcitx5`) |
| `CMakeLists.txt` | uses `add_fcitx5_addon` like fcitx5's own modules |

The addon binds `fcitx5.sock` with mode 0600 and refuses to clobber a live
listener. Committing goes to `lastFocusedInputContext()` (fallback: any
focused context), matching where Ctrl+V would have landed.
