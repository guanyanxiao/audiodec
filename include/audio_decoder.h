/*
 * audiodec — C ABI 头文件（手写，禁止 bindgen；与实现同步靠 abi_check 测试）
 * ABI 版本：1
 *
 * 版权：Copyright (c) 2026 GYX。保留所有权利，未授予使用许可。
 * 专利：本库中 MP3/AAC 相关实现仅用于**互操作与格式研究**，不随本库授予任何
 *       专利许可；商用分发前请自行评估相关专利池（见 README「法律声明」）。
 *
 * 位置单位：全库唯一的位置单位是**采样帧**（frame），即"每声道一个样本"。
 * `seek` / `get_position` / `get_total_frames` 全部以帧为单位；
 * `read*` 的容量与写出数以**交织元素**（element）为单位，不是字节、不是帧。
 *
 * 错误串格式：`<FORMAT>:<op>:<reason_code>[ detail]`
 *   FORMAT ∈ {WAV, FLAC, MP3, AAC, PROBE, ABI}；op ∈ {open, read, seek, close, probe, alloc}；
 *   reason_code 为稳定 snake_case 枚举，永不改拼写、永不本地化；detail 段仅供人读，
 *   允许变化，测试不得断言。
 *
 * 线程：同一 AudioDecoderContext 不得并发使用，也不得跨线程迁移；不同 ctx 互不影响。
 */

#ifndef AUDIO_DECODER_H
#define AUDIO_DECODER_H

#include <stdint.h>
#include <stddef.h>

#define AUDIO_DECODER_ABI_VERSION 1

#ifdef __cplusplus
extern "C" {
#endif

/* 不透明句柄，布局不对外暴露。 */
typedef struct AudioDecoderContext AudioDecoderContext;

/* 返回码：EOF 不是错误，`read*` 在 EOF 返回 OK 且 *elems_written == 0。 */
#define AUDIO_DECODER_OK               0
#define AUDIO_DECODER_INVALID_DATA    (-1)
#define AUDIO_DECODER_UNSUPPORTED     (-2)
#define AUDIO_DECODER_IO_ERROR        (-3)
#define AUDIO_DECODER_OUT_OF_MEMORY   (-4)
#define AUDIO_DECODER_NULL_PTR        (-5)
#define AUDIO_DECODER_NOT_OPEN        (-6)
#define AUDIO_DECODER_INVALID_ARG     (-7)
#define AUDIO_DECODER_LIMIT_EXCEEDED  (-8)
#define AUDIO_DECODER_INTERNAL        (-9)

/* 状态码（audio_decoder_get_state 返回值）。 */
#define AUDIO_DECODER_STATE_CLOSED    0
#define AUDIO_DECODER_STATE_OPENED    1
#define AUDIO_DECODER_STATE_POISONED  2

/* 样本类型编码（audio_decoder_get_pcm_format 的 sample_format 出参）。 */
#define AUDIO_DECODER_SAMPLE_FORMAT_INT    0
#define AUDIO_DECODER_SAMPLE_FORMAT_FLOAT  1

/*
 * 流式读回调。
 * 功能：把最多 len 字节写入 buf，返回实际写入字节数；返回 0 表示 EOF。
 * 约束：不得返回大于 len 的值（违反者库内按 IO_ERROR 处理）；失败请返回 0。
 * 线程：与所属 ctx 同线程调用，库内不并发调用同一回调。
 */
typedef size_t (*AudioDecoderReadFn)(void* user, uint8_t* buf, size_t len);

/*
 * 功能：创建解码器上下文。
 * 参数：无。
 * 返回：成功返回非 NULL 句柄；失败返回 NULL（内存不足）。
 * 线程：安全；不同 ctx 可并行。
 */
AudioDecoderContext* audio_decoder_new(void);

/*
 * 功能：销毁上下文并释放内部资源（内部先 close）。
 * 参数：ctx 可为 NULL（NULL 时直接返回，不做任何事）。
 * 返回：无。
 * 线程：同 ctx 不并发即可。
 */
void audio_decoder_free(AudioDecoderContext* ctx);

/*
 * 功能：打开本地文件并自动探测格式。
 * 参数：path_utf8 —— UTF-8 且以 '\0' 结尾的路径；所有权归调用方，库内不保存指针。
 * 返回：AUDIO_DECODER_OK 或错误码。
 * 错误：NULL_PTR（ctx 或路径为 NULL）、INVALID_ARG（路径非 UTF-8）、
 *       IO_ERROR（打不开）、UNSUPPORTED（格式已识别但本版本未实现）、
 *       INVALID_DATA（码流损坏）。
 * 线程：同 ctx 不并发即可。
 */
int32_t audio_decoder_open_file(AudioDecoderContext* ctx, const char* path_utf8);

/*
 * 功能：从内存打开。**入参会被复制**，函数返回后调用方即可释放 data。
 * 参数：data —— 至少 len 字节可读；len —— 字节数，必须 > 0 且 ≤ 2GiB。
 * 返回：AUDIO_DECODER_OK 或错误码（含 UNSUPPORTED：超过 2GiB）。
 * 错误：NULL_PTR、INVALID_ARG（len == 0）、OUT_OF_MEMORY、INVALID_DATA、UNSUPPORTED。
 * 线程：同 ctx 不并发即可。
 */
int32_t audio_decoder_open_memory(AudioDecoderContext* ctx, const uint8_t* data, size_t len);

/*
 * 功能：从不可 seek 的流打开（管道、网络、内存游标等）。
 * 参数：read_fn —— 读回调，不可为 NULL；user —— 透传给 read_fn 的调用方指针。
 * 返回：AUDIO_DECODER_OK 或错误码。
 * 说明：该 ctx 上当前解码帧内移动与前向 seek 可用，跨帧回退返回 UNSUPPORTED
 *       （reason seek_unsupported，如 AAC:seek:seek_unsupported）；
 *       get_total_frames 的 known 可能为 0（长度未知）。
 * 线程：同 ctx 不并发即可。
 */
int32_t audio_decoder_open_stream(AudioDecoderContext* ctx, AudioDecoderReadFn read_fn, void* user);

/*
 * 功能：关闭并释放解码资源，回到 CLOSED 状态。
 * 返回：AUDIO_DECODER_OK（幂等，未打开时也返回 OK）。
 * 线程：同 ctx 不并发即可。
 */
int32_t audio_decoder_close(AudioDecoderContext* ctx);

/*
 * 功能：读取 i16 交织样本。
 * 参数：buffer —— 至少 buffer_capacity_elems 个 int16_t 可写，不可为 NULL；
 *       buffer_capacity_elems —— **元素**容量（不是字节数）；
 *       elems_written —— 必填出参，写出**交织元素数**（不是字节数，不是帧数）。
 * 返回：OK 或错误码；EOF 时返回 OK 且 *elems_written == 0。
 * 错误：NULL_PTR、NOT_OPEN、INVALID_ARG（容量不足一帧，即 < channels 时**不写任何字节**；
 *       capacity == 0 时 reason 为 buffer_too_small，0 < capacity < channels 时为 invalid_arg）、
 *       INVALID_DATA、IO_ERROR、LIMIT_EXCEEDED、INTERNAL。
 * 线程：同 ctx 不并发即可。
 */
int32_t audio_decoder_read(AudioDecoderContext* ctx, int16_t* buffer,
                           size_t buffer_capacity_elems, size_t* elems_written);

/*
 * 功能：读取 i32 交织样本（可承载 24/32-bit 原生精度）。单位同 audio_decoder_read。
 * 返回：OK 或错误码；EOF 时 *elems_written == 0。
 * 线程：同 ctx 不并发即可。
 */
int32_t audio_decoder_read_i32(AudioDecoderContext* ctx, int32_t* buffer,
                               size_t buffer_capacity_elems, size_t* elems_written);

/*
 * 功能：读取 f32 交织样本（范围约定 [-1.0, 1.0]，源为整数时按位深归一）。单位同上。
 * 返回：OK 或错误码；EOF 时 *elems_written == 0。
 * 线程：同 ctx 不并发即可。
 */
int32_t audio_decoder_read_f32(AudioDecoderContext* ctx, float* buffer,
                               size_t buffer_capacity_elems, size_t* elems_written);

/*
 * 功能：定位到第 frame 个**采样帧**。
 * 参数：frame —— 目标帧号；actual_frame —— 必填出参，实际落点（超出末尾时被钳到末尾）。
 * 返回：OK 或错误码（UNSUPPORTED 表示该源不可 seek）。
 * 说明：帧对齐，误差上界见 README「已知限制」（WAV 精确到帧）。
 * 线程：同 ctx 不并发即可。
 */
int32_t audio_decoder_seek(AudioDecoderContext* ctx, uint64_t frame, uint64_t* actual_frame);

/*
 * 功能：取当前播放位置（**采样帧**）。
 * 参数：frame —— 必填出参。
 * 返回：OK 或错误码。
 * 线程：同 ctx 不并发即可。
 */
int32_t audio_decoder_get_position(AudioDecoderContext* ctx, uint64_t* frame);

/*
 * 功能：取总帧数。
 * 参数：frames —— 必填出参；known —— 必填出参，1 表示已知、0 表示未知。
 * 返回：OK 或错误码。
 * 注意：**known == 0 时 *frames 的值未定义**，调用方必须先判 known 再取值。
 * 线程：同 ctx 不并发即可。
 */
int32_t audio_decoder_get_total_frames(AudioDecoderContext* ctx, uint64_t* frames, int32_t* known);

/*
 * 功能：取源原生 PCM 格式（open 成功后不再变化）。
 * 参数：sample_rate / channels / bits_per_sample / valid_bits / sample_format /
 *       channel_mask —— 六个必填出参，均不可为 NULL。
 * 返回：OK 或错误码。
 * 说明：bits_per_sample 是容器位深，valid_bits 是有效位深（普通 PCM 两者相等）；
 *       sample_format 见 AUDIO_DECODER_SAMPLE_FORMAT_*；channel_mask 未提供时为 0。
 * 线程：同 ctx 不并发即可。
 */
int32_t audio_decoder_get_pcm_format(AudioDecoderContext* ctx,
                                     uint32_t* sample_rate, uint8_t* channels,
                                     uint8_t* bits_per_sample, uint8_t* valid_bits,
                                     uint8_t* sample_format, uint32_t* channel_mask);

/*
 * 功能：取状态码。
 * 返回：AUDIO_DECODER_STATE_*，或 AUDIO_DECODER_NULL_PTR（ctx 为 NULL）。
 * 说明：POISONED 表示曾发生 panic 或不可恢复内部错误，只能 close 后重开。
 * 线程：安全（只读）。
 */
int32_t audio_decoder_get_state(AudioDecoderContext* ctx);

/*
 * 功能：取最近一次错误串。
 * 返回：指向**库内缓冲**的 C 字符串；无错误时为空串；ctx 为 NULL 时返回 NULL。
 * 说明：调用方**禁止 free**；下一次对同一 ctx 调用任何函数后该指针失效；非线程安全。
 * 线程：同 ctx 不并发即可。
 */
const char* audio_decoder_last_error(AudioDecoderContext* ctx);

/*
 * 功能：取 ABI 版本号，用于运行时兼容性校验。
 * 返回：AUDIO_DECODER_ABI_VERSION 的当前值。
 * 线程：安全。
 */
int32_t audio_decoder_abi_version(void);

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* AUDIO_DECODER_H */
