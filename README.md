# Aqelio

[English](README.md) · [中文](README.zh-CN.md) · [CI](https://github.com/andelf/aqelio/actions/workflows/ci.yml)

**Chinese voice typing for Omarchy.** Aqelio is a desktop dictation app for Linux Wayland and Hyprland. It recognizes Chinese offline and supports dictation that mixes Chinese and English.

Aqelio is a project incubated by [Picc](https://github.com/andelf/picc).

- Record through PipeWire using push-to-talk, a recording toggle, or the CLI.
- See a flowing outline around the focused window while recording and an amber pulse during recognition.
- Paste using the focused app’s shortcut and restore the original clipboard formats afterward.
- Manage vocabulary, formatting, and history in a settings window that follows the Omarchy palette.

## Build and start

Install Rust, the ALSA and PipeWire development libraries, libclang for the PipeWire bindings, and the Lua 5.5 or 5.4 development files and pkg-config for the Hyprland shortcut module. Build the binaries and install them in a directory on your PATH.

~~~sh
cargo build --release --workspace --locked
install -Dm755 -t "$HOME/.local/bin" target/release/{aqelio,aqeliod,aqelio-glow,aqelio-panel,aqelio-tray}
aqelio service enable
~~~

Aqelio downloads the default SenseVoice model on first use into ~/.local/share/aqelio/models/. Run aqelio models download to fetch it in advance.

## Dictate

In **Audio → Other audio while recording**, choose to keep playing, lower the volume, or temporarily mute other apps.
You can also run `aqelio audio set defaultPlaybackBehavior duck`, with `mute` and `keepPlaying` as alternatives.
Other playback streams fade back when you stop or cancel recording. This requires `pactl` and PipeWire-Pulse or PulseAudio.

### ASR API

Enable **Engine → ASR API** in settings, or run:

~~~sh
aqelio settings set asr_api.enabled true
curl --fail-with-body http://127.0.0.1:8765/v1/audio/transcriptions \
  -F file=@speech.wav -F model=sensevoice-small-int8 -F language=en
~~~

OpenAI clients can use `http://127.0.0.1:8765/v1` as their base URL. The API supports
`GET /v1/models`, `response_format=json` (default) or `text`, and `language=auto|zh|en|ja|ko|yue`.
The `whisper-1` model name is accepted as a compatibility alias and still runs SenseVoice.
It requires FFmpeg with the `fd` input protocol. Supported uploads are WAV, MP3, MPGA,
MPEG audio, MP4, M4A, WebM, FLAC and Ogg, up to 25 MiB and 10 minutes per request.
It processes one HTTP transcription at a time and does not paste results or add them to history.
It uses the active local SenseVoice profile, or the managed local model if the active profile uses HTTP.

The API is off by default and listens on loopback when enabled. You can adjust `asr_api.bind`
and `asr_api.port`. A non-loopback address requires `AQELIO_ASR_API_KEY` in the daemon's
environment. When that variable is set, send `Authorization: Bearer <key>`. Use an HTTPS
reverse proxy to carry the key and audio over an untrusted network.

If Omarchy uses Aqelio as its dictation backend, **Alt+Space** toggles recording and **Right Alt** is push-to-talk. Aqelio shows these active bindings separately in **Shortcuts**.

For independent shortcuts in a Hyprland Lua setup, choose unused keys. The following bindings are examples for testing alongside another dictation app.

~~~sh
aqelio shortcuts set toggle F8
aqelio shortcuts set hold F10
aqelio shortcuts set cancel F11
aqelio hyprland install
hyprctl reload
~~~

To upgrade from the old Hyprland shortcut bridge, install both new binaries and
sign out of Hyprland. Run `aqelio hyprland install` from a TTY or SSH to
regenerate both shortcut files before signing in again. If you run `aqeliod`
outside the graphical session, restart it to activate the new socket.

~~~sh
aqelio record                          # Toggle dictation
aqelio cancel                          # Discard the current recording
aqelio transcribe recording.wav --insert
aqelio status                          # Check the daemon, microphone, and model
aqelio doctor
~~~

Most editors receive Ctrl+V. Terminals usually receive Ctrl+Shift+V, and apps such as Emacs and Neovide use Shift+Insert. In clipboard mode, if focus changes during recognition, Aqelio leaves the result on the clipboard. Select **Fcitx5 direct input** under **Settings → General → Speech and delivery → Input method** to submit through the [Fcitx5 addon](fcitx5-addon/) without using the clipboard.

## Tray, overlay, and settings

~~~sh
aqelio tray-icon           # Register the system tray icon
aqelio settings-window     # Open the settings window directly
aqelio glow                # Show the recording and recognition overlay
~~~

Click the tray icon to open the menu. **Settings** opens the panel, and **Start/Stop recording** controls dictation. A custom Waybar module can use aqelio tray --watch to stream status JSON.

Use **Formatting** to control punctuation and spacing between Chinese, Latin text, and numbers. **Vocabulary** supports custom words and replacements. **History** shows previous dictations.

## Recognition engines

Aqelio uses SenseVoice locally and supports OpenAI-compatible audio transcription endpoints. Add a profile to ~/.config/aqelio/config.toml and keep the API key in an environment variable.

~~~toml
[engine.profiles.groq]
engine = "http"
model = "whisper-large-v3"
baseUrl = "https://api.groq.com/openai/v1"
apiKeyEnv = "GROQ_API_KEY"
~~~

~~~sh
aqelio settings set engine.profile '"groq"'
~~~

Local GGUF models, real-time previews, silence segmentation, and Arch package validation are future work. See the [design notes](DESIGN.md) for more context.

## License

MIT or Apache 2.0. Some dictation and text-processing code comes from [Picc](https://github.com/andelf/picc). See [MIT](LICENSE-MIT) and [Apache 2.0](LICENSE-APACHE).
