audiodec — C ABI 使用说明（随二进制包分发）

本包是解码引擎，不是播放器：它把 WAV / FLAC / MP3(Layer III) / AAC-LC(ADTS) 解成
PCM（i16 / i32 / f32 三种读出方式），声音要由宿主程序送去声卡或编码。

一、包内文件

  audiodec_ffi.dll / libaudiodec_ffi.so / libaudiodec_ffi.dylib / libaudiodec_ffi.a
                          引擎本体（动态库或静态库，按平台）
  导入库（仅 Windows）    audiodec_ffi.dll.lib
  audio_decoder.h         手写头文件（C11 可用，无 bindgen）
  NOTICE      许可：无；MP3 数值表取自 minimp3（CC0 1.0）

二、最短用法（C11，完整可编译）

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

      float buf[4096 * 8];
      size_t n = 0;
      while (audio_decoder_read_f32(ctx, buf, sizeof buf / sizeof buf[0], &n)
             == AUDIO_DECODER_OK && n > 0) {
          fwrite(buf, sizeof(float), n, out);   /* n = 交织元素数，恒为 ch 的整数倍 */
      }

      uint64_t frames = 0;
      int32_t known = 0;
      audio_decoder_get_total_frames(ctx, &frames, &known);  /* known==0 时 frames 未定义 */

      audio_decoder_free(ctx);
      fclose(out);
      return 0;
  }

三、链接

  Windows / MSVC : cl main.c audiodec_ffi.dll.lib
                   （运行时把 audiodec_ffi.dll 放在 exe 同目录）
  Windows / MinGW: gcc main.c -L. -l:audiodec_ffi.dll.lib -o app.exe
  Linux          : gcc main.c -L. -laudiodec_ffi -Wl,-rpath,'$ORIGIN' -o app
  macOS          : clang main.c -L. -laudiodec_ffi -Wl,-rpath,@executable_path -o app

四、语义要点（踩坑最多的地方）

  1. 句柄先 audio_decoder_new()，再 open_file / open_memory / open_stream。
     所有调用返回 int32_t：0 = OK，负数为错误码（见头文件宏）。
  2. read_* 的容量与返回值单位是“交织元素数”，不是字节、不是帧；
     返回值恒为声道数整数倍，末帧不返半帧。EOF 返回 OK 且 elems_written = 0。
  3. 位置单位统一为“采样帧”（每声道一个样本）：seek / get_position /
     get_total_frames 都用帧；要把元素数换算成帧，除以声道数。
  4. get_total_frames 必须同时读出 known：known == 0 时帧数未定义
     （无索引的 MP3、ADTS 的 AAC、不可 seek 的流都属于这种情况）。
  5. 同一 ctx 不得并发使用、不得跨线程迁移；不同 ctx 互不影响。
  6. audio_decoder_last_error 返回库内缓冲，禁止 free，下一次调用后失效；
     错误串格式 FORMAT:op:reason_code，reason_code 稳定不改。
  7. 无索引/不可 seek 的流上 seek 返回 AUDIO_DECODER_UNSUPPORTED（回退不可用）。

五、平台差异

  Android  : 用 NDK 编译；jniLibs 里是对应 ABI 的 .so。Kotlin/Java 侧需自行写 JNI
             壳，本包不含 JNI 绑定。open_file 需要可读路径（assets 请先落地成文件，
             或用 open_memory / open_stream）。
  iOS      : 只提供静态库（.a）。XCFramework 需用 xcodebuild 自行封装。
  macOS    : dylib 为 universal（x86_64 + arm64），签名/公证未做，分发前请自行处理。

六、版本

  本包与同名 tag 的源码一一对应；版本号取自仓库根 Cargo.toml 的
  [workspace.package] version，不在包内另写一份。
