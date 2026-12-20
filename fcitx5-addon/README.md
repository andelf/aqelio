# Aqelio Fcitx5 addon

The addon uses `InputContext::commitString()` to submit dictated Unicode text
through Fcitx5 without touching the clipboard.

## Install on Omarchy

Install Fcitx5, a C++20 compiler and pkg-config, then run this from the repository root.

```sh
./scripts/build-fcitx5-addon.sh
```

The script installs the library and its metadata in `~/.local/share/fcitx5/addon`
by default. Run `systemctl --user edit omarchy-fcitx5.service` and add this drop-in.
If you already set `FCITX_ADDON_DIRS`, keep your existing paths in the list.

```ini
[Service]
Environment="FCITX_ADDON_DIRS=%h/.local/share/fcitx5/addon:/usr/lib/fcitx5"
```

With a custom `XDG_DATA_HOME`, substitute the directory printed by the build
script. Restart Fcitx5 to load the addon, then select **Fcitx5 direct input**
under **Settings → General → Speech and delivery → Input method** or use the CLI.

```sh
systemctl --user restart omarchy-fcitx5.service
aqelio settings set inject.method '"fcitx5"'
```

Use `./scripts/build-fcitx5-addon.sh -n` to build without installing. Fcitx5
5.1.24 crashes at startup when the addon is registered as `Category=Extra`.
The addon uses `Category=Module`.

## Verify or switch back

Focus a text field and run `aqelio inject-test '听写测试 Aqelio'`. The CLI should
report `fcitx5`, and the text should appear in the field. If the addon or input
context is unavailable, Aqelio reports the delivery error and keeps the
transcript in history when history is enabled.

```sh
aqelio settings set inject.method '"clipboard"'
```
