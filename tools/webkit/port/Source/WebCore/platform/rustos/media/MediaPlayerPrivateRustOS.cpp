/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 */

#include "config.h"
#include "MediaPlayerPrivateRustOS.h"

#if ENABLE(MEDIA_SOURCE)

#include "GraphicsContext.h"
#include "MediaPlayer.h"
#include "MediaSourcePrivateClient.h"
#include "MediaSourcePrivateRustOS.h"
#include "NativeImage.h"
#include "VideoPlaybackQualityMetrics.h"
#include <cairo.h>
#include <wtf/MainThread.h>
#include <wtf/TZoneMallocInlines.h>
#include <wtf/text/StringToIntegerConversion.h>

extern "C" {
#include <libswscale/swscale.h>
}

namespace WebCore {

WTF_MAKE_TZONE_ALLOCATED_IMPL(MediaPlayerPrivateRustOS);

// A picture is converted no larger than this; Cairo stretches it further if asked to.
static constexpr int maximumWidth = 1920;
static constexpr int maximumHeight = 1080;

// Whether BROWSER_MEDIA_STATS asks for a record of what happens.
static bool mediaLog()
{
    static const bool wanted = getenv("BROWSER_MEDIA_STATS");
    return wanted;
}

class MediaPlayerFactoryRustOS final : public MediaPlayerFactory {
    WTF_MAKE_TZONE_ALLOCATED_INLINE(MediaPlayerFactoryRustOS);
    WTF_OVERRIDE_DELETE_FOR_CHECKED_PTR(MediaPlayerFactoryRustOS);
private:
    MediaPlayerEnums::MediaEngineIdentifier identifier() const final { return MediaPlayerEnums::MediaEngineIdentifier::GStreamerMSE; }
    Ref<MediaPlayerPrivateInterface> createMediaEnginePlayer(MediaPlayer& player) const final { return adoptRef(*new MediaPlayerPrivateRustOS(player)); }
    void getSupportedTypes(HashSet<String>& types) const final { MediaPlayerPrivateRustOS::getSupportedTypes(types); }
    MediaPlayer::SupportsType supportsTypeAndCodecs(const MediaEngineSupportParameters& parameters) const final { return MediaPlayerPrivateRustOS::supportsType(parameters); }
};

void MediaPlayerPrivateRustOS::registerMediaEngine(MediaEngineRegistrar registrar)
{
    registrar(makeUnique<MediaPlayerFactoryRustOS>());
}

void MediaPlayerPrivateRustOS::getSupportedTypes(HashSet<String>& types)
{
    types = HashSet<String> { "video/mp4"_s, "audio/mp4"_s, "video/webm"_s, "audio/webm"_s };
}

// The codecs that FFmpeg was built with (tools/webkit/build-ffmpeg.sh), by their names in a
// "codecs" parameter.
static bool isSupportedCodec(StringView codec)
{
    for (auto prefix : { "avc1"_s, "avc3"_s, "mp4a.40"_s, "vp09"_s }) {
        if (codec.startsWith(prefix))
            return true;
    }
    for (auto name : { "vp8"_s, "vp8.0"_s, "vp9"_s, "vp9.0"_s, "opus"_s, "vorbis"_s, "flac"_s, "mp4a.67"_s, "mp4a.69"_s, "mp4a.6B"_s }) {
        if (equalIgnoringASCIICase(codec, name))
            return true;
    }
    return false;
}

MediaPlayer::SupportsType MediaPlayerPrivateRustOS::supportsType(const MediaEngineSupportParameters& parameters)
{
    // Only what a page feeds in itself: there is no loading of a file from an address yet.
    if (parameters.platformType != PlatformMediaDecodingType::MediaSource)
        return MediaPlayer::SupportsType::IsNotSupported;
    HashSet<String> containers;
    getSupportedTypes(containers);
    auto container = parameters.type.containerType().convertToASCIILowercase();
    if (container.isEmpty() || !containers.contains(container))
        return MediaPlayer::SupportsType::IsNotSupported;

    // Sites ask with a size to find out how good a stream to send. Pictures are decoded and drawn
    // by the processor: say no to more than 1080p at 60.
    auto number = [&](ASCIILiteral name) { return parseInteger<int>(parameters.type.parameter(name)).value_or(0); };
    if (number("width"_s) > maximumWidth || number("height"_s) > maximumHeight || number("framerate"_s) > 60)
        return MediaPlayer::SupportsType::IsNotSupported;

    auto codecs = parameters.type.parameter(ContentType::codecsParameter());
    if (codecs.isEmpty())
        return MediaPlayer::SupportsType::MayBeSupported;
    for (auto codec : StringView(codecs).split(',')) {
        if (!isSupportedCodec(codec.trim(isASCIIWhitespace<char16_t>)))
            return MediaPlayer::SupportsType::IsNotSupported;
    }
    return MediaPlayer::SupportsType::IsSupported;
}

MediaPlayerPrivateRustOS::MediaPlayerPrivateRustOS(MediaPlayer& player)
    : m_player(player)
    , m_audio(m_clock)
    , m_timer(RunLoop::mainSingleton(), "MediaPlayerPrivateRustOS::Tick"_s, this, &MediaPlayerPrivateRustOS::tick)
{
}

MediaPlayerPrivateRustOS::~MediaPlayerPrivateRustOS()
{
    if (m_converter.joinable()) {
        {
            std::lock_guard lock(m_requestLock);
            m_quit = true;
        }
        m_requestWake.notify_all();
        m_converter.join();
    }
    if (mediaLog() && m_statistics.since)
        fprintf(stderr, "media: player gone at %.3f\n", m_clock.now());
    sws_freeContext(m_scaler);
}

void MediaPlayerPrivateRustOS::load(const String&)
{
    m_networkState = MediaPlayer::NetworkState::FormatError;
    if (RefPtr player = m_player.get())
        player->networkStateChanged();
}

void MediaPlayerPrivateRustOS::load(const URL&, const LoadOptions&, MediaSourcePrivateClient& client)
{
    if (RefPtr existing = downcast<MediaSourcePrivateRustOS>(client.mediaSourcePrivate())) {
        existing->setPlayer(this);
        m_mediaSource = WTF::move(existing);
        client.reOpen();
    } else
        m_mediaSource = MediaSourcePrivateRustOS::create(*this, client);
    updateTimer();
}

void MediaPlayerPrivateRustOS::cancelLoad()
{
    m_timer.stop();
    pause();
}

void MediaPlayerPrivateRustOS::updateTimer()
{
    // Often while the picture may change; now and then to feed the decoders while it may not.
    auto interval = m_playing || m_seeking ? 8_ms : 40_ms;
    if (m_timer.isActive() && m_timerInterval == interval)
        return;
    m_timerInterval = interval;
    m_timer.startRepeating(interval);
}

void MediaPlayerPrivateRustOS::play()
{
    if (m_playing)
        return;
    m_playing = true;
    m_ended = false;
    m_clock.setPlaying(true);
    m_audio.setPlaying(true);
    updateTimer();
}

void MediaPlayerPrivateRustOS::pause()
{
    if (!m_playing)
        return;
    m_playing = false;
    m_audio.setPlaying(false);
    m_clock.setPlaying(false);
    updateTimer();
}

void MediaPlayerPrivateRustOS::reportStatistics()
{
    if (!mediaLog())
        return;
    auto now = MonotonicTime::now();
    Seconds period = now - m_statistics.since;
    if (period < 5_s)
        return;
    if (m_seeking && m_mediaSource)
        fprintf(stderr, "media: waiting to seek to %.3f; buffered %s\n", m_seeking->time.toDouble(), m_mediaSource->buffered().toString().utf8().data());
    unsigned decoded = m_video.decodedFrames();
    unsigned dropped = m_video.droppedFrames();
    if (m_statistics.since) {
        auto size = naturalSize();
        fprintf(stderr, "media: %dx%d shown at %dx%d, %.1f s, per second %.1f decoded %.1f dropped %.1f painted, %.1f ms a conversion (%u of %u on the GPU), %.1f ms a draw, %.2f s queued; %s\n",
            static_cast<int>(size.width()), static_cast<int>(size.height()), m_pictureSize.width(), m_pictureSize.height(), m_clock.now(),
            (decoded - m_statistics.decoded) / period.value(), (dropped - m_statistics.dropped) / period.value(), m_statistics.paints / period.value(),
            m_statistics.conversions ? m_statistics.converting.milliseconds() / m_statistics.conversions : 0.0, m_statistics.accelerated, m_statistics.conversions,
            m_statistics.paints ? m_statistics.drawing.milliseconds() / m_statistics.paints : 0.0, m_video.queuedSeconds(), m_video.describe(m_clock.now()).c_str());
    }
    m_statistics = { now, decoded, dropped };
}

void MediaPlayerPrivateRustOS::tick()
{
    RefPtr mediaSource = m_mediaSource;
    if (!mediaSource)
        return;
    double now = m_clock.now();
    double end = duration().toDouble();

    if (m_playing && !m_seeking) {
        bool atEnd = mediaSource->isEnded() && std::isfinite(end) && now >= end;
        // Without data for this place the clock waits for it.
        m_clock.setStalled(!atEnd && !mediaSource->isEnded() && !mediaSource->hasFutureTime(MediaTime::createWithDouble(now), MediaTime::zeroTime()));
        if (atEnd && !m_ended) {
            m_ended = true;
            m_clock.setStalled(true);
            m_clock.seek(end);
            if (RefPtr player = m_player.get())
                player->timeChanged();
        }
    }

    if (m_video.advance(now)) {
        if (RefPtr player = m_player.get()) {
            if (!m_shownFirstFrame) {
                m_shownFirstFrame = true;
                player->firstVideoFrameAvailable();
                player->sizeChanged();
            }
            if (!requestConversion())
                player->repaint();
        }
    }
    mediaSource->feed();
    reportStatistics();
}

MediaTime MediaPlayerPrivateRustOS::currentTime() const
{
    if (m_seeking)
        return m_seeking->time;
    auto time = MediaTime::createWithDouble(std::max(0.0, m_clock.now()), 1000000);
    auto total = duration();
    return total.isValid() && total > MediaTime::zeroTime() ? std::min(time, total) : time;
}

MediaTime MediaPlayerPrivateRustOS::duration() const
{
    RefPtr mediaSource = m_mediaSource;
    return mediaSource ? mediaSource->duration() : MediaTime::zeroTime();
}

bool MediaPlayerPrivateRustOS::timeIsProgressing() const
{
    if (!m_playing || m_seeking || m_ended)
        return false;
    RefPtr mediaSource = m_mediaSource;
    return mediaSource && mediaSource->hasFutureTime(currentTime(), MediaTime::zeroTime());
}

Ref<MediaTimePromise> MediaPlayerPrivateRustOS::seekToTarget(const SeekTarget& target)
{
    m_seeking = target;
    m_ended = false;
    m_clock.setStalled(true);
    m_seekPromise.emplace(PlatformMediaError::Cancelled);
    Ref<MediaTimePromise> promise = *m_seekPromise;
    updateTimer();

    if (mediaLog())
        fprintf(stderr, "media: seek from %.3f to %.3f\n", m_clock.now(), target.time.toDouble());
    RefPtr mediaSource = m_mediaSource;
    mediaSource->waitForTarget(target)->whenSettled(RunLoop::currentSingleton(), [weakThis = WeakPtr { *this }](auto&& result) {
        RefPtr protectedThis = weakThis.get();
        if (!protectedThis)
            return;
        if (mediaLog())
            fprintf(stderr, "media: seek: %s\n", result ? "the data is there" : "given up");
        if (!result) {
            if (auto seekPromise = std::exchange(protectedThis->m_seekPromise, std::nullopt))
                seekPromise->reject(result.error());
            return;
        }
        auto time = *result;
        // Set before the source buffers hand over the samples from there: they are told where
        // to start by the clock.
        // The audio is flushed first: until then it moves the clock.
        protectedThis->m_audio.flush(time.toDouble());
        protectedThis->m_video.flush();
        protectedThis->m_clock.seek(time.toDouble());
        RefPtr mediaSource = protectedThis->m_mediaSource;
        mediaSource->reenqueueMediaForTime(time)->whenSettled(RunLoop::currentSingleton(), [weakThis, time](auto&& result) {
            RefPtr protectedThis = weakThis.get();
            if (mediaLog())
                fprintf(stderr, "media: seek: %s\n", result ? "done" : "the samples were not queued");
            if (!protectedThis || !result)
                return;
            protectedThis->m_seeking.reset();
            protectedThis->m_clock.setStalled(false);
            if (auto seekPromise = std::exchange(protectedThis->m_seekPromise, std::nullopt))
                seekPromise->resolve(time);
        });
    });
    return promise;
}

MediaPlayer::ReadyState MediaPlayerPrivateRustOS::readyState() const
{
    RefPtr mediaSource = m_mediaSource;
    return mediaSource ? mediaSource->mediaPlayerReadyState() : MediaPlayer::ReadyState::HaveNothing;
}

void MediaPlayerPrivateRustOS::readyStateFromMediaSourceChanged()
{
    if (RefPtr player = m_player.get())
        player->readyStateChanged();
    updateTimer();
}

void MediaPlayerPrivateRustOS::characteristicsFromMediaSourceChanged()
{
    if (RefPtr player = m_player.get())
        player->characteristicChanged();
}

void MediaPlayerPrivateRustOS::notifyActiveSourceBuffersChanged()
{
    if (RefPtr player = m_player.get())
        player->activeSourceBuffersChanged();
}

void MediaPlayerPrivateRustOS::durationChanged()
{
    if (RefPtr player = m_player.get())
        player->durationChanged();
}

void MediaPlayerPrivateRustOS::mediaSourceHasRetrievedAllData()
{
    m_networkState = MediaPlayer::NetworkState::Loaded;
    if (RefPtr player = m_player.get())
        player->networkStateChanged();
}

bool MediaPlayerPrivateRustOS::didLoadingProgress() const
{
    RefPtr mediaSource = m_mediaSource;
    unsigned appended = mediaSource ? mediaSource->appendCount() : 0;
    return std::exchange(m_progressSeen, appended) != appended;
}

FloatSize MediaPlayerPrivateRustOS::naturalSize() const
{
    RefPtr mediaSource = m_mediaSource;
    return mediaSource ? mediaSource->videoSize() : FloatSize();
}

bool MediaPlayerPrivateRustOS::hasVideo() const
{
    RefPtr mediaSource = m_mediaSource;
    return mediaSource && mediaSource->hasVideo();
}

bool MediaPlayerPrivateRustOS::hasAudio() const
{
    RefPtr mediaSource = m_mediaSource;
    return mediaSource && mediaSource->hasAudio();
}

void MediaPlayerPrivateRustOS::setRateDouble(double rate)
{
    if (rate <= 0)
        return;
    m_rate = rate;
    m_clock.setRate(rate);
    m_audio.setRate(rate);
    if (RefPtr player = m_player.get())
        player->rateChanged();
}

void MediaPlayerPrivateRustOS::setVolume(float volume) { m_audio.setVolume(volume); }
void MediaPlayerPrivateRustOS::setMuted(bool muted) { m_audio.setMuted(muted); }

RefPtr<NativeImage> MediaPlayerPrivateRustOS::picture(int width, int height) const
{
    IntSize size { std::clamp(width, 1, maximumWidth), std::clamp(height, 1, maximumHeight) };
    {
        std::lock_guard lock(m_pictureLock);
        m_wanted = size;
        // Taken as it is even if a newer frame is being converted: it is on its way.
        if (m_picture && m_pictureSize == size)
            return m_picture;
    }
    return convert(size, true);
}

bool MediaPlayerPrivateRustOS::requestConversion()
{
    {
        std::lock_guard lock(m_pictureLock);
        if (!m_picture || m_wanted.isEmpty())
            return false;
    }
    if (!m_converter.joinable())
        m_converter = std::thread([this] { converterRun(); });
    {
        std::lock_guard lock(m_requestLock);
        m_requested = true;
    }
    m_requestWake.notify_one();
    return true;
}

void MediaPlayerPrivateRustOS::converterRun()
{
    std::unique_lock lock(m_requestLock);
    for (;;) {
        m_requestWake.wait(lock, [this] { return m_quit || m_requested; });
        if (m_quit)
            return;
        m_requested = false;
        lock.unlock();
        IntSize size;
        {
            std::lock_guard pictureLock(m_pictureLock);
            size = m_wanted;
        }
        convert(size, true);
        callOnMainThread([player = m_player] {
            if (RefPtr strong = player.get())
                strong->repaint();
        });
        lock.lock();
    }
}

RefPtr<NativeImage> MediaPlayerPrivateRustOS::convert(const IntSize& size, bool keep) const
{
    std::lock_guard convertLock(m_convertLock);
    AVFrame* frame = m_video.currentFrame();
    if (!frame)
        return nullptr;

    auto converting = MonotonicTime::now();
    // High definition video that does not say otherwise uses the BT.709 colours.
    bool bt709 = frame->colorspace == AVCOL_SPC_BT709 || (frame->colorspace == AVCOL_SPC_UNSPECIFIED && frame->height >= 720);
    // The graphics processor does it where it can; the processor and FFmpeg elsewhere.
    auto surface = adoptRef(m_gpuVideo.convert(frame, size.width(), size.height(), bt709));
    bool converted = !!surface;
    if (!converted) {
        surface = adoptRef(cairo_image_surface_create(CAIRO_FORMAT_RGB24, size.width(), size.height()));
        if (cairo_surface_status(surface.get()) != CAIRO_STATUS_SUCCESS) {
            av_frame_free(&frame);
            return nullptr;
        }
        m_scaler = sws_getCachedContext(m_scaler, frame->width, frame->height, static_cast<AVPixelFormat>(frame->format),
            size.width(), size.height(), AV_PIX_FMT_BGRA, SWS_FAST_BILINEAR, nullptr, nullptr, nullptr);
        if (m_scaler) {
            sws_setColorspaceDetails(m_scaler, sws_getCoefficients(bt709 ? SWS_CS_ITU709 : SWS_CS_ITU601),
                frame->color_range == AVCOL_RANGE_JPEG, sws_getCoefficients(SWS_CS_DEFAULT), 1, 0, 1 << 16, 1 << 16);
            uint8_t* to[4] = { cairo_image_surface_get_data(surface.get()) };
            int strides[4] = { cairo_image_surface_get_stride(surface.get()) };
            sws_scale(m_scaler, frame->data, frame->linesize, 0, frame->height, to, strides);
            cairo_surface_mark_dirty(surface.get());
        }
    }
    av_frame_free(&frame);

    auto picture = NativeImage::create(WTF::move(surface));
    std::lock_guard lock(m_pictureLock);
    ++m_statistics.conversions;
    if (converted)
        ++m_statistics.accelerated;
    m_statistics.converting += MonotonicTime::now() - converting;
    if (keep) {
        m_picture = picture;
        m_pictureSize = size;
    }
    return picture;
}

void MediaPlayerPrivateRustOS::paint(GraphicsContext& context, const FloatRect& rect)
{
    if (context.paintingDisabled())
        return;
    // Converted to the size it has on the screen, so that FFmpeg does the stretching.
    auto device = context.getCTM().mapRect(rect).size();
    auto image = picture(std::lround(device.width()), std::lround(device.height()));
    if (!image) {
        context.fillRect(rect, Color::black);
        return;
    }
    auto drawing = MonotonicTime::now();
    context.drawNativeImage(*image, rect, FloatRect { { }, m_pictureSize });
    m_statistics.drawing += MonotonicTime::now() - drawing;
    ++m_statistics.paints;
}

RefPtr<NativeImage> MediaPlayerPrivateRustOS::nativeImageForCurrentTime()
{
    auto size = naturalSize();
    // For a canvas or an image: not the size on the screen, so not what painting reuses.
    return convert({ std::clamp(static_cast<int>(size.width()), 1, maximumWidth), std::clamp(static_cast<int>(size.height()), 1, maximumHeight) }, false);
}

bool MediaPlayerPrivateRustOS::hasAvailableVideoFrame() const
{
    return m_video.serial();
}

std::optional<VideoPlaybackQualityMetrics> MediaPlayerPrivateRustOS::videoPlaybackQualityMetrics()
{
    return VideoPlaybackQualityMetrics { m_video.decodedFrames(), m_video.droppedFrames(), 0, 0, 0 };
}

} // namespace WebCore

#endif // ENABLE(MEDIA_SOURCE)
