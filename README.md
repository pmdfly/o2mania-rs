# o2mania-rs

用 Rust 重做 **O2Mania / O2Jam** 的一个**可玩 MVP**：原生读取 `.ojn` / `.ojm` 曲库，7 键下落式谱面、keysound 发声、判定连击计分、选曲与结算。

原版 O2Mania 是 Windows 上的单机音游模拟器（FancyZero，1.20 / 1.30 Beta，后有 1.42 圣诞版），支持 O2Jam、BMS、DJMAX、VOS 多格式、换肤、BGA、延迟校准。一次全量复刻不现实，本工程先把**最核心、也最能体现 O2Jam 味道的那条链路**用 Rust 打通：读真谱面 → 按绝对时间轴驱动 → 自动伴奏 + 玩家按键共同发声 → 判定。

> 这不是「把 C++ 翻译成 Rust」，而是按公开的格式规范与开源实现重新设计的一套可编译工程：纯 Rust 核心库 + 可选的游戏层，无 unsafe、无 C FFI、无运行时 DLL。

---

## 生成 Windows 可执行文件（.exe）

工程已按 **Windows 便携版** 适配，编译产物不需要安装 VC++ 运行库、不需要 Rust 环境：

| 适配点 | 作用 |
|---|---|
| `.cargo/config.toml` | 对 `x86_64-pc-windows-msvc` 静态链接 CRT，exe 可在干净系统直接运行 |
| `main.rs` 的 `windows_subsystem` | Windows 下不弹黑色控制台；启动诊断写入 exe 同目录 `o2mania-rs.log` |
| `default_songs_dir()` | 曲库按 **exe 所在目录** 解析，不再依赖工作目录，双击即可运行 |
| release profile | LTO + `strip = "symbols"`，单文件体积更小 |

### 方式 A：GitHub Actions（不用装 Rust，最省事）

1. 把解压后的整个目录（**含 `.github/`**）推到任意 GitHub 仓库；
2. 打开 **Actions → Windows build → Run workflow**（push 也会自动触发）；
3. 下载 artifact `o2mania-rs-windows-x86_64` → 解压 → 双击 `o2mania-rs.exe`。

若创建 Release，workflow 会自动把 zip 挂到 Release 附件。CI 同时会跑一遍 `cargo test --no-default-features`，编译或解析回归会直接让构建失败。

### 方式 B：本机一键编译

双击 **`build_windows.bat`**：检测/安装 rustup → 加 target → 编译 `o2mania-rs.exe` 与 `ojninfo.exe` → 连同 `assets/` 打包为 `o2mania-rs-windows-x86_64.zip`。

需要 **Visual Studio Build Tools** 的「Desktop development with C++」（提供 MSVC 链接器）；装完重开终端再跑。用 MinGW 的话执行 `build_windows.bat gnu`，并确保 `x86_64-w64-mingw32-gcc` 在 PATH。手动等价命令：

```powershell
rustup target add x86_64-pc-windows-msvc
cargo build --release --bin o2mania-rs
cargo build --release --no-default-features --bin ojninfo
```

> 静态 CRT 若与你的工具链冲突，删掉 `.cargo/config.toml` 再编译即可（此时目标机器需装 VC++ 运行库）。若升级 macroquad 后 `windows_subsystem` 与入口宏冲突，删掉 `main.rs` 顶部那行 `cfg_attr`，只影响是否弹控制台。

### 产物结构与曲库

```
o2mania-rs-windows-x86_64/
  o2mania-rs.exe      游戏，双击运行
  ojninfo.exe         谱面检查 / 样本导出，命令行工具
  assets/songs/       曲库，内置示例曲 rustymania
  README.txt
```

读自己的曲库：把 `.ojn` / `.ojm` 放进 `assets/songs`，或给 exe 建快捷方式、在目标后追加参数：

```
o2mania-rs.exe --songs "D:\O2Jam\Music" --difficulty hard --offset -20
```

```powershell
ojninfo.exe assets\songs\rustymania\rustymania.ojn
ojninfo.exe D:\O2Jam\Music\o2ma100.ojm --extract .\samples
```

选曲界面会显示实际搜索的曲库路径；如果一首歌都没扫到，先看这个路径对不对。

---

## 快速开始

```bash
# 需要 Rust 1.70+
cargo run --release
```

默认读取 `assets/songs`（已内置一首可玩的示例曲 `Rusty Mania`）。读自己的曲库：

```bash
cargo run --release -- --songs D:/O2Jam/Music --difficulty hard --offset -20
```

Linux 上 macroquad / rodio 需要图形与音频开发库：

```bash
sudo apt install libx11-dev libxi-dev libgl1-mesa-dev libasound2-dev
```

无图形环境只想验证解析，用独立 CLI（不需要 `game` feature）：

```bash
cargo run --bin ojninfo -- assets/songs/rustymania/rustymania.ojn
cargo run --bin ojninfo -- assets/songs/rustymania/rustymania.ojm --extract ./dumped_samples
cargo test --no-default-features      # 核心库单测，不链接窗口/音频
```

完整参数：

```
--songs <DIR>        曲库目录（递归 4 层）
--difficulty <D>     easy | normal | hard，锁定难度
--offset <MS>        音画偏移，-500..500
--speed <F>          下落速度倍率，0.5..4.0
--volume <F>         主音量，0.0..1.0
--m30-32-plain       M30 flag=32 按明文 Ogg 处理（见「格式支持」）
--help
```

## 操作

| 场景 | 按键 |
|---|---|
| 选曲 | `↑` `↓` 选曲，`←` `→` 切难度，`Enter` 开始 |
| 游玩 | `S` `D` `F` `Space` `J` `K` `L`（7 轨，左→右） |
| 暂停 | `P` / `Esc` 暂停或继续；暂停时 `Enter` 返回选曲 |
| 结算 | `Enter` / `Esc` 返回选曲 |

---

## 已实现

| 能力 | 说明 |
|---|---|
| OJN 解析 | 300 字节头、3 难度 note section、package / event 解析、CP949(EUC-KR) 文本 |
| 韩版加密 OJN | `new` 容器：字节逆序 + 变长 XOR 密钥还原，并用 magic 校验 |
| OJM 解析 | M30（flag 0 / 16 / 32）、OMC / OJM（WAV + OGG 目录） |
| M30 解密 | `nami` / `0412` 四字节 XOR，末尾不足 4 字节保持原样 |
| OMC 加密 PCM | 17 块重排表 + 跨条目累积 ACC-XOR，重组为标准 RIFF/WAVE |
| 时间轴 | 小节分数（channel 0）、曲中变速（channel 1）、长键配对、绝对毫秒时间 |
| Keysound | 自动伴奏（channel ≥ 9）按谱触发，命中音符按 `sample_ref` 触发，音量 / 声像取自 vol_pan |
| 判定 | 5 档窗口、Tap / Hold（头 + 尾两个判定点）、Miss、Combo、分数、准确率 |
| 渲染 | 7 轨、节拍线、下落音符、长条、判定线、键位高亮、HUD、进度条、暂停 / 结算 |
| 曲库 | 递归扫描 `.ojn`，只读头部，自动定位同名 `.ojm` |
| 健壮性 | 截断文件容错、无音频设备降级静音、缺 OJM 仍可游玩、异常计数有上限 |

## 格式支持

**OJN 头（300 字节，小端）**，对齐 open2jam `OJNParser.java` 与 O2Game `OJN.h`：

```
0   i32 song_id          4   "ojn\0"          8   f32 encode_version
12  i32 genre            16  f32 bpm          20  u16 level[4]
28  u32 event_count[3]   40  u32 note_count[3]
52  u32 measure_count[3] 64  u32 package_count[3]
76  u16 old_ver          78  u16 old_songid   80  char old_genre[20]
100 u32 bmp_size        104 u32 file_version  108 char title[64]
172 char artist[32]     204 char noter[32]   236 char ojm_file[32]
268 u32 cover_size      272 u32 duration[3]  284 u32 offset[4]
```

`offset[4]` = `[easy, normal, hard, cover]`，相邻两个值界定一个难度的 note section。

**Note package**：`u32 measure, u16 channel, u16 event_count`，随后 `event_count` 个 4 字节事件。
channel 0/1 为 `f32`；其余为 `u16 value, u8 vol_pan, u8 type`。`value == 0` 是占位事件；`value` 从 1 起算（解析时减 1）；`type % 8 > 3` 切到 M/OGG 音源库（ref + 1000）；`type % 4`：2 = 长键头，3 = 长键尾。

**时间模型**：全局事件按 `(measure + i/event_count, channel)` 排序，用 `4*60*1000 / bpm` 把拍距换成毫秒，从 1500 ms 前奏开始累加。小节分数事件缩短当前小节，BPM 事件在曲中即时生效——变速与分数小节都真实参与计算，而不是只按头部 BPM 匀速铺。

**OJM**：

| 容器 | 结构 | 解密 |
|---|---|---|
| `M30\0` | 28 B 头 + 52 B 条目 + Ogg Vorbis | flag 0 明文 / 16 `nami` / 32 `0412` |
| `OMC\0` | 20 B 头 + 56 B WAV 条目 + 36 B OGG 条目 | WAV PCM 需 17 块重排 + ACC-XOR |
| `OJM\0` | 同上 | WAV PCM 明文 |

关于 **flag 32** 有一处社区分歧：open2jam 与 O2Game 都执行 `0412` XOR，而 RenderOJN 的语料统计把它当作明文变体（且真实语料里几乎没有 flag 32 包）。本工程默认跟随 open2jam，遇到解不开的包加 `--m30-32-plain` 即可。

> 谱面里 `duration` 只是选曲界面的显示元数据，真实谱面常有音符超出它（RenderOJN 在 229 首普通谱里找到 30 首）。本工程按「最后一个音符 + 2 秒」与实际内容取较大值，不会截断尾音。

---

## 架构

```
src/
  binary.rs      小端 Reader、CP949/Latin-1 文本解码
  ojn.rs         300B 头、new 容器解密、package/event
  chart.rs       绝对时间轴、变速、长键、keysound 引用
  ojm.rs         M30 / OMC / OJM，解密与 RIFF 重组
  rearrange.rs   OMC 17 块重排表（逐字转录）
  judge.rs       判定窗口、评级、计分板
  songdb.rs      曲库扫描
  config.rs      CLI 参数
  audio.rs       rodio：解码缓存 + 并发 keysound 播放   [feature=game]
  game.rs        选曲 / 游玩 / 结算状态机             [feature=game]
  render.rs      macroquad 绘制                        [feature=game]
  main.rs        窗口入口                             [feature=game]
  bin/ojninfo.rs 无图形环境的谱面检查与样本导出工具
tools/make_demo.py  生成内置示例曲（ffmpeg 造 Ogg → 打包 OJM → 写 OJN）
tests/format.rs     golden 测试 + 合成格式测试
```

`cargo test --no-default-features` 只编译 `encoding_rs`，核心解析逻辑可以跑在无显示、无声卡的机器上；窗口与音频由 `game` feature 隔离。

### 为什么是「按键发声」而不是「播一首 MP3」

O2Jam 谱面**没有整曲 BGM 文件**：音乐由两部分拼出来——channel ≥ 9 的自动伴奏按谱面时间自行触发，玩家命中音符时再触发该音符绑定的 keysound。漏键不只是掉血，是**真的少一个音**。所以本工程用同一个单调时钟同时驱动画面、autoplay 和命中发声，天然对齐；rodio 的动态混音器让多个 `Sink` 叠加，正好对应 keysound 的重叠播放。

这也是判断一个「O2Jam 模拟器」是否做对的分水岭：如果它只是把谱面转成 osu!mania 再放一首完整音频，那已经不是 O2Mania 了。

---

## 校准与判定

`song_time = 单调时钟 + offset_ms`。若你发现**必须提前按**才能拿 PERFECT，把 `--offset` 调大；反之调小。它同时移动画面和声音触发点，不会破坏两者对齐。

默认判定窗口：

| 评级 | 窗口 | 基础分 |
|---|---|---|
| PERFECT | ±45 ms | 1000 |
| GREAT | ±90 ms | 700 |
| GOOD | ±135 ms | 400 |
| BAD | ±180 ms | 100 |
| MISS | 超过 ±220 ms | 0 |

连击每级额外 +2 分（上限 100 连击）。长键占 2 个判定点（头 + 尾），按住到尾自动完成，提前松开按 MISS 计。

## 示例曲与复现

`assets/songs/rustymania/` 是一首真格式的 8 小节示例：BPM 130、含 160 BPM 变速段、0.75 分数小节、2 组长键、32 个自动伴奏触发、64 个可击打音符，OJM 为 `encryption_flag=16` 的 nami 加密 M30 包。重新生成：

```bash
python3 tools/make_demo.py                 # 需要 ffmpeg + libvorbis
python3 tools/make_demo.py --plain         # 生成明文 M30 版本
```

脚本内另含一份**独立的 Python 参考解析器**，`tests/format.rs` 里断言的 golden 数值（首个音符 1500 ms、末音符 14567.3077 ms、64 notes / 32 auto / 66 判定点等）就来自它，两套实现互为交叉校验。

---

## 尚未实现（明确的边界）

- BMS / DJMAX / VOS 谱面，DJMAX BGA 动画
- Skin 系统、自定义字体（非 ASCII 曲名目前依赖 macroquad 内置字体）
- 血条 / 失败判定、道具、对战 / 联机、回放录制
- 音频设备延迟的自动测量（目前靠手动 `--offset`）
- keysound 的 Sink 池化（当前每次触发新建一个短生命周期 Sink，密集谱面有额外开销）
- 逐采样点精确混音与重采样策略优化（交给 rodio 的 `UniformSourceIterator`）
- OJM 里的 Ogg 若为非 Vorbis 编码、或极老版本的加密变体，可能解码失败

## 后续路线

1. **渲染层替换**：把 `render.rs` 换成 wgpu / 自定义管线，接入 Skin 与 BGA。
2. **音频层打磨**：Sink 池 + 预调度，消除密集 keysound 的分配抖动；接入设备延迟查询。
3. **格式扩展**：BMS 解析器（`#WAV` / `#BPM` / 通道），与现有 `Chart` 抽象对齐。
4. **玩法补全**：血条、失败、练习模式、倍速、回放（记录输入时间戳即可重放）。
5. **工程化**：曲库缓存、封面显示（OJN 里已有 cover/thumbnail 字节）、配置持久化。

## 依据与致谢

格式规范参考：

- open2jam（`OJNParser.java` / `OJMParser.java` / `docs/notes.txt`，Artistic License 2.0）
- O2Game（`OJN.cpp` / `OJM.cpp`，MIT）
- O2Tools 文档与 File Formats Wiki 的 OJN / OJM 条目
- RenderOJN 的兼容性说明（M30 flag、分数小节、duration 语义）
- keigen-shu 对 `vol_pan` 高低半字节的修正（open2jam issue #12）

本工程只包含重新实现的解析与游戏逻辑代码，**不附带任何原版曲目、音频或皮肤素材**。请仅对你合法持有的谱面与音频使用；从加密容器中提取样本也请遵守所在地版权法规。

内置示例曲的音频由 `tools/make_demo.py` 用 ffmpeg 现场合成，不含第三方音乐。
