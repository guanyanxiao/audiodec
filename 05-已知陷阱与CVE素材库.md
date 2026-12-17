# 音频解码器 · 已知陷阱与 CVE 素材库
**文档编号**：05
**文档状态**：APPEND-ONLY 活文档（只增不改，废弃标 `RETIRED`；M0 基线已签字 2026-12-16，见 00 8.4）
**版本**：v1.16
**生效日期**：2026-12-17
**维护者**：GYX
**关联**：01 第十编（索引）、07（正向规则）、09（裁定）

> **证据分级**（C-19 落地，全文强制）：
> `[V]` = 已核实，附一手来源 URL（本人打开过）；`[I]` = 由规范条文或可复现实验推断，无外部 URL；`[U]` = `[UNVERIFIED]` 未核实，**禁止作为实现依据**，只能作为"需要自己验证的疑点"。
> 原文 v1.0 中的若干 CVE/issue 编号无法在公开库中定位，本版一律降级为 `[U]` 并保留其**行为描述**（行为类别本身可由规范与代码审查独立验证）。

---

## 第一编 位置与状态类（T1-T8）

### T1 位置基于字节偏移估算 `[I]`
- 现象：`get_position()` 用"已读字节 / 平均码率 × 采样率"推算。
- 必守：只按**已交付帧数**递增（01 第二编铁律 4）。
- 关联：通用（VBR 尤甚）。

### T2 缓冲区内的数据被计入位置 `[I]`
- 现象：预读/内部缓冲的采样被提前算进 position，导致 UI 进度条超前于声音。
- 必守：`read_*` 返回后才递增；预读不计入。

### T3 seek 后内部状态残留 `[I]`
- 现象：MDCT/IMDCT 重叠缓冲、合成滤波历史、Huffman 位储器、LPC 历史未清零 → 目标点后 1-2 帧爆音/破音。
- 必守：`seek` 清空下列**全部**状态：`overlap[]`、`synth_hist[]`、`bit_reservoir`、`lpc_hist[]`、`prev_block_type`、`prev_scalefactor[]`、抖动状态。
- 关联：MP3、AAC、（FLAC 的 LPC 历史）。

### T4 VBR 用 CBR 公式算位置 `[I]`
- 现象：用首帧比特率推总时长，VBR 文件进度条整体错位（可达数十秒）。
- 必守：检出 Xing/Info/VBRI 即走 TOC；无 TOC 则逐帧建索引（可缓存于 B 账本）。

### T5 帧粒度 seek 却声称采样精度 `[V-类]` `[I]`
- 现象：`seek(frame)` 返回请求值，实际落点是帧边界，调用方以为精确。
- 必守：返回**实际落点**；文档给误差上界，且必须分清两种"帧"——MP3 Layer III 为 **≤1 个 MP3 帧 = 1152 采样帧**（44.1kHz 下 ≈26.1ms），MPEG-2/2.5 为 576 采样帧（11.025kHz 下 ≈52.2ms）。

### T6 实例泄漏 `[I]`
- 现象：反复 open 不 close，RSS 单调上升。
- 必守：`close` 幂等且真正释放；`free` 内部先 `close`；常驻 ≤4MB（03 第二编）。

### T7 解码中调用改状态的函数 `[I]`
- 现象：`read_*` 内部调 `seek`（如跳空白帧），状态与位置计数错乱。
- 必守：查询函数纯读（`&self` 且不改缓冲）；`read_*` 内禁止隐式 seek。

### T8 编码器延迟/尾部 padding 未处理 `[V-类]` `[I]`
- 现象：MP3 起点约 500-1100 **采样帧**的编码器延迟静音、终点多余的 padding **采样帧**，导致与视频/字幕不同步。
- 必守：从 LAME tag / Xing 扩展读 `delay`、`padding` 字段；**禁止硬编码 576/1105/529**（不同编码器不同，硬编码只在"无从读取"时作为兜底常量并记 WARN 级诊断）。
- 关联：MP3、AAC（iTunSMPB 类信息不在本库范围，需调用方提供）。

---

## 第二编 数值、资源与越界（T9-T12、T27-T29、T36）

### T9 整数溢出导致缓冲区过小 `[V]`
- 证据：FAAD2 系列整数溢出（CVE-2007-4619 为 libFLAC 的同类问题；FAAD2 见第二编 CVE 表）。
- 必守：`checked_mul/checked_add`；溢出即 `LimitExceeded`；`overflow-checks = true`。

### T10 恶意构造导致死循环 `[V-类]` `[I]`
- 现象：帧头声明的长度使游标原地踏步（长度 0、负增益、`main_data_begin` 自指）。
- 必守：每个解析循环同时具备**迭代上限**与**游标单调前进**断言；游标未前进 ≥1 字节则立即 `InvalidData`。

### T11 信任头部 size 字段导致超大分配 `[V]`
- 证据：libFLAC CVE-2007-6277（Metadata Block Size / VORBIS comment 长度 / PICTURE 长度直接用于分配）。
- 必守：上界 = 实际剩余字节；分配前先做预算检查（不超 B 账本）。

### T12 空指针未检查 `[V]`
- 证据：FAAD2 2.9.0 changelog 明列 "Fix crash with unsupported MP4 files (NULL pointer dereference, division by zero)"。
- 必守：C ABI 全入口 NULL 检查，返回 `NULL_PTR`。

### T27 死循环（容器/格式无关） `[I]`
- 同上 T10，额外要求：位流读取器读越界必须返回错误而非补零循环。

### T28 超大 size 导致 OOM `[V]`
- 证据：同 T11。
- 必守：`try_reserve` 而非 `reserve`；失败返回 `OutOfMemory`（不得 abort）。

### T29 解码器写出调用方缓冲区之外 `[V]`
- 证据：**CVE-2024-10573**（mpg123：解码 PCM 时写出堆缓冲区末尾，可致堆破坏）；**CVE-2017-9872**（LAME/mpglib `III_dequantize_sample` 栈溢出）；**CVE-2026-1766**（GNOME localsearch 处理畸形 ID3v2.3 COMM 标签时堆溢出）。
- 必守：产出帧数 = `floor(容量元素/channels)`；所有写入经 `get_mut` 边界检查；**"我有 1152 帧要吐，但用户只给了 100 容量的缓冲"必须按容量截断并记住剩余**，而不是直接写。
- 关联：通用（这是本库**最高频**的真实崩溃形态）。

### T36 超过 4GB 的偏移用 32 位承载 `[I]`
- 现象：`usize` 在 32 位目标上截断文件偏移；或 `u32` 存 chunk 偏移回绕。
- 必守：文件偏移/长度一律 `u64`；`usize` 只用于内存缓冲；跨类型转换必须有证明。
- 关联：WAV（RF64）、FLAC（大文件 seektable）。

---

## 第三编 格式正确性（T13-T24、T31、T34、T37）

### T13 输出格式静默变化 `[I]`
- 现象：seek 后采样率/声道变化但未通知；或 AAC 中途从 LC 切到 SBR。
- 必守：`open()` 后 `PcmFormat` 不可变；会变化的特性在检出时即 `Unsupported`（见 T32）。

### T14 缺元数据的帧被丢弃 `[I]`
- 现象：无时间戳/无位置信息的帧被跳过 → 音频缺块。
- 必守：只要解码成功就输出；元数据缺失只影响 `get_total_frames()` 的 `Some/None`，不影响输出。

### T15 WAV `WAVE_FORMAT_EXTENSIBLE` 未校验 SubFormat GUID `[I]`
- 必守：`wFormatTag == 0xFFFE` 时必须读 `SubFormat`（16 字节 GUID）并与
  `KSDATAFORMAT_SUBTYPE_PCM {00000001-0000-0010-8000-00AA00389B71}`、
  `..._IEEE_FLOAT {00000003-...}` 精确比对；不匹配 → `Unsupported`（不得按 PCM 硬解）。
- 同时校验 `cbSize >= 22`、`wValidBitsPerSample <= wBitsPerSample`、`dwChannelMask` 位数与 `nChannels` 一致（T37）。
- **T15-B（2026-12-16 追加，裁定 09 C-26）**：`wValidBitsPerSample < wBitsPerSample` 时**不得右移对齐**。WAV 的样本在容器内 MSB 左对齐、低位补零，容器值本身即满量程；右移 `bits − valid_bits` 会让 24-in-32 / 20-in-32 母带文件幅度衰减到接近静音且不报错。`valid_bits` 只作上报，不参与换算。

### T16 WAV 浮点被当整数截断 `[I]`
- 必守：`wFormatTag==3`（或 EXTENSIBLE float GUID）走浮点路径；`bits 32/64` 分别 f32/f64；`read_i16` 按 02 第五编换算（乘 32768 + clamp），禁止把 float 位模式当 i32 用。

### T17 chunk size 未受文件大小约束 `[V-类]` `[I]`
- 必守：`chunk_size` 必须 ≤ 剩余字节；不足则 `InvalidData`（截断文件）或按 `len_hint` 上限钳制并记诊断（流式）。

### T18 奇数 chunk 未跳 pad 字节 `[I]`
- 必守：RIFF 规定 chunk 数据段按偶数字节对齐；`size` 为奇数时读取后**必须**前进 1 字节（该字节不计入数据）。

### T19 FLAC 侧通道截断 i32 `[I]`
- 现象：`bps=32` 或 LPC 预测累加溢出 i32，左右/中侧运算失真。
- 必守：侧通道与 LPC 累加用 `i64`；输出前按 `bps` 钳到合法范围（`-(2^(bps-1)) .. 2^(bps-1)-1`），钳位需与实际码流一致（正常码流不应触发）。

### T20 FLAC 帧头 `sample_rate` code = 0 `[V]` ← **v1.0 结论错误已推翻**
- v1.0 原文："`sample_rate=0` → 除零 → 零值报错"。
- 事实：FLAC 帧头 `sample rate` 4 bit 字段值为 `0b0000` 时表示"**沿用 STREAMINFO 的值**"，是**合法且常见**的编码方式。按原文实现会**拒绝大量正常文件**。
- 必守：
  - 帧头 code `0b0000` → 取 STREAMINFO 的 `sample_rate`；
  - 帧头 code 为 `0b1100`-`0b1110`（保留）或 `0b1111`（无效）→ `InvalidData`；
  - **STREAMINFO 中 `sample_rate == 0`** → `InvalidData`（这才是真正的除零来源）；
  - 全局一致性：帧头给出的非零采样率必须与 STREAMINFO 相同，否则 `InvalidData`。

### T21 FLAC 帧头 `bits_per_sample` code = 0 `[V]` ← **v1.0 结论错误已推翻**
- 同上：`sample size` 3 bit 字段取值为 `0b000`=沿用 STREAMINFO、`0b001`=8、`0b010`=12、`0b011`=保留、`0b100`=16、`0b101`=20、`0b110`=24、`0b111`=32。**只有 `0b011` 是保留值**，其余全部合法；只有 **STREAMINFO 里 `bps == 0`** 才非法。
- 必守：`bps` 合法区间 `1..=32`；`>32` → `Unsupported`；`bps_code == 0b011` → `InvalidData`；移位量必须 `< 32` 且 `< bps`；实现必须覆盖 16/20/24/32 四个常见值（20 bit 常被漏掉）。

### T22 ID3v2 位置冲突 `[I]`
- 必守：ID3v2 只允许在**文件头**（同步字之前）或 **ID3v1/APE 尾部标签区**；出现在帧流中间 → 当作损坏数据，走重同步（T23），不得改变解析状态机。ID3v2 长度用 syncsafe（每字节 7 bit）解析，且必须校验 footer 标志与版本（2.2/2.3/2.4 的长度规则不同）。

### T23 单帧损坏即终止全文件 `[I]`
- 必守：损坏帧 → 丢弃并在后续 ≤64KB 内搜索下一个有效同步字；连续 N（建议 32）次失败才判定流结束/`InvalidData`。重同步期间**不得**推进 position。

### T24 后缀伪装 `[I]`
- 必守：只认特征码（01 第三编）；`.mp3` 里装 FLAC 必须按 FLAC 解，或明确报探测结果。

### T31 FLAC 帧 CRC 未校验 `[I]`（新增）
- 现象：损坏数据静默通过，输出噪声；或校验了但把不匹配当致命错误导致整文件失败。
- 必守（C-25）：
  - **帧头 CRC-8**：必须校验，不匹配 → 该帧作废并重同步（不是整文件失败）。
  - **帧尾 CRC-16**：默认校验；不匹配 → 该帧 PCM **不输出**，记一次诊断，继续下一帧。
  - 提供编译期/运行期开关 `strict_crc`（默认 on）；关闭时只统计不阻断，供容错场景使用。
  - **STREAMINFO 的 MD5**：1.0 不实现全流 MD5 校验（需整文件两遍解码，违背流式与性能目标）；README 必须声明"不做 MD5 校验"。

### T34 ID3v2 标签 >8KB 导致探测失败 `[I]`（新增）
- 现象：带专辑封面的 MP3，ID3v2 常有 100KB+，同步字远在 8KB 之外 → 探测判"不支持"。
- 必守：探测到 `ID3` 前缀时用 syncsafe 长度**跳过标签**再找同步字；标签长度上限 1MB（超限视为恶意）；跳过后额外读取额度 4KB；全程 `peek` 保证游标复原。

### T37 WAV 多声道 `dwChannelMask` 与实际布局不符 `[I]`（新增）
- 必守：`dwChannelMask` 的置位个数必须等于 `nChannels`；交织顺序按 mask 的低位到高位映射到声道序号；mask 为 0 或个数不符 → 按 WAVE 默认顺序（FL,FR,FC,LFE,BL,BR,...）处理并在文档声明；**禁止**猜测"第 3 声道一定是中置"。

---

## 第四编 有损特有（T25-T26、T30、T32、T33、T35）

### T25 AAC 整数溢出致堆缓冲过小 `[V]`
- 证据：CVE-2021-32277（`sbr_qmf_analysis_32` 堆溢出）、CVE-2021-32278（`lt_prediction` 堆溢出）、CVE-2018-20196/20197（`sbr_hfadj` 中 `calculate_gain` 栈溢出/下溢）、CVE-2019-6956（`ps_dec` 未净化 `iid_index`）。
- 必守：所有 `× channels × window_len × sizeof` 组合 `checked_*`；SBR 频带边界、`iid_index`、scale factor 带索引必须范围校验后才索引。

### T26 空指针/越界解引用 `[V]`
- 证据：FAAD2 2.9.0 changelog（NULL deref + 除零）。
- 必守：入参 NULL 检查 + 除零前置检查（`sample_rate`、`channels`、`window_sequence`）。

### T30 MP3 位储器未预热 `[I]`（新增，**影响最大的一条 MP3 正确性缺陷**）
- 现象：`main_data_begin` 可指向前 1-2 帧的 main_data（最多 511 字节）。`seek` 到第 N 帧直接从 N 解，前若干帧 PCM **静音/爆音**，且与"seek 精度"无关——是**数据不足**。
- 必守：
  1. 定位到目标帧后，向前回退到**最近的 `main_data_begin == 0` 帧**（最多回退 `ceil(511 / 单帧main_data字节) + 1`，工程实现取保守 3 帧上限）；
  2. 从该帧开始连续解码，**丢弃**预热帧 PCM（不输出、不推进 position）；
  3. 到达目标帧后正常输出，`seek` 返回值 = 目标帧号（帧对齐语义不变）。
- 附带：`main_data_begin` 大于当前已缓存字节 → 判定为流首/损坏，按 T23 容错。

### T32 SBR/PS 隐式改变输出格式 `[V-类]` `[I]`（新增）
- 现象：HE-AAC 的 SBR 使输出采样率翻倍、PS 使单声道变立体声；且 SBR 头是**隐式**的，可能在若干帧解码后才出现。与"`open()` 后格式不可变"（T13）**根本冲突**。
- 必守（裁定 C-11）：
  - 1.0 **只支持 AAC-LC**；ADTS 的 `profile` 字段非 LC → `Unsupported`；
  - 解码过程中解析到 SBR/PS 扩展载荷 → 立即 `Unsupported`（`last_error` 写明"HE-AAC (SBR/PS) 不在 1.0 支持范围"）；
  - 因为隐式信号延迟到达，**必须在 README 明确**：HE-AAC 文件可能在解码前若干帧后才被拒绝，这属预期行为，不是"解码一半崩了"；
  - 若要支持，须引入"格式二次协商"接口（`format_changed` 事件 + 允许 `PcmFormat` 变更），列为 2.0 议题，1.0 不预留半成品。

### T33 高位深降位深无固定规则 `[I]`（新增）
- 现象：24-bit 源，一处用 `>>8`、一处用 `>>9` 或四舍五入，不同构建输出不同 → 回归测试无法定位。
- 必守：换算表写死在 02 第五编；只允许"截断右移"与"乘 32768 + clamp"两种形式；禁止抖动、禁止软限幅（否则无法 bit-exact 复现）。

### T35 时长口径混用 delay/padding `[I]`（新增）
- 现象：`get_total_frames()` 含 delay，而 `seek(f)` 按绝对帧号解释，导致每次 seek 系统性偏移 delay 个帧；进度条末尾永远差一段。
- 必守：统一"**可播放帧**"口径（00 第四编）：`total = frames×spf − delay − padding`；`seek(f)` 内部换算 `abs_frame = f + delay`；`get_position()` 返回不含 delay 的已播放帧。三者必须由同一处换算函数产出，并有单元测试覆盖 `f=0`、`f=total`。

---

## 第五编 流程类（T38、T60）

### T38 用未核实来源当作实现依据 `[V]`（新增，元级陷阱）
- 现象：文档/PR 里引用不存在的 CVE 号或 issue 号，据此实现"加固"，实际加固错了方向，同时污染证据库。
- 必守（C-19）：引用必须带**亲自打开过**的 URL + 原文摘录 ≤200 字符 + 访问日期；无法核实的写 `[U]` 且**禁止**据此下结论；同一结论进 T 清单需 ≥2 个独立来源（规范条文 + 一个实现/漏洞报告）。

### T60 本地门禁与 CI 的编译器/lint 版本不一致，本地全绿 CI 连红 `[V]`（本仓自踩）
- 现象：本地 nightly 1.102 的 clippy 放过了 `inconsistent_digit_grouping`、`manual_is_multiple_of` 两条 lint，CI 的 stable 1.100 直接 `-D warnings` 判死，连续 6 个提交在 CI 上红，而本地四项门禁全绿。
- 根因：CI 用 `dtolnay/rust-toolchain@stable` 浮在最新 stable，本地 rustup 默认是 nightly，两套 lint 集合不同步；"本地绿"不等于"CI 绿"。
- 必守：`rust-toolchain.toml` 钉死具体版本（当前 `1.100.0`），CI 的 rust-toolchain 步骤传同一版本号；本地用 `rustup toolchain install <同一版本>`，门禁一律在该版本下跑。禁止只凭本地 nightly 的结果就推送。
- 关联：CI、门禁、工具链。

---

## 第六编 已核实 CVE 表 `[V]`

> 访问日期 2026-12-16。**修复版本必须在使用前重新核对**（本表只标注"受影响上限"，不代表当前版本仍受影响）。

| CVE | 组件 | 格式 | 类别 | 关键点 | 来源 |
|---|---|---|---|---|---|
| CVE-2024-10573 | libmpg123 | MP3→PCM | 堆越界写 | 解码 PCM 时写出堆缓冲末尾 | IBM 安全公告 / mpg123 发布说明 |
| CVE-2017-9872 | LAME / mpglib | MP3 | 栈溢出 | `III_dequantize_sample` | CISA 周报 2017-06-26 |
| CVE-2017-9545 | libmpg123 1.24.0 | MP3 | 越界读 | `id3.c` `next_text` | SUSE CVE 页 |
| CVE-2017-8576 | libmpg123 1.25.0 | MP3 | 堆越界读 | `id3.c` `convert_latin1` | CISA 周报 |
| CVE-2026-1766 | GNOME localsearch | MP3 | 堆溢出 | 畸形 ID3v2.3 `COMM` 标签 | NVD |
| CVE-2019-6956 | FAAD2 2.8.8 | AAC | 越界 | `ps_dec` 未净化 `iid_index` | FAAD2 ChangeLog / NVD |
| CVE-2018-20196 | FAAD2 2.8.8 | AAC(SBR) | 栈溢出 | `sbr_hfadj` `calculate_gain`，`S_M` 处理不当 | NVD |
| CVE-2018-20197 | FAAD2 2.8.8 | AAC(SBR) | 栈下溢 | 同函数，`G_max > G` 时噪声能量限幅错误 | CISA 周报 2018-12-17 |
| CVE-2021-32277 | FAAD2 ≤2.10.0 | AAC(SBR) | 堆溢出 | `sbr_qmf.c` `sbr_qmf_analysis_32` | Tenable / ManageEngine |
| CVE-2021-32278 | FAAD2 ≤2.10.0 | AAC | 堆溢出 | `lt_predict.c` `lt_prediction` | Tenable |
| CVE-2007-4619 | libFLAC <1.2.1 | FLAC | 整数溢出→堆溢出 | 畸形 FLAC 触发错误分配 | NVD |
| CVE-2007-6277 | libFLAC <1.2.1 | FLAC | 堆/栈溢出 | Metadata Block Size、VORBIS comment 长度、PICTURE MIME/描述/数据长度、PADDING 长度、宽高 | NVD |
| CVE-2014-8962 | libFLAC ≤1.3.0 | FLAC | 栈/堆溢出 | `stream_decoder.c` 处理恶意 .flac | 厂商公告 CVE 页 |
| CVE-2014-9028 | libFLAC ≤1.3.0 | FLAC | 栈/堆溢出 | 同上（另一路径） | RHSA-2015:0767 |

**间接可用（非解码器，但对"元数据块数量上限"有直接价值）**
| CVE | 组件 | 结论 |
|---|---|---|
| CVE-2026-132857 | flac CLI 编码器 | 栈数组 `metadata_blocks[1024]` 无界追加导致溢出 → 本库**必须给元数据块数量设上限**（建议 128） |
| CVE-2026-137081 | libFLAC 1.5.0 编码器 | 编码器内存泄漏（不在本库范围，仅记录） |

---

## 第七编 待核实条目 `[U]`（**禁止作为实现依据**）

原文 v1.0 引用下列标识，公开库中未能定位到对应记录。其**行为类别**（整数溢出、OOM、死循环）本身真实存在且有上表 `[V]` 证据支撑，故保留行为描述、撤销编号引用：

| 原文引用 | 原文声称 | 处置 |
|---|---|---|
| `CVE-2026-150624`（miniaudio dr_wav） | `channels*bps` 溢出 | `[U]`，改为由 T9 覆盖 |
| `CVE-2026-118968`（Qt WAV） | chunk size=0xFFFFFFFF 致 OOM/越界 | `[U]`，改为由 T11/T17 覆盖 |
| `CVE-2026-53705`（GStreamer WavPack） | 死循环 + 超大分配 | `[U]`，改为由 T10/T28 覆盖；且 WavPack 不在 1.0 范围 |
| `FFmpeg ticket #420` | 恶意帧头死循环 | `[U]`，T10 覆盖 |
| `mpg123 #328` | 空指针 / 帧损坏终止 | `[U]`，T12/T23 覆盖（真实 mpg123 漏洞用 T29 的 CVE 表） |
| `go-mp3 #39` | seek 帧对齐却声称采样精度 | `[U]`，T5 覆盖（结论由规范即可推出） |
| `torchcodec 1105 采样` | 编码器延迟=1105 | `[U]`；T8 改为"读 LAME tag，不硬编码" |
| `NAudio WAV seek / 浮点截断` | 定性描述 | `[I]`，T3/T16 覆盖 |

> **纪律**：任何人（含 AI）若要把上表某条升为 `[V]`，必须补 URL + 原文摘录 + 访问日期，并在此处留痕。

---

## 第八编 新增陷阱登记流程（含多源交叉，09 C-32）

1. **先定来源级别**：规范原文 ＞ 三条独立血缘实现一致 ＞ 单一实现；同源 fork 不重复计数。
2. **差异先定位到字段级**：写清谁放宽/谁收紧、放宽的界在哪、会造成越界写还是静默错误输出，再裁定。
3. **默认取严格侧**；只有当严格侧会判死合法主流码流（需实测样本）才取宽松侧并登记豁免。
4. **闭源公告只作旁证** `[I]`，不得作为字段语义依据。
5. 以上结论同时写入 09 对应条目；本条目的证据行须列出全部来源与"不一致项"，禁止只写支持自己的那一家。



1. 发现 → 按第六编格式写证据（`[V]/[I]/[U]` + URL + 摘录 + 日期）。
2. 分配编号（接续当前最大值，当前 T38）。
3. 补"必守规则"一条，必须可写成**可检查的断言**（能被测试或 lint 验证）。
4. 同步 01 第十编索引 + 07 对应格式自查清单。
5. 若与既有条文冲突 → 先进 09 定 C 编号，再改条文（禁止直接改）。
6. 汇报 GYX 确认后生效。

---

---

## 第十编 AAC-LC 专项（M3.5 起，2026-12-17 补录）

> 本编每条都对应"别人已经踩爆、我们抄不到只能自证"的问题。条目一旦在实现中被触发，按 01 第十编计缺陷。

### T39 零长度频谱 section `[V]`
- 现象：`section_data` 里某个 section 的 `section_length == 0`，解码器按"空段"继续推进，sfb 计数不前进，后续全部错位或原地打转。
- 必守：section 长度必须 ≥1；为 0 即 `InvalidData`（不得宽容跳过）。
- 证据：FFmpeg PR #26811（2026-12-12，Baptiste Coudurier）明确 "rejects zero-length spectral sections"，见 https://www.mail-archive.com/ffmpeg-devel@ffmpeg.org/msg192910.html
- 关联：AAC。

### T40 codebook 11 的 escape 长度无上限 `[V]`
- 现象：码本 11 的 `escape_sequence`（连续 `0xFF`）不设上限，攻击者可用长串 0xFF 让幅度指数化膨胀，或让码字读取越过帧尾。
- 必守：escape 计数封顶；量化幅度上限 8191；越界即 `InvalidData`（与 09 C-31 同类：宁可终止也不补位）。
- 证据：FAAD2 2.11.3 ChangeLog "Cap escape length in `huffman_spectral_data_2`"，见 http://raw.githubusercontent.com/knik0/faad2/refs/tags/2.11.4/ChangeLog
- 关联：AAC。

### T41 逆量化表索引越界（-32768） `[V]`
- 现象：反量化查 `x^(4/3)` 表时用未做域检查的量化值做索引，`-32768` 这类极值直接越界读。
- 必守：量化值先做区间检查（AAC 合法域约为 `-8191..=8191`，含符号扩展）再查表；表索引一律 `checked` 或先判域。
- 证据：FAAD2 2.11.3 ChangeLog "Fix out-of-bounds `iq_table` read in `iquant` for -32768"（同上 URL）。
- 关联：AAC。

### T42 比例因子差分累积越界 `[V]`
- 现象：`scale_factor_data` 是差分累积，码字可把累积值推到 0 以下或远超 255；后续拿它做移位/查表即越界。
- 必守：累积值必须落在 `0..=255`，越界即 `InvalidData`；噪声带用独立的累积量，不得与谱带混用同一个。
- 证据：FFmpeg `aac.c` 中对 `offset > 255U` 直接报错返回（`sf[idx] = ff_aac_pow2sf_tab[-offset + 300]` 之前），见 https://ffmpeg.org/doxygen/0.5/aac_8c-source.html
- 关联：AAC。

### T43 噪声带（PNS）的比例因子不是 Huffman 差分 `[V]`
- 现象：以为所有带都走同一个比例因子码本，于是噪声带读错位数并连带把后面整帧读歪。
- 必守：`NOISE_BT` 带每带读 9 bit 的 `noise_nrg` 绝对值（`值 - 256`），只有非首带且 `noise_flag` 已耗尽时才回到 Huffman 差分。
- 证据：FFmpeg `aac.c` 里 `NOISE_BT` 分支 `offset[1] += get_bits(gb, 9) - 256;`（同上 URL）。
- 关联：AAC。

### T44 噪声能量求和的整型溢出 `[V]`
- 现象：把多个带的噪声能量累加成定点和时溢出，静音或反相输出。
- 必守：能量累加用更宽的类型或浮点，累加前先判上界。
- 证据：FAAD2 2.11.3 ChangeLog "Fix signed overflow in `estimate_current_envelope` energy sum"（同 T40 URL）。
- 关联：AAC。

### T45 `ms_mask_present == 3` 是保留值 `[V]`
- 现象：把 3 当成"全带使用 M/S"处理，得到能播但相位错的结果。
- 必守：3 一律 `Unsupported`；0 = 不用，1 = 逐带读 `ms_used`，2 = 全带用。
- 证据：FFmpeg `aacdec.c` 注释 "[3] reserved for scalable AAC"，见 https://ffmpeg.org/doxygen/0.6/aacdec_8c.html
- 关联：AAC。

### T46 `common_window` 时第二声道重复读 `ics_info` `[I]`
- 现象：CPE 两声道共享一份 `ics_info`，实现里对第二声道又读一遍，之后每一位都错位，整帧报废且不报错。
- 必守：`common_window == 1` 时 `ics_info` 只解析一次并复制给两声道；第二声道从 `global_gain` 继续。
- 关联：AAC。

### T47 强度立体声的 `pos == 15` 非法 `[I]`
- 现象：`pos` 取 15 时按 `(pos+1)/2` 之类的换算得到非预期缩放，输出电平异常。
- 必守：`pos == 15` 视为无效，按 0 处理或拒绝，不得进入缩放公式。
- 关联：AAC（强度立体声带）。

### T48 短窗分组末组不得合并 `[I]`
- 现象：按 `scale_factor_grouping` 把 8 个短窗全合并，最后一组被越过 1024 边界。
- 必守：分组位只有 7 位（最多合并前 7 个边界），最后一段永远独立；合并后的组宽必须与 sfb 表对齐。
- 关联：AAC。

### T49 单个 `raw_data_block` 可含多个元素 `[I]`
- 现象：只解第一个元素就当作整帧结束，双声道/带填充/带耦合的流少解一半声道且不报错。
- 必守：按 `id_syn_ele` 循环直到 `ID_END`；`ID_FIL` 必须按 `count` 跳过；出现未知元素按 `Unsupported`。
- 关联：AAC（当前 M3.5 实现只解到首元素头，属已知未完成项，不是缺陷）。

### T50 ADTS 异常帧的语义以实测为准 `[V]`
- 现象：凭想象决定"截断补静音""坏帧整条流报废"，与主流实现行为不一致。
- 必守：按 09 C-30 第 6 项执行（丢坏帧继续 / 帧内截断即正常结束且不补零 / 起点无同步字即 `Unsupported`）。
- 证据：本机 ffmpeg 4.4.2 实测（2026-12-17），结论已固化进 09 v1.9。
- 关联：AAC、ADTS。

### T51 `section_data()` 段长字段位宽分档且带 escape `[V]`
- 现象：按"码本 4 位 + 段长 4 位"固定读；真实帧第一组看着还能对齐，第二组起整段错位，表现为中途冒出 `codebook==12`（保留值）或段长越界。
- 必守：码本 4 位；段长按窗口类型取宽——**长窗 5 位、八短窗 3 位**；读到全 1（31 / 7）是 escape，需继续读同宽增量并累加，直到增量不是全 1；`sect_len==0` 直接判错；`k+sect_len > max_sfb` 判错；`codebook==12` 判错。
- 证据（三条独立血缘一致，按 09 C-32 认定）：FFmpeg `libavcodec/aac/aacdec.c` `decode_band_types()`（`bits = EIGHT_SHORT ? 3 : 5`、escape 累加、`sect_end > max_sfb` 报错、`sect_band_type == 12` 报错）；FAAD2 2.11.4 `syntax.c` `section_data()`（`sect_bits = 3 / 5`、`sect_esc_val`、`sect_lim`）；FDK-AAC `cpp/libAACdec/src/block.cpp` `CBlock_ReadSectionData()`（`nbits = IsLongBlock ? 5 : 3`、`sect_esc_val`、`BOOKSCL` 非法）。
- 本仓落点：`ics::parse_section_data`，单测 `section_length_escape_accumulates`。
- 关联：AAC、section_data、escape。

### T52 `ms_used` 位图长度是 窗组数 × `max_sfb` `[V]`
- 现象：按 `max_sfb` 个位读 M/S 位图；八短窗帧从 `global_gain` 起全体错位，解出离谱的 `global_gain`（如 255）与非法段长。
- 必守：`ms_mask_present==1` 时读 `num_window_groups × max_sfb` 个位；`==2` 表示全带 M/S、**不占位**；`==3` 保留值（见 T45）。
- 证据（三源一致）：FFmpeg `aacdec.c` `decode_mid_side_stereo()`（`max_idx = num_window_groups * max_sfb`、`==2` 时 `memset` 全 1）；FAAD2 `syntax.c` 双层 `for (g...) for (sfb < max_sfb)`；FDK `stereo.cpp` `CJointStereo_Read()`（`for group < windowGroups, for band < scaleFactorBandsTransmitted`，`case 2` 置 255 不读位）。
- 本仓落点：`parse_head` 的 `ms_used` 读取（`u128` 容纳 8×15=120 位）。
- 关联：AAC、M/S、common_window。

### T53 `scale_factor_grouping` 的 1 表示"同组"`[V]`
- 现象：把 1 当"另起一组"，窗组数偏大（54 → 5 组而非 4 组），连带 T52 的位数和段循环次数全错。
- 必守：7 个位依次对应窗 0-1 … 6-7 边界，**位为 1 表示相邻两窗同组，位为 0 才另起一组**；`num_window_groups = 1 + 该 7 位的 0 的个数`。
- 证据（三源一致）：FFmpeg `aacdec.c`（`if (get_bits1(gb)) group_len[last]++ else num_window_groups++`）；FAAD2 `window_grouping_info()` 同义；FDK `channelinfo.cpp`（`mask = 1 << (6 - i)`，命中则累加当前组长度，未命中才 `WindowGroups++`）。
- 本仓落点：`IcsInfo::window_groups()`。
- 关联：AAC、八短窗、分组。

### T54 实现间分歧：段长越过 `max_sfb` 是否接受 `[V]`（已裁定取严格）
- 现象：同一段畸形/异常码流，一家实现报错、另一家静默解出结果，容易被误判成"我方解析顺序错"。
- 实况：FFmpeg 与 FAAD2 在 `k + sect_len > max_sfb` 时报错；FDK-AAC 只在越过 `num_swb`（长窗另限 64 条谱线、短窗限 `8*16`）时报错，末段越过 `max_sfb` 会被静默接受并写进码本表。
- 必守：按 **09 C-32** 取严格侧——`band + len > max_sfb` 直接 `InvalidData`；不得为了"多解出几帧"放宽。
- 证据：FFmpeg `decode_band_types()`；FAAD2 `section_data()`；FDK `CBlock_ReadSectionData()`（宽松侧原文）。
- 关联：AAC、section_data、实现分歧。

### T55 闭源解码器同类缺陷的旁证 `[I]`（不得作语义依据）
- 现象：闭源实现（Apple CoreAudio、各厂商自带 AAC）的历史公告中，反复出现"处理恶意构造音频文件导致越界读/越界写/意外终止"。
- 用法：只用于确认"侧信息这类长度字段必须按不可信输入对待"这一结论，**不得**用来推断任何字段语义（09 C-32 第 4 项）。
- 本仓对应硬约束：所有长度/计数（`sect_len`、`max_sfb`、`num_window_groups`、`swb` 索引、后续 Huffman 的 `max_idx`）一律先校验后使用，禁止"先按位读、事后靠断言兜"。
- 关联：AAC、安全、输入校验。

### T56 从闭源公告反推的"缺校验"缺陷类型 `[I]`
- 前提：闭源解码器（Apple CoreAudio、厂商内置 AAC、各类播放器商业核）不公开掩码与字段语义，公告只描述**影响与修复动作**。它们能提供"缺陷类型"，不能提供"字段该怎么解"（边界见 09 C-32 第 4 项）。
- 归纳到的类型（按公告措辞归类，非逐案引用）：
  1. **长度未与剩余缓冲核对** → 越界读（"out-of-bounds read … improved bounds checking"）。
  2. **计数与表容量不一致** → 越界写（"write past the end of an allocated buffer"）。
  3. **仅做边界检查、未做大小校验** → 溢出（"buffer overflow … improved size validation"，含 Fraunhofer IIS 研究者报告的案例）。
  4. **跨帧/跨调用状态未无条件复位** → 累加型整数溢出绕过尺寸检查（FFmpeg APAC `bitstream_index` 未复位，CWE-190，2026-11 公告）。
- 必守（映射到本仓）：
  - 一切长度先校验再使用：`sect_len`、`max_sfb`、`num_window_groups`、`swb` 下标、后续 Huffman 的 `max_idx` / `no_lines`。
  - 累加字段（段长、比例因子差分、位游标）**每步判上限**，禁止"先加再判"。
  - 跨帧状态（噪声能量、TNS、上一帧 `global_gain` 等）**每帧入口显式复位**，不得依赖"上次恰好归零"。
  - 数组写入必须由"已经校验过的计数"驱动，不得由码流里的裸索引驱动。
- 关联：AAC、安全、输入校验、跨帧状态。

### T57 "闭源比开源强"不构成语义依据 `[I]`
- 现象：商业解码器确实更耐脏流（能放更多畸形文件），但它的宽容是**产品策略**，没有公开判据。
- 必守：不得因为"某个商业播放器能放"就放宽本仓的校验；宽容行为一律走 09 C-32 第 3 项的例外通道（须有实测样本 + 登记豁免）。
- 关联：AAC、容错策略。

### T58 霍夫曼表"按码长分段"的区间下标 off-by-one `[V]`（本仓自踩）

- 现象：把 121 个码字按码长排成三张平行表（`SF_LEN` / `SF_CODE` / `SF_SYM`）后，用 `SF_OFFSET[len]` 表示"码长为 `len` 的条目起点"。写成 `SF_OFFSET[len-1] .. SF_OFFSET[len]` 时，表本身与总和检查都通得过，真实码流却会解出 `InvalidData`。
- 根因：`SF_OFFSET` 的第 `L` 项是"码长 `< L` 的条目累计数"，所以码长为 `len` 的区间是 `[SF_OFFSET[len], SF_OFFSET[len+1])`。用 `len-1` 起会整体错一格，短码字永远查不到（表内最长 19 位，最长码字仍可能偶然命中，掩盖错误）。
- 表现与 03 的位错位不同：**不是**读错位、不是后续字段错乱，而是"表里有这个符号但永远解不出来"，容易被误判成码流损坏或码表抄错。
- 必守：分段表的边界语义在文件头写清（首项是 0、末项等于条目数）；必须有一条"全部符号自编码→自解码回环"的测试，覆盖每个符号与码长；只靠真实样本测不出这类错。
- 关联：AAC、Huffman、位读取、测试设计。


- 现象：FDK-AAC 的比例因子码本 `HuffmanCodeBook_SCL` 是 `USHORT[65][4]` 的**打包四叉树**（叶子值另加 `Offset=60`），与 FFmpeg/FAAD2 的"平行码字表"结构不同，不能逐值直比。
- 必守：本仓比例因子码表当前只做到**两源逐值一致（121/121）+ FDK 语义一致**；在按其解码器语义把树展开比对之前，文件头与文档不得写"三源一致"。表值比对待核项登记在案。
- 关联：AAC、多源交叉（09 C-32）、文档诚实性。

### T59 第三来源 FDK 的码表未展开前，不得声称"三源逐值一致" `[V]`（本仓现状声明）

- 现象：FDK-AAC 的比例因子码本 `HuffmanCodeBook_SCL` 是 `USHORT[65][4]` 的**打包四叉树**（叶子值另加 `Offset=60`），与 FFmpeg/FAAD2 的"平行码字表"结构不同，不能逐值直比。
- 必守：本仓比例因子码表当前只做到**两源逐值一致（121/121）+ FDK 语义一致**；在按其解码器语义把树展开比对之前，文件头与文档不得写"三源一致"。表值比对待核项登记在案。
- 关联：AAC、多源交叉（09 C-32）、文档诚实性。

### T61 频谱码本的最长码字不是 12 位，最短也不是 6 位 `[V]`（本仓自踩）

- 现象：实现频谱霍夫曼解码时按"最大码长 12 位"起循环，码本 3 的尾部码字（最长 16 位）永远解不出，报 `InvalidData`；自编码→自解码回环一跑就暴露，只有码本 3/5/9 会中。
- 实测各码本最长码长：1→11、2→9、3→**16**、4→12、5→13、6→11、7→12、8→10、9→15、10→12、11→12。
- 必守：码长上限必须取全库最大（16），或按码本分别给上限；不得用"看起来合理"的常数。每个码本都要有全码字回环测试 + Kraft 和校验（本仓 11 本共 1241 个码字，Kraft 和逐个恰为 1）。
- 关联：AAC、Huffman、测试设计。

### T62 频谱码本的两源核对口径：FFmpeg 的向量表是反量化后的浮点 `[V]`（方法记录）

- 现象：FFmpeg `aactab.c` 的 `codebook_vector*` 存的是已反量化的浮点（`x**(4/3)`），直接与 FAAD2 的整数表比会满屏"值不一致"（如 4 vs 3）；应先按 `round(|v|**0.75)` 还原幅度再比。
- 另两处口径：FAAD2 的码本 7–11 只存幅度、符号位单独读，比对时取绝对值；escape 标记 FFmpeg 用 `64.0f`，FAAD2 用 `12`（码本 9/10）与 `16`（码本 11），归一后才能对齐。
- 结果：11 个码本、1241 个码字，码字集合 / 码长 / 符号值两源完全一致，Kraft 和均为 1。
- 关联：AAC、多源交叉、码表生成。

### T63 escape 只属于码本 11，码本 9/10 的 12 是合法幅度 `[V]`（本仓自踩）

- 现象：把"值 == 12 即 escape"写进通用分支，会让码本 9/10 的合法幅度 12 走进 escape 位读，之后整个带的符号位全部错位，表现为后面若干带解出乱值或直接 `InvalidData`，而错点离"真正的错"很远。
- 实测：FFmpeg `aacdec_proc_template.c` 只在 `codebook == 11` 时读 escape，`12` 在码本 9/10 是正常幅度；FAAD2 亦同（其 11 号码本的标记是 16）。
- 必守：escape 判定必须同时带码本号（`book == 11 && v == 16`），不能只认值。
- 关联：AAC、Huffman、位失同步类缺陷。

### T64 码本 11 的 escape 位宽上限：规范 < 22 位，实现分歧在 `b > 8` `[V]`（实现分歧登记）

- 现象：escape 序列是"一进制计数 b 个 1 + b 位读出"；规范把整段限制在 22 位内，等价于 `b ≤ 8`。
- 分歧：FFmpeg 判 `b > 8` 报 "ESC overflow"（严格侧，整段 < 22 位）；FAAD2 允许 `i = 4..15`、无显式上限（宽松侧）。
- 必守：按 09 C-32 取严格侧——`1 + b + (b + 4) > 21` 即判错，且失败不得回退成"截断后继续解"。放宽会吃下本应报错的畸形帧，并给后续 IMDCT 送进巨值。
- 关联：AAC、escape、畸形输入、09 C-32。

### T65 短窗的窗组**不等长**，`8 / 组数` 是错的 `[V]`（本仓自踩，真实样本才暴露）

- 现象：把短窗 8 个窗按"组数平均分"写谱线，等长组的情况（如 4+4、1×8）恰好能过，一旦遇到 `scale_factor_grouping = 0b1110000` 这类 **4+1+1+1+1** 的不等长分组就整段错位：有的窗被写两遍、有的窗永远不写，最后表现为后面元素解 `InvalidData`。
- 实测：`grouping` 的 7 个位只表示"相邻两窗是否同组"（位 1 = 同组），组长度只能逐位还原（本仓 `IcsInfo::group_lengths`），组长度之和必须恒为 8（自检条件）。
- 必守：凡是"按窗组循环"的地方（谱线写入、PNS、TNS、MS）都用逐窗组长度，不许用平均值；单测要覆盖 4+1+1+1+1、8、1×8 三个端点。
- 关联：AAC、短窗、窗组、位失同步类缺陷。

### T66 反量化常量表要用"最短往返十进制"或位模式生成，且大表用 `static` `[V]`（本仓自踩）

- 现象：把参考表的 10 位有效数字直接抄进 Rust 字面量，clippy（`excessive_precision` 与 `large_const_arrays`）在 `-D warnings` 下直接判红：多出的十进制位在 f32 里根本不存在，而 `const` 大表会在每个使用点复制。
- 必守：表值以 f32 位模式为准（生成时按 `f32` 舍入），源码里写最短往返十进制（或用位模式常量生成），大表声明为 `static`；生成后必须回头按位模式与参考表逐项比对（本仓 8192 项零差异）。
- 关联：AAC、反量化、门禁、构建。

### T67 `2^(k/4)` 用"2 的幂 × 4 项小数表"时与 `powf` 可能差最后一位 `[I]`（待对齐项）

- 现象：反量化增益 `2^(sfo/4)` 若用 `2^floor(k/4) × FRAC[k mod 4]` 连乘实现，结果与直接 `powf` 可能在 f32 末位差 1 ulp；对 16-bit PCM 输出通常不可见，但对"bit-exact 对拍"是噪声源。
- 必守：对拍时必须先判定差异是否只来自这条路径（增益表），再决定是否改用与参考实现完全一致的查表方式；不得用"听不出来"来给 bit-exact 松绑。
- 关联：AAC、反量化、bit-exact 对拍。


### T68 长窗 `ics_info()` 是 **11 位**，末尾还有 `predictor_data_present` `[V]`（本仓自踩，真实样本暴露）

- 现象：长窗分支按"reserved 1 + window_sequence 2 + window_shape 1 + max_sfb 6"读成 10 位，整条链路从 `sections` 起全部提早 1 位，表现为码本、比例因子、谱线全是垃圾值，最终报 `InvalidData`。
- 实测：FFmpeg n7.1 位置转储（192k 样本帧 0）：`fe=199 → gb=274`，扣掉 `id+tag+cw=8`、`ms=2`、`ms_used=46`、`global_gain=8` 后，`ics_info` 实占 **11 位**。LC 下该位恒为 0；为 1 说明是 MAIN（预测）流，应报不支持而不是继续解。
- 必守：长窗必须读掉这一位；短窗分支没有这一位（4 位 `max_sfb` + 7 位 `grouping`）。
- 关联：AAC、位失同步、`ics_info`、静默错解。

### T69 反量化增益就是 `2^(sfo/4)`，`sfo` 已减 100，**不许再 +100** `[V]`（本仓自踩）

- 现象：`sfo` 存的是 `factor - 100`，反量化时又写成 `2^((sfo+100)/4)`，整帧所有系数被放大 `2^25`。位流对齐完全正确、比例因子逐值相同，只有数值离谱——很容易被误判成"表错了"或"码本错了"。
- 实测：192k 样本帧 0，我方与 FFmpeg 反量化结果之比恒为 `33554432 = 2^25`（即 `2^(100/4)`），逐值可比。
- 必守：`gain = pow2_quarter(sfo)`；噪声带同一条公式（`sfo` 里已经含 `-90` 偏移，不再另加）。对拍时先用比值定位量级错误，再怀疑码表。
- 关联：AAC、反量化、量级错误、bit-exact。

### T70 码本 3/4 是四元组，但**符号位在码流里另读** `[V]`（本仓自踩）

- 现象：把"符号在码表内"错记成码本 1–6，于是码本 3/4 不读符号位，每个符号少读 1–4 位。高位段（常出现码本 3/4）整段错位，只在部分帧/部分采样率上炸。
- 实测：FFmpeg `aacdec_proc_template.c` 里 `cbt_m1>>1 == 1`（码本 3/4）走"四元组 + `nnz` 个符号位"分支；`0`（码本 1/2）与 `2`（码本 5/6）才是符号内嵌。
- 必守：读符号位的条件是 `codebook == 3 || codebook == 4 || codebook >= 7`；维度：码本 1–4 为 4，码本 5–11 为 2。
- 关联：AAC、Huffman、位失同步。

### T71 TNS 压缩系数的"全 1"不是错误，判错会误杀真实帧 `[V]`（本仓自踩）

- 现象：自行加了一条"压缩系数不能全 1（会解出 +1 反射系数）"的校验，结果 22.05k/16k 单声道样本里正常帧直接被判 `InvalidData`。
- 实测：FFmpeg `ff_aac_decode_tns()` 只校验 `order > tns_max_order`（LC 长窗 12 / 短窗 7），对系数值不做任何限制；FAAD2 同样不判。
- 必守：TNS 只做"位宽分档 + 阶数上限"校验；系数保留值照收，稳定性问题留给后续处理，不许在语法层拒绝。
- 关联：AAC、TNS、过严校验、误杀合法流。

### T72 帧首可能是 FIL，`raw_data_block` 要循环到 END `[V]`（本仓自踩）

- 现象：只看第一个元素就下结论，帧首是 FIL（编码器串 `Lavc58.134.100`）时误判"这帧没音频"，随后把下一帧当成首帧对比，整条对齐基准错位。
- 实测：192k 样本帧 0 的负载以 `de 04 00 4c 61 76 63 …` 开头，FIL 占 `199-56=143` 位；FFmpeg 在同一 packet 内继续解到后面的 CPE。FIL 结构是 3 位 `id` + 4 位计数（15 时接 8 位扩展计数再减 1）+ `8×计数` 位载荷。
- 必守：`raw_data_block` 必须循环解元素直到 `END`；FIL/DSE 要按语法把位读掉；对拍前先确认"这一帧的音频元素在第几个"。
- 关联：AAC、元素循环、FIL、对拍基准。

### T73 对拍前先确认符号约定：参考实现的谱线可能是**整体取反**的 `[V]`（对拍口径）

- 现象：FFmpeg 的比例因子存负值（`sf = -2^(sfo/4)`），反量化后整帧谱线与"规范符号"相反。若直接逐值比较，会把 100% 的系数判成"全错"，看起来像解码崩了。
- 实测：192k 样本帧 0/1、48k 样本帧 0，我方谱线与 FFmpeg 逐值满足 `ours == -ref`（含 MS 之后），差异只剩 `+0.0/-0.0` 与已知的 `2^(k/4)` 1 ulp。
- 必守：跨实现对拍先做"符号归一"；归一后仍要区分"仅 `±0.0` 差异""1 ulp 差异"与"结构性差异"，不许混成一个"差异数"。
- 关联：AAC、bit-exact 对拍、MS、PNS。

### T74 TNS 位宽分档：`n_filt`/`length`/`order` 随窗类型变，`coef_res` 每窗只读一次 `[S]`

- 现象：按固定 2/6/5 位读，八短窗（`n_filt` 1 位、`length` 4 位、`order` 3 位）整段错位；把 `coef_res` 当成"每个滤波器读一次"也会错位。
- 依据：`tns_data()` 的位宽随 `is8` 切换；`coef_res` 在**每个窗的滤波器列表开头**读一次，该窗所有滤波器共用，系数位宽 = `3 + coef_res - coef_compress`。
- 必守：四个位宽参数（`n_filt`、`length`、`order`、系数）全部按窗类型分档；`order == 0` 时不读方向与压缩位。
- 关联：AAC、TNS、位失同步。

### T75 TNS 阶数上限只管"最大阶"，不判系数值 `[V]`

- 现象：见 T71。上限本身是分档的：AAC-LC 长窗 12、短窗 7（MAIN/SSR 另有更大上限）。
- 实测：FFmpeg `tns_max_order` 分支与 FAAD2 `TNS_MAX_ORDER` 分档一致；`order` 超限即 `InvalidData` 是本仓唯一保留的 TNS 语法校验。
- 必守：`order > max_order` 判错；`coef_compress`/方向位不设额外限制；`coefs` 数组容量取长窗上限（12），短窗够用。
- 关联：AAC、TNS、上限。

### T76 TNS 系数表"分歧"是**符号折叠**，不是实现分歧；且可用公式代替常量表 `[V]`

- 现象：FFmpeg 的 `ff_tns_tmp2_map` 与 FAAD2 的 `tns_coef_0_3/…` 逐值互为相反数，看起来像两家对规范理解不同。
- 实测：FFmpeg 在 Levinson 入口就把反射系数取反（`lpc_functions.h` 里 `r = -autoc[i]`），而表本身已取反，两次取反抵消；FAAD2 直接 `a[m] = tmp2[m-1]`。三源（FFmpeg / FAAD2 / Symphonia）解出的 LPC 语义一致。
- 更强的一点：系数不是"表"，而是**量化角的正弦**——正值除 `base-0.5`、负值除 `base+0.5`（按 π/2 归一），`base` 由 `coef_res` 决定（3 位 → 4、4 位 → 8）；符号位是**传输的最高位**，按补码还原（`coef_compress` 后符号位随位宽前移）。Symphonia 就这么算，且与 FAAD2 的四张表逐项一致。
- 必守：本仓按公式生成，不落第三方常量表（避免搬运数据）；改公式前先用四张表（0_3 / 0_4 / 1_3 / 1_4）逐项校验。
- 关联：AAC、TNS、Levinson、表数据来源。

### T77 TNS 应用：区间受 `max_tns_sfb` 钳制，滤波器状态等价于零初始化 `[V]`

- 现象：区间两端若不按每采样率的 `max_tns_sfb` 与 `max_sfb` 双向钳制，会把最后几个带也滤掉（典型 16 kHz 长窗带数 43、上限 42，最后一个带不参与）。
- 实测：FFmpeg `apply_tns` 用 `mmm = min(tns_max_bands, max_sfb)` 钳两端，再查 `swb_offset`；FAAD2/Symphonia 同构。三家都把循环写成 `j < min(m, order)`，即**从不读区间起点之前的样点**——与 FAAD2 显式零初始化状态数组等价。
- 必守：`start = swb_offset[min(bottom, limit)]`、`end = swb_offset[min(top, limit)]`；`direction` 只改扫描方向（`start` 取 `end-1`、步长 -1），不改区间；区间为空直接跳过。
- 关联：AAC、TNS、max_tns_sfb、滤波状态。

### T78 TNS 的 LPC 递推加法顺序不同，结果会差几个 ulp `[V]`（对拍容差）

- 现象：本仓按 FAAD2/Symphonia 的递推顺序（`b[i] = a[i] + k*a[m-i]`，成对覆盖）算 LPC，与 FFmpeg 的对称配对写法只在加法顺序上不同，LPC 系数差 ~1e-7（几个 ulp）。
- 实测：22.05k / 16k 单声道带 TNS 的真实帧，解析参数（含 12 个系数、`coef_res`、方向、长度）与参考**零不一致**；把参考"TNS 前谱线"灌进本仓 `apply` 后与参考"TNS 后谱线"比：533 位完全相等、198 位在 1 ulp 内、293 位差 2–4 ulp（最大 1.5e-5，相对 3.7e-7）。
- 必守：这类差异是浮点加法顺序导致，不是逻辑缺陷，不许为"对齐参考舍入"去改递推写法；IMDCT 之后再评估是否需要专门对齐（与 T67 同批处理）。
- 关联：AAC、TNS、bit-exact 容差、Levinson 舍入。

### T79 IMDCT 不含量化因子 `2/M`，合成阶段必须单独补 `[V]`

- 现象：MDCT-IV 的逆变换有两种"约定"：定义式 `y[n]=ΣX[k]cos(…)` 与合成式 `y[n]=(2/M)ΣX[k]cos(…)`。把快速算法（预旋转 + `2M` 点 FFT）落地时只实现了前者，若漏乘 `2/M`，整帧音量差 1024 倍（长窗）——不是噪声、是线性缩放，用"听起来对不对"永远测不出来。
- 实测：本仓把两帧随机信号正向 MDCT → IMDCT → sine 加窗 → 重叠相加，重叠段按 `2/M` 还原，最大误差 2.7e-7（纯 f32 舍入）；不乘 `2/M` 时误差量级为原信号本身（即完全不成比例）。FFmpeg/FAAD2 都把该因子放在合成入口（`imdct_and_window` 里开窗的 `scale` / FAAD2 `mdct.c` 的 `1/2` 与 `2^n` 组合），变换核本身不带。
- 必守：变换核保持"定义式原样"，`2/M` 只在合成阶段一次性补，且用 TDAC 还原误差（不是听感）作为判据。
- 关联：AAC、IMDCT、归一化、TDAC。

### T80 自造窗表必须用 TDAC 恒等式验证，且长/短窗的 KBD α 不可互换 `[V]`

- 现象：窗表是自己按公式生成的（不许搬第三方常量表），容易只验"形状像"就放行：端点接近 0、峰值接近 1 都成立，但归一化错了照样能过肉眼检查。
- 实测：`w[i]² + w[N-1-i]² == 1` 这个 TDAC 恒等式对 sine 窗与 KBD 窗都精确成立（本仓实测最大偏差 1e-16 量级，短窗同样）；KBD 的 α 长窗取 4、短窗取 6，若把长窗表套到短窗，恒等式仍"近似"成立但幅度曲线错，重叠段会出现 1–2 dB 的周期性起伏。另：KBD 的两种等价写法（`I0(√(i(n-i))·2απ/n)` 与 `I0(πα√(1-(2i/n-1)²))`）算出的表最大差 4e-8，可互相验证，但**不要**把两种写法的归一化分母混用。
- 必守：任何窗表入库前跑 TDAC 恒等式 + 端点/峰值 + 长短表互不替换三条检查；KBD 归一化分母含"内部点双计 + 1"。
- 关联：AAC、窗函数、KBD、TDAC。

### T81 `EightShort` 的第 8 个短窗后 128 点必须溢到下一帧 `[V]`

- 现象：把 8 个短窗简单叠加成 1024 点输出、丢掉第 8 窗的后半，会让**每帧少 128 点**，误差逐帧累积成整体时移；症状是长文件越听越"错位"，单帧对拍却看不出来（因为首帧的重叠区恰好还正常）。
- 实测：8 窗以 128 步长叠加后总跨度 1152 点（8×128+128），`[0,128)` 只有 1 个窗、`[128,1024)` 是 2 个窗、`[1024,1152)` 是第 8 窗独有的尾巴。本仓把这 128 点存进下一帧重叠缓冲、其余 896 点清零，用"下一帧全零输入"回读验证通过（下一帧前 128 点应恰好等于该尾巴）。
- 必守：`LongStart` / `LongStop` 的过渡窗（左半短、右半长，或反之）与短窗尾巴必须严格配对；`prev` 缓冲在短窗帧之后只有前 128 个非零，不许残留上一帧的旧值。
- 关联：AAC、EightShort、重叠相加、帧对齐。

### T82 脉冲补正的位置是**累加**语义，且八短窗里压根不许出现 `[V]`

- 现象：`pulse_data()` 只给"起始带 + 数量（2 位 +1）+ 每项 5 位"。5 位是**相对上一个脉冲位置的增量**，起点是 `k = swb_offset[pulse_start_sfb]`；把 5 位当绝对索引，会让第一个脉冲（常见偏移 0，落在起点）仍然正确、后面的脉冲全跑到错误位置——低带听起来没毛病，只有高带发毛。
- 实测：FFmpeg `decode_pulses()` 与 FAAD2 `pulse_decode()` 都是累加式；本仓按累加实现后，脉冲样本逐采样差从 1e-3 量级回落到 4e-8。
- 零处符号分歧（登记、不追平）：`q == 0` 时 FFmpeg 取正向 `+amp`，FAAD2 直译规范取 `-amp`。规范原文只写"`q > 0` 加、否则减"，零不属于任何一侧；本仓取 FAAD2 直译，差异仅影响恰好为零的系数，属实现分歧而非缺陷。
- 必守：八短窗（`EIGHT_SHORT_SEQUENCE`）出现 `pulse_data_present` 一律判 `InvalidData`（FFmpeg 同样报错），不得"照读不误"。
- 关联：AAC、脉冲补正、反量化、短窗。

### T83 短窗的 448 点偏移必须三条路径同源，错一条只在过渡帧暴露 `[V]`

- 现象：`LongStart` 的右半、`LongStop` 的左半、`EightShort` 的起始位置都含 `448 + 128` 的短窗区。若其中一条用了 0 偏移、另一条用 448，则**纯长窗帧完全正确**，只有长↔短过渡帧的前/后 448 点错位，单帧对拍时很容易被"整体 100 dB 以上"糊过去。
- 实测：44.1k 立体声样本首帧序列 `(1,0)(2,1)(3,2)(0,3)` 覆盖了全部四种窗序；三条路径统一用 `SHORT_OFFSET = 448` 后，过渡帧与稳态帧一起回到 136 dB。
- 必守：`448` 只许有一处定义（本仓 `window.rs::SHORT_OFFSET`），三条路径全部引用它；`EightShort` 的总跨度 `[448, 1472)` 不许写成 `[0, 1024)`。
- 关联：AAC、加窗、重叠相加、窗序过渡。

### T84 处理顺序必须是 PNS → M/S → TNS，且 PNS 状态是**全局单例** `[V]`

- 现象一：M/S 必须在两侧 PNS 填充之后、TNS 之前。挪到 PNS 前，噪声带会被 M/S 合并成"mid±side"再各自填噪声，幅度对但内容错，SNR 掉到 20–30 dB 量级，容易被误当成"浮点容差"。
- 现象二：PNS 的随机数是**解码器级**单例状态，一帧内按 ch0→ch1 顺序推进、跨帧连续。每个声道各建一个状态、或每帧重置，噪声带幅度仍然正确（能量归一化掩盖），只有相位不同——单声道样本听不出来，立体声才炸。
- 实测：本仓按"元素内 ch0→ch1 顺序、跨帧连续、种子 `0x1f2e3d4c`"实现后，5 份真实样本（含 4 个带噪声带的立体声帧）逐采样差 ≤ 6e-8。
- 必守：顺序不许调换；PNS 状态挂在解码器实例上而不是元素/声道上；噪声带不参与 M/S（见 T70）与强度立体声（见 T86）。
- 关联：AAC、PNS、M/S、TNS、整帧组装。

### T85 PCM 归一化是 `1/(M·32768)`，漏掉 `1/32768` 会让输出整体大 `2^16` `[V]`

- 现象：首版整帧输出比参考**恰好大 65536 倍**。原因是参考 float MDCT 的初始化 `scale = (1.0/len) / 32768`（`init_dsp()` 的 `MDCT_INIT`），即合成因子 `1/(M·32768)`；而 IMDCT 定义式给的是 `2/M`。本仓把归一化集中到 `frame.rs::pcm_scale(m) = 1/(m·32768)`（等价于 `2/M × 1/32768`），与 MP3 侧 `SCALE = 1/32768` 口径一致。
- 反面教训：`peak < 8.0` 这种"看起来能抓住归一化错"的断言抓不住——0.088 × 65536 = 5778，只有把上界收到满量程（f32 以 ±1 为满量程，实测峰值 0.0884）才有判别力。
- 必守：归一化只在合成阶段补一次，变换核保持定义式原样；任何"顺手在 IMDCT 里乘个系数"都会导致二次缩放且难以定位。
- 关联：AAC、IMDCT、PCM 归一化、断言设计。

### T86 强度立体声（码本 14/15）是"反向指数 + 双重符号"，缺它时 mid 看着正常、side 全错 `[V]`

- 现象：本仓最后一块精度缺口就出在这。缺实现时逐帧 SNR 呈"mid 90–137 dB 正常、side 17–90 dB 烂"，且误差只出现在**含强度带的帧**与其**下一帧的起头**（重叠尾巴泄漏），稳态帧回到 136 dB——极容易被误判成"首帧预热的浮点问题"。
- 语义（三源一致，按参考实现数值）：
  1. 右声道该带**不读频谱数据**，直接由左声道复制；
  2. 符号 `c = -1 + 2·(cb - 14)`（cb=14 → -1，cb=15 → +1）；
  3. M/S 生效（`ms_mask_present != 0` 且该带 `ms_mask` 为 1）时再乘一次 `-1`；
  4. 缩放因子是 `2^(-位置/4)` ——**指数取反**，与普通带的 `2^(+位置/4)` 相反；本仓存储的 `sfo = 位置 - 100`，故实现为 `pow2_quarter(-(sfo + 100))`。
  5. 强度带与 M/S **互斥**：`apply_ms` 按 `cb >= NOISE_HCB` 跳过，不会重复合并。
- 实测：补上后 5 份样本（44.1k 192k/128k、48k 256k、22.05k、16k）总 SNR 135.3–136.0 dB、最大绝对差 ≤ 5.96e-8，原本 f0 side 的 4.9e-4 消失。
- 必守：`ms_mask` 的位序是 `g·max_sfb + sfb`（与读位顺序同向）；强度带的 `sfo` 用 `INTENSITY_CLAMP(-155, 100)` 裁剪后的值，不许套普通带的 `0..=255` 校验。
- 关联：AAC、强度立体声、M/S、比例因子、整帧组装。

### T87 ADTS「前导垃圾」没有唯一正确语义：参考实现按探测启发式决定，本仓必须自己裁定 `[V]`

- 现象：09 C-30 第 6 项第 4 条原写「无 ADTS 同步字（首帧头缺失或损坏）→ `open()` 返回 `Unsupported`」。2026-12-17 在 ffmpeg n7.1 上重测，同一个「起点没有合法头」的家族会分裂成**两种相反行为**，原条文无法同时覆盖。
- 实测（44.1k/2ch/192k，45 帧 / 46080 采样；参考侧 `tools/aacref/decode_ref`，本仓侧 `examples/aacpcm`）：

  | 构造 | 参考 7.1 | 本仓当前 |
  |---|---|---|
  | 帧 10 载荷全填 0xA5（边界完好） | 44 帧，PCM 与本仓逐帧 ≤ 4.8e-8 | 44 帧，同 |
  | 帧 9 长度字段 +3（边界错位） | 44 帧（日志 `Error decoding AAC frame header`），PCM 同 | 44 帧，同 |
  | 帧 20 中间截断 | 20 帧，不补零、EOF 正常 | 20 帧，同 |
  | 首帧整帧删除（流从帧 1 起） | 44 帧 | 44 帧，同 |
  | 头部插 64 字节垃圾（后面 45 帧完好） | **45 帧全解** | **`Unsupported`** |
  | 首帧头 7 字节清零（后面 44 帧完好） | **拒绝**（`Could not find codec parameters`） | `Unsupported` |
  | 全文件垃圾（无任何同步字） | 拒绝 | `Unsupported` |
- 成因：参考侧的决定发生在 **libavformat 的探测**，不是解码器语义——探针在头部窗口内能否凑出一份可解析的 `AudioSpecificConfig`，决定了 64 字节垃圾能过、而「首帧头清零」过不了；两者对解码器本身都没有区别。
- 结论：这一条不能照抄参考，必须由本仓裁定「容器入口的起点规则」。两条候选：
  1. **保持严格**（当前实现）：起点必须是合法头，前导垃圾交给探测层处理；差异登记在案。
  2. **跳过前导垃圾**：`AdtsFrames::new` 在 `MAX_RESYNC`（64 KiB）内找首个可解析头。能救回"前面多几十字节脏数据"的真实文件（与参考的 64 字节情形一致），但在「首帧头清零」上会与参考相反（本仓解 44 帧、参考拒绝）；且探测层需叠加「连续两帧头都合法」才算 AAC，否则随机二进制有误判风险。
- 必守：无论选哪条，**不得**用「帧数对得上」当验证——上表前四行的通过依据是 PCM 数值一致（≤ 4.8e-8），说明丢帧后重叠状态与参考同源（失败帧不推进 `overlap`）。
- 状态：**待裁定**（2026-12-17 记录）。裁定前 `adts.rs` 维持严格起点。

## 第九编 检索关键词（与 06 联动）

- 安全类：`CVE {format} decoder`、`oss-fuzz {lib} crash`、`integer overflow {format} decode`、`heap buffer overflow {format}`、`out of bounds read {format}`
- 行为类：`{format} decoder pitfall`、`{format} seek accuracy`、`{format} encoder delay padding`、`{format} VBR seek`、`{format} specification errata`
- 对照类：`{lib} github issue decoder`、`{format} decoder test failure`
- AAC 专项：`aacdec zero length section`、`faad2 changelog huffman_spectral_data`、`aac iquant -32768`、`aac dec_refbits TNS`、`aac ms_mask_present 3`、`aac section_data sect_len escape`、`aac scale_factor_grouping semantics`

---

## 修订记录

| 版本 | 日期 | 条款 | 变更摘要 | 依据 |
|---|---|---|---|---|
| v1.0 | 2026-12-16 | — | T1-T28 初版 | — |
| v1.1 | 2026-12-16 | 全文 | 引入证据分级 `[V]/[I]/[U]`；**推翻 T20/T21**（帧头 code=0 是继承而非错误）；新增 T29-T38；原 8 条无法核实的 CVE/issue 降级 `[U]` 并保留行为；新增已核实 CVE 表（14 条 + 2 条间接）；新增 FLAC CRC 策略（T31/C-25） | C-09 C-12 C-19 C-25 |
| v1.2 | 2026-12-16 | T5 | seek 误差上界区分"MP3 帧"与"采样帧"，补 MPEG-2/2.5 的 576 采样帧 | 外部审阅 P1 |
| v1.3 | 2026-12-16 | T15 | 追加 T15-B：EXTENSIBLE `valid_bits < bits` 不得右移（MSB 左对齐，容器即满量程）；`valid_bits` 仅上报 | **09 C-26**（M1 实现期发现） |
| v1.15 | 2026-12-17 | 第十编（新增 T82-T86）：整帧组装与 PCM 对拍 | 脉冲位置是累加语义且八短窗禁止脉冲（零处符号与 FFmpeg 分歧按 FAAD2 直译登记）、短窗 448 偏移三条路径必须同源、PNS→M/S→TNS 顺序与 PNS 全局单例状态、PCM 归一化 `1/(M·32768)`（漏乘即大 2^16）、强度立体声反向指数与双重符号 | 本仓 41 例测试 + 5 份真实样本逐采样对拍（总 SNR 135.3–136.0 dB，最大绝对差 5.96e-8）；FFmpeg n7.1 `aacdec.c`/`aacdec_dsp_template.c`/`aacdec_proc_template.c`；FAAD2 2.11.4 `pulse.c`/`specrec.c`；Symphonia 0.5.4 |
| v1.16 | 2026-12-17 | 第十编（新增 T87） | ADTS「前导垃圾」无唯一语义：n7.1 上 64 字节垃圾解 45 帧、首帧头清零则拒绝（探测启发式而非解码语义）；四类异常帧里前 3 类以 PCM ≤4.8e-8 复证，第 4 类拆分为两件事并标记待裁定 | 09 C-30 第 8 项重测要求；`tools/aacref/decode_ref` 与 `examples/aacpcm` 同批样本对照 |
| v1.14 | 2026-12-17 | 第十编（新增 T79-T81）：IMDCT/加窗/重叠 | IMDCT 定义式不含 `2/M`（合成阶段补，漏乘即线性缩放 1024 倍）、自造窗表用 TDAC 恒等式验证且长 α=4/短 α=6 不可互换、`EightShort` 第 8 窗后 128 点必须溢到下一帧 | 本仓 39 例测试：TDAC 还原最坏 2.7e-7、`w[i]²+w[N-1-i]²=1` 偏差 1e-16、短窗链 1/2/1 分布回读；FFmpeg n7.1 `kbdwin.c`/`sinewin_tablegen.h` 定义式 + Symphonia 0.5.4 独立写法互验（最大差 4e-8） |
| v1.13 | 2026-12-17 | 第十编（新增 T74-T78）：TNS 全链路 | 位宽分档、阶数上限、系数"表分歧"实为符号折叠（并给出正弦公式替代常量表）、应用区间受 `max_tns_sfb` 钳制且状态零初始化、LPC 递推舍入差几个 ulp 的容差口径 | 真实样本 22.05k/16k 带 TNS 帧：解析参数零不一致、滤波后 533 位逐位相等、最大相对差 3.7e-7；FFmpeg n7.1 / FAAD2 2.11.4 / Symphonia 0.5.4 三源 |
| v1.12 | 2026-12-17 | 第十编（新增 T68-T73） | 补录对齐链路上的六个坑：长窗 `ics_info` 是 11 位（含 `predictor_data_present`）、反量化增益就是 `2^(sfo/4)` 不许再 +100（错则整帧放大 `2^25`）、码本 3/4 符号位在码流里另读、TNS 全 1 压缩系数不许判错、帧首 FIL 与元素循环、对拍前先做符号归一 | 本仓 30 例测试 + 真实样本逐带位位置转储；FFmpeg n7.1 `aacdec.c`/`aacdec_proc_template.c` |
| v1.11 | 2026-12-17 | 第十编（新增 T63-T67） | 补录频谱解码落地时的坑：escape 只属码本 11（12 是合法幅度）、escape 位宽取严格侧 `b ≤ 8`、短窗窗组不等长（`8/组数` 必错，真实样本 4+1+1+1+1 才暴露）、反量化大表要最短往返十进制 + `static`、`2^(k/4)` 与 `powf` 的 1 ulp 差异待对齐 | 本仓 30 例测试与真实样本；FFmpeg n7.1 `aacdec_proc_template.c`；FAAD2 2.11.4 `specrec.c` |
| v1.10 | 2026-12-17 | 第十编（新增 T61/T62） | 补录频谱码本落地时的两个坑：最长码字不是 12 位（码本 3 达 16 位，按 12 位截断会解不出尾部码字）；以及两源核对口径——FFmpeg 向量表是反量化浮点需 `**(3/4)` 还原、FAAD 码本 7–11 只存幅度、escape 标记 64.0/12/16 需归一。11 本 1241 码字两源一致、Kraft=1 | 本仓回环测试；FFmpeg `aactab.c`；FAAD2 2.11.4 `hcb_1..11.h` |
| v1.9 | 2026-12-17 | 第五编（新增 T60） | 本地 nightly 与 CI stable 的 clippy lint 集合不同步导致连红 6 次而本地全绿；改为 `rust-toolchain.toml` + CI 同版本钉死 1.100.0 | CI 日志（`inconsistent_digit_grouping`、`manual_is_multiple_of`，rust-1.100.0） |
| v1.8 | 2026-12-17 | 第十编（新增 T58/T59） | 补录比例因子落地时自踩的两个坑：按码长分段的哈夫曼表区间下标应取 `[start[len], start[len+1])`，错成 `len-1` 起会让短码字永远解不出且只表现为 `InvalidData`；FDK 的 `HuffmanCodeBook_SCL` 为打包四叉树，未展开前只能声明"两源逐值一致 + FDK 语义一致" | 本仓实现与测试（`huffman.rs` 回环用例）；FDK-AAC `aac_rom.cpp`（表结构）、`block.cpp`（解码语义） |
| v1.7 | 2026-12-17 | 第十编（新增 T56/T57） | 从闭源公告反推四类"缺校验"缺陷（长度未核对/计数与容量不符/仅边界检查未尺寸校验/跨帧状态未复位），落成本仓四条硬约束；明确"商业解码器能放"不构成放松校验的依据 | Apple 安全公告与 ZDI 条目（`[I]`，仅类型归纳）；FFmpeg APAC CVE-2026-125267（`[V]`，公开细节）；09 C-32 |
| v1.6 | 2026-12-17 | 第十编（新增 T54/T55）、第八编 | T51-T53 各补第三条独立血缘来源（FDK-AAC，Fraunhofer 系）；新增 T54（段长可否越过 `max_sfb` 的实现分歧，按 09 C-32 取严格）、T55（闭源公告只作旁证，用于确立"长度字段一律先校验"）；第八编补多源交叉流程 | 09 C-32；FDK-AAC `block.cpp`/`stereo.cpp`/`channelinfo.cpp`；Apple 安全公告（`[I]`） |
| v1.5 | 2026-12-17 | 第十编（新增 T51-T53） | 补录三处实测踩坑：段长位宽分档 + escape 累加、`ms_used` 长度=窗组×`max_sfb`、`scale_factor_grouping` 位 1 表示同组 | FFmpeg `aacdec.c` `decode_band_types()`/`decode_mid_side_stereo()`/`ics_info` 分组循环 + FAAD2 2.11.4 `syntax.c` `section_data()`/`window_grouping_info()`（两份独立实现一致） |
| v1.4 | 2026-12-17 | 第十编（新增 T39-T50） | 补录 AAC-LC 专项 12 条：零长度 section、码本 11 escape 无上限、反量化索引越界、比例因子差分越界、PNS 噪声能量语义与溢出、`ms_mask_present==3` 保留值、common_window 重复解析、强度立体声 pos=15、短窗分组末组、多元素 rdb、ADTS 异常帧语义；每条标 `[V]/[I]` 与来源 | 外部前辈记录（FFmpeg PR #26811、FAAD2 2.11.3 ChangeLog、FFmpeg aac.c/aacdec.c）+ 09 C-30 |

---

本素材库为活文档：**只增不减**。任何 T 编号对应的行为在实现中被触发，即为缺陷（01 第十编）。
