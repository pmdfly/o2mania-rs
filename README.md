# o2mania-rs

用 Rust 重做的 O2Jam / O2Mania 七键节奏游戏。直接读取 `.ojn` / `.ojm`、`.bms` / `.bme` / `.bml` 与 `.bmson` 曲库：按键音由按下触发，漏键少音、多按多音。全中文界面，文字支持中英日韩。

判定与计分对齐 O2Mania 1.4.2，可选 O2Jam / Mania 两套判定方式与三档判定难度；判定难度与歌曲难度相互独立。开启生存模式后，血量归零即终止播放。

## 运行

Windows 下 CI 会自动构建并发布 Release，产物开箱即用，无需 Rust 或 VC++ 运行库。源码构建与测试：

```bash
cargo run --release
cargo test --no-default-features
```

Linux 编译需 `libx11-dev libxi-dev libasound2-dev`，运行需 Vulkan loader 或等价后端；无硬件适配器时回退软件后端。曲库目录默认为 `assets/songs`，也可在程序内添加任意多个文件夹。配色与布局通过 `assets/skin.ini` 调整。

## 边界

- 只有整曲 BGM、没有按键音样本的 OJM，按键音物理上不存在，无法恢复；M30 目录的样本引用常是稀疏的，缺失位置会静音并在启动时提示。
- BMS 系列仍是七轨布局：2P 侧与 PMS 九键通道没有对应轨；玩法参数沿用 O2Mania 判定内核，不换成 BMS 自己的判定与血量。按键音支持 WAV / Ogg Vorbis / MP3 / M4A-AAC / FLAC，找不到或解不开的样本会在播放页显示数量；视频格式取决于系统已装的解码器。
- `.bmson` 与 BMS 系列共用「BMS」格式与单谱面界面；部分官方及第三方扩展字段未实现，个别规范细节（版本字符串、stop 口径、polyphony 音量叠加、资源路径校验）与规范有偏差。stem 以整段解码常驻内存，多轨长曲包内存占用明显高于 BMS 的小文件样本。
- 未实现：DJMAX / VOS 谱面、换肤素材包、道具 / 联机 / 回放、设备延迟自动测量、非 Vorbis 的 Ogg 与极老加密变体。

## 许可与第三方声明

本项目源码以 `MIT OR Apache-2.0` 双许可发布（`LICENSE` 为索引，全文见 `LICENSE-MIT` / `LICENSE-APACHE`）。随二进制分发的依赖版权与许可义务汇总在 `THIRD_PARTY_NOTICES.md`；其中 Symphonia 系列为 MPL-2.0（全文 `LICENSE-MPL-2.0`，源码形式获取方式见该声明文件）。两份内置字体的版权行与许可见 `assets/fonts/FONT-NOTICES.md`、`assets/fonts/OFL.txt` 与 `LICENSE-APACHE`。发布用的 zip 会把这些许可文本一并放进 `LICENSE/` 文件夹，请随产物一起分发。

---

仅对你合法持有的谱面与音频使用；从加密容器提取样本请遵守所在地版权法规。内置示例曲现场合成，不含第三方音乐。
