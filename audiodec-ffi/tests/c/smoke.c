/*
 * C 语言冒烟：真用 cc 编译这份手写头文件、真链接交付物。
 *
 * 为什么需要它：`xtask abi-check` 比对的是"头文件里出现的名字"与"nm 里的符号"，
 * 两边的**语法、类型、调用约定、链接名**它一概看不见。头文件写错一个类型、
 * 漏掉 `extern "C"`、`size_t` 宽度对不上，nm 都照样"一致"。
 *
 * 构建与运行见同目录 run.sh（CI job：`ffi-c-smoke`）。
 */

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "audio_decoder.h"

/* 编译期钉住对外常量：头文件或实现单方面改动，这里先炸。 */
_Static_assert(AUDIO_DECODER_ABI_VERSION == 1, "ABI 版本必须与头文件同步");
_Static_assert(AUDIO_DECODER_OK == 0, "OK 必须是 0");
_Static_assert(AUDIO_DECODER_NULL_PTR == -5, "返回码数值是 ABI 的一部分");
_Static_assert(AUDIO_DECODER_STATE_POISONED == 2, "状态码数值是 ABI 的一部分");
_Static_assert(sizeof(size_t) == sizeof(uintptr_t), "size_t 宽度异常，本平台不在支持范围");

static int fail(const char *what, int32_t rc, AudioDecoderContext *ctx) {
    const char *err = ctx == NULL ? NULL : audio_decoder_last_error(ctx);
    fprintf(stderr, "FAIL：%s（rc=%d，last_error=%s）\n",
            what, rc, err == NULL ? "(null)" : err);
    return 1;
}

/* 读到 EOF，返回交织元素总数；ERROR 时返回 0（main 里已有 rc 检查会先报错）。 */
static size_t drain_i16(AudioDecoderContext *ctx, int32_t *out_rc) {
    int16_t buf[4096];
    size_t total = 0;
    for (;;) {
        size_t got = 0;
        int32_t rc = audio_decoder_read(ctx, buf, sizeof buf / sizeof buf[0], &got);
        if (rc != AUDIO_DECODER_OK) {
            *out_rc = rc;
            return 0;
        }
        if (got == 0) {
            *out_rc = AUDIO_DECODER_OK; /* EOF：OK 且 elems_written == 0 */
            return total;
        }
        total += got;
    }
}

int main(int argc, char **argv) {
    if (argc < 2) {
        fprintf(stderr, "用法：%s <wav 文件>\n", argv[0]);
        return 2;
    }

    if (audio_decoder_abi_version() != AUDIO_DECODER_ABI_VERSION) {
        fprintf(stderr, "FAIL：运行时 ABI 版本 %d 与头文件 %d 不一致\n",
                audio_decoder_abi_version(), AUDIO_DECODER_ABI_VERSION);
        return 1;
    }

    /* NULL 防护是最容易在 C 侧踩到的边界，先验。 */
    if (audio_decoder_get_state(NULL) != AUDIO_DECODER_NULL_PTR) {
        fprintf(stderr, "FAIL：get_state(NULL) 未返回 NULL_PTR\n");
        return 1;
    }
    {
        size_t got = 7;
        if (audio_decoder_read(NULL, NULL, 0, &got) != AUDIO_DECODER_NULL_PTR) {
            fprintf(stderr, "FAIL：read(NULL) 未返回 NULL_PTR\n");
            return 1;
        }
    }

    AudioDecoderContext *ctx = audio_decoder_new();
    if (ctx == NULL) {
        fprintf(stderr, "FAIL：audio_decoder_new 返回 NULL\n");
        return 1;
    }

    int32_t rc = audio_decoder_open_file(ctx, argv[1]);
    if (rc != AUDIO_DECODER_OK) {
        int bad = fail("open_file", rc, ctx);
        audio_decoder_free(ctx);
        return bad;
    }
    if (audio_decoder_get_state(ctx) != AUDIO_DECODER_STATE_OPENED) {
        fprintf(stderr, "FAIL：open 后状态不是 OPENED\n");
        audio_decoder_free(ctx);
        return 1;
    }

    uint32_t rate = 0;
    uint32_t mask = 0;
    uint8_t ch = 0;
    uint8_t bits = 0;
    uint8_t valid = 0;
    uint8_t sf = 0;
    rc = audio_decoder_get_pcm_format(ctx, &rate, &ch, &bits, &valid, &sf, &mask);
    if (rc != AUDIO_DECODER_OK || ch == 0 || rate == 0) {
        int bad = fail("get_pcm_format", rc, ctx);
        audio_decoder_free(ctx);
        return bad;
    }
    if (sf != AUDIO_DECODER_SAMPLE_FORMAT_INT && sf != AUDIO_DECODER_SAMPLE_FORMAT_FLOAT) {
        fprintf(stderr, "FAIL：sample_format=%u 不在约定取值域\n", (unsigned)sf);
        audio_decoder_free(ctx);
        return 1;
    }

    /* 容量不足一帧：必须 INVALID_ARG，且不写任何字节（elems_written 保持 0）。 */
    if (ch > 1) {
        int16_t tiny[1] = {0};
        size_t got = 123;
        rc = audio_decoder_read(ctx, tiny, 1, &got);
        if (rc != AUDIO_DECODER_INVALID_ARG || got != 0) {
            fprintf(stderr, "FAIL：不足一帧的读取 rc=%d got=%zu（应 INVALID_ARG / 0）\n",
                    rc, got);
            audio_decoder_free(ctx);
            return 1;
        }
    }

    int32_t drain_rc = AUDIO_DECODER_OK;
    size_t elems = drain_i16(ctx, &drain_rc);
    if (drain_rc != AUDIO_DECODER_OK) {
        int bad = fail("读完整个文件", drain_rc, ctx);
        audio_decoder_free(ctx);
        return bad;
    }
    if (elems == 0 || elems % ch != 0) {
        fprintf(stderr, "FAIL：读出的交织元素数 %zu 与声道数 %u 不自洽\n", elems, (unsigned)ch);
        audio_decoder_free(ctx);
        return 1;
    }

    uint64_t pos = 0;
    rc = audio_decoder_get_position(ctx, &pos);
    if (rc != AUDIO_DECODER_OK || pos != elems / ch) {
        fprintf(stderr, "FAIL：get_position=%llu，期望 %zu 帧（位置单位必须是采样帧）\n",
                (unsigned long long)pos, elems / ch);
        audio_decoder_free(ctx);
        return 1;
    }

    uint64_t frames = 0;
    int32_t known = 0;
    rc = audio_decoder_get_total_frames(ctx, &frames, &known);
    if (rc != AUDIO_DECODER_OK) {
        int bad = fail("get_total_frames", rc, ctx);
        audio_decoder_free(ctx);
        return bad;
    }
    if (known != 0 && known != 1) {
        fprintf(stderr, "FAIL：known=%d 不是 0/1\n", known);
        audio_decoder_free(ctx);
        return 1;
    }
    if (known == 1 && frames * ch != elems) {
        fprintf(stderr, "FAIL：total_frames=%llu 帧与读出的 %zu 元素不自洽\n",
                (unsigned long long)frames, elems);
        audio_decoder_free(ctx);
        return 1;
    }

    /* seek 回 0，再读一批 f32，验证两个读口共用同一位置语义。 */
    uint64_t actual = 999;
    rc = audio_decoder_seek(ctx, 0, &actual);
    if (rc != AUDIO_DECODER_OK || actual != 0) {
        fprintf(stderr, "FAIL：seek(0) rc=%d actual=%llu\n", rc, (unsigned long long)actual);
        audio_decoder_free(ctx);
        return 1;
    }
    {
        float f32buf[256];
        size_t got = 0;
        rc = audio_decoder_read_f32(ctx, f32buf, sizeof f32buf / sizeof f32buf[0], &got);
        if (rc != AUDIO_DECODER_OK || got == 0 || got % ch != 0) {
            fprintf(stderr, "FAIL：seek 后 read_f32 rc=%d got=%zu\n", rc, got);
            audio_decoder_free(ctx);
            return 1;
        }
        for (size_t i = 0; i < got; i++) {
            if (!(f32buf[i] >= -1.0f && f32buf[i] <= 1.0f)) {
                fprintf(stderr, "FAIL：f32 样本 %zu 超出 [-1,1]：%f\n", i, (double)f32buf[i]);
                audio_decoder_free(ctx);
                return 1;
            }
        }
    }

    if (audio_decoder_last_error(ctx) == NULL) {
        fprintf(stderr, "FAIL：last_error 返回 NULL（约定为空串）\n");
        audio_decoder_free(ctx);
        return 1;
    }

    rc = audio_decoder_close(ctx);
    if (rc != AUDIO_DECODER_OK) {
        int bad = fail("close", rc, ctx);
        audio_decoder_free(ctx);
        return bad;
    }
    if (audio_decoder_get_state(ctx) != AUDIO_DECODER_STATE_CLOSED) {
        fprintf(stderr, "FAIL：close 后状态不是 CLOSED\n");
        audio_decoder_free(ctx);
        return 1;
    }

    audio_decoder_free(ctx);
    audio_decoder_free(NULL); /* 约定：NULL 直接返回 */

    printf("C 冒烟通过：%s（%u Hz / %u 声道 / %u 位 / %zu 元素）\n",
           argv[1], rate, (unsigned)ch, (unsigned)bits, elems);
    return 0;
}
