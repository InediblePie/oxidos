/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 *
 * What a page appends to a SourceBuffer is a stream cut anywhere: fragmented MP4 or WebM. This
 * takes it apart into the initialization segment and into pieces of media that can each be
 * demuxed after it, on their own. No WebKit and no FFmpeg here, so that it can be tested alone
 * (tools/webkit/tests/media-engine-test.cpp).
 */

#pragma once

#include <cstddef>
#include <cstdint>
#include <vector>

namespace RustOSMedia {

class SegmentSplitter {
public:
    using Bytes = std::vector<uint8_t>;

    struct Piece {
        // An initialization segment (a new one replaces the last), or media that follows it.
        bool isInitialization;
        Bytes bytes;
    };

    enum class Container : uint8_t { MP4, WebM };
    explicit SegmentSplitter(Container container)
        : m_container(container)
    {
    }

    // Returns false if the bytes are not what the container looks like.
    bool append(const uint8_t* data, size_t size, std::vector<Piece>& out);
    // Forget a half-received segment (SourceBuffer.abort()).
    void reset();

private:
    bool splitMP4(std::vector<Piece>&);
    bool splitWebM(std::vector<Piece>&);

    Container m_container;
    Bytes m_pending;
    // MP4: the ftyp of an initialization segment, or the moof and what follows until its mdat.
    Bytes m_fileType;
    Bytes m_fragment;
    // WebM: what is collected of an initialization segment, and the cluster being read.
    Bytes m_header;
    bool m_inHeader { false };
    Bytes m_clusterTime;
    bool m_inCluster { false };
    uint64_t m_clusterRemaining { 0 };
};

} // namespace RustOSMedia
