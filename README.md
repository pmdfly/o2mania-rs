# o2mania-rs

用 Rust 重做的 O2Jam / O2Mania 七键节奏游戏。直接读取 `.ojn` / `.ojm` 曲库：按键音由按下触发，漏键少音、多按多音。全中文界面，文字支持中英日韩。

判定与计分对齐 O2Mania 1.4.2，可选 O2Jam / Mania 两套判定方式与三档判定难度；判定难度与歌曲的简单 / 普通 / 困难谱面难度相互独立。血量与扣血量由这两项设置决定；开启生存模式后，血量归零即终止播放并进入结算页。

## 运行

**Windows**：把工程（含 `.github/`）推到 GitHub 仓库，push 到 `main` 会自动构建并发布 Release，zip 挂在 Releases 页面。产物 `o2mania-rs.exe` + `ojninfo.exe` + `assets/`，双击即玩，无需 Rust 或 VC++ 运行库。

**源码**：

```bash
cargo run --release
cargo test --no-default-features
```

Linux 编译需 `libx11-dev libxi-dev libasound2-dev`，运行需 Vulkan loader 或等价后端；无硬件适配器时回退软件后端。

曲库：把 `.ojn` / `.ojm` 放进 `assets/songs`，或在程序内添加任意多个文件夹并分别命名、启用 / 停用。默认目录 `assets/songs` 始终存在。

主程序**没有命令行参数**，在游戏界面内操作。`ojninfo.exe` 是独立的命令行诊断工具，参数见 `--help`。配色与布局可通过 `assets/skin.txt` 调整。

## 边界

- 只有整曲 BGM、没有按键音样本的 OJM，按键音物理上不存在，无法恢复。
- M30 目录的样本引用常是稀疏的，缺失位置会静音并在启动时提示。
- 未实现：BMS / DJMAX / VOS 谱面、BGA 动画、换肤素材包、道具 / 联机 / 回放、设备延迟自动测量、非 Vorbis 的 Ogg 与极老加密变体。

---

仅对你合法持有的谱面与音频使用；从加密容器提取样本请遵守所在地版权法规。内置示例曲由 `tools/make_demo.py` 现场合成，不含第三方音乐。
