# 音频解码器 · 已知陷阱与 CVE 素材库
**文档编号**：05
**文档状态**：APPEND-ONLY 活文档（只增不改，废弃标 `RETIRED`；M0 基线已签字 2026-12-16，见 00 8.4）
**版本**：v1.3
**生效日期**：2026-12-16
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

## 第五编 流程类（T38）

### T38 用未核实来源当作实现依据 `[V]`（新增，元级陷阱）
- 现象：文档/PR 里引用不存在的 CVE 号或 issue 号，据此实现"加固"，实际加固错了方向，同时污染证据库。
- 必守（C-19）：引用必须带**亲自打开过**的 URL + 原文摘录 ≤200 字符 + 访问日期；无法核实的写 `[U]` 且**禁止**据此下结论；同一结论进 T 清单需 ≥2 个独立来源（规范条文 + 一个实现/漏洞报告）。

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

## 第八编 新增陷阱登记流程

1. 发现 → 按第六编格式写证据（`[V]/[I]/[U]` + URL + 摘录 + 日期）。
2. 分配编号（接续当前最大值，当前 T38）。
3. 补"必守规则"一条，必须可写成**可检查的断言**（能被测试或 lint 验证）。
4. 同步 01 第十编索引 + 07 对应格式自查清单。
5. 若与既有条文冲突 → 先进 09 定 C 编号，再改条文（禁止直接改）。
6. 汇报 GYX 确认后生效。

---

## 第九编 检索关键词（与 06 联动）

- 安全类：`CVE {format} decoder`、`oss-fuzz {lib} crash`、`integer overflow {format} decode`、`heap buffer overflow {format}`、`out of bounds read {format}`
- 行为类：`{format} decoder pitfall`、`{format} seek accuracy`、`{format} encoder delay padding`、`{format} VBR seek`、`{format} specification errata`
- 对照类：`{lib} github issue decoder`、`{format} decoder test failure`

---

## 修订记录

| 版本 | 日期 | 条款 | 变更摘要 | 依据 |
|---|---|---|---|---|
| v1.0 | 2026-12-16 | — | T1-T28 初版 | — |
| v1.1 | 2026-12-16 | 全文 | 引入证据分级 `[V]/[I]/[U]`；**推翻 T20/T21**（帧头 code=0 是继承而非错误）；新增 T29-T38；原 8 条无法核实的 CVE/issue 降级 `[U]` 并保留行为；新增已核实 CVE 表（14 条 + 2 条间接）；新增 FLAC CRC 策略（T31/C-25） | C-09 C-12 C-19 C-25 |
| v1.2 | 2026-12-16 | T5 | seek 误差上界区分"MP3 帧"与"采样帧"，补 MPEG-2/2.5 的 576 采样帧 | 外部审阅 P1 |
| v1.3 | 2026-12-16 | T15 | 追加 T15-B：EXTENSIBLE `valid_bits < bits` 不得右移（MSB 左对齐，容器即满量程）；`valid_bits` 仅上报 | **09 C-26**（M1 实现期发现） |

---

本素材库为活文档：**只增不减**。任何 T 编号对应的行为在实现中被触发，即为缺陷（01 第十编）。
