/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 *
 * MediaSource and SourceBuffer. WebCore keeps the buffered samples, throws old ones out and says
 * which are to be played; here the appended bytes are taken apart into samples, and the ones
 * WebCore hands back go to the decoders.
 */

#pragma once

#if ENABLE(MEDIA_SOURCE)

#include "MediaPlayer.h"
#include "MediaPlayerPrivateRustOS.h"
#include "MediaSourcePrivate.h"
#include "SourceBufferPrivate.h"
#include "engine/Demuxer.h"
#include "engine/SegmentSplitter.h"
#include <wtf/HashSet.h>
#include <wtf/WeakPtr.h>

namespace WebCore {

class SourceBufferPrivateRustOS;

class MediaSourcePrivateRustOS final : public MediaSourcePrivate {
public:
    static Ref<MediaSourcePrivateRustOS> create(MediaPlayerPrivateRustOS&, MediaSourcePrivateClient&);
    virtual ~MediaSourcePrivateRustOS();

    constexpr MediaPlatformType platformType() const final { return MediaPlatformType::GStreamer; }

    RefPtr<MediaPlayerPrivateInterface> player() const final;
    void setPlayer(MediaPlayerPrivateInterface*) final;
    MediaPlayerPrivateRustOS* rustPlayer() const { return m_player.get(); }

    // Give the source buffers that were full a chance to hand over more.
    void feed();
    unsigned appendCount() const { return m_appends; }
    void didAppend() { ++m_appends; }
    FloatSize videoSize() const { return m_videoSize; }
    void setVideoSize(const FloatSize&);

private:
    MediaSourcePrivateRustOS(MediaPlayerPrivateRustOS&, MediaSourcePrivateClient&);

    AddStatus addSourceBuffer(const ContentType&, const MediaSourceConfiguration&, RefPtr<SourceBufferPrivate>&) final;
    void durationChanged(const MediaTime&) final;
    void notifyActiveSourceBuffersChanged() final;

    WeakPtr<MediaPlayerPrivateRustOS> m_player;
    FloatSize m_videoSize;
    unsigned m_appends { 0 };
};

class SourceBufferPrivateRustOS final : public SourceBufferPrivate {
public:
    static Ref<SourceBufferPrivateRustOS> create(MediaSourcePrivateRustOS&, RustOSMedia::SegmentSplitter::Container);
    virtual ~SourceBufferPrivateRustOS();

    constexpr MediaPlatformType platformType() const final { return MediaPlatformType::GStreamer; }

    void feed();

private:
    SourceBufferPrivateRustOS(MediaSourcePrivateRustOS&, RustOSMedia::SegmentSplitter::Container);

    Ref<MediaPromise> appendInternal(Ref<SharedBuffer>&&) final;
    void resetParserStateInternal() final;
    void flush(TrackID) final;
    void enqueueSample(Ref<MediaSample>&&, TrackID) final;
    void allSamplesInTrackEnqueued(TrackID) final;
    bool isReadyForMoreSamples(TrackID) final;
    void notifyClientWhenReadyForMoreSamples(TrackID) final;
    bool canSwitchToType(const ContentType&) final;

#if !RELEASE_LOG_DISABLED
    const Logger& sourceBufferLogger() const final { return m_logger.get(); }
    uint64_t sourceBufferLogIdentifier() final { return m_logIdentifier; }
    ASCIILiteral logClassName() const final { return "SourceBufferPrivateRustOS"_s; }
    WTFLogChannel& logChannel() const final;
#endif

    MediaPlayerPrivateRustOS* player() const;
    bool isVideo(TrackID trackID) const { return m_videoTracks.contains(trackID); }
    void reportInitialization(const RustOSMedia::Demuxed&);

    RustOSMedia::SegmentSplitter m_splitter;
    std::vector<uint8_t> m_initialization;
    std::vector<RustOSMedia::Track> m_tracks;
    HashSet<TrackID, DefaultHash<TrackID>, WTF::UnsignedWithZeroKeyHashTraits<TrackID>> m_videoTracks;
    HashSet<TrackID, DefaultHash<TrackID>, WTF::UnsignedWithZeroKeyHashTraits<TrackID>> m_waiting;
#if !RELEASE_LOG_DISABLED
    const Ref<const Logger> m_logger;
    const uint64_t m_logIdentifier;
#endif
};

} // namespace WebCore

SPECIALIZE_TYPE_TRAITS_BEGIN(WebCore::MediaSourcePrivateRustOS)
static bool isType(const WebCore::MediaSourcePrivate& source) { return source.platformType() == WebCore::MediaPlatformType::GStreamer; }
SPECIALIZE_TYPE_TRAITS_END()

SPECIALIZE_TYPE_TRAITS_BEGIN(WebCore::SourceBufferPrivateRustOS)
static bool isType(const WebCore::SourceBufferPrivate& buffer) { return buffer.platformType() == WebCore::MediaPlatformType::GStreamer; }
SPECIALIZE_TYPE_TRAITS_END()

#endif // ENABLE(MEDIA_SOURCE)
