# Aqelio

[English](README.md) · [中文](README.zh-CN.md) · [CI](https://github.com/andelf/aqelio/actions/workflows/ci.yml)

**适配 Omarchy 的中文语音输入法。** Aqelio 是面向 Linux Wayland 和 Hyprland 的桌面听写工具，支持中文离线语音识别和中英文混合输入。

Aqelio 是由 [Picc](https://github.com/andelf/picc) 孵化的项目。

- 使用 PipeWire 录音，支持按住说话、切换录音和取消。
- 在前台窗口描边。录音时边框随声音流动，识别时切换为琥珀色呼吸效果。
- 自动选择适合当前应用的粘贴键，保留原剪贴板的各类格式。
- 提供跟随 Omarchy 配色的设置窗口，以及托盘菜单、听写历史和自定义词表。

## 构建

需要 Rust、ALSA 和 PipeWire 开发库，以及供 PipeWire 绑定使用的 libclang。Hyprland 快捷键模块还需要 Lua 5.5 或 5.4 开发文件和 pkg-config。

```sh
cargo build --release --workspace --locked
install -Dm755 -t "$HOME/.local/bin" target/release/{aqelio,aqeliod,aqelio-glow,aqelio-panel,aqelio-tray}
```

首次识别会自动下载 SenseVoice(zh/en/ja/ko/yue,int8,约 230 MB)到
`~/.local/share/aqelio/models/`,或手动 `aqelio models download`。

## 启动

```sh
aqelio serve                        # 前台(调试)
# 或作为 systemd 用户服务:
aqelio service enable               # 写 ~/.config/systemd/user/aqelio.service 并 enable --now
```

## 用

```sh
aqelio status                       # phase / 麦克风 / 模型 / 上一次听写
aqelio record                       # 开始;再按一次(或 aqelio stop)结束并落字
aqelio start / stop / cancel        # 显式会话控制
aqelio transcribe file.wav --insert # 转写文件,可选粘贴进焦点窗口
```

听写结果按 Aqelio 的词表和文本规则处理。Hyprland 根据目标应用发送粘贴键，普通编辑器用
`Ctrl+V`，终端通常用 `Ctrl+Shift+V`，部分应用用 `Shift+Insert`。粘贴后默认恢复原剪贴板的各类格式。
使用剪贴板模式时，识别期间切换窗口会将结果留在剪贴板。要绕开剪贴板，在 **Settings → General → Speech and delivery → Input method** 选择 **Fcitx5 direct input**，并按[插件说明](fcitx5-addon/)安装。

在设置窗口的 **Audio → Other audio while recording** 中，可以选择保持播放、降低音量或临时静音。
也可以运行 `aqelio audio set defaultPlaybackBehavior duck`（`mute` 为临时静音，`keepPlaying` 为保持播放）。
淡入淡出只调整其他应用的播放流，停止或取消录音时会恢复音量。需要 `pactl` 和 PipeWire-Pulse 或 PulseAudio。

### ASR API

在 **Engine → ASR API** 启用，或运行：

~~~sh
aqelio settings set asr_api.enabled true
curl --fail-with-body http://127.0.0.1:8765/v1/audio/transcriptions \
  -F file=@speech.wav -F model=sensevoice-small-int8 -F language=zh
~~~

OpenAI 客户端的 Base URL 填 `http://127.0.0.1:8765/v1`。接口支持 `GET /v1/models`，
返回格式为 `json`（默认）或 `text`，语言可选 `auto/zh/en/ja/ko/yue`。
`whisper-1` 是兼容别名，实际仍由 SenseVoice 识别。支持 WAV、MP3、MPGA、MPEG 音频、MP4、M4A、WebM、FLAC 和 Ogg，
最大 25 MiB、10 分钟，需要支持 `fd` 输入的 FFmpeg。同一时间处理一个 API 请求，结果只通过 HTTP 返回。
API 使用当前本地 SenseVoice 配置；如果当前配置使用远程 HTTP 引擎，API 会改用本地模型。

API 默认关闭，开启后默认只监听本机。可以通过 `asr_api.bind` 和 `asr_api.port` 改地址和端口。
监听非本机地址前，需在守护进程环境里设置 `AQELIO_ASR_API_KEY`；设置后请求需带
`Authorization: Bearer <key>`。跨不受信任的网络时，请使用 HTTPS 反向代理来传输 API 密钥和音频。

## 快捷键（Hyprland / Omarchy）

当 Omarchy 已将 Aqelio 设为默认听写服务时，Alt+Space 切换录音，右 Alt 按住说话。设置页会单独显示这些生效的 Omarchy 快捷键。

```sh
aqelio shortcuts set toggle F8                  # 开始 / 停止
aqelio shortcuts set hold F10                    # 按住说话
aqelio shortcuts set cancel F11                  # 取消
aqelio hyprland install                          # 生成 ~/.config/hypr/aqelio.lua 并挂到 hyprland.lua
hyprctl reload
```

从旧版 Hyprland 快捷键桥接升级时，请安装新版 `aqelio` 和 `aqeliod` 后退出 Hyprland。
在 TTY 或 SSH 中运行 `aqelio hyprland install`，更新两份快捷键配置后再登录。
如果 `aqeliod` 独立于图形会话运行，也需要重启它来启用新版 socket。

以上是可用于并行测试的示例。先用 `superwhisper shortcuts show` 和 `hyprctl binds` 检查实际占用。
快捷键设为 `none` 可关闭。按住说话在物理按键松开时提交，轻敲（300 ms 内）取消。

## 配置 / 词表 / 历史

```sh
aqelio settings show                       # 打印整份 TOML
aqelio settings set general.language '"en"'
aqelio general set tone '"formal"'  # 值都是 JSON
aqelio vocab add "WirePlumber" "韦尔普兰伯" # 词表:让识别认识专名 + 纠正同音误识
aqelio vocab preview "整段文本"             # 看后处理结果
aqelio history list
```

## 托盘、浮层与设置

在系统托盘点击 Aqelio 图标会打开菜单。通过 **Settings** 打开设置，或点击 **Start/Stop recording** 控制录音。设置窗口会跟随 Omarchy 的明暗模式和配色。

~~~sh
aqelio tray-icon           # 注册 StatusNotifierItem 托盘图标
aqelio settings-window    # 直接打开设置窗口
aqelio glow               # 录音时前台窗口边框流动，识别时琥珀色呼吸
~~~

Waybar 自定义模块可用 `aqelio tray --watch` 输出状态 JSON。

## 诊断

```sh
aqelio doctor             # 检查 wayland/hyprland、wl-copy、socket、麦克风、模型、快捷键
```

## 换引擎(OpenAI 兼容端点)

`~/.config/aqelio/config.toml` 里加一个 profile,密钥走环境变量:

```toml
[engine.profiles.groq]
engine = "http"
model = "whisper-large-v3"
baseUrl = "https://api.groq.com/openai/v1"
apiKeyEnv = "GROQ_API_KEY"
```

```sh
aqelio settings set engine.profile '"groq"'     # 切档;'"default"' 切回本地 SenseVoice
```

## 当前范围

- 本地识别支持 SenseVoice。也可配置 OpenAI 兼容的转写和文本整理接口。
- Hyprland 下已验证 GTK 编辑器和 foot 的中英文回填、前台窗口描边、托盘设置入口和 Omarchy 录音入口。
- 后续工作包括本地 GGUF 模型、流式预览、静音分段和 Arch 安装包验证。

## 许可

MIT 或 Apache 2.0。部分听写和文本规则来自 [Picc](https://github.com/andelf/picc)。详见 [MIT](LICENSE-MIT) 和 [Apache 2.0](LICENSE-APACHE)。
