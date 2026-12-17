/*
 * 参考侧 PCM 转储：用 FFmpeg 公开 API 把 ADTS 解成交错 f32（小端）。
 * 只调用公开头文件，不依赖 FFmpeg 内部结构，也不含 FFmpeg 源码片段。
 *
 * 用法：decode_ref <in.aac> <out.f32>
 * 输出：木 f32 LE，交错；用于 tools/aacref/compare_pcm.py 与 09 C-30 第 7 项判据。
 */
#include <stdio.h>
#include <stdlib.h>

#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavutil/channel_layout.h>
#include <libavutil/frame.h>

int main(int argc, char **argv)
{
    if (argc < 3) {
        fprintf(stderr, "usage: decode_ref <in.aac> <out.f32>\n");
        return 2;
    }
    AVFormatContext *fmt = NULL;
    if (avformat_open_input(&fmt, argv[1], NULL, NULL) < 0)
        return 1;
    if (avformat_find_stream_info(fmt, NULL) < 0)
        return 1;
    int idx = av_find_best_stream(fmt, AVMEDIA_TYPE_AUDIO, -1, -1, NULL, 0);
    if (idx < 0)
        return 1;
    const AVCodec *codec = avcodec_find_decoder(fmt->streams[idx]->codecpar->codec_id);
    if (!codec)
        return 1;
    AVCodecContext *dec = avcodec_alloc_context3(codec);
    if (!dec)
        return 1;
    if (avcodec_parameters_to_context(dec, fmt->streams[idx]->codecpar) < 0)
        return 1;
    if (avcodec_open2(dec, codec, NULL) < 0)
        return 1;

    FILE *out = fopen(argv[2], "wb");
    if (!out)
        return 1;
    AVPacket *pkt = av_packet_alloc();
    AVFrame *frame = av_frame_alloc();
    long frames = 0;
    while (av_read_frame(fmt, pkt) >= 0) {
        if (pkt->stream_index != idx) {
            av_packet_unref(pkt);
            continue;
        }
        if (avcodec_send_packet(dec, pkt) < 0) {
            av_packet_unref(pkt);
            continue;
        }
        av_packet_unref(pkt);
        while (avcodec_receive_frame(dec, frame) >= 0) {
            int nch = frame->ch_layout.nb_channels;
            for (int i = 0; i < frame->nb_samples; i++) {
                for (int c = 0; c < nch; c++) {
                    float v = ((const float *)frame->data[c])[i];
                    fwrite(&v, sizeof(v), 1, out);
                }
            }
            frames++;
        }
    }
    av_frame_free(&frame);
    av_packet_free(&pkt);
    fclose(out);
    avcodec_free_context(&dec);
    avformat_close_input(&fmt);
    fprintf(stderr, "%ld frames\n", frames);
    return 0;
}
