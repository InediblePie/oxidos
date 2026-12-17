/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 *
 * Video and audio elements: Media Source Extensions on FFmpeg (media/engine).
 */

#pragma once

#if ENABLE(MEDIA_SOURCE)

#include "MediaPlayerPrivate.h"
#include "engine/GpuVideo.h"
#include "engine/Playback.h"
#include <condition_variable>
#include <mutex>
#include <thread>
#include <wtf/MediaTime.h>
#include <wtf/NativePromise.h>
#include <wtf/RefCounted.h>
#include <wtf/RunLoop.h>
#include <wtf/TZoneMalloc.h>
#include <wtf/WeakPtr.h>

struct SwsContext;

namespace WebCore {

class MediaSourcePrivateRustOS;

class MediaPlayerPrivateRustOS final
    : public MediaPlayerPrivateInterface
    , public RefCounted<MediaPlayerPrivateRustOS>
    , public CanMakeWeakPtr<MediaPlayerPrivateRustOS> {
    WTF_MAKE_TZONE_ALLOCATED(MediaPlayerPrivateRustOS);
public:
    void ref() const final { RefCounted::ref(); }
    void deref() const final { RefCounted::deref(); }

    explicit MediaPlayerPrivateRustOS(MediaPlayer&);
    virtual ~MediaPlayerPrivateRustOS();

    static void registerMediaEngine(MediaEngineRegistrar);
    static void getSupportedTypes(HashSet<String>&);
    static MediaPlayer::SupportsType supportsType(const MediaEngineSupportParameters&);

    // There is no GStreamer in this port: its values stand for this player.
    constexpr MediaPlayerType mediaPlayerType() const final { return MediaPlayerType::GStreamerMSE; }

    RustOSMedia::VideoPipeline& video() { return m_video; }
    RustOSMedia::AudioPipeline& audio() { return m_audio; }
    double position() { return m_clock.now(); }
    // Where playback is to start over from.
    void flushAudio() { m_audio.flush(m_clock.now()); }

    void durationChanged();
    void notifyActiveSourceBuffersChanged() final;

private:
    void load(const String&) final;
    void load(const URL&, const LoadOptions&, MediaSourcePrivateClient&) final;
    void cancelLoad() final;
    void play() final;
    void pause() final;
    bool paused() const final { return !m_playing; }
    FloatSize naturalSize() const final;
    bool hasVideo() const final;
    bool hasAudio() const final;
    void setPageIsVisible(bool) final { }
    MediaTime currentTime() const final;
    MediaTime duration() const final;
    MediaTime maxTimeSeekable() const final { return duration(); }
    bool timeIsProgressing() const final;
    Ref<MediaTimePromise> seekToTarget(const SeekTarget&) final;
    MediaPlayer::NetworkState networkState() const final { return m_networkState; }
    MediaPlayer::ReadyState readyState() const final;
    void readyStateFromMediaSourceChanged() final;
    void characteristicsFromMediaSourceChanged() final;
    void mediaSourceHasRetrievedAllData() final;
    const PlatformTimeRanges& buffered() const final { return PlatformTimeRanges::emptyRanges(); }
    bool didLoadingProgress() const final;
    void setRateDouble(double) final;
    double rate() const final { return m_rate; }
    void setVolume(float) final;
    void setMuted(bool) final;
    void setPresentationSize(const IntSize&) final { }
    void paint(GraphicsContext&, const FloatRect&) final;
    DestinationColorSpace colorSpace() final { return DestinationColorSpace::SRGB(); }
    RefPtr<NativeImage> nativeImageForCurrentTime() final;
    bool hasAvailableVideoFrame() const final;
    unsigned decodedFrameCount() const final { return m_video.decodedFrames(); }
    unsigned droppedFrameCount() const final { return m_video.droppedFrames(); }
    unsigned audioDecodedByteCount() const final { return m_audio.decodedBytes(); }
    std::optional<VideoPlaybackQualityMetrics> videoPlaybackQualityMetrics() final;
    String engineDescription() const final { return "rust_os (FFmpeg)"_s; }
    bool supportsFullscreen() const final { return false; }

    void tick();
    void updateTimer();
    // The picture for painting at `width` by `height`: the last one converted at that size
    // (the converter thread keeps it up to date), else one converted now.
    RefPtr<NativeImage> picture(int width, int height) const;
    // The current frame at that size; one conversion at a time. `keep` makes it the picture that
    // `picture` hands out.
    RefPtr<NativeImage> convert(const IntSize&, bool keep) const;
    // Has the converter thread make a picture of the newest frame, at the size last painted, and
    // repaint when it is done. False if nothing has been painted yet, so that there is no size.
    bool requestConversion();
    void converterRun();

    ThreadSafeWeakPtr<MediaPlayer> m_player;
    RefPtr<MediaSourcePrivateRustOS> m_mediaSource;

    mutable RustOSMedia::Clock m_clock;
    mutable RustOSMedia::VideoPipeline m_video;
    mutable RustOSMedia::AudioPipeline m_audio;

    RunLoop::Timer m_timer;
    Seconds m_timerInterval;
    std::optional<SeekTarget> m_seeking;
    std::optional<MediaTimePromise::AutoRejectProducer> m_seekPromise;
    MediaPlayer::NetworkState m_networkState { MediaPlayer::NetworkState::Empty };
    double m_rate { 1 };
    bool m_playing { false };
    bool m_ended { false };
    bool m_shownFirstFrame { false };

    // Converting a picture to the colours and size on the screen takes a few milliseconds a
    // frame at 1080p: that must not be the thread that paints.
    mutable std::mutex m_convertLock; // GpuVideo and swscale state
    mutable std::mutex m_pictureLock; // m_picture, m_pictureSize and the statistics' counters
    mutable RustOSMedia::GpuVideo m_gpuVideo;
    mutable SwsContext* m_scaler { nullptr };
    mutable RefPtr<NativeImage> m_picture;
    mutable IntSize m_pictureSize;
    // The size last painted at, for the converter thread.
    mutable IntSize m_wanted;
    std::mutex m_requestLock;
    std::condition_variable m_requestWake;
    bool m_requested { false };
    bool m_quit { false };
    std::thread m_converter;
    mutable unsigned m_progressSeen { 0 };

    // With BROWSER_MEDIA_STATS=1, a line to the console every five seconds (docs/BROWSER.md).
    void reportStatistics();
    struct Statistics {
        MonotonicTime since;
        unsigned decoded { 0 };
        unsigned dropped { 0 };
        unsigned paints { 0 };
        unsigned conversions { 0 };
        unsigned accelerated { 0 };
        Seconds converting;
        Seconds drawing;
    };
    mutable Statistics m_statistics;
};

} // namespace WebCore

SPECIALIZE_TYPE_TRAITS_BEGIN(WebCore::MediaPlayerPrivateRustOS)
static bool isType(const WebCore::MediaPlayerPrivateInterface& player) { return player.mediaPlayerType() == WebCore::MediaPlayerType::GStreamerMSE; }
SPECIALIZE_TYPE_TRAITS_END()

#endif // ENABLE(MEDIA_SOURCE)
