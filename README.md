# o2mania-rs

用 Rust 重做的 **O2Jam / O2Mania 7 键**可玩 MVP：原生读取 `.ojn` / `.ojm` 曲库，keysound 发声、判定连击计分、选曲与结算。窗口用 winit、**渲染后端为 wgpu**（不再是 macroquad / OpenGL）。

> 不是把谱面转成 osu!mania 再放一整首音频：O2Jam 的音乐由 autoplay 通道 + 玩家命中触发的 keysound 拼出来，漏键真的少一个音。本工程用同一个单调时钟驱动画面与声音，保持这个特性。

## 运行

**Windows 便携版**：把工程目录（含 `.github/`）推到 GitHub 仓库。**每次 push 到 `main` 会自动构建并发布一个 Release**，tag 为 `v<日期>-<短 SHA>`（如 `v2026.12.10-a1b2c3d`），zip 直接挂在 Releases 页面；其它分支 push 和手动 Run workflow 只上传 Actions artifact，不发版。也可本机双击 `build_windows.bat`（需 Visual Studio Build Tools 的 C++ 工具链）。产物为 `o2mania-rs.exe` + `ojninfo.exe` + `assets/`，双击即玩，不需装 Rust 或 VC++ 运行库。

**源码**：

```bash
cargo run --release                          # 默认读 assets/songs，内置示例曲
cargo run --release -- --songs D:/O2Jam/Music
cargo test --no-default-features             # 核心库单测，无需窗口/声卡
```

Linux 编译需 `libx11-dev libxi-dev libasound2-dev`；运行需 Vulkan loader（`libvulkan1`）或 D3D12/Metal 等价后端，无硬件适配器时会回退到软件适配器。无图形环境可用 `ojninfo` 检查谱面 / 导出样本：

```bash
cargo run --bin ojninfo -- assets/songs/rustymania/rustymania.ojn
ojninfo.exe o2ma548.ojm --extract ./samples
```

把 `.ojn` / `.ojm` 放进 `assets/songs`（可递归 4 层），或给 exe 快捷方式追加 `--songs "D:\O2Jam\Music"`。

### 参数

```
--songs <DIR>        曲库目录（默认：exe 同目录 assets/songs）
--difficulty <D>     easy | normal | hard（默认 hard，游戏内 ←/→ 可切）
--offset <MS>        音画偏移 -500..500；必须提前按才能 PERFECT 就调大
--speed <F>          下落速度 0.5..4.0
--volume <F>         主音量 0.0..1.0
--encoding <E>       auto | utf8 | gbk | euc-kr | big5 | shift-jis | latin1
--autoplay           可击打轨道的 keysound 也按时间轴自动发声（试听整曲）
--m30-32-plain       M30 flag=32 按明文 Ogg 处理
--help
```

### 按键

| 场景 | 按键 |
|---|---|
| 选曲 | `↑` `↓` 选曲，`←` `→` 切难度，`Enter` 开始 |
| 游玩 | `S` `D` `F` `Space` `J` `K` `L`（7 轨，左→右） |
| 暂停 | `P` / `Esc`；暂停时 `Enter` 返回选曲 |
| 结算 | `Enter` / `Esc` 返回选曲 |

默认判定窗口 PERFECT ±45 / GREAT ±90 / GOOD ±135 / BAD ±180 / MISS >±220 ms；长键占头尾两个判定点。

## 曲库兼容要点

- **中文歌名变方块**：国服谱面用 GBK，旧版按 EUC-KR 解会变谚文混排；位图字体又没有 CJK 字形。现已自动识别并用内置 `assets/fonts/o2mania-cjk.ttf`（Noto Sans SC 子集，SIL OFL 1.1）经 fontdue 光栅化进 wgpu atlas。短的纯中文名无法从字节判定，整库统一加 `--encoding gbk`。
- **只有整曲 BGM、没有按键音的 OJM**：后期打包 `wav_count=0` + 单个 Ogg。现在整曲会按谱面时间轴播放并自动循环到覆盖全曲，退出即停；**按键音物理上不存在，无法恢复**，界面会提示 `BGM-only OJM`。
- **有音乐声、没有按键声**（完整 M30 keysound 版）：旋律放在可击打轨道，只在命中时发声，这是 O2Jam 机制而非故障。加 `--autoplay` 可不按键听完整曲，判定计分仍归玩家。
- **仍有个别音发不出来**：M30 目录的 `reference` 常是稀疏的，谱面引用的样本可能不在 OJM 里。启动会打印 `N playable refs missing from OJM`，这些位置静音是文件本身缺样本。

## 皮肤与 BGA

编辑 **`assets/skin.txt`**（exe 同目录或工作目录），重启即生效，无需重编译。文件列出全部配色键（`r,g,b,a` 各 0.0..1.0）和几项布局：

```
accent       = 0.22, 0.85, 0.95, 1.0
judge_y_offset = 118      # 判定线距窗口底部
lane_w_ratio   = 0.086    # 轨道宽 / 窗口宽
note_height    = 18
bga_alpha      = 0.30     # 封面背景透明度
show_bga       = 1        # 0 关闭
```

未知键 / 写坏的行会忽略并保持内置值。**BGA** 取 OJN 头里现成的封面（JPEG，缺失时退回 BMP 缩略图），解码后写进 wgpu 的 2048² RGBA atlas，按窗口比例居中裁切铺在轨道背后；解码失败只是不显示背景，不会崩溃。

渲染器只用一个 WGSL 管线：矩形、字形、封面全是 instanced quad，字形按需光栅化并缓存，**整帧一次 draw call**，alpha 混合由 GPU 按提交顺序完成。

## 已实现与边界

已实现：OJN 300B 头与三难度谱面、韩版 `new` 加密容器、M30 / OMC / OJM 三种样本容器与解密、变速与分数小节时间轴、长键、5 档判定、曲库扫描、**winit + wgpu 渲染**、CJK 字体（fontdue atlas）、Skin、BGA、`--autoplay`、BGM 循环、缺样本诊断。

未实现：BMS / DJMAX / VOS 谱面与 BGA 动画、换肤素材包（目前只换配色与布局）、血条 / 失败 / 道具 / 联机 / 回放、Sink 对象池、设备延迟自动测量（用 `--offset` 手动校准）、非 Vorbis 的 Ogg 与极老加密变体。

## 后续路线

1. **渲染层替换**：**已完成**。macroquad/miniquad 全栈移除，改为 winit 窗口 + wgpu 渲染（单 WGSL 管线、instanced quad、字形/BGA 共用 atlas），输入改为中性 `Input` 快照，游戏状态机与渲染指令层解耦。本地无 Rust 工具链，**尚未跑过 `cargo build`**；首次 CI 若报依赖或 shader 校验错误，按标红步骤修。
2. **音频层打磨**：已完成 PCM `Arc` 零拷贝共享、`--autoplay` 时间游标；不做设备延迟自动查询（cpal 0.15 未稳定暴露，且无由此产生的故障）。
3. **格式扩展**：BMS 解析器（`#WAV` / `#BPM` / 通道），与现有 `Chart` 抽象对齐。
4. **玩法补全**：血条、失败、练习模式、倍速、回放。
5. **工程化**：曲库缓存、选曲封面缩略图、配置持久化。

---

仅对你合法持有的谱面与音频使用；从加密容器提取样本请遵守所在地版权法规。内置示例曲由 `tools/make_demo.py` 现场合成，不含第三方音乐。格式参考 open2jam、O2Game、O2Tools 与 File Formats Wiki。
