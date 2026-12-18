# audiodec v1.1.2 使用说明

**一句话：这是一个解码引擎（库），不是播放器。** 它把音频文件解成 PCM，声音要由你自己的程序送去声卡或编码。
形态和 `libmpg123`、FAAD2、libFLAC 同类：一个动态库 + 一个头文件，Windows 上就是 `.dll` + `.h`。

| 项目 | 内容 |
| --- | --- |
| 可解码 | WAV（PCM 8/16/24/32-bit、float 32/64）、FLAC（16/20/24 bit）、MP3（Layer III）、AAC-LC（ADTS） |
| 明确不支持 | ADIF 容器、AAC 的 SBR/PS（HE-AAC）、LATM/LOAS、MP4 封装、MP3 Layer I/II、free-format 码率；不做编码 |
| C ABI | ABI 版本 1，手写头文件 `audio_decoder.h`，无 bindgen，C11 可直接用 |
| 许可 | 无，保留所有权利；MP3 数值表取自 minimp3（CC0 1.0）的数据，算法独立重写，见包内 `NOTICE` |

---

## 一、下载哪个包

| 文件 | 给谁用 | 内容 |
| --- | --- | --- |
| `audiodec-1.1.2-win64.zip` | Windows x64（C/C++/C#/Python ctypes） | `audiodec_ffi.dll` + `audiodec_ffi.dll.lib` + 静态库 + `.pdb` + 头文件 |
| `audiodec-1.1.2-linux-x64.zip` | Linux x86_64 | `libaudiodec_ffi.so` + `.a` + 头文件 |
| `audiodec-1.1.2-linux-arm64.zip` | Linux ARM64（树莓派 64 位、ARM 服务器） | 同上 |
| `audiodec-1.1.2-android.zip` | Android（NDK 编译的 JNI 壳） | `jniLibs/{arm64-v8a,armeabi-v7a,x86_64}/libaudiodec_ffi.so` + 头文件 |
| `audiodec-1.1.2-macos-universal.zip` | macOS（Intel + Apple Silicon 通用） | `libaudiodec_ffi.dylib`（universal）+ `.a` + 头文件 |
| `audiodec-1.1.2-ios.zip` | iOS | 真机 / 模拟器静态库 `.a` + 头文件（iOS 不允许动态库） |

每个包旁边都有同名 `.sha256`，下载后可校验：

```
Windows : certutil -hashfile audiodec-1.1.2-win64.zip SHA256
Linux   : sha256sum -c audiodec-1.1.2-linux-x64.zip.sha256
macOS   : shasum -a 256 -c audiodec-1.1.2-macos-universal.zip.sha256
```

所有包内都带：库本体、`audio_decoder.h`、`LICENSE-MIT`、`LICENSE-APACHE`、`NOTICE`、`README.txt`（本说明的精简版）。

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
   `AUDIO_DECODER_INVALID_ARG` 表示你给的容量不足一帧（此时一个字节都不会写）。
3. **位置单位是采样帧**（每声道一个样本）：`seek` / `get_position` / `get_total_frames` 都用帧。
   要把元素数换算成帧，除以声道数。
4. **`total_frames` 必须同时看 `known` 出参**：`known == 0` 时帧数值未定义。
   无索引的 MP3、ADTS 的 AAC、不可 seek 的流都属于这种情况——这不是 bug，是流本身没写长度。
5. **同一个 ctx 不得并发使用、不得跨线程迁移**；不同 ctx 之间互不影响。
6. **错误串指针归库所有**：`audio_decoder_last_error` 的返回值禁止 `free`，下一次调用后失效。
   错误串格式是 `FORMAT:op:reason_code[ detail]`，其中 `reason_code` 稳定不变，可以拿来做判断。

---

## 四、各平台接入要点

**Android**：把 `jniLibs/` 整个拷进工程的 `src/main/jniLibs/`，NDK 编译时 `#include "audio_decoder.h"` 并链接 `-laudiodec_ffi`。
本包**不含 JNI 绑定**，Kotlin/Java 侧要自己写薄壳。`assets` 里的音频请先落地成文件，或用 `open_memory` / `open_stream`。

**iOS**：只提供静态库（iOS 不允许第三方动态库）。真机用 `libaudiodec_ffi-device.a`，Apple Silicon 模拟器用 `libaudiodec_ffi-sim-arm64.a`；
需要 XCFramework 自己用 `xcodebuild -create-xcframework` 封装。macOS 的 dylib 未签名/未公证，对外分发前自行处理。

**macOS**：`libaudiodec_ffi.dylib` 是 universal（x86_64 + arm64），`lipo -info` 可验证。

**不可 seek 的流**（管道、网络）：用 `open_stream` 传入读回调；这种 ctx 上 `seek` 一定返回 `UNSUPPORTED`，
`total_frames` 的 `known` 通常为 0。

---

## 五、已知限制与已知缺陷

**设计边界（不是缺陷）**

- 不重采样、不改声道、不做响度处理；`get_pcm_format` 报的是**源原生格式**。
- 不做整流的 MD5 校验（要两遍解码，与流式/内存预算冲突）。
- 不可 seek 的流不解析索引：无长度、MP3 的索引帧会作为静音输出、LAME 的 delay/padding 不裁。
- LAME 扩展的识别判据是“扩展块首字节非 0”，不枚举写入器字符串；已验证 `LAME` / `Lavc` 两种布局。

**锚点定位（v1.1.1 起，无索引也不慢）**

- `seek` 不再依赖索引是否就绪：没有可用索引点时，引擎按“时间比例猜字节位置 → 在 ±128 KB 内找合法帧头 → 读帧头里的帧号算出精确采样号 → 割线法再校准 1–3 次 → 从该帧解到目标”走一遍，全程不解码多余 PCM。
- 落点**依旧精确**（不引入位置误差）：锚点只决定“从哪一帧开始解”，最终位置仍由“解码到目标采样”给出，返回实际落点。
- 实测 192 kHz/2ch/93 MB flac（无 `SEEKTABLE`、索引全程未启用）：seek 到 10%/50%/85%/90%/99% 均为 **1.5–2.0 ms**，落点逐样本与线性解码一致；动态极端的样本（20 秒静音接 10 秒爆音）为 1–4 ms。
- 优先级（包含关系）：文件 `SEEKTABLE` / 自建索引点 > 帧头锚点 > 从第 0 帧线性解码。三层互不冲突——它们只决定起点，不决定终点；锚点解不动会自动退回线性，绝不给错位置。
- 帧号不可信的文件（例如把两段 flac 直接拼接）会被“下一帧帧号必须连续”这条校验挡掉，退回索引/线性。

**索引线程让路（v1.1.2 起）**

- 后台索引不再跟播放抢：起跑先让 800 ms，之后读取限速 32 MB/s，Windows 上线程优先级降到最低。
- 索引因此晚到约 2.5 秒（93 MB 文件 1.05 s → 3.6 s），但 seek 已由锚点覆盖，用户侧不可见。
- 目的只有一个：切歌后头一秒，磁盘和 CPU 只服务播放。

**帧索引（v1.1.0 起自动）**

- 没有内建索引的文件（转码产出的 flac 通常没有 `SEEKTABLE`），`open_file` 成功后引擎会**自己**在后台线程顺序扫一遍帧、建一张 `(采样号, 字节偏移)` 索引表；不需要你多调任何函数，也不新增 ABI。
- 索引就绪前不再“慢”：走上面的锚点定位，仍是毫秒级；索引就绪后省掉那几次读盘，常数时间。
- 实测 44.1kHz/2ch/4 分钟 flac（无 `SEEKTABLE`）：seek 到 50%/85%/90% 分别从 172ms/278ms/300ms 降到 **0.14–0.18ms**；后台扫描 339ms。
- 只对**文件源**生效；`open_memory` 不建索引（调用方本来就把整块内存握在手里，可自行缓存）。

**已知缺陷（1.x 修）**

- **VBRI 索引的 MP3 流**：能读出帧数，但索引帧会被当静音输出，交付帧数比 `total_frames` 多一帧。
  1.0 不支持 VBRI 索引流。

---

## 六、许可与法务提示

- 代码：保留所有权利，未授予使用许可。
- MP3 数值表（哈夫曼表、合成窗等**数据**）取自 minimp3（CC0 1.0），算法为本项目独立重写，溯源见包内 `NOTICE`。
- **专利提示**：MP3 / AAC 相关专利池的授权与本库无关，商用分发前请自行评估（头文件开头也写了这一条）。

---

## 七、版本口径

本包与 tag `v1.1.2` 的源码一一对应。版本号唯一来源是仓库根 `Cargo.toml` 的 `[workspace.package] version`，
包名、包内说明、程序集版本都从它派生，不在别处另写一份。

工程侧的验收记录（G1–G7 证据、fuzz 账、裁定书）在仓库里：`release-notes/v1.0.0.md`、`09-规范冲突裁定书.md`、`05-已知陷阱与CVE素材库.md`。
那份是给我们自己看的，使用者只需要本页。
