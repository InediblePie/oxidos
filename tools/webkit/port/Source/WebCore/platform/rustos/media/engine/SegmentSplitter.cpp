/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 */

#include "config.h"
#include "SegmentSplitter.h"

#include <cstring>

namespace RustOSMedia {

namespace {

// Nothing a player is sent is larger than this; more means the stream is not understood.
constexpr uint64_t maximumElement = 256u * 1024 * 1024;

// EBML element ids.
constexpr uint32_t ebmlHeader = 0x1A45DFA3;
constexpr uint32_t segment = 0x18538067;
constexpr uint32_t info = 0x1549A966;
constexpr uint32_t tracks = 0x1654AE6B;
constexpr uint32_t cluster = 0x1F43B675;
constexpr uint32_t clusterTimecode = 0xE7;
constexpr uint32_t simpleBlock = 0xA3;
constexpr uint32_t blockGroup = 0xA0;
constexpr uint64_t unknownSize = ~0ull;

void add(SegmentSplitter::Bytes& to, const uint8_t* data, size_t size)
{
    to.insert(to.end(), data, data + size);
}

struct Element {
    uint32_t id { 0 };
    uint64_t size { 0 };
    size_t headerSize { 0 };
};

// 1 if an element header was read, 0 if more bytes are needed, -1 if these are not one.
int readElement(const uint8_t* data, size_t available, Element& element)
{
    if (!available)
        return 0;
    // The number of leading zeros of the first byte is how many more bytes the number has.
    size_t idLength = 1;
    while (idLength <= 4 && !(data[0] & (0x100 >> idLength)))
        ++idLength;
    if (idLength > 4)
        return -1;
    if (available < idLength + 1)
        return 0;
    uint32_t id = 0;
    for (size_t i = 0; i < idLength; ++i)
        id = id << 8 | data[i];

    const uint8_t* p = data + idLength;
    size_t sizeLength = 1;
    while (sizeLength <= 8 && !(p[0] & (0x100 >> sizeLength)))
        ++sizeLength;
    if (sizeLength > 8)
        return -1;
    if (available < idLength + sizeLength)
        return 0;
    uint64_t size = p[0] & (0xFF >> sizeLength);
    bool allOnes = size == (0xFFu >> sizeLength);
    for (size_t i = 1; i < sizeLength; ++i) {
        size = size << 8 | p[i];
        allOnes &= p[i] == 0xFF;
    }
    element = { id, allOnes ? unknownSize : size, idLength + sizeLength };
    return 1;
}

// An element header that says the element's length is not known.
void openElement(SegmentSplitter::Bytes& to, uint32_t id)
{
    for (int shift = 24; shift >= 0; shift -= 8) {
        if (id >> shift)
            to.push_back(id >> shift);
    }
    static const uint8_t length[8] = { 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF };
    add(to, length, sizeof(length));
}

} // namespace

void SegmentSplitter::reset()
{
    m_pending.clear();
    m_fileType.clear();
    m_fragment.clear();
    m_header.clear();
    m_inHeader = false;
    m_clusterTime.clear();
    m_inCluster = false;
}

bool SegmentSplitter::append(const uint8_t* data, size_t size, std::vector<Piece>& out)
{
    add(m_pending, data, size);
    bool understood = m_container == Container::MP4 ? splitMP4(out) : splitWebM(out);
    if (!understood)
        reset();
    return understood;
}

bool SegmentSplitter::splitMP4(std::vector<Piece>& out)
{
    size_t at = 0;
    while (m_pending.size() - at >= 8) {
        const uint8_t* box = m_pending.data() + at;
        size_t available = m_pending.size() - at;
        uint64_t length = static_cast<uint64_t>(box[0]) << 24 | box[1] << 16 | box[2] << 8 | box[3];
        uint64_t header = 8;
        if (length == 1) {
            if (available < 16)
                break;
            length = 0;
            for (int i = 8; i < 16; ++i)
                length = length << 8 | box[i];
            header = 16;
        }
        if (length < header || length > maximumElement)
            return false;
        if (available < length)
            break;
        auto is = [box](const char* type) { return !std::memcmp(box + 4, type, 4); };
        if (is("ftyp")) {
            m_fileType.assign(box, box + length);
            m_fragment.clear();
        } else if (is("moov")) {
            Bytes initialization = std::move(m_fileType);
            add(initialization, box, length);
            out.push_back({ true, std::move(initialization) });
            m_fileType.clear();
            m_fragment.clear();
        } else if (is("moof"))
            m_fragment.assign(box, box + length);
        else if (is("mdat")) {
            if (!m_fragment.empty()) {
                add(m_fragment, box, length);
                out.push_back({ false, std::move(m_fragment) });
                m_fragment.clear();
            }
        }
        // styp, sidx, emsg, free and the like say nothing the demuxer needs.
        at += length;
    }
    m_pending.erase(m_pending.begin(), m_pending.begin() + at);
    return true;
}

bool SegmentSplitter::splitWebM(std::vector<Piece>& out)
{
    size_t at = 0;
    Bytes blocks;
    auto flush = [&] {
        if (blocks.empty())
            return;
        Bytes media;
        openElement(media, cluster);
        add(media, m_clusterTime.data(), m_clusterTime.size());
        add(media, blocks.data(), blocks.size());
        out.push_back({ false, std::move(media) });
        blocks.clear();
    };
    while (at < m_pending.size()) {
        Element element;
        int read = readElement(m_pending.data() + at, m_pending.size() - at, element);
        if (read < 0)
            return false;
        if (!read)
            break;
        const uint8_t* start = m_pending.data() + at;
        uint64_t total = element.size == unknownSize ? unknownSize : element.headerSize + element.size;
        bool whole = total != unknownSize && total <= m_pending.size() - at;

        if (element.id == segment) {
            // Its children are read one by one.
            if (m_inHeader)
                openElement(m_header, segment);
            at += element.headerSize;
            continue;
        }
        if (element.id == cluster) {
            flush();
            m_inCluster = true;
            m_inHeader = false;
            m_clusterRemaining = element.size;
            m_clusterTime.clear();
            at += element.headerSize;
            continue;
        }
        if (total == unknownSize || total > maximumElement)
            return false;
        if (!whole)
            break;

        bool inCluster = element.id == clusterTimecode || element.id == simpleBlock || element.id == blockGroup;
        if (element.id == ebmlHeader) {
            flush();
            m_inCluster = false;
            m_inHeader = true;
            m_header.assign(start, start + total);
        } else if (m_inHeader && (element.id == info || element.id == tracks)) {
            add(m_header, start, total);
            if (element.id == tracks) {
                // What follows the tracks (cues, tags) is not needed to demux the clusters.
                out.push_back({ true, std::move(m_header) });
                m_header.clear();
                m_inHeader = false;
            }
        } else if (m_inCluster && element.id == clusterTimecode)
            m_clusterTime.assign(start, start + total);
        else if (m_inCluster && inCluster)
            add(blocks, start, total);

        // A cluster of known length ends by itself; one of unknown length at the next cluster.
        if (m_inCluster && m_clusterRemaining != unknownSize) {
            if (total >= m_clusterRemaining) {
                flush();
                m_inCluster = false;
            } else
                m_clusterRemaining -= total;
        }
        at += total;
    }
    flush();
    m_pending.erase(m_pending.begin(), m_pending.begin() + at);
    return true;
}

} // namespace RustOSMedia
