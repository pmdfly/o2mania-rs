# o2mania-rs

用 Rust 重做的 O2Jam / O2Mania 七键节奏游戏。直接读取 `.ojn` / `.ojm`、`.bms` / `.bme` / `.bml`、`.bmson` 与 DJMAX Online 的 `.pt` 曲库：按键音由按下触发，漏键少音、多按多音。全中文界面，文字支持中英日韩。

判定与计分对齐 O2Mania 1.4.2，可选 O2Jam / Mania 两套判定方式与三档判定难度；判定难度与歌曲难度相互独立。开启生存模式后，血量归零即终止播放。

支持播放速度调节、下落特效、3 / 5 / 7 键切换、分段练习、收藏、暂停与连播；轨道与功能键均可在设置中改绑。

## 运行

Windows 下 CI 会自动构建并发布 Release，产物开箱即用；也可按 Rust 项目常规方式从源码构建与测试。Linux 下需相应的系统依赖与图形后端。曲库目录默认为 `assets/songs`，也可在程序内添加任意多个文件夹。配色与布局通过 `assets/skin.ini` 调整；播放页的 BGA / 视频背景可在设置中开关。

## 边界

- 只有整曲 BGM、没有按键音样本的 OJM，按键音物理上不存在，无法恢复；M30 目录的样本引用常是稀疏的，缺失位置会静音并在启动时提示。
- BMS 系列仍是七轨布局：2P 侧与 PMS 九键通道没有对应轨；玩法参数沿用 O2Mania 判定内核，不换成 BMS 自己的判定与血量。按键音支持 WAV / Ogg Vorbis / MP3 / M4A-AAC / FLAC，找不到或解不开的样本会在播放页显示数量；视频格式取决于系统已装的解码器。
- `.bmson` 与 BMS 系列共用「BMS」格式与单谱面界面；部分官方及第三方扩展字段未实现，个别规范细节（版本字符串、stop 口径、polyphony 音量叠加、资源路径校验）与规范有偏差。stem 以整段解码常驻内存，多轨长曲包内存占用明显高于 BMS 的小文件样本。
- DJMAX Online 按原版的三件套读取：`PTFF` 谱面（`.pt`）、`Song/<Tag>SND/*.ogg` 按键音、以及 `plus/di.dat` 曲目表（曲名、作曲家、曲风、BPM、时长、5K/7K 各 EZ~SC 等级）。**XIP2 `.pak` 可以直接读**，无需预解包：曲库目录下（或其父目录/子目录）的 `.pak` 会按原版 `OpenPak` 流程就地解密——散落字段定位 `secretA`、RSA-like 密钥表还原目录、日文文本表解掩码 0x11c 文件描述符、位重排还原长度、RSA-like 解密加密块、LZO1X 解压，再按扩展名做 `.ini`/`.vce` 等二次解掩码。pak 内的 `.pt` 直接成为选曲条目，音源与 Eyecatch 封面同样从 pak 内读取；解包到磁盘的目录结构仍兼容。
- `di.dat` 乱码已修复：原版文件为 EUC-KR，本项目的 `plus/di.dat` 已转成 **UTF-8（带 BOM）Unicode** 保存，解析器同时兼容 UTF-8/BOM 与原 EUC-KR。文件名解析出 Tag、5/7 键与难度；找不到 `di.dat` 时仍可游玩，曲名回退为 Tag、等级为 0。播放时以 `Song/<Tag>/Eyecatch` 的标题图（磁盘或 pak 内）作背景。
- DJMAX 边界：5K 谱面使用七轨**中间的五轨**（`lane_range(5) = (1,5)`，两端轨自动演奏），与 7K 的中间五轨对齐；不解码 `.vcq` 背景动画；`Chart` 的三档难度槽只用于显示映射，真实难度名与等级来自文件名与 `di.dat`。原版仅内置国际版密钥表（`assets/xip2/`，逐字节取自原版 exe 资源），国服客户端的中文版密钥不在其中；`.vci`/`.vce` 等掩码类型已支持，超大文件循环加密变体（`(A2>>16)&3 != 0`）暂不支持。
- 选曲列表在「按歌曲名排序」时会把同一首歌的多张谱面折叠成一行，可点开逐张选择：BMS / bmson 按同目录下 keysound 清单的**重叠度**认歌，共用音源达到较小清单的 80% 即可，不要求引用的音频文件完全相同（不同难度常多出或少了几个采样）；DJMAX 按 `di.dat` 的 Tag 认歌（同一首歌的 5K/7K、EZ~SC 谱面音源清单可能不同，不能按音源拆组）。分组根统一到曲包目录，pak 内谱面与磁盘谱面可折到一起；OJN 一个文件已是一首歌，不参与聚合。
- 未实现：VOS 谱面、换肤素材包、道具 / 联机 / 回放、设备延迟自动测量、非 Vorbis 的 Ogg 与极老加密变体。

## 真实曲包验证

`tests/fixtures/real/` 收录了 `A.I`（tag `ai`）的 4 张真实 PTFF 谱面（`ai_5k` / `ai_5kMX` / `ai_7k` / `ai_7kMX`），`tests/real_pt.rs` 用它们校验 OGG 引用表、63 条轨道、BPM 138、长短键、5K/7K 轨道映射与 `di.dat` 元数据。配套的 15 MB `ai.pak` 体积过大不随源码分发，用环境变量启用可选端到端测试：

```sh
DJMAX_REAL_PAK=/path/to/ai.pak cargo test --test real_pak
DJMAX_REAL_PAK=/path/to/ai.pak DJMAX_REAL_PAK_FULL=1 cargo test --test real_pak

# 无需 Rust 工具链的等价独立验证（纯标准库）
python3 tools/verify_real_pak.py /path/to/ai.pak --full \
  --pt /path/to/ai_7k.pt --di plus/di.dat
```

已用该真实 pak 验证：368 个条目全部解密 / LZO1X 解压 / CRC32 通过，目录末尾偏移与文件长度精确对齐；`song/ai/SND` 的 251 个音源覆盖 4 张谱面的全部 249 / 207 个 OGG 引用，Eyecatch 按难度选中 `AI_ORG_hd.jpg` / `AI_ORG_mx.jpg`。真实 pak 也暴露并修正了三处问题：目录 checksum 字节原版只计算不拦截、`<tag>_<5|7>k[难度]` 命名、以及谱面在磁盘而音源在 pak 内的关联方式。

二次复查又收紧了几处边界并同步了测试：`PakRef::chart` 改为 `Option<String>` 后 `tests/pak.rs` 的两处断言/调用、`scan` 会向上找 pak 导致 `tests/real_pt.rs` 多出一条 pak 内谱面（改为按 tag 过滤并显式断言该条目存在）、`PakArchive::find` 的后缀匹配加路径分隔符边界、`pick_eyecatch` 改为按 `_<难度>` 后缀精确选封面，并订正了 pan 中心值与资源布局的过时注释。核心解密 / 解压算法未改动，全量 368 条目 CRC 回归仍通过。

`cargo test --no-default-features` 实跑后修正了两处测试期望：`tests/pak.rs` 的 12 字节解密向量后两块转写有误（社区 `mul_mod` / `pow_mod` 值本身正确，真实 `ai.pak` 的 secretA 用同一走表解出 `file_offset=413, count=368, checksum=1`）；`di.dat` 唯一 tag 数应为 163——164 行数据里 `ElasticSTAR` 有 ORG 与 rm1 两行。另清掉了 `parse_stem` 的一处 `unused_parens` 警告。

## 许可与第三方声明

本项目源码以 `MIT OR Apache-2.0` 双许可发布（`LICENSE` 为索引，全文见 `LICENSE-MIT` / `LICENSE-APACHE`）。随二进制分发的依赖版权与许可义务汇总在 `THIRD_PARTY_NOTICES.md`；其中 Symphonia 系列为 MPL-2.0（全文 `LICENSE-MPL-2.0`，源码形式获取方式见该声明文件）。两份内置字体的版权行与许可见 `assets/fonts/FONT-NOTICES.md`、`assets/fonts/OFL.txt` 与 `LICENSE-APACHE`。发布用的 zip 会把这些许可文本一并放进 `LICENSE/` 文件夹，请随产物一起分发。

---

仅对你合法持有的谱面与音频使用；从加密容器提取样本请遵守所在地版权法规。内置示例曲现场合成，不含第三方音乐。
