# o2mania-rs

用 Rust 重做的 O2Jam / O2Mania 七键节奏游戏。直接读取 `.ojn` / `.ojm` 与 `.bms` / `.bme` / `.bml` 曲库：按键音由按下触发，漏键少音、多按多音。全中文界面，文字支持中英日韩。

判定与计分对齐 O2Mania 1.4.2，可选 O2Jam / Mania 两套判定方式与三档判定难度；判定难度与歌曲的简单 / 普通 / 困难谱面难度相互独立。血量与扣血量由这两项设置决定；开启生存模式后，血量归零即终止播放并进入结算页。

## 运行

**Windows**：把工程（含 `.github/`）推到 GitHub 仓库，push 到 `main` 会自动构建并发布 Release，zip 挂在 Releases 页面。产物 `o2mania-rs.exe` + `ojninfo.exe` + `assets/`，双击即玩，无需 Rust 或 VC++ 运行库。

**源码**：

```bash
cargo run --release
cargo test --no-default-features
```

Linux 编译需 `libx11-dev libxi-dev libasound2-dev`，运行需 Vulkan loader 或等价后端；无硬件适配器时回退软件后端。

曲库：把 `.ojn` / `.ojm` 或 `.bms` / `.bme` / `.bml`（连同它引用的 `#WAVxx`、图片、视频文件）放进 `assets/songs`，或在程序内添加任意多个文件夹并分别命名、启用 / 停用。默认目录 `assets/songs` 始终存在。BMS 系列按 BM98 主干解析，支持 `#RANDOM` / `#SWITCH` 分支、SC/SP 滚动、两种长键记号、BGA 图层与 `#VIDEOFILE` 视频背景（视频解码用 Windows Media Foundation）。通道分配沿用 O2Mania 1.4.2 的内部通道重映射：出现 19/59 时切 IIDX-like 七键布局，否则用 1.2 的碟盘兼容布局；规范里的 31-39 隐藏音不显示、不判定，只在按下对应轨时发声。

等级筛选右侧的 **格式复选**（O2JAM / BMS / DJMAX / VOS）按谱面格式过滤，DJMAX / VOS 尚无解析器，置灰不可勾选。生存模式左侧的 **随机谱面** 开关：开启时 BMS 每次开播重摇 `#RANDOM` / `#SWITCH` 分支，OJN 用原版混乱戒指式的整曲 7 轨随机置换（7! 种，按键音随音符走）；关闭时 BMS 固定走 RANDOM 1 / CASE 1，OJN 用原谱面。两种随机都在每次打开时重新摇，同一文件两次打开可以不同。

主程序**没有命令行参数**，在游戏界面内操作。`ojninfo.exe` 是独立的命令行诊断工具，参数见 `--help`。配色与布局可通过 `assets/skin.ini` 调整。

## 边界

- 只有整曲 BGM、没有按键音样本的 OJM，按键音物理上不存在，无法恢复。
- M30 目录的样本引用常是稀疏的，缺失位置会静音并在启动时提示。
- BMS 系列仍是七轨布局：2P 侧与 PMS 九键通道没有对应轨；`#RANK` / `#TOTAL` 等玩法参数沿用 O2Mania 判定内核，不换成 BMS 自己的判定与血量。`#WAVxx` 支持 WAV / Ogg Vorbis / MP3 / M4A-AAC / FLAC，找不到或解不开的样本会在播放页显示数量、细节走诊断输出。视频格式取决于系统已装的 Media Foundation 解码器，叠加层按 alpha 混合而非「纯黑透明」。
- 未实现：DJMAX / VOS 谱面、换肤素材包、道具 / 联机 / 回放、设备延迟自动测量、非 Vorbis 的 Ogg 与极老加密变体。

## 许可与第三方声明

本项目源码以 `MIT OR Apache-2.0` 双许可发布（`LICENSE` 为索引，全文见 `LICENSE-MIT` / `LICENSE-APACHE`）。随二进制分发的依赖版权与许可义务汇总在 `THIRD_PARTY_NOTICES.md`；其中 Symphonia 系列为 MPL-2.0（全文 `LICENSE-MPL-2.0`，源码形式获取方式见该声明文件）。两份内置字体的版权行与许可见 `assets/fonts/FONT-NOTICES.md`、`assets/fonts/OFL.txt` 与 `LICENSE-APACHE`。发布用的 zip 会把这些许可文本一并放进去，请随产物一起分发。

---

仅对你合法持有的谱面与音频使用；从加密容器提取样本请遵守所在地版权法规。内置示例曲由 `tools/make_demo.py` 现场合成，不含第三方音乐。
