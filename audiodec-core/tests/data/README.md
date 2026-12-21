# 测试样本来源说明

本目录所有音频均为**自制合成信号**（正弦、噪声、静音），不含任何商业录音、影视原声或第三方版权内容。
生成工具为 ffmpeg（libmp3lame / 内置 aac 编码器），ffmpeg 仅作生成器使用，不参与本库代码。

> **留档缺陷（如实记录）**：原始生成命令当时未逐字保存。下表给出的是**按文件实测参数反推、可复现的等价命令**，
> 以及畸形样本的**精确篡改位置**（可据此逐字节重建）。以后新增样本必须在此登记原始命令。

## 一、正常样本

| 文件 | 实测参数 | 用途 | 等价生成命令 |
| --- | --- | --- | --- |
| `aac/aac_16000_1_32k.aac` | AAC-LC 16000 Hz 单声道 32 kbps 1.09 s | 最低采样率与低码率边界 | `ffmpeg -f lavfi -i "sine=frequency=440:sample_rate=16000:duration=1.09" -ac 1 -c:a aac -b:a 32k out.aac` |
| `aac/aac_22050_1_64k.aac` | AAC-LC 22050 Hz 单声道 64 kbps 1.07 s | 22.05 kHz 单声道 | `ffmpeg -f lavfi -i "sine=frequency=440:sample_rate=22050:duration=1.07" -ac 1 -c:a aac -b:a 64k out.aac` |
| `aac/aac_44100_2_128k.aac` | AAC-LC 44100 Hz 立体声 128 kbps 1.04 s | 常见档位 | `ffmpeg -f lavfi -i "sine=frequency=440:sample_rate=44100:duration=1.05" -ac 2 -c:a aac -b:a 128k out.aac` |
| `aac/aac_44100_2_192k.aac` | AAC-LC 44100 Hz 立体声 192 kbps 1.04 s | **畸形样本的基准文件** | 同上，`-b:a 192k` |
| `aac/aac_48000_2_256k.aac` | AAC-LC 48000 Hz 立体声 256 kbps 1.02 s | 最高档位 | `ffmpeg -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=1.02" -ac 2 -c:a aac -b:a 256k out.aac` |
| `mp3/mixed_header_sr_ch.mp3` | MPEG-2 8000 Hz 单声道 1.32 s，帧头采样率/声道声明不一致 | 逐帧头校验（不信首帧） | 由 8 kHz 源编码后按帧改写帧头字段构造 |
| `mp4/b.m4a` | MP4/AAC-LC 44100 Hz 立体声 2 s，23193 B；`stsz` 88 变长样本（22034 B）、`stsc` 单段、`stco` 单 chunk @44、`stts` 87×1024+1×136、`elst` `media_time=1024` | MP4 容器（09 C-50）表结构与 priming | `ffmpeg -f lavfi -i "sine=frequency=440:sample_rate=44100:duration=2" -ac 2 -c:a aac -b:a 128k out.m4a` |
| `mp4/a.m4a` | MP4/ALAC 44100 Hz 立体声 2 s，34974 B；cookie `frameLength=4096, bitDepth=16, pb/mb/kb=40/10/14`、22 帧（34151 B）、`elst` `media_time=0` | MP4 容器 + ALAC 配置与逐字节门禁 | 同上，`-c:a alac` |
| `mp4/c.m4a` | MP4/ALAC 44100 Hz 立体声 24 bit 0.25 s，27489 B；`bits_per_raw_sample=24`、`frame_length=4096` | 24 bit ALAC 路径 | `ffmpeg -f lavfi -i "sine=frequency=660:sample_rate=44100:duration=0.25" -ac 2 -c:a alac -sample_fmt s32p out.m4a` |
| `mp4/he.mp4` | HE-AAC（隐式 SBR）真实产物 163514 B，来源 `https://samples.ffmpeg.org/A-codecs/AAC/ct_nero-heaac.mp4`；`moov` 在前、20 chunk、`stsc` 三段 24/22/12、432 样本、无 `elst` | 隐式 SBR 拒收与多 chunk/多 stsc 段覆盖（09 C-50/C-51、05 T109） | `curl -sL -o he.mp4 https://samples.ffmpeg.org/A-codecs/AAC/ct_nero-heaac.mp4` |
| `mp4/d.m4a` | 由 `b.m4a` 重排出的多 chunk 版本 23225 B：3 个 chunk（样本 30/30/28）、`stsc` 三段、`stco` 3 项（44 / 7700 / 15066），数据与 `b.m4a` 逐字节相同 | 多 chunk / 多 stsc 段下的 seek 与解码一致性（09 C-50 第 5 项） | `python3 tools/mp4ref/rechunk.py b.m4a d.m4a 30,30,28` |
| `mp4/a.s16le` | `a.m4a` 的裸 PCM（352800 B），**与源 WAV 的 PCM 逐字节一致** | ALAC 逐字节门禁（同时钉住无损） | `ffmpeg -i a.m4a -f s16le -acodec pcm_s16le a.s16le` |
| `mp4/c.s32le` | `c.m4a` 的裸 PCM（88200 B，24 bit 左对齐到 32 bit） | 24 bit ALAC 对拍 | `ffmpeg -i c.m4a -f s32le -acodec pcm_s32le c.s32le` |
| `no_seektable.flac` | FLAC 22050 Hz 单声道 20 s，783497 B，`min_block=max_block=2304`，`total=441000`，**无 SEEKTABLE** | 帧头锚点定位的基准样本 | `ffmpeg -f lavfi -i "anoisesrc=color=pink:sample_rate=22050:duration=20" -ac 1 -c:a flac -write_seekpoints 0 out.flac` |

## 二、畸形样本（均由 `aac_44100_2_192k.aac` 逐字节改写或截断而来）

| 文件 | 篡改内容（相对基准文件） | 测什么 |
| --- | --- | --- |
| `aac/aac_bad_genlong.aac` | 偏移 **4** 处 `0x64 → 0x66`，即 ADTS 帧长字段 +2 字节，声明长度超过实际 | 帧长越界时的重同步 |
| `aac/aac_bad_mid_zero.aac` | 偏移 **3506–3508** 三字节清零，中段帧体损坏 | 单帧损坏只丢该帧、后续照常 |
| `aac/aac_bad_nohdr.aac` | 偏移 **0** 处 `0xFF → 0xE0`，首帧同步字被破坏 | 无有效同步时的 `Unsupported` 判定 |
| `aac/aac_bad_mid_trunc.aac` | 截断到 **6850 B**（约 40%） | 中途截断：已解帧保留、不补零 |
| `aac/aac_bad_trunc.aac` | 截断到 **537 B**（仅首帧） | 极短输入的边界 |

## 三、WAV ADPCM 固定样本（C-53，2026-12-21）

生成工具：ffmpeg 4.4.2（`adpcm_ms` / `adpcm_ima_wav` 编码器）。四份均为 44,100 Hz 正弦 440 Hz、时长 0.11 s；
`.s16le` 为同一 ffmpeg 解码该 `.wav` 的 16-bit 交错参考 PCM，用例 `tests/wav_adpcm.rs` 逐字节对拍。

| 文件 | 参数 | 帧数 / 块数 | 用途 |
| --- | --- | --- | --- |
| `wav/ms_mono_44100_1.wav` + `.s16le` | WAVE_FORMAT_ADPCM 0x0002，44,100 Hz / 1 ch / 4-bit，block_align=1024，wSamplesPerBlock=2036 | 6,108 帧 / 3 块 | MS ADPCM 单声道逐字节对拍 |
| `wav/ms_stereo_44100_2.wav` + `.s16le` | WAVE_FORMAT_ADPCM 0x0002，44,100 Hz / 2 ch / 4-bit，block_align=1024，wSamplesPerBlock=1012 | 5,060 帧 / 5 块 | MS ADPCM 立体声块头字段交错布局 |
| `wav/ima_mono_44100_1.wav` + `.s16le` | WAVE_FORMAT_IMA_ADPCM 0x0011，44,100 Hz / 1 ch / 4-bit，block_align=1024，wSamplesPerBlock=2041 | 6,123 帧 / 3 块 | IMA ADPCM 单声道逐字节对拍 |
| `wav/ima_stereo_44100_2.wav` + `.s16le` | WAVE_FORMAT_IMA_ADPCM 0x0011，44,100 Hz / 2 ch / 4-bit，block_align=1024，wSamplesPerBlock=1017 | 5,085 帧 / 5 块 | IMA ADPCM 立体声分组交织 |

原始生成命令（把 `NAME` 换成对应文件名，`CH` 为 1/2，`CODEC` 为 `adpcm_ms`/`adpcm_ima_wav`）：

```sh
ffmpeg -v error -y -f lavfi -i "sine=frequency=440:sample_rate=44100:duration=0.11" \
  -ac CH -c:a CODEC audiodec-core/tests/data/wav/NAME.wav
ffmpeg -v error -y -i audiodec-core/tests/data/wav/NAME.wav \
  -f s16le -acodec pcm_s16le audiodec-core/tests/data/wav/NAME.s16le
```

参考文件 sha256：

```
97e018c6a3f923ac98d6efa86e3f69ec45c672576c6fe60654d3dabfac4b9cbf  ima_mono_44100_1.wav
7dad500834209eea10c8c2e30d9f4cd22358c17b146dc52febc962ccda47471b  ima_mono_44100_1.s16le
d3e755ea6cb56dce8d92adfd67298fcfc15b981ba56e0bc2f4cc9ef46ff5e442  ima_stereo_44100_2.wav
f5f1e2cc000ef39528afb1573a65d59e0ae2c82435bf4d81997298612721ec7b  ima_stereo_44100_2.s16le
e1326314fe5320903130620e1a3063f526fe59ef917238d8a19582a6b9776286  ms_mono_44100_1.wav
a5295061344ec06df91768e47837a47360f57d197abe882406f5894f2a5498f9  ms_mono_44100_1.s16le
d5a50f907a470c9a2083deb865dd7f9fb3a62b99f711b1f5b6bd7ff65948c047  ms_stereo_44100_2.wav
bec0feb20ea23b8a9277c4f232061d3639775d522319797c58ecf29cc22c9b8a  ms_stereo_44100_2.s16le
```

## 四、fuzz 产物

| 文件 | 说明 |
| --- | --- |
| `hang_c2e33f69.mp3` | fuzz 发现的**挂起**输入（MPEG-2 8000 Hz 单声道，2390 B），文件名即 fuzz 内容哈希；已修复并固化为回归样本，对应 05 T91 / 09 C-35 |

## 五、规则

1. 新增样本必须在此登记：文件、参数、用途、**原始生成命令或篡改偏移**。
2. 禁止提交来源不明、含版权内容的音频（03 第八编）。
3. 畸形样本一律从正常样本派生，保证可逐字节复现。
