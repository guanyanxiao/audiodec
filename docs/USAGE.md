# audiodec v1.7.0 使用说明

**一句话：这是一个解码引擎（库），不是播放器。** 它把音频文件解成 PCM，声音要由你自己的程序送去声卡或编码。
形态和 `libmpg123`、FAAD2、libFLAC 同类：一个动态库 + 一个头文件，Windows 上就是 `.dll` + `.h`。

| 项目 | 内容 |
| --- | --- |
| 可解码 | WAV（PCM 8/16/24/32-bit、float 32/64、MS/IMA ADPCM 4-bit 1–2 声道）、FLAC（16/20/24 bit）、**FLAC-in-Ogg（.oga/.ogg）**、MP3（Layer III）、AAC-LC（ADTS、LATM/LOAS、**MP4 里的 AAC**，含开发主线 C-56 fragmented MP4 单音轨可 seek 自包含）、**HE-AAC v1（SBR）与 v2（PS）**（含 LATM/LOAS 与 MP4 的显式 AOT=5/29 配置，1.6.0 C-54）、**MP4 里的 ALAC（16/24 bit，含 C-56 fMP4）** |
| 明确不支持 | ADIF 容器、迟到 SBR/PS/格式中途变化的 `he_aac_ps_unsupported` 边界、中途 `StreamMuxConfig` 漂移、非 seek/多轨/加密/外部 init 多源分片的 fragmented MP4、CAF 里的 ALAC、Ogg 里的 Vorbis/Opus、多节目/多层 LATM、MP3 Layer I/II；不做编码 |
| C ABI | ABI 版本 1，手写头文件 `audio_decoder.h`，无 bindgen，C11 可直接用 |
| 许可 | 无，保留所有权利，未授予使用许可；MP3 数值表取自 minimp3（CC0 1.0）的数据，算法独立重写，见包内 `NOTICE` |

**本库的边界：只做解码，不装策略。**

| 属于本库 | 不属于本库（该在你的应用里做） |
| --- | --- |
| 解析容器与头信息、把字节解成 PCM | 后台建索引、扫描线程、限速、线程优先级 |
| 采样精确的 seek（靠帧头锚点，1.5–2 ms） | 预取下一首、PCM 缓存、进度条乐观更新、索引落盘 |
| 报错说明"这个流没有长度" | 网络、播放列表、设备输出、UI |

判据只有一条：**这个能力只有读文件里的信息才拿得到（帧在哪、总共几帧），是库里的事；它只是调度、缓存、并发、显示，是应用的事。** 后者我们不在库里实现，但会在文档里写清"怎么做"——要不要用、怎么配，你自己定。

---

## 一、下载哪个包

> 下表包名与校验命令对应 GitHub Release `v1.7.0` 的 7 个平台 zip（源码 tag `v1.7.0` 推送后由 `release.yml` 自动打出）。

| 文件 | 给谁用 | 内容 |
| --- | --- | --- |
| `audiodec-1.7.0-win64.zip` | Windows x64（C/C++/C#/Python ctypes） | `audiodec_ffi.dll` + `audiodec_ffi.dll.lib` + 静态库 + `.pdb` + 头文件（动态 CRT） |
| `audiodec-1.7.0-win64-static-crt.zip` | Windows x64（单文件分发、不依赖 vcruntime140.dll） | 同 win64，改用静态 CRT |
| `audiodec-1.7.0-linux-x64.zip` | Linux x86_64 | `libaudiodec_ffi.so` + `.a` + 头文件 |
| `audiodec-1.7.0-linux-arm64.zip` | Linux ARM64（树莓派 64 位、ARM 服务器） | 同上 |
| `audiodec-1.7.0-android.zip` | Android（NDK 编译的 JNI 壳） | `jniLibs/{arm64-v8a,armeabi-v7a,x86_64}/libaudiodec_ffi.so` + 头文件 |
| `audiodec-1.7.0-macos-universal.zip` | macOS（Intel + Apple Silicon 通用） | `libaudiodec_ffi.dylib`（universal）+ `.a` + 头文件 |
| `audiodec-1.7.0-ios.zip` | iOS | 真机 / 模拟器静态库 `.a` + 头文件（iOS 不允许动态库） |

每个包旁边都有同名 `.sha256`，下载后可校验：

```
Windows : certutil -hashfile audiodec-1.7.0-win64.zip SHA256
Linux   : sha256sum -c audiodec-1.7.0-linux-x64.zip.sha256
macOS   : shasum -a 256 -c audiodec-1.7.0-macos-universal.zip.sha256
```

所有包内都带：库本体、`audio_decoder.h`、`NOTICE`、`README.txt`（本说明的精简版）。

---

## 二、30 秒上手（Windows 为例）

解压后得到 `audiodec_ffi.dll`、`audiodec_ffi.dll.lib`、`audio_decoder.h`。新建 `main.c`：

```c
#include <stdio.h>
#include "audio_decoder.h"

int main(void) {
    FILE *out = fopen("out.f32", "wb");
    AudioDecoderContext *ctx = audio_decoder_new();
    if (!ctx) return 1;

    if (audio_decoder_open_file(ctx, "in.mp3") != AUDIO_DECODER_OK) {
        fprintf(stderr, "%s\n", audio_decoder_last_error(ctx));
        audio_decoder_free(ctx);
        return 1;
    }

    uint32_t rate = 0, mask = 0;
    uint8_t ch = 0, bits = 0, valid = 0, fmt = 0;
    audio_decoder_get_pcm_format(ctx, &rate, &ch, &bits, &valid, &fmt, &mask);
    printf("%u Hz, %u ch\n", rate, ch);

    float buf[4096 * 8];
    size_t n = 0;
    while (audio_decoder_read_f32(ctx, buf, sizeof buf / sizeof buf[0], &n)
           == AUDIO_DECODER_OK && n > 0) {
        fwrite(buf, sizeof(float), n, out);   /* n 是交织元素数，恒为 ch 的整数倍 */
    }

    audio_decoder_free(ctx);
    fclose(out);
    return 0;
}
```

编译与运行：

```
MSVC : cl main.c audiodec_ffi.dll.lib
MinGW: gcc main.c -L. -l:audiodec_ffi.dll.lib -o app.exe
```

运行时把 `audiodec_ffi.dll` 放到 `app.exe` 同目录。输出是**裸 PCM**（float32 交织），
想听声音：用 Audacity「文件 → 导入 → 原始数据」选 float32、对应采样率与声道即可试听；
或者把它喂给你自己的声卡回调。

Linux / macOS 编译：

```
Linux: gcc main.c -L. -laudiodec_ffi -Wl,-rpath,'$ORIGIN' -o app
macOS: clang main.c -L. -laudiodec_ffi -Wl,-rpath,@executable_path -o app
```

---

## 三、必须知道的 6 条规则

1. **先建句柄再打开**：`audio_decoder_new()` → `open_file` / `open_memory` / `open_stream`。
   所有调用返回 `int32_t`，`0` 是 OK，负数是错误码（见头文件宏；EOF 不是错误）。
2. **`read_*` 的单位是交织元素数**，不是字节、不是帧。返回值恒为声道数的整数倍，末帧不会给你半帧。
   `AUDIO_DECODER_INVALID_ARG` 表示你给的容量不足一帧（此时一个字节都不会写）；reason 区分：
   `buffer_capacity_elems == 0` → `buffer_too_small`，`0 < buffer_capacity_elems < channels` → `invalid_arg`。
3. **位置单位是采样帧**（每声道一个样本）：`seek` / `get_position` / `get_total_frames` 都用帧。
   要把元素数换算成帧，除以声道数。
4. **`total_frames` 必须同时看 `known` 出参**：`known == 0` 时帧数值未定义。
   无索引的 MP3、ADTS 的 AAC、不可 seek 的流都属于这种情况——这不是 bug，是流本身没写长度。
5. **同一个 ctx 不得并发使用、不得跨线程迁移**；不同 ctx 之间互不影响。
6. **错误串指针归库所有**：`audio_decoder_last_error` 的返回值禁止 `free`，下一次调用后失效。
   错误串格式是 `FORMAT:op:reason_code[ detail]`，其中 `reason_code` 稳定不变，可以拿来做判断。
   容器结构损坏（例如 Ogg 页 CRC 不符）报 `malformed`，与读盘失败的 `io` 区分开；Ogg 里是 Vorbis/Opus 时
   格式标签为 `OGGFLAC`、`reason_code` 为 `unsupported`（"容器认得、编解码不认"，不是文件坏了）。

---

## 四、各平台接入要点

**Android**：把 `jniLibs/` 整个拷进工程的 `src/main/jniLibs/`，NDK 编译时 `#include "audio_decoder.h"` 并链接 `-laudiodec_ffi`。
本包**不含 JNI 绑定**，Kotlin/Java 侧要自己写薄壳。`assets` 里的音频请先落地成文件，或用 `open_memory` / `open_stream`。

**iOS**：只提供静态库（iOS 不允许第三方动态库）。真机用 `libaudiodec_ffi-device.a`，Apple Silicon 模拟器用 `libaudiodec_ffi-sim-arm64.a`；
需要 XCFramework 自己用 `xcodebuild -create-xcframework` 封装。macOS 的 dylib 未签名/未公证，对外分发前自行处理。

**macOS**：`libaudiodec_ffi.dylib` 是 universal（x86_64 + arm64），`lipo -info` 可验证。

**不可 seek 的流**（管道、网络）：用 `open_stream` 传入读回调；这种 ctx 上当前解码帧内移动与跨帧前向 seek 可用，
跨帧回退返回 `UNSUPPORTED`（reason `seek_unsupported`，如 `AAC:seek:seek_unsupported`；其余格式按各自实现），
`total_frames` 的 `known` 通常为 0。

---

## 五、已知限制与已知缺陷

**设计边界（不是缺陷）**

- 不重采样、不改声道、不做响度处理；`get_pcm_format` 报的是**源原生格式**。
- **MP4（v1.2 起）**：探测看到 `ftyp` 且 `moov/stsd` 是 `mp4a` 报 `MP4`、是 `alac` 报 `ALAC`（`audio_decoder_probe` 的枚举追加在末尾，旧序号不变）。`elst` 的 priming 由库内裁掉，交付帧数与其它播放器一致；8 KiB 窗口内够不着 `moov` 的不可 seek 流报 `UNSUPPORTED`。开发主线（C-56，未发版）起支持单音轨、可 seek、自包含 fragmented MP4（`moov/mvex` + `moof`/`mdat`，AAC-LC/ALAC，`sidx`/`styp` 可跳过）；非 seek 源、多轨/加密、外部 init 多源分片仍报 `UNSUPPORTED`。
- **HE-AAC（1.3.0 起 SBR 支持，1.4.0 起 PS 支持）**：`probe` 仍报 `AAC`/`MP4`。HE-AAC v1（SBR）进入 SBR 解码（he.mp4 实测 44.1k/2ch/**879,866 帧**，与 ffmpeg n7.1 参考整体 SNR **131.38 dB**、maxabs 7.75e-7；CI `sbr-gate-v4` 硬线 maxabs≤1e-5、核心/A/B/C ≥ 120/110/105/90 dB、能量比 ±0.5 dB）。HE-AAC v2（PS）自 1.4.0 起解码（File1–4 各 44.1k/2ch/**346,112 帧**，对拍 n7.1 `maxabs` 2.086e-7–2.384e-7、整体 SNR 132.98–133.02 dB、PS 相关度 0.673349/0.673466 与参考差 0；CI `ps-gate-v4`；C 带参考能量约 -96 dB，低于 -80 dB 适用下限故仅记录）。迟到 PS/格式中途变化仍返回 `UNSUPPORTED`，reason 为 `he_aac_ps_unsupported`（三档：SBR `he_aac_sbr_unsupported` / PS `he_aac_ps_unsupported` / 一般 AAC profile `aac_profile_unsupported`；旧 `he_aac_unsupported` 1.3.0 起不再发出）——正常 PS 流不再报此错。中途 `StreamMuxConfig` 配置漂移内部返回 `DecodeError::Unsupported`，C ABI 映射为 `UNSUPPORTED` / reason `format_not_implemented`（形如 `AAC:read:format_not_implemented`），不新增错误码；播放器/调用方按终止流处理。`probe` 只从起点（或跳过 ID3v2 后）识别 ADTS/LOAS，不扫描前导垃圾；ADTS 解码器的 64 KiB 前导跳过不延伸到 `probe`/FFI。
- 不做整流的 MD5 校验（要两遍解码，与流式/内存预算冲突）。
- 不可 seek 的流不解析索引：无长度、MP3 的索引帧会作为静音输出、LAME 的 delay/padding 不裁。
- LAME 扩展的识别判据是“扩展块首字节非 0”，不枚举写入器字符串；已验证 `LAME` / `Lavc` 两种布局。

**锚点定位（v1.1.1 起，无索引也不慢）**

- `seek` 不再依赖索引是否就绪：没有可用索引点时，引擎按“时间比例猜字节位置 → 在 ±128 KB 内找合法帧头 → 读帧头里的帧号算出精确采样号 → 割线法再校准 1–3 次 → 从该帧解到目标”走一遍，全程不解码多余 PCM。
- 落点**依旧精确**（不引入位置误差）：锚点只决定“从哪一帧开始解”，最终位置仍由“解码到目标采样”给出，返回实际落点。
- 实测 192 kHz/2ch/93 MB flac（无 `SEEKTABLE`、索引全程未启用）：seek 到 10%/50%/85%/90%/99% 均为 **1.5–2.0 ms**，落点逐样本与线性解码一致；动态极端的样本（20 秒静音接 10 秒爆音）为 1–4 ms。
- 优先级（包含关系）：文件 `SEEKTABLE` / 自建索引点 > 帧头锚点 > 从第 0 帧线性解码。三层互不冲突——它们只决定起点，不决定终点；锚点解不动会自动退回线性，绝不给错位置。
- 帧号不可信的文件（例如把两段 flac 直接拼接）会被“下一帧帧号必须连续”这条校验挡掉，退回索引/线性。

**引擎不建索引、不开线程（v1.1.3 起）**

- `open_file` 只做一件事：打开文件、解析头信息。**不起后台线程、不做全量扫描、不读多余字节**。实测打开后第 1 秒读入 0.4 MB（只有文件头与一次锚点探测），此后不再增长。
- 上一版（1.1.0–1.1.2）内建的"后台自动索引 + 让路 + 限速 + 降优先级"已整段删除。理由：索引与调度是**应用层策略**，不属于解码器；塞在引擎里既没法关，也让"纯净解码"变成空话。
- `seek` 不因此变慢（锚点定位见上节，任意位置 1.5–2.0 ms）。所以绝大多数场景**不需要索引**。
- 如果你确实要索引（例如超大文件上高频随机跳转），Rust 侧有两个显式 API，**由你自己决定何时建、在哪个线程建、限不限速**：
  ```rust
  let mut scanner = FlacDecoder::new();            // 独立实例，别碰正在播放的那个
  scanner.open(Box::new(FileSource::open(path)?))?;
  let points = scanner.build_seek_index()?;        // 阻塞、顺序扫，跑到 EOF
  player.set_seek_index(&points);                  // 喂给正在播放的实例
  ```
  索引点单位 `(采样号, 相对首帧字节偏移)`，约 16 B/帧。C ABI **不导出**这两个函数：本库的 C 接口只做解码，不替调用方调度。

**已知缺陷（1.x 修）**

- **VBRI 索引的 MP3 流**：能读出帧数，但索引帧会被当静音输出，交付帧数比 `total_frames` 多一帧。
  1.0 不支持 VBRI 索引流。

---

## 六、许可与法务提示

- 代码：保留所有权利，未授予使用许可。商用或集成前须取得维护者书面授权。
- MP3 数值表（哈夫曼表、合成窗等**数据**）取自 minimp3（CC0 1.0），算法为本项目独立重写，溯源见包内 `NOTICE`。
- **专利提示**：MP3 / AAC 相关专利池的授权与本库无关，商用分发前请自行评估（头文件开头也写了这一条）。

---

## 七、版本口径

本包与 tag `v1.7.0` 的源码一一对应（包名 `audiodec-1.7.0-*.zip`）。版本号唯一来源是仓库根 `Cargo.toml` 的 `[workspace.package] version`，
包名、包内说明、程序集版本都从它派生，不在别处另写一份。

工程侧的验收记录（G1–G7 证据、fuzz 账、裁定书）在仓库里：`release-notes/v1.0.0.md`、`09-规范冲突裁定书.md`、`05-已知陷阱与CVE素材库.md`。
那份是给我们自己看的，使用者只需要本页。
