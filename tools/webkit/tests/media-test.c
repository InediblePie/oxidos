/*
 * FFmpeg on rust_os (docs/BROWSER.md): decode a file and say how fast.
 *
 *     media-test FILE              video frames are decoded and converted to BGRA, audio to
 *                                  48 kHz stereo; prints the counts, rates and checksums
 *     media-test --play FILE       also plays the sound on /dev/audio
 */
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavutil/adler32.h>
#include <libavutil/cpu.h>
#include <libswresample/swresample.h>
#include <libswscale/swscale.h>

static double now(void)
{
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

struct stream {
    AVCodecContext* codec;
    int index;
    long frames;
};

static void open_stream(AVFormatContext* format, enum AVMediaType type, struct stream* s)
{
    const AVCodec* codec = NULL;
    s->index = av_find_best_stream(format, type, -1, -1, &codec, 0);
    if (s->index < 0 || !codec)
        return;
    s->codec = avcodec_alloc_context3(codec);
    avcodec_parameters_to_context(s->codec, format->streams[s->index]->codecpar);
    s->codec->thread_count = 0; /* one per processor */
    if (avcodec_open2(s->codec, codec, NULL) < 0) {
        fprintf(stderr, "media-test: cannot open %s\n", codec->name);
        exit(1);
    }
    printf("stream %d %s\n", s->index, codec->name);
}

static struct SwsContext* scaler;
static struct SwrContext* resampler;
static uint8_t* picture;
static double converting;
static unsigned long video_sum = 1, audio_sum = 1;
static long audio_samples;
static int speaker = -1;

static void take_video(const AVFrame* frame)
{
    double start = now();
    if (!picture) {
        picture = malloc((size_t)frame->width * frame->height * 4 + 64);
        scaler = sws_getContext(frame->width, frame->height, frame->format, frame->width, frame->height,
            AV_PIX_FMT_BGRA, SWS_BILINEAR, NULL, NULL, NULL);
        printf("video %dx%d\n", frame->width, frame->height);
    }
    uint8_t* to[4] = { picture };
    int strides[4] = { frame->width * 4 };
    sws_scale(scaler, (const uint8_t* const*)frame->data, frame->linesize, 0, frame->height, to, strides);
    converting += now() - start;
    /* One row in sixteen is enough to notice wrong pictures without timing the checksum. */
    for (int y = 0; y < frame->height; y += 16)
        video_sum = av_adler32_update(video_sum, frame->data[0] + (size_t)y * frame->linesize[0], frame->width);
}

static void take_audio(const AVFrame* frame)
{
    static int16_t out[65536 * 2];
    if (!resampler) {
        AVChannelLayout stereo = AV_CHANNEL_LAYOUT_STEREO;
        swr_alloc_set_opts2(&resampler, &stereo, AV_SAMPLE_FMT_S16, 48000, &frame->ch_layout, frame->format,
            frame->sample_rate, 0, NULL);
        swr_init(resampler);
    }
    uint8_t* to = (uint8_t*)out;
    int n = swr_convert(resampler, &to, 65536, (const uint8_t**)frame->extended_data, frame->nb_samples);
    if (n <= 0)
        return;
    audio_samples += n;
    audio_sum = av_adler32_update(audio_sum, (const uint8_t*)out, (size_t)n * 4);
    if (speaker >= 0 && write(speaker, out, (size_t)n * 4) != (ssize_t)n * 4) {
        perror("media-test: /dev/audio");
        exit(1);
    }
}

static void decode(struct stream* s, const AVPacket* packet, AVFrame* frame, void (*take)(const AVFrame*))
{
    if (!s->codec)
        return;
    if (avcodec_send_packet(s->codec, packet) < 0 && packet)
        return;
    while (!avcodec_receive_frame(s->codec, frame)) {
        s->frames++;
        take(frame);
    }
}

int main(int argc, char** argv)
{
    int play = argc > 1 && !strcmp(argv[1], "--play");
    if (argc != 2 + play) {
        fprintf(stderr, "usage: media-test [--play] FILE\n");
        return 2;
    }
    if (play && (speaker = open("/dev/audio", O_WRONLY)) < 0) {
        perror("media-test: /dev/audio");
        return 1;
    }
    av_log_set_level(AV_LOG_WARNING);
    AVFormatContext* format = NULL;
    if (avformat_open_input(&format, argv[1 + play], NULL, NULL) < 0 || avformat_find_stream_info(format, NULL) < 0) {
        fprintf(stderr, "media-test: cannot read %s\n", argv[1 + play]);
        return 1;
    }
    int flags = av_get_cpu_flags();
    printf("cpus %d, sse2 %d ssse3 %d avx %d avx2 %d\n", av_cpu_count(), !!(flags & AV_CPU_FLAG_SSE2),
        !!(flags & AV_CPU_FLAG_SSSE3), !!(flags & AV_CPU_FLAG_AVX), !!(flags & AV_CPU_FLAG_AVX2));
    struct stream video = { 0 }, audio = { 0 };
    open_stream(format, AVMEDIA_TYPE_VIDEO, &video);
    open_stream(format, AVMEDIA_TYPE_AUDIO, &audio);
    AVPacket* packet = av_packet_alloc();
    AVFrame* frame = av_frame_alloc();
    double start = now();
    while (av_read_frame(format, packet) >= 0) {
        if (packet->stream_index == video.index)
            decode(&video, packet, frame, take_video);
        else if (packet->stream_index == audio.index)
            decode(&audio, packet, frame, take_audio);
        av_packet_unref(packet);
    }
    decode(&video, NULL, frame, take_video);
    decode(&audio, NULL, frame, take_audio);
    double seconds = now() - start;
    if (video.frames)
        printf("video frames %ld in %.2f s = %.1f fps (conversion to BGRA %.2f s), sum %08lx\n",
            video.frames, seconds, video.frames / seconds, converting, video_sum);
    if (audio.frames)
        printf("audio samples %ld, sum %08lx\n", audio_samples, audio_sum);
    return video.frames || audio.frames ? 0 : 1;
}
