# o2mania-rs

用 Rust 重做的 O2Mania

## 运行

Linux 下需相应的系统依赖与图形后端。

## 边界

- M30 目录的稀疏样本引用会在缺失处静音并提示。
- BMS 系列仍是七轨布局，2P 侧与 PMS 九键通道没有对应轨；玩法参数沿用 O2Mania 判定内核。按键音支持常见格式，视频格式取决于系统已装的解码器。
- `.bmson` 与 BMS 系列共用格式与单谱面界面；部分扩展字段未实现，个别规范细节有偏差，且整段 stem 常驻内存，多轨长曲包占用明显高于 BMS 的小文件样本。
- DJMAX Online 曲目表缺失时曲名回退为 Tag。
- VOS 需 Windows 的 MIDI 输出端口，Creator 两版仍依据社区逆向文档，个别未破译字段按占位读取。
- 未实现：换肤素材包、道具 / 联机 / 回放、设备延迟自动测量、非 Vorbis 的 Ogg。

## 许可与第三方声明

本项目源码以 `MIT OR Apache-2.0` 双许可发布（`LICENSE` 为索引，全文见 `LICENSE-MIT` / `LICENSE-APACHE`）。随二进制分发的依赖版权与许可义务汇总在 `THIRD_PARTY_NOTICES.md`；其中 Symphonia 系列为 MPL-2.0（全文 `LICENSE-MPL-2.0`，源码形式获取方式见该声明文件）。两份内置字体的版权行与许可见 `assets/fonts/FONT-NOTICES.md`、`assets/fonts/OFL.txt` 与 `LICENSE-APACHE`。发布用的 zip 会把这些许可文本一并放进 `LICENSE/` 文件夹，请随产物一起分发。

---

仅对你合法持有的谱面与音频使用；从加密容器提取样本请遵守所在地版权法规。内置示例曲现场合成，不含第三方音乐。
