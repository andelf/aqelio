# aqelio 设计文档

日期：2026-12-20。当前实现包括原生 PipeWire 采集、Hyprland 快捷键和回填、录音／识别边框、Omarchy 主题设置面板及托盘菜单。
后续章节包含原始设计和阶段记录。当前用法以 [中文 README](README.zh-CN.md) 为准。

## 1. 动机与目标

替换 Superwhisper(本机 `superwhisper-bin 1.4.1`,systemd user service)的原因:

1. **模型不可自定义** — 离线模式锁死 Cohere Transcribe Q4(`cohere-transcribe-03-2026-Q4_K_M.gguf`)+ S1 Mini(`s1-mini-v080-iq4_xs.gguf`),无法换成本机表现更好的模型。
2. **模型性能差** — 实测最近一次听写:21.4 s 中文语音,ASR 3.6 s、释放到落字 3.7 s(`superwhisper status` 的 `release_to_text_ms=3693`)。
3. **缺选项** — 需要的开关(语言、风格、注入方式、模型、VAD 行为等)没有暴露。

要保留/借鉴的 Superwhisper 优点:

- **edgeGlow**:录音期间聚焦窗口四周的边缘流动光效(用户点名要抄)。
- 快捷键语义:按住说话/松开落字、轻敲取消、tap+hold 修正模式(picc 的 `hotkey.rs` 状态机与此一致)。
- daemon + 控制 socket 架构(面板/TUI/脚本都是薄客户端)。
- 词表(vocabulary)、历史、`keepMicrophoneReady`(防首字被吃)。

非目标(v1 不做):云端账号体系、多机同步、macOS/Windows。

## 2. 本机环境约束

| 项 | 值 | 含义 |
|---|---|---|
| CPU | Intel Core Ultra 9 285HX(Arrow Lake-HX),24 核 | CPU int8 推理充裕,是 ASR 主路径 |
| GPU | 核显仅 4 个 Xe 核(Arc iGPU),无独显、无 CUDA | 大模型可走 Vulkan(llama.cpp),但 ASR 上 iGPU 收益预计有限;Vulkan 留给后续 LLM |
| NPU | 有:`00:0b.0 [8086:ad1d]` = **NPU3720**(与 Meteor Lake 同代,13 TOPS INT8),已绑 in-tree `intel_vpu` 驱动,固件 `vpu_37xx_v1.bin`,`/dev/accel/accel0`(另有 GNA `[8086:ae4c]`,未绑定,可忽略) | 能用但算力弱,详见 §2.1 —— **不进 v1**;若做,放"实验性 engine"里程碑 |
| RAM | ~202 GB | 大 CPU 推理与常驻多模型无压力 |
| 音频 | PipeWire 1.6.12 + WirePlumber | 采集用 cpal(PipeWire 后端)即可;Superwhisper 还替换了 WirePlumber 的 suspend hook 来保活麦克风 |
| 桌面 | Hyprland(Omarchy) | 有 Lua 插件体系(`hl.*`),layer-shell 可用;Superwhisper 正是用它做快捷键与 glow 定位 |
| 麦克风 | Olympus DR Series USB(mono)+ 内置 | 设备选择必须可配 |
| 语言 | 听写语言 `zh`,混合英文术语;picc 另有 de-en 调研 | 默认模型要中文强、中英混说稳 |
| 工具链 | rustc/cargo 1.100 | crates:`ort 2.0-rc15`、`cpal 0.18`、`sherpa-onnx 2.0`(k2-fsa 官方 Rust 绑定,默认 static:构建时从 GitHub release 下载预编译静态库,不走 CMake;已替换弃用的 sherpa-rs) |

### 2.1 Intel NPU 现状调研(2026-12,结论:NPU 不进 v1)

栈(kernel→应用,均已核实):

- **内核**:`intel_vpu`(in-tree DRM accel)在本机 ad1d 上正常工作。
- **UMD**:`intel/linux-npu-driver`(Level Zero 插件 `libze_intel_npu.so`),官方文档 Arrow Lake 自 **v1.5.0** 起支持;Arch extra 已打包:`intel-npu-driver 1.39.1`、`intel-npu-compiler`、`openvino(+ -intel-npu-plugin / -intel-gpu-plugin)2026.5.1`、`intel-compute-runtime`、`ggml-openvino`。本机已装 `level-zero-loader 1.34.0`,**未装** openvino/npu-driver;用户不在 `render` 组(用前需加)。
- **OpenVINO NPU 插件**:支持列表明确含 **NPU3720 / 0xAD1D**;**不支持 dynamic shapes**(SenseVoice 变长输入必须 padding/bucket 成静态 shape);2026.1 起默认 compiler-in-plugin;AOT 需显式 `ov::intel_npu::platform=3720`。
- **ONNX Runtime**:OpenVINO EP 支持 NPU(FP16);动态输入需 `reshape_input` 给静态边界,不支持的算子回退 CPU。
- **sherpa-onnx**:PR #3910(2026-09 合并)起 v1.13.8 原生提供 `--provider=openvino`(默认 device_type=NPU,有 OPENVINO.md);需自建带 OV EP 的 onnxruntime。作者自述**小模型在 NPU 上提速不明显,收益主要是功耗**。另:绑定库已从 thewh1teagle/sherpa-rs(已弃用)迁到 k2-fsa 官方 `sherpa-onnx` crate(M0 即采用)。

结论与建议:

1. **CPU int8 保持主路径**:SenseVoice-small 是非自回归单次前向,24 核 CPU 上十几秒语音 <1 s 出结果;NPU3720 只有 13 TOPS(Intel 最弱一档,LNL 才 48T),未必更快,首次编译还多花数秒(靠 OV 编译缓存缓解)。
2. 若将来验证:约半小时路径 —— `pacman -S openvino python-openvino intel-npu-driver openvino-intel-npu-plugin` → 加 `render` 组 → python-openvino 把 SenseVoice 固定 shape(如 15 s/30 s 两档)compile 到 `"NPU"` 跑 RTF,与 CPU 对比;值得再上 sherpa-onnx `--provider=openvino`。**放"实验性 engine"里程碑(M3+)**,不进 v1。
3. Whisper 走 OpenVINO GenAI NPU 路径(NPUW)2026-12 仍有大量 open PR,未成熟。GNA 可忽略。3720 上的 ASR 实测数字无公开基准(未确认)。

来源:intel/linux-npu-driver docs、OpenVINO intel_npu 插件 README、docs.openvino.ai 2026、onnxruntime.ai OpenVINO-EP 文档、k2-fsa/sherpa-onnx PR #3910 + OPENVINO.md(v2.0.4)、archlinux.org/packages(extra)、Wikipedia Arrow Lake(285HX 13 TOPS)。

## 3. 调研结论 A:picc 已有的可搬资产

picc(/home/mono/Work/picc,macOS Rust 听写工具)已有完整管线,**纯 Rust 部分可近乎原样搬入**:

### 3.1 直接复用(改链接不改逻辑)

| picc 资产 | 作用 | 搬入方式 |
|---|---|---|
| `crates/picc-speech/src/postprocess.rs` | 全半角、CJK↔Latin 空格、标点整理,纯函数带测试 | 原样复制 |
| `crates/picc-speech/src/hotkey.rs` | hold/tap/tap+hold 状态机(`HotkeyPolicy`) | 原样复制,只换按键事件源 |
| `crates/picc-speech/src/session.rs` | start/stop/cancel 原子信号 | 原样复制 |
| `crates/homophone-replacer/` | 同音热词替换(pinyin 词典 66k 条 + 规则集 + HMR1 缓存) | 原样复制 |
| `crates/picc-speech/src/models.rs` | 模型自动下载(HF→GitHub 回退,sha 校验可加) | 小改(路径、镜像) |
| `dictation_streaming/recognizer.rs` | sherpa-onnx Online API FFI + 三条 endpoint 规则(2.4s/1.2s/20s) | 原样移植 |
| `text_sink.rs` 的策略表 | 按 app 决定"直接键入 / 只剪贴板 / 禁全选替换"(终端、浏览器、Electron 分类) | 逻辑保留,key 换成 app-id/WM_CLASS |
| `voice_correct.rs` 的 Silero VAD 分段→并行 ASR→按序拼接 | 长句分段识别 | 逻辑移植 |
| `dictation_pause.rs` | 停顿即重写(在光标处改写会话文本) | 高级特性,v2 |

### 3.2 macOS 专属,需 Linux 重写(接口形状保留)

| macOS | aqelio(Linux) |
|---|---|
| AVAudioEngine tap(`audio.rs`) | cpal 采集 → f32 mono + 重采样到 16k(下游完全一致) |
| CGEventTap 修饰键监听 | 方案见 §5.1(Hyprland Lua bridge 或 evdev) |
| `type_text`(CGEvent unicode)/ NSPasteboard | 见 §5.4(uinput / clipboard+paste / fcitx5) |
| AXUIElement 读写聚焦文本 | AT-SPI2(能力弱、覆盖不全,按 Superwhisper 的实践:以剪贴板为主) |
| SFSpeechRecognizer 引擎 | 删除,无对应物 |
| NSStatusItem/NSPanel 声波胶囊 | tray + layer-shell 浮层 |

### 3.3 picc 内模型实测记录

| 模型 | 形态 | 语言 | 结论 |
|---|---|---|---|
| SenseVoice small(int8 onnx,~230 MB) | 离线整段 | zh/en/ja/ko/yue,自带标点/ITN | picc 主推,`--engine sensevoice`;速度基准 |
| 流式 Zipformer zh-xlarge(int8,~726 MB) | Online 流式 | zh | `dictation-streaming` 实验;真流式 partial |
| Paraformer zh+en | 离线/流式 | zh/en | 自动按文件探测 |
| Fun-ASR-Nano(int8,~715 MB,带 Qwen3-0.6B tokenizer) | 离线 | 31 语 | `dictation-ng` 试验,**README 标注慢、不推荐** |
| Parakeet TDT 0.6B v3 | 离线 | de + 25 欧洲语 | `--engine parakeet-de`(WER de 7.4%) |
| Silero VAD(小) | — | — | 分段与静音裁剪 |
| whisper 系/Qwen3-ASR/Moonshine/Canary 等 | — | — | 仅 `german-english-asr-research.md` 调研,未接线 |

## 4. 调研结论 B:Superwhisper  Linux 版内部架构(抄作业对象)

从 `/opt/superwhisper`(`run.sh`、`bin/*`、strings)与 `~/.config/superwhisper` 观察:

- **daemon**(`bin/superwhisper`,Rust):PipeWire 采集(专用 stream `superwhisper-capture`,读设备延迟对齐)、会话编排、历史(sqlite `WAL`)、`$XDG_RUNTIME_DIR/superwhisper/control.sock` 上的 **NDJSON 控制协议**(`status`/`models_get`/`general_get`/`audio_get`/`history_list`…)。所有 UI(bar 面板 `superwhisper-panel` 插件、settings 窗口、CLI)都只是 socket 客户端。
- **workers**:`asr-worker`(llama.cpp GGUF,Vulkan/CPU 两版,`SW_ASR_BACKEND=auto|cpu|cuda|vulkan`)、`cleanup-worker(-vulkan)`(S1 Mini,Qwen3 chat template,做风格/整理,`cleanupGpuLayers` 控制卸载层数)、`cloud-worker`。
- **onnxruntime**(`libonnxruntime.so`):Silero VAD(`vad-v2.onnx`)+ 声学词表(`supervocab`,把词表编成声学 needles 做音级纠错)。
- **快捷键**:Omarchy Hyprland 的 Lua 插件跑 `shortcuts.lua`,起一个 `shortcut-bridge` 子进程,**按键事件经 stdio JSON 流入 daemon**("observed, not consumed"),Hyprland `bind` 产生边沿。不需要 root。
- **edgeGlow**:独立 layer-shell 客户端(命名空间 `superwhisper-edge-glow` / `superwhisper-indicator`),**自己逐帧画动画**;通过 Hyprland IPC(`hl.get_active_window()` / socket)拿聚焦窗口几何并对准;给这两类层加 `no_anim` 的 layer rule 防止 Hyprland 淡入干扰;还有个 `superwhisper-indicator` 小二进制画录音指示。
- **文本注入**:剪贴板绕过(paste 后 1 s 恢复原剪贴板,`restoreClipboardTimeDelay`)、按应用定制 `paste-keys.json`(不同 app 粘贴组合键不同)、**fcitx5 socket(`superwhisper-fcitx5.sock`)直写 CJK**(textCommit)、`linux.textCommit` 开关。
- **keepMicrophoneReady**:替换 WirePlumber suspend hook,麦克风半睡,Hyprland 下 10 min 无键鼠才睡 —— 解决首字丢失。
- 模型清单在 `assets/models.json`(HF `handy-computer/*` GGUF + sha256),`linux.modelDirectory` 可指到别处——但**可换的只有它内置的几款**,这就是要替换它的核心原因。

## 5. aqelio 架构设计

```
 hotkey(Hyprland lua bridge / evdev)      麦克风(cpal→PipeWire)
        │ 键事件 JSON                            │ f32 mono
        ▼                                        ▼
   ┌──────────────────────── aqeliod(daemon, tokio)────────────────────────┐
   │ session 状态机(hotkey.rs 移植)→ recorder(+Silero VAD 分段)          │
   │        │                                                               │
   │        ▼                                                               │
   │ ASR 引擎抽象 trait ──┬─ sherpa(SenseVoice/Paraformer/Zipformer-stream)│
   │                      ├─ llama(whisper GGUF / cohere / Voxtral…)      │
   │                      └─ http(OpenAI 兼容 /v1/audio/transcriptions)   │
   │        ▼                                                               │
   │ 后处理:homophone-replacer → postprocess 规则 → (可选)LLM 整理         │
   │        ▼                                                               │
   │ 注入:text_sink 策略(clipboard+Ctrl+V / uinput / fcitx5 commit)        │
   └───────────────┬───────────────────────────────┬───────────────────────┘
                   │ control.sock (NDJSON)          │ 状态事件(phase/RMS/geometry)
                   ▼                                ▼
        CLI / TUI / omarchy 面板 / 历史      glow 浮层(layer-shell,自绘动画)
```

### 5.1 快捷键
- 首选 **Hyprland Lua bridge**(同 Superwhisper):安装时往 `~/.config/hypr/` 落一段 lua,绑定用户配置的组合键(默认 `Ctrl+Alt+Space` toggle、`RightAlt` hold),按键经 stdio 进 daemon。无特权、无竞态。
- 兜底 **evdev** 监听(`/dev/input` 原始事件,需 input 组):用于非 Hyprland 会话。
- 语义直接移植 `hotkey.rs`:hold=录,release=交字;短按(<300 ms)取消;tap+hold=修正模式(v2)。

### 5.2 ASR 引擎抽象(解决"模型不可自定义")
```rust
trait Engine {  // 异步 worker 子进程或进程内
    fn transcribe(&self, pcm: &[f32], lang: Lang, hints: &[String]) -> Result<Segments>;
    // 流式引擎额外:fn stream(&self) -> impl Stream<Item = Partial>;
}
```
配置(TOML,`~/.config/aqelio/config.toml`)以 **profile** 描述一套引擎+模型:
- `engine="sherpa"`:`model_dir`(SenseVoice/Paraformer/zipformer 任一 sherpa 布局,离线/流式按文件探测——picc 已有探测代码)、`provider=cpu|cuda|vulkan`、`language`、`use_itn`。
- `engine="llama"`:任意 **GGUF 音频模型**(whisper 全系、cohere-transcribe 等)、`ngl` 卸载层数、`vulkan|cpu`、`flash_attn`。子进程复用 llama.cpp 的 `whisper-cli`/server,或直接依赖 llama.cpp-cpp。
- `engine="http"`:任意 **OpenAI 兼容端点**(`base_url`+`api_key_env`+`model`),覆盖 Groq/OpenRouter/自建 vLLM(Qwen3-ASR)/whisper.cpp server——弱机器也能用强模型。
- 模型管理沿用 picc `models.rs`:manifest(JSON+sha256+镜像 URL)、首次自动下载到 `~/.local/share/aqelio/models/`、`aqelio models download/list/remove`。

默认 profile 建议(本机 zh 为主):**SenseVoice-small int8**(快、自带标点、CPU 即可)做即时档;**whisper large-v3 GGUF(Vulkan)**做准确档;**流式 zipformer-zh** 做实时预览档(可选,默认关)。

**引擎现状(2026-12-19)**:`sherpa`(本地 SenseVoice)与 `http`(OpenAI 兼容 `/audio/transcriptions`,multipart 传 16-bit wav)已实现并端到端验证;`llama`/流式待 M3 续。`engine=http` profile 示例(`[engine.profiles.groq]`):

```toml
[engine.profiles.groq]
engine = "http"
model = "whisper-large-v3"
baseUrl = "https://api.groq.com/openai/v1"
apiKeyEnv = "GROQ_API_KEY"   # bearer token 取自该环境变量;密钥不进配置文件/进程参数
```

切档:`aqelio settings set engine.profile '"groq"'`(或面板 Engine 页)。失败时保留原文不丢听写。

### 5.3 edgeGlow 与指示器

- `aqelio-glow` 通过 layer-shell 在每块屏幕上建立输入透明的浮层。浮层使用完整屏幕坐标，包括状态栏保留区域。
- 窗口与屏幕的位置来自 Hyprland IPC。录音时沿当前窗口边框流动，亮度随音量变化。识别时使用琥珀色呼吸效果，结束后淡出。也可以选择胶囊指示器。

### 5.4 文本回填

- 默认经 Wayland 剪贴板投递。Hyprland 按窗口地址发送应用对应的粘贴键，其他兼容的 Wayland 合成器可走虚拟键盘。剪贴板恢复保留原来的 MIME 格式。
- fcitx5 直写通过独立插件提供。插件不可用时回退到剪贴板。当前机器的插件加载问题见 [插件说明](fcitx5-addon/)。
- 读取输入框和确认粘贴属于后续工作。

### 5.5 后处理管线(顺序)
1. ASR 原文(SenseVoice 自带标点/ITN;whisper 需补标点)。
2. **homophone-replacer**:词表(`~/.config/aqelio/terms.txt`)→ 拼音规则(原 crate)。
3. `postprocess.rs` 规则(空格/标点/全半角),可配。
4. 可选 **LLM 整理**(默认关):OpenAI 兼容 chat 端点(用户自选模型),`tone` 风格档、`{transcript}` 模板;对齐 Superwhisper cleanup-worker 的角色但完全开放。
5. 声学词表(Superwhisper supervocab 式)→ 研究项,不做承诺。

### 5.6 其他保留特性
- 控制协议 `control.sock`:NDJSON 命令(`status`/`settings_get|set`/`models_*`/`history_*`/`record start|stop|cancel`/`transcribe <file> --insert`),协议直接**参考 Superwhisper PROTOCOL.md**,面板/TUI 皆客户端;Omarchy bar 插件可后期直接改 `superwhisper-panel`。
- 历史:`~/.local/share/aqelio/history.jsonl`(默认只存文本,录音可配保留期)。
- `keepMicrophoneReady`:v1 简化版(常驻 cpal stream,设备热切换重连),WirePlumber hook 替换作后续项。
- systemd user service + `aqelio doctor`。

## 6. Workspace 布局

实际落地布局(2026-12-19,M1 后):

```
aqelio/
├─ crates/
│  ├─ aqelio-core/        # paths/config(含 revision 校验)/session/hotkey/postprocess/resample/wav/models 下载/NDJSON 协议
│  ├─ aqelio-homophone/   # 原样搬 homophone-replacer(lexicon 已 include_str! 内嵌)
│  ├─ aqelio-capture/     # cpal:record_until_enter(CLI)+ Recorder(daemon 常驻热流,begin/end/cancel 门控,RMS)
│  ├─ aqelio-asr/         # 官方 sherpa-onnx crate 的 SenseVoice 封装(离线整段)
│  ├─ aqelio-inject/      # Wayland 剪贴板 + 应用粘贴键 + fcitx5 socket 客户端
│  ├─ aqelio-daemon/      # aqeliod:纯 std 线程;状态机、hotkey 门控、ASR worker、历史、词表、音效、LLM 整理
│  ├─ aqelio-glow/        # edgeGlow/pill layer-shell 浮层客户端
│  └─ aqelio-panel/       # eframe/egui 设置面板(纯 control.sock 客户端)
├─ fcitx5-addon/          # 非 cargo 成员:C++ fcitx5 插件(监听 aqelio/fcitx5.sock,commitString)
├─ src/main.rs + local.rs # aqelio CLI(薄客户端;无 daemon 时本地兜底;bridge/hyprland/service/doctor/tray)
└─ DESIGN.md
```

要点:**不引入 tokio**(每连接一线程足够,依赖更干净);glow 用 SCTK 与 Wayland 共享内存绘制;面板用 `eframe + egui`(Wayland/X11 自适配)。

## 7. 里程碑

- **M0 骨架 ✅**(2026-12-19):`aqelio record/transcribe/devices/models`,cpal+SenseVoice+wl-clipboard 端到端;后迁官方 sherpa-onnx 绑定。
- **M1 daemon 化 ✅**(2026-12-19):`aqeliod` + NDJSON `control.sock`(status/settings_*/vocab_*/history_*/models_*/devices_list/transcribe_file/session 控制/shortcut_event)、session 状态机(hold/tap-cancel/toggle/cancel)、Hyprland lua bridge 生成与 install/uninstall、systemd user service(含 launchAtLogin 联动)、历史 JSONL(分页/搜索/删除/prune/retry)、词表(拼音同音规则 + 音素提示 + CSV 导入导出)、按键音效、LLM 整理档(可选,失败不丢原文)、`aqelio doctor`、waybar 状态图标(`aqelio tray --watch`)。CLI 全量,daemon 不在时本地兜底。
- **fcitx5 插件 ⚠(代码/构建 OK,加载暂缓)**:g++(C++20)+ pkg-config 直编无警告;但本机 fcitx5 5.1.24 加载任何用户目录第三方 addon(含 20 行 no-op)都在 `InputMethodManager::load` 段错误(疑似 Arch 打包 + GCC16 的 RTTI 兼容问题,与本 addon 代码无关,详见 `fcitx5-addon/README.md`)。daemon 侧 `fcitx5_commit()→剪贴板回退` 已接好,该通道休眠,不影响使用。
- **M1 真机 ✅(2026-12-19 切换完成)**:Superwhisper disable;aqelio/ glow/ tray 三服务开机自启;Omarchy `defaults/dictation` → aqelio(Alt+Space 轻敲切换、右Alt 按住说话、Ctrl+Alt+Space 原生、Esc 取消);doctor 全绿;edgeGlow 像素差分验证(窗缘 29% 采样点亮度变化);面板窗口实机映射;托盘注册 quickshell。
- **M2 glow + pill ✅(代码+单测)**:`aqelio-glow` 用 smithay-client-toolkit 0.21 + sctk `SlotPool`(ARGB8888,非 softbuffer——其 Wayland 后端强制 XRGB 会糊黑桌面),27 单测过,浮层渲染/定位/fade 已纯函数化并验证;面板 `aqelio-panel`(eframe/egui 0.38)七页签、7 单测;托盘 `aqelio-tray`(ksni 0.3.9,async-io 无 tokio)SNI,6 单测。均纯 socket 客户端;真机验收 ✅:浮层在录制的同一秒于聚焦窗边缘渲染(像素差分 29% 采样点变化)、面板窗口映射(1181×1300)、托盘 `org.kde.StatusNotifierItem-*` 注册进 quickshell bar。顺带修掉 glow 一个启动竞态(过早读空的 `shm.formats()` 误报不支持 ARGB8888)。
- **M3 引擎扩展 🚧**:`http` 后端 ✅(OpenAI 兼容 `/audio/transcriptions`,multipart 16-bit wav,fake-endpoint 端到端 + 3 单测);LLM 整理(tone)✅;面板 Engine 页 ✅;⏭ llama GGUF、流式 zipformer 实时预览。
- **M4 打磨**:uinput 逐字键入档、terms 声学(v2)、Omarchy 面板插件移植、打包(PKGBUILD + fcitx5 addon 包 + udev 规则)。

## 8. 已定决策(2026-12-19 拍板)

1. **语言**:zh 为主 + 英文术语混说。默认 SenseVoice small(快档)+ whisper large-v3 GGUF(准档);德语不进 v1。
2. **引擎顺序**:sherpa-onnx 先行(M0 即用),llama-GGUF 与 http 后端 M3 接。
3. **快捷键**:Hyprland Lua bridge 为主,evdev 兜底(非 Hyprland 会话)。
4. **注入**:剪贴板+粘贴(组合键走 `zwp_virtual_keyboard_v1`)与 **fcitx5 commit addon 都进 v1**;uinput 逐字键入 post-v1。

待定的实现细节(不阻塞开工):
- glow 渲染:softbuffer(CPU,简单)vs wgpu(GPU,更炫)——建议 softbuffer 起步,效果不够再升级。
- 命名按默认走:二进制 `aqelio`/`aqeliod`,目录 `~/.config/aqelio`、`~/.local/share/aqelio`(如需改动请说)。

## 附:主要调研来源
- picc 仓库代码与文档:`crates/picc-speech`、`crates/dictation-ng`、`src/bin/dictation*`、`streaming-asr-plan.md`、`german-english-asr-research.md`、`vendor/sherpa-onnx`
- 本机 Superwhisper 安装:`/opt/superwhisper/{run.sh,bin,assets/models.json}`、`~/.config/superwhisper/{preferences.json,shortcuts.lua}`、`superwhisper-panel/PROTOCOL.md`、`superwhisper status/general/audio/models/shortcuts/vocab show`
- sherpa-onnx 预训练模型索引:k2-fsa.github.io(sherpa/onnx/pretrained_models)
- Qwen3-ASR:github.com/QwenLM/Qwen3-ASR(Apache-2.0,0.6B/1.7B,30 语 + 22 中文方言,AISHELL-2 WER 2.71 vs whisper-large-v3 5.06;Python/vLLM 部署,无官方 ONNX)
