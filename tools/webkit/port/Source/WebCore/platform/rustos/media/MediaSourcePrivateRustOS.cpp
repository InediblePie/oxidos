/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 */

#include "config.h"
#include "MediaSourcePrivateRustOS.h"

#if ENABLE(MEDIA_SOURCE)

#include "AudioTrackPrivate.h"
#include "ContentType.h"
#include "Logging.h"
#include "MediaDescription.h"
#include "MediaPlayer.h"
#include "MediaSample.h"
#include "MediaSourcePrivateClient.h"
#include "PlatformMediaError.h"
#include "SharedBuffer.h"
#include "SourceBufferPrivateClient.h"
#include "VideoTrackPrivate.h"
#include <wtf/TZoneMallocInlines.h>

namespace WebCore {

// Seconds of compressed media the decoders are given ahead of playing.
static constexpr double queueSeconds = 1;

namespace {

class MediaSampleRustOS final : public MediaSample {
public:
    static Ref<MediaSampleRustOS> create(RustOSMedia::Packet&& packet) { return adoptRef(*new MediaSampleRustOS(WTF::move(packet))); }

    // The packet with the times as they are now: a source buffer moves samples about.
    RustOSMedia::Packet packet() const
    {
        RustOSMedia::Packet result = m_packet;
        auto micro = [](const MediaTime& time) { return static_cast<int64_t>(std::llround(time.toDouble() * 1e6)); };
        result.presentationTime = micro(m_presentationTime);
        result.decodeTime = micro(m_decodeTime);
        result.duration = micro(m_duration);
        result.timeScale = 1000000;
        // A copy of the description of the data, which itself is shared.
        result.data = std::shared_ptr<AVPacket>(av_packet_clone(m_packet.data.get()), [](AVPacket* p) { av_packet_free(&p); });
        if (result.data) {
            result.data->pts = result.presentationTime;
            result.data->dts = result.decodeTime;
            result.data->duration = result.duration;
        }
        return result;
    }

    bool shown() const { return !m_nonDisplaying; }

    MediaTime presentationTime() const final { return m_presentationTime; }
    MediaTime decodeTime() const final { return m_decodeTime; }
    MediaTime duration() const final { return m_duration; }
    TrackID trackID() const final { return m_packet.track; }
    size_t sizeInBytes() const final { return m_packet.data->size + sizeof(*this); }
    FloatSize presentationSize() const final
    {
        auto* parameters = m_packet.config->parameters;
        return m_packet.isVideo ? FloatSize(parameters->width, parameters->height) : FloatSize();
    }
    void offsetTimestampsBy(const MediaTime& offset) final
    {
        m_presentationTime += offset;
        m_decodeTime += offset;
    }
    void setTimestamps(const MediaTime& presentation, const MediaTime& decode) final
    {
        m_presentationTime = presentation;
        m_decodeTime = decode;
    }
    Ref<MediaSample> createNonDisplayingCopy() const final
    {
        auto copy = adoptRef(*new MediaSampleRustOS(*this));
        copy->m_nonDisplaying = true;
        return copy;
    }
    Ref<MediaSample> createCopyWithAdjustedStartTime(const MediaTime& offset) const final
    {
        auto clamped = std::max(MediaTime::zeroTime(), std::min(offset, m_duration));
        auto copy = adoptRef(*new MediaSampleRustOS(*this));
        copy->m_presentationTime += clamped;
        copy->m_decodeTime += clamped;
        copy->m_duration = m_duration - clamped;
        return copy;
    }
    SampleFlags flags() const final
    {
        unsigned flags = None;
        if (m_packet.isSync)
            flags |= IsSync;
        if (m_nonDisplaying)
            flags |= IsNonDisplaying;
        return static_cast<SampleFlags>(flags);
    }
    // Only this file's source buffer is given these samples, and it knows their class.
    PlatformSample platformSample() const final { return PlatformSample { static_cast<const MockSampleBox*>(nullptr) }; }
    Type type() const final { return Type::None; }

private:
    explicit MediaSampleRustOS(RustOSMedia::Packet&& packet)
        : m_packet(WTF::move(packet))
        , m_presentationTime(m_packet.presentationTime, m_packet.timeScale)
        , m_decodeTime(m_packet.decodeTime, m_packet.timeScale)
        , m_duration(m_packet.duration, m_packet.timeScale)
    {
    }
    MediaSampleRustOS(const MediaSampleRustOS& other)
        : m_packet(other.m_packet)
        , m_presentationTime(other.m_presentationTime)
        , m_decodeTime(other.m_decodeTime)
        , m_duration(other.m_duration)
        , m_nonDisplaying(other.m_nonDisplaying)
    {
    }

    RustOSMedia::Packet m_packet;
    MediaTime m_presentationTime;
    MediaTime m_decodeTime;
    MediaTime m_duration;
    bool m_nonDisplaying { false };
};

class MediaDescriptionRustOS final : public MediaDescription {
public:
    static Ref<MediaDescriptionRustOS> create(const RustOSMedia::Track& track) { return adoptRef(*new MediaDescriptionRustOS(track)); }
    bool isVideo() const final { return m_isVideo; }
    bool isAudio() const final { return !m_isVideo; }
    bool isText() const final { return false; }

private:
    explicit MediaDescriptionRustOS(const RustOSMedia::Track& track)
        : MediaDescription(String::fromUTF8(track.codec.c_str()))
        , m_isVideo(track.isVideo)
    {
    }
    const bool m_isVideo;
};

class VideoTrackPrivateRustOS final : public VideoTrackPrivate {
    WTF_MAKE_TZONE_ALLOCATED_INLINE(VideoTrackPrivateRustOS);
public:
    static Ref<VideoTrackPrivateRustOS> create(TrackID id) { return adoptRef(*new VideoTrackPrivateRustOS(id)); }
    TrackID id() const final { return m_id; }

private:
    explicit VideoTrackPrivateRustOS(TrackID id)
        : m_id(id)
    {
    }
    const TrackID m_id;
};

class AudioTrackPrivateRustOS final : public AudioTrackPrivate {
    WTF_MAKE_TZONE_ALLOCATED_INLINE(AudioTrackPrivateRustOS);
public:
    static Ref<AudioTrackPrivateRustOS> create(TrackID id) { return adoptRef(*new AudioTrackPrivateRustOS(id)); }
    TrackID id() const final { return m_id; }

private:
    explicit AudioTrackPrivateRustOS(TrackID id)
        : m_id(id)
    {
    }
    const TrackID m_id;
};

} // namespace

Ref<MediaSourcePrivateRustOS> MediaSourcePrivateRustOS::create(MediaPlayerPrivateRustOS& player, MediaSourcePrivateClient& client)
{
    Ref source = adoptRef(*new MediaSourcePrivateRustOS(player, client));
    client.setPrivateAndOpen(source.copyRef());
    return source;
}

MediaSourcePrivateRustOS::MediaSourcePrivateRustOS(MediaPlayerPrivateRustOS& player, MediaSourcePrivateClient& client)
    : MediaSourcePrivate(client)
    , m_player(player)
{
}

MediaSourcePrivateRustOS::~MediaSourcePrivateRustOS() = default;

RefPtr<MediaPlayerPrivateInterface> MediaSourcePrivateRustOS::player() const
{
    return m_player.get();
}

void MediaSourcePrivateRustOS::setPlayer(MediaPlayerPrivateInterface* player)
{
    m_player = downcast<MediaPlayerPrivateRustOS>(player);
}

MediaSourcePrivate::AddStatus MediaSourcePrivateRustOS::addSourceBuffer(const ContentType& contentType, const MediaSourceConfiguration&, RefPtr<SourceBufferPrivate>& out)
{
    MediaEngineSupportParameters parameters {
        .platformType = PlatformMediaDecodingType::MediaSource,
        .type = contentType
    };
    if (MediaPlayerPrivateRustOS::supportsType(parameters) == MediaPlayer::SupportsType::IsNotSupported)
        return AddStatus::NotSupported;
    bool isWebM = contentType.containerType().endsWithIgnoringASCIICase("webm"_s);
    {
        Locker locker { m_lock };
        m_sourceBuffers.append(SourceBufferPrivateRustOS::create(*this,
            isWebM ? RustOSMedia::SegmentSplitter::Container::WebM : RustOSMedia::SegmentSplitter::Container::MP4));
        out = m_sourceBuffers.last();
    }
    out->setMediaSourceDuration(duration());
    return AddStatus::Ok;
}

void MediaSourcePrivateRustOS::durationChanged(const MediaTime& duration)
{
    MediaSourcePrivate::durationChanged(duration);
    if (RefPtr player = m_player.get())
        player->durationChanged();
}

void MediaSourcePrivateRustOS::notifyActiveSourceBuffersChanged()
{
    if (RefPtr player = m_player.get())
        player->notifyActiveSourceBuffersChanged();
}

void MediaSourcePrivateRustOS::setVideoSize(const FloatSize& size)
{
    m_videoSize = size;
}

void MediaSourcePrivateRustOS::feed()
{
    for (auto& buffer : sourceBuffers())
        downcast<SourceBufferPrivateRustOS>(buffer.get()).feed();
}

Ref<SourceBufferPrivateRustOS> SourceBufferPrivateRustOS::create(MediaSourcePrivateRustOS& source, RustOSMedia::SegmentSplitter::Container container)
{
    return adoptRef(*new SourceBufferPrivateRustOS(source, container));
}

SourceBufferPrivateRustOS::SourceBufferPrivateRustOS(MediaSourcePrivateRustOS& source, RustOSMedia::SegmentSplitter::Container container)
    : SourceBufferPrivate(source)
    , m_splitter(container)
#if !RELEASE_LOG_DISABLED
    , m_logger(Logger::create(this))
    , m_logIdentifier(1)
#endif
{
}

SourceBufferPrivateRustOS::~SourceBufferPrivateRustOS() = default;

#if !RELEASE_LOG_DISABLED
WTFLogChannel& SourceBufferPrivateRustOS::logChannel() const
{
    return LogMediaSource;
}
#endif

MediaPlayerPrivateRustOS* SourceBufferPrivateRustOS::player() const
{
    RefPtr source = downcast<MediaSourcePrivateRustOS>(m_mediaSource.get().get());
    return source ? source->rustPlayer() : nullptr;
}

void SourceBufferPrivateRustOS::reportInitialization(const RustOSMedia::Demuxed& demuxed)
{
    SourceBufferPrivateClient::InitializationSegment segment;
    segment.duration = demuxed.duration > 0 ? MediaTime::createWithDouble(demuxed.duration, 1000000) : MediaTime::positiveInfiniteTime();
    m_videoTracks.clear();
    for (auto& track : demuxed.tracks) {
        if (track.isVideo) {
            m_videoTracks.add(track.id);
            SourceBufferPrivateClient::InitializationSegment::VideoTrackInformation information;
            information.track = VideoTrackPrivateRustOS::create(track.id);
            information.description = MediaDescriptionRustOS::create(track);
            segment.videoTracks.append(information);
            if (RefPtr source = downcast<MediaSourcePrivateRustOS>(m_mediaSource.get().get()))
                source->setVideoSize({ static_cast<float>(track.width), static_cast<float>(track.height) });
        } else {
            SourceBufferPrivateClient::InitializationSegment::AudioTrackInformation information;
            information.track = AudioTrackPrivateRustOS::create(track.id);
            information.description = MediaDescriptionRustOS::create(track);
            segment.audioTracks.append(information);
        }
    }
    didReceiveInitializationSegment(WTF::move(segment));
}

// A segment that cannot be read ends playback: always worth a line.
static Ref<MediaPromise> unreadable(const char* what, std::span<const uint8_t> bytes)
{
    fprintf(stderr, "media: %s: an append of %zu bytes, starting", what, bytes.size());
    for (size_t i = 0; i < std::min<size_t>(bytes.size(), 12); ++i)
        fprintf(stderr, " %02x", bytes[i]);
    fprintf(stderr, "\n");
    return MediaPromise::createAndReject(PlatformMediaError::ParsingError);
}

Ref<MediaPromise> SourceBufferPrivateRustOS::appendInternal(Ref<SharedBuffer>&& data)
{
    std::vector<RustOSMedia::SegmentSplitter::Piece> pieces;
    auto bytes = data->makeContiguous();
    auto span = bytes->span();
    if (!m_splitter.append(span.data(), span.size(), pieces))
        return unreadable("not a segment", span);

    for (auto& piece : pieces) {
        RustOSMedia::Demuxed demuxed;
        if (piece.isInitialization) {
            if (!RustOSMedia::demux(piece.bytes, { }, nullptr, demuxed))
                return unreadable("bad initialization segment", span);
            m_initialization = std::move(piece.bytes);
            m_tracks = demuxed.tracks;
            reportInitialization(demuxed);
            continue;
        }
        if (m_initialization.empty())
            return unreadable("media before an initialization segment", span);
        if (!RustOSMedia::demux(m_initialization, piece.bytes, &m_tracks, demuxed))
            return unreadable("bad media segment", span);
        // With BROWSER_MEDIA_STATS=1, what each segment covers.
        static const bool log = getenv("BROWSER_MEDIA_STATS");
        if (log && !demuxed.packets.empty()) {
            auto seconds = [](const RustOSMedia::Packet& packet) { return static_cast<double>(packet.presentationTime) / packet.timeScale; };
            fprintf(stderr, "media: appended %s %.3f-%.3f, %zu packets%s\n", demuxed.packets.front().isVideo ? "video" : "audio",
                seconds(demuxed.packets.front()), seconds(demuxed.packets.back()), demuxed.packets.size(), demuxed.packets.front().isSync ? "" : ", not starting at a key frame");
        }
        for (auto& packet : demuxed.packets)
            didReceiveSample(MediaSampleRustOS::create(WTF::move(packet)));
    }
    if (RefPtr source = downcast<MediaSourcePrivateRustOS>(m_mediaSource.get().get()))
        source->didAppend();
    return MediaPromise::createAndResolve();
}

void SourceBufferPrivateRustOS::resetParserStateInternal()
{
    if (getenv("BROWSER_MEDIA_STATS"))
        fprintf(stderr, "media: append aborted\n");
    m_splitter.reset();
}

void SourceBufferPrivateRustOS::flush(TrackID trackID)
{
    auto* player = this->player();
    if (!player)
        return;
    if (isVideo(trackID))
        player->video().flush();
    else
        player->flushAudio();
}

void SourceBufferPrivateRustOS::enqueueSample(Ref<MediaSample>&& sample, TrackID trackID)
{
    auto* player = this->player();
    if (!player)
        return;
    auto& ours = static_cast<MediaSampleRustOS&>(sample.get());
    auto packet = ours.packet();
    if (!packet.data)
        return;
    if (isVideo(trackID))
        player->video().push(packet, ours.shown());
    else if (ours.shown())
        player->audio().push(packet);
}

void SourceBufferPrivateRustOS::allSamplesInTrackEnqueued(TrackID trackID)
{
    auto* player = this->player();
    if (!player)
        return;
    if (isVideo(trackID))
        player->video().endOfStream();
    else
        player->audio().endOfStream();
}

bool SourceBufferPrivateRustOS::isReadyForMoreSamples(TrackID trackID)
{
    auto* player = this->player();
    if (!player)
        return false;
    return (isVideo(trackID) ? player->video().queuedSeconds() : player->audio().queuedSeconds()) < queueSeconds;
}

void SourceBufferPrivateRustOS::notifyClientWhenReadyForMoreSamples(TrackID trackID)
{
    m_waiting.add(trackID);
}

void SourceBufferPrivateRustOS::feed()
{
    Vector<TrackID> ready;
    for (auto trackID : m_waiting) {
        if (isReadyForMoreSamples(trackID))
            ready.append(trackID);
    }
    for (auto trackID : ready) {
        m_waiting.remove(trackID);
        provideMediaData(trackID);
    }
}

bool SourceBufferPrivateRustOS::canSwitchToType(const ContentType& contentType)
{
    MediaEngineSupportParameters parameters {
        .platformType = PlatformMediaDecodingType::MediaSource,
        .type = contentType
    };
    return MediaPlayerPrivateRustOS::supportsType(parameters) != MediaPlayer::SupportsType::IsNotSupported;
}

} // namespace WebCore

#endif // ENABLE(MEDIA_SOURCE)
