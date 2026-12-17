# ADR 0028: sound, and video in the web browser

Status: accepted (2026-12-14).

## Context
The browser (ADR 0026) had no video or sound: the system had no audio driver at all, and the
WebKit port was built without `ENABLE_VIDEO`. The aim was that YouTube plays properly on the
Latitude 7490 (Intel HD Audio with an ALC256 codec, UHD 620, eight hardware threads).

## Decision

**A small sound layer in the kernel** (`kernel/src/audio`, shared types in `crates/sound`):
- `/dev/audio`: every open is its own stream of 48 kHz stereo 16-bit samples. A write blocks while
  the stream's 200 ms buffer is full; a read returns how much has been written and how much has
  left the speaker, which is what a player sets its clock from.
- One mixer task adds the streams into the ring the hardware plays, 40 ms ahead of it.
- A backend is only that ring (`start`, `stop`, `position`, `write`). The one backend is Intel
  High Definition Audio: codec graph walking in `crates/sound/src/hda.rs` (host-tested), polled.
- `/dev/audioctl` (volume, mute), `/sys/audio`, the `play` and `volume` commands.
- No new system calls, so no ABI bump.

**Media in WebKit through Media Source Extensions and FFmpeg**, not GStreamer:
- GStreamer with its plugins and GLib is a much larger port than the few things needed here.
  FFmpeg 8.1.4 is built as static libraries with only the decoders and demuxers listed in
  `tools/webkit/build-ffmpeg.sh` (LGPL parts only).
- The engine (`platform/rustos/media/engine`) knows nothing of WebKit: a splitter that cuts
  appended bytes into whole MP4 boxes or WebM clusters, a demuxer per piece, one decoder thread for
  pictures and one for sound, and a clock that follows the sound. `MediaPlayerPrivateRustOS` and
  `MediaSourcePrivateRustOS` connect it to WebCore.
- H.264, VP8, VP9, AAC, Opus, Vorbis, MP3, FLAC. **AV1 is refused** (`isTypeSupported`), so sites
  offer VP9 or H.264.
- Frames are converted to the shown size by swscale and painted by Cairo like any other image.

**Video is decoded and painted on the processor.** Measured on the laptop, H.264 1080p decodes at
about 350 frames a second, and a playing 1080p video uses about two of the eight hardware threads.
The video decode engine of the GPU (MFX) is not planned.

## Consequences
- Plain `<video src="file.mp4">` is not supported: only Media Source (which YouTube uses). No DRM,
  so no paid streaming services.
- `/dev/audio` is open to every user (there are no groups in the kernel to limit it with). There is
  no recording.
- Video costs processor time and heat in proportion to its size. A GPU path for scaling and colour
  conversion would need the Gen9 render engine (ADR 0024 has only the blitter).
- Anything drawn behind a video is paid for at the video's frame rate. YouTube blurs a thumbnail
  behind its player; the browser hides that one element (`BrowserView.cpp`), because a blur
  computed on the processor at 30 frames a second cost more than the video.
