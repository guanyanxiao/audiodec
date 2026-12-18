/* minimp3 参考解码器（C-41 双口径对拍用，不入交付物）。
 *
 *   mp3ref raw  <in.mp3> <out.f32>   mp3dec_decode_frame 裸循环：不跳索引帧、不做 gapless
 *   mp3ref ex   <in.mp3> <out.f32>   mp3dec_load 高层 API：跳 Xing/Info 帧 + 按 LAME 扩展裁 gapless
 *   mp3ref info <in.mp3>             spf/delay/padding/声道，供对拍脚本算切片边界
 */
#define MINIMP3_IMPLEMENTATION
#define MINIMP3_FLOAT_OUTPUT
#include "minimp3_ex.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static unsigned char *read_file(const char *path, size_t *size)
{
    FILE *f = fopen(path, "rb");
    if (!f) return NULL;
    if (fseek(f, 0, SEEK_END)) { fclose(f); return NULL; }
    long sz = ftell(f);
    if (sz < 0 || fseek(f, 0, SEEK_SET)) { fclose(f); return NULL; }
    unsigned char *buf = malloc((size_t)sz);
    if (!buf || fread(buf, 1, (size_t)sz, f) != (size_t)sz) { free(buf); fclose(f); return NULL; }
    fclose(f);
    *size = (size_t)sz;
    return buf;
}

static int write_f32(const char *path, const float *data, size_t n)
{
    FILE *f = fopen(path, "wb");
    if (!f) return 1;
    size_t wr = fwrite(data, sizeof(float), n, f);
    fclose(f);
    return wr == n ? 0 : 1;
}

static int mode_raw(const char *in, const char *out)
{
    size_t size = 0;
    unsigned char *buf = read_file(in, &size);
    if (!buf) { fprintf(stderr, "raw: 读不到 %s\n", in); return 1; }

    const unsigned char *p = buf;
    size_t left = size;
    mp3dec_skip_id3(&p, &left);

    mp3dec_t dec;
    mp3dec_init(&dec);
    mp3dec_frame_info_t info;
    memset(&info, 0, sizeof info);
    float pcm[MINIMP3_MAX_SAMPLES_PER_FRAME];
    /* 逐帧追加，避免再算一次长度 */
    size_t cap = size * 8 + 4096, n = 0;
    float *all = malloc(cap * sizeof(float));
    while (all && left > 0)
    {
        int s = mp3dec_decode_frame(&dec, p, (int)left, pcm, &info);
        if (!info.frame_bytes) break;
        size_t elems = (size_t)s * (size_t)info.channels;
        if (n + elems > cap) break;
        memcpy(all + n, pcm, elems * sizeof(float));
        n += elems;
        p += info.frame_bytes;
        left -= (size_t)info.frame_bytes;
    }
    free(buf);
    if (!all) return 1;
    int rc = write_f32(out, all, n);
    free(all);
    return rc;
}

static int mode_ex(const char *in, const char *out)
{
    mp3dec_t dec;
    mp3dec_file_info_t fi;
    memset(&fi, 0, sizeof fi);
    if (mp3dec_load(&dec, in, &fi, NULL, NULL)) { fprintf(stderr, "ex: 解码失败 %s\n", in); return 1; }
    int rc = write_f32(out, fi.buffer, fi.samples);
    free(fi.buffer);
    return rc;
}

static int mode_info(const char *in)
{
    size_t size = 0;
    unsigned char *buf = read_file(in, &size);
    if (!buf) return 1;
    const unsigned char *p = buf;
    size_t left = size;
    mp3dec_skip_id3(&p, &left);

    mp3dec_t dec;
    mp3dec_init(&dec);
    mp3dec_frame_info_t info;
    memset(&info, 0, sizeof info);
    float pcm[MINIMP3_MAX_SAMPLES_PER_FRAME];
    int s = mp3dec_decode_frame(&dec, p, (int)left, pcm, &info);
    uint32_t frames = 0;
    int delay = 0, padding = 0;
    int has_tag = info.frame_bytes > 0
                      ? mp3dec_check_vbrtag(p, info.frame_bytes, &frames, &delay, &padding)
                      : 0;
    /* spf 由单帧样点数给出（索引帧解出的就是 spf 个样点）。 */
    printf("%d\t%d\t%d\t%d\t%d\t%d\n", s, info.channels, frames, delay, padding, has_tag > 0);
    free(buf);
    return s > 0 ? 0 : 1;
}

int main(int argc, char **argv)
{
    if (argc < 3) { fprintf(stderr, "usage: mp3ref raw|ex|info <in.mp3> [out.f32]\n"); return 2; }
    if (!strcmp(argv[1], "info")) return mode_info(argv[2]);
    if (argc < 4) { fprintf(stderr, "usage: mp3ref raw|ex|info <in.mp3> [out.f32]\n"); return 2; }
    if (!strcmp(argv[1], "raw")) return mode_raw(argv[2], argv[3]);
    if (!strcmp(argv[1], "ex")) return mode_ex(argv[2], argv[3]);
    fprintf(stderr, "未知模式 %s\n", argv[1]);
    return 2;
}
