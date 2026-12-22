# audiodec

纯解码音频库：**探测格式 → 解码 PCM → 提供位置/seek**。Rust core + 手写 C ABI，不做播放、渲染、重采样、封装解析。

**当前发布版本：1.7.0**（C-55：修复 AAC 前向跳过后回退 seek 卡死 EOF、C ABI probe 吞掉 `aac_profile_unsupported`、poisoned 态 close 被拦截；统一 `open_stream` seek 口径、配置漂移 reason 映射、`probe` 前导垃圾边界与 buffer 容量 reason 区分；新增 5 例边界回归与 11 份 fuzz 种子，本地 **277 测试**全绿、CI 21/21）。1.6.0：LATM/LOAS 与 MP4 显式 HE-AAC AOT=5/29 配置（C-54）；1.5.0：WAV MS/IMA ADPCM 4-bit；1.4.1：HE-AAC 回退 seek 采样率修复；1.4.0：C-51 HE-AAC v2 PS 解码。

**当前状态**：1.7.0 已发布收口；开发主线（未发版）已完成 C-56 fragmented MP4 扩展（单音轨、可 seek、自包含 AAC-LC/ALAC），本地 **282 测试**全绿、新增 5 例与 3 份 fuzz 种子，尚未 bump/tag。格式探测、解码、seek、MP4/ALAC（含 fMP4）、WAV ADPCM、HE-AAC SBR/PS 与 LATM/MP4 显式 AOT=5/29 均已接入统一入口与 C ABI。逐版本动机、做法、证据与遗留见 `10-演进史与路线图.md`；文档地图见 `00-立项总纲与文档地图.md`。

FLAC 对拍证据（Linux，参考 `flac 1.3.3`）：
- **bit-exact**：36 个码流 × 逐字节比对 **36/36 全等**。覆盖 8/16/24 bit、1/2/6 声道、`-0`/`-5`/`-8 -e -p -l 12` 三档、blocksize 16 与 4608、带与不带 SEEKTABLE、静音/满量程交替/低幅 16 bit/白噪/正弦。
- **seek 精确性**：34 个文件 × 10 个落点 = **331 次比对全等**（含 0、块边界、块内、中点、末帧），返回值即实际落点。
- 工具：`cargo run -p audiodec --example rawdump -- <file> [seek_frame]` 输出与 `flac -d --force-raw-format` 同口径的裸 PCM。

本地门禁：`fmt` / `clippy -D warnings` / `build` / `test **282 项**` / `doc` / `no_std` / fuzz check 全绿。M0 立项冻结见 tag `docs-v1.4-signed`。

## 支持的格式

| 格式 | 语法 | 级别 | 明确排除 |
|---|---|---|---|
| WAV | RIFF/WAVE，PCM 8/16/24/32、IEEE float 32/64、EXTENSIBLE；RIFX 大端；RF64/BW64；ALaw/µLaw；**MS/IMA ADPCM 4-bit（1–2 声道，C-53）** | PCM/float 完整；ADPCM 受限（4-bit、1–2 声道、小端） | MP3-in-WAV、RIFX 下的 EXTENSIBLE、RIFX+ADPCM、3-bit/高位深 ADPCM、>8 声道（ADPCM >2 声道） |
| FLAC | 原生 FLAC（RFC 9639）+ **Ogg-FLAC**（Ogg 页层 + RFC 5334 映射，C-49） | 完整 | Ogg-Vorbis/Opus、bps > 32、Ogg-FLAC 的帧跨包/多流续接（C-49） |
| MP3 | MPEG-1/2/2.5 **Layer III** | 解码完整（bit-exact 对拍）+ 统一入口/FFI 已接 + **采样精确 `seek`**（位储器预热）+ **坏帧重同步**（≤64 KiB 内重找同步字）+ Xing/Info/**VBRI** 索引帧整帧跳过 + **free-format**（帧长按同步字间距探测，C-47） | Layer I/II；无 Xing/VBRI 时不给时长 |
| AAC | ADTS / **LATM·LOAS** / **MP4 里的 AAC**（AAC-LC + 显式 AOT=5/29；含 **fragmented MP4** 单音轨可 seek 自包含，C-56）/ **LC 核心**（ADIF 不支持，见 09 C-40） | ADTS 切帧（前导垃圾跳过 + 跳过量上报）+ LOAS 切帧（`StreamMuxConfig` 单节目单层 CBR，payload 按位重对齐；LATM/MP4 自 1.6.0 起接 AOT=5/29 与显式 SBR/PS，LATM 零信令首帧预扫（非字节对齐 payload 先对齐），C-48/C-54）+ **LC 整帧解码**（对拍 SNR 135 dB+，CI 双门禁 + fuzz 已接）+ **MP4 抽样本补 ADTS 头零复制复用**（`stsc` 多段/多 chunk/`co64`/`elst` priming 裁剪，C-50；对拍 SNR 136.12 dB）+ **fragmented MP4 分片索引**（`mvex/trex` + `moof/traf/tfhd/tfdt/trun`、`sidx` 跳过、多 fragment seek，C-56；对拍 SNR 135.95 dB）+ 探测层与统一入口已接 + **HE-AAC v1（SBR）解码**（1.3.0 起，he.mp4 44.1k/2ch、879,866 帧；对拍整体 SNR 131.38 dB，CI `sbr-gate-v4`）+ **HE-AAC v2（PS）解码**（1.4.0 起，File1–4 各 44.1k/2ch、346,112 帧；对拍 maxabs 2.1e-7–2.4e-7、PS 相关度 0.673349/0.673466 与参考一致，CI `ps-gate-v4`） | 非 seek fMP4、多轨/加密/外部 init 多源分片、多节目/多层/CRC 的 LATM；单帧流与 ADIF 探测不出；ADIF 报 `aac_profile_unsupported`；迟到 SBR/PS/格式中途变化仍 `he_aac_ps_unsupported`；中途 `StreamMuxConfig` 漂移内部返回 `Unsupported`，C ABI reason 为 `format_not_implemented` |
| ALAC | **MP4 里的 ALAC**（16/24 bit、1–2 声道，C-50） | 完整：24 B cookie → rice 自适应 + LPC + 立体声去相关；与 ffmpeg 解码**逐字节相同**（16 bit 352,800 B / 24 bit 66,150 B） | CAF 里的 ALAC、20/32 bit、>2 声道 |

## 已知限制（必须提前知道）

- **不做整流校验**：不解 STREAMINFO 的 MD5（需两遍解码，与流式/内存预算冲突）。
- **不做位深以外的音频处理**：不重采样、不改声道。位深/样本类型转换只经 `read_i16` / `read_i32` / `read_f32` 三条固定规则，`get_pcm_format()` 报的是**源原生格式**。
- **位置单位统一为采样帧**：`seek`/`get_position`/`get_total_frames` 都是"帧"，`read_*` 返回交织样本元素数（声道数的整数倍）。**`read_*` 容量不足的 reason 区分（C-55）**：`buffer_capacity_elems == 0` 返回 `INVALID_ARG` / `buffer_too_small`；`0 < buffer_capacity_elems < channels` 返回 `INVALID_ARG` / `invalid_arg`；两者都不写任何字节。
- **MP3 的 `seek` 与重同步口径**：`seek()` 采样精确——先回溯到最近 `main_data_begin == 0` 的帧（上限 32 帧）补齐位储器与合成滤波历史，落点帧与顺序解码逐位相同；坏帧丢弃后在 64 KiB 内重找自洽帧头，连续 32 次失败才判流结束，重同步期间不推进 position；`get_total_frames()` 仅在 Xing/VBRI 存在时给出，**无周边索引时长度未知**（既定语义，不是缺陷）。Xing/Info 索引帧只带元数据、不产出音频（整帧跳过）；LAME/Lavc 扩展的 `delay`（含解码器 529）与 `padding` 一并裁剪，三条量同源，输出与 ffmpeg、minimp3 高层逐位一致（09 C-41）。**VBRI 索引帧已按同级处理（09 C-46，05 T104 转已修）**：`VBRI` 固定在帧首 +36（不是"侧信息之后"，否则单声道/MPEG-2 会错位），索引帧整帧跳过，交付帧数与 `total_frames` 一致；自造 41 帧样本上与 ffmpeg 同为 46,080 样点、最大样本差 2.3e-07。
- **MP3 的 `seek` 代价与文件大小成正比**：每次远距离 seek 都会从文件头扫一遍帧头（只读帧头与侧信息，不解码），不建内存索引；不可 seek 的流只能前向 seek，回退返回 `UNSUPPORTED`。
- **AAC 已进统一入口，限制如下**：`probe()` 按 09 C-30 第 7 项用「合法 ADTS 头 + 按其帧长定位到的第二帧头也合法」判定，因此**单帧流和超过 8185 字节的单帧探测不出**，ADIF 明确不支持（09 C-40：无可核定证据，`ADIF` 开头一律 `UNSUPPORTED`）。`AacDecoder` 已实现 `Decoder`：支持 LC 核心 + SBR/PS（Main/SSR/LTP 仍 `aac_profile_unsupported`），只收单/双声道与单块帧（`raw_blocks != 0` 拒绝），ADTS 无索引故 `total_frames` 恒 `None`，尾帧不足一整帧按流结束（截断录音可播）。`seek` 帧对齐且精确：落点前先解前置帧补 IMDCT 重叠，落点帧与顺序解码逐位相同；带 PNS 噪声带的落点帧因噪声种子起点不同有 ≤1e-5 残差，之后各帧恢复逐位相同。**`seek` 可用范围（1.7.0 起统一口径）**：当前解码帧内移动与跨帧前向 seek 可用；跨帧回退返回 `UNSUPPORTED`（reason `seek_unsupported`，如 `AAC:seek:seek_unsupported`）；`open_stream` 不可 seek 源同样保留帧内与前向 seek，跨帧回退同报该错。**`probe` 边界（C-55）**：只从起点（或跳过 ID3v2 后）识别 ADTS/LOAS，不扫描前导垃圾；ADTS 解码器的 64 KiB 前导跳过属 open 级恢复，不延伸到 `probe`/FFI。**配置漂移 C ABI 口径（C-55）**：中途 `StreamMuxConfig` 变化内部返回 `DecodeError::Unsupported`，FFI 经 `map_decode` 映射为 `UNSUPPORTED` / reason `format_not_implemented`（形如 `AAC:read:format_not_implemented`），不新增错误码，播放器/调用方按终止流处理。
- **MP4 容器（C-50）的限制**：只认 `moov/stsd` 单条目为 `mp4a`（AAC-LC/AAC 核心）或 `alac`（ALAC）的音轨，`ftyp` 品牌走白名单；`stsc` 多段、多 chunk、`co64`、`stsz` 变长/定长都支持，`stsz`/`stts`/`stsc` 三方不一致 → `INVALID_DATA`。`elst.media_time` 是 priming 的唯一来源（只取首项，负数=空编辑按 0），**必须裁**否则与其它播放器差一帧。`mdhd.timescale` 与 ASC 采样率不一致时按比例换算帧数；`mdhd.timescale == 2×` 不再单独拒（T115，AAC-LC 22,050+timescale 44,100 合法）。fragmented MP4 自 C-56 起支持单音轨、可 seek、自包含文件（`moov/mvex` + `moof`/`traf`/`tfhd`/`tfdt`/`trun`，`ftyp` 增加 `iso5`/`iso6`，跳过 `styp`/`sidx`；首片 `tfdt` 可非 0 作基线，后续必须与累计样本时长连续，合法 priming/末帧短时长不误杀）；非 seek 源 fMP4、多轨、加密、外部 init 多源分片，以及非 seek 源且 `moov` 在 `mdat` 之后仍 `UNSUPPORTED`；探测只在 8 KiB 窗口内够得着 `moov` 时给出 `MP4`/`ALAC`。MP4 里的 AAC：1.6.0 起接受 AOT=5（显式 SBR）与 AOT=29（内嵌 LC 的显式 PS），ASC 按 ISO/IEC 14496-3 位序解析（核心采样率/声道在前，扩展采样率与 nested LC 在后），显式 SBR/PS 在 `open` 期注入解码器；syncExt 0x2B7/0x548 与带内 PS 继续支持；迟到 SBR/PS/格式中途变化 `he_aac_ps_unsupported`，Main/SSR/LTP/ADIF → `aac_profile_unsupported`；ALAC 只认 16/24 bit、1–2 声道，CAF 里的 ALAC 不做。
- **HE-AAC 现状**（C-51、05 T109/T117）：SBR 解码已支持（1.3.0；he.mp4 44.1k/2ch、**879,866 帧**，对拍整体 SNR **131.38 dB**、maxabs 7.75e-7；CI `sbr-gate-v4` 硬线 maxabs≤1e-5、核心/A/B/C ≥ 120/110/105/90 dB、能量比 ±0.5 dB，全带 SNR 与 tail_pad_diff 仅记录）。**PS（HE-AAC v2）自 1.4.0 起支持**：File1–4 各 44.1k/2ch、**346,112 帧**，对拍 n7.1 `maxabs` 2.086e-7–2.384e-7、整体 SNR 132.98–133.02 dB、PS 相关度 0.673349/0.673466 与参考差 0；CI `ps-gate-v4` 硬线帧数/采样率/声道、maxabs≤1e-5、核心/A/B ≥120/110/105 dB、能量比 ±0.5 dB、PS corr≤0.9 且差≤0.1；C 带因参考能量约 -96 dB 低于 -80 dB 适用下限，仅记录 SNR（4.4.2 vs n7.1 自比也仅 55.9 dB）。迟到 PS/格式中途变化仍 `HeAacPsUnsupported`（reason `he_aac_ps_unsupported`）。`mdhd.timescale == 2×` 不再单独作为拒收判据（T115）；`probe` 仍只回答格式，能力判断在 `open`/解码层。**1.6.0（C-54）**：LATM/LOAS 支持显式 AOT=5/29，零信令流在 `open` 期预扫首帧（LATM 非字节对齐 payload 按位对齐）；MP4 AOT=29 旧位序测试向量已作废并按 ISO 修正。中途配置漂移内部 `DecodeError::Unsupported`（C ABI 映射 `format_not_implemented`）；迟到 SBR 复用 `he_aac_ps_unsupported` 以保持 C ABI 稳定。
- **FLAC 的大块 × 多声道组合会被拒绝**：`blocksize × channels` 超出预算表时 `open()` 返回 `UNSUPPORTED`，不静默降级。
- **FLAC 32-bit 立体声走 33 位侧声道**：mid/left/right-side 的侧声道位宽 = bps+1 = 33（RFC 9639 §9.2.2），已支持并有单测；与真实 `flac -8 --lax` 样本逐字节对拍通过。
- **WAV ADPCM 的口径（C-53，1.5.0）**：只收小端 RIFF/RF64/BW64 的 `0x0002`（MS）/`0x0011`（IMA）4-bit、1–2 声道；`wSamplesPerBlock` 与 `block_align` 公式不符、坏块头（predictor 越界/IMA step_index>88）→ `INVALID_DATA`，`block_align > 32 KiB` → `LIMIT_EXCEEDED`，RIFX+ADPCM、3-bit、>2 声道、MP3-in-WAV → `UNSUPPORTED`。`fact` 在 `data` 之前时作为总帧数（超块容量 → `INVALID_DATA`），缺失或位于 `data` 之后按块容量推算（含末块填充，与 ffmpeg 输出同口径）。`seek` 按块重定位；不可 seek 源可 open 并流式解码（`data` 长度未知时 `total_frames=None`，读到 EOF），仅 `seek()` 返回 `UNSUPPORTED`。
- **WAV 的 `data` 长度超标按文件尾钳制**：流式（`0xFFFFFFFF`）或中断录音的 `data` 长度大于实际字节时，读到文件尾为止、`total_frames` 报实际帧数（09 C-36）；`fmt ` 等结构块仍按 T17 严判。
- **构建基线 rustc 1.88**：`Cargo.toml` 声明 `rust-version = "1.88"`（1.87 因 `slice_as_chunks` 未稳定失败，1.88 全 workspace 实测通过）。
- **FLAC 20 bit 暂无参考对拍样本**：本机可用的 `flac 1.3.3` 不接受 `--bps=20`，该位深目前由单测覆盖（样本在内部一律左对齐到 32 bit），待 `flac 1.4+` 环境补逐字节对拍。
- **FLAC fuzz 预算**：M2 出口要求 24 CPU 小时，当前 **100829s**（已满足），逐次记录见 `fuzz/fuzz_budget.tsv`；全项目 G4 累计 414159s / 259200s（159.8%，两轮完整夜跑已补记）。
- **不提供一次性解完全曲的接口**：请用循环 `read_*` + 固定缓冲。

## 集成约束

- cdylib 以 `panic = "unwind"` 编译，每个 C 入口 `catch_unwind`；捕获后实例进入 poisoned 状态（除 `close`/`free` 外全部返回 `INTERNAL`）。
- 解码器**非线程安全**，同一实例禁止并发调用。
- C ABI 中 `buffer_capacity_elems` 是**元素个数**，不是字节数。

## 构建

需要 Rust stable（MSRV 1.88）。当前仓库已实现全部已列格式，CI 会跑 `fmt` / `clippy` / `build` / `test` / `doc`、`no_std` 交叉编译、AAC 双门禁与五个 fuzz smoke。

```sh
cargo build --workspace --release
cargo test --workspace
```

推送前的本地门禁（`--all-targets` **不覆盖** `fuzz/`，它是独立 crate，见 05 T114）：

```sh
cargo fmt --all --check
cargo clippy --workspace --offline --all-targets -- -D warnings
cargo test --workspace --offline
cargo doc -p audiodec-core --offline --no-deps
# 编译期覆盖 fuzz crate（约 7 s）：挡 match 不穷尽 / 签名漂移
cargo check --manifest-path fuzz/Cargo.toml --offline --bins
# 运行期短跑：挡「合法拒绝被当崩溃」（离线需先 export CARGO_NET_OFFLINE=true）
cargo fuzz run decode_probe -- -runs=500
cargo fuzz run aac_decode -- -runs=500
cargo fuzz run flac_decode -- -runs=500
cargo fuzz run mp3_decode -- -runs=500   # CI 五个 smoke 之一
cargo fuzz run wav_decode -- -runs=500
# C-51 证据素材下载 + sha256 校验（CI 同名 job：evidence-c51）
bash tools/evidence/fetch_c51.sh /tmp/c51-evidence
# C-51 SBR 门禁 v4（he.mp4 固定样本 + n7.1 decode_ref；CI 同名 job：sbr-gate-v4）
bash tools/aacref/run_sbr_gate.sh
# C-51 PS 门禁 v4（File1–4 固定样本 + n7.1 decode_ref；CI 同名 job：ps-gate-v4）
bash tools/aacref/run_ps_gate.sh
```

## 法律声明

- 本库对 MP3、AAC 的支持**仅用于互操作与研究目的，不附带任何专利授权**。使用者需自行评估所在司法辖区的专利许可义务。
- 不内置 DRM，不绕过加密。
- 开发遵循 clean-room 纪律：参考格式规范与公开漏洞报告，**不复制** GPL/LGPL 实现的源码。

## 文档

立项与实现规范全部在根目录，按序号阅读（`docs/00` 第七编给了效力顺序与推荐阅读路径）：

| 编号 | 文件 | 作用 |
|---|---|---|
| 00 | 00-立项总纲与文档地图 | 范围、支持矩阵、单位口径、里程碑 |
| 01 | 01-项目宪法 | 铁律、T1-T38 陷阱索引 |
| 02 | 02-架构与接口规范 | 分层、`AudioSource`、状态机、C ABI |
| 03 | 03-性能与内存规范 | 内存三账本、热路径禁令、fuzz 门禁 |
| 04 | 04-AI施工规范 | 检索证据制、改动纪律、CI 门禁 |
| 05 | 05-已知陷阱与CVE素材库 | T1-T38 详述、已核实 CVE 表 |
| 06 | 06-格式规范参考与检索指引 | 规范入口、各格式分歧点 |
| 07 | 07-格式正向实现规则 | 四格式正向流程 + 自查清单 |
| 08 | 08-AI角色扮演与协作规程 | 角色、权限阶梯、交付契约 |
| 09 | 09-规范冲突裁定书 | C-01..C-26 冲突与裁定 |
| 10 | 10-演进史与路线图 | 每版"为什么改/怎么改/拿什么证明"+ 下一步 |

## 版权

Copyright (c) 2026 GYX · guanyanxiao@outlook.com

保留所有权利，未授予任何使用许可。源码仅供阅读与学习；未经书面许可，不得用于任何产品或服务、不得再分发、不得修改后发布。
