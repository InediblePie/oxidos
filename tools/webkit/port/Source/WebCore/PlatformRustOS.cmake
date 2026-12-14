# rust_os (docs/BROWSER.md): curl, OpenSSL, Cairo, FreeType and HarfBuzz on the CPU. Where the
# PlayStation port's platform files are plain code, they are used as they are.
include(platform/Curl.cmake)
include(platform/ImageDecoders.cmake)
include(platform/OpenSSL.cmake)
include(platform/Cairo.cmake)
include(platform/FreeType.cmake)

list(APPEND WebCore_PRIVATE_INCLUDE_DIRECTORIES
    ${WEBCORE_DIR}/platform
    ${WEBCORE_DIR}/platform/generic
    ${WEBCORE_DIR}/platform/mediacapabilities
    ${WEBCORE_DIR}/platform/playstation
    ${WEBCORE_DIR}/platform/video-codecs
    ${WEBCORE_DIR}/rendering/playstation
)

list(APPEND WebCore_SOURCES
    accessibility/playstation/AXObjectCachePlayStation.cpp
    accessibility/playstation/AccessibilityObjectPlayStation.cpp

    editing/libwpe/EditorLibWPE.cpp

    platform/ScrollAnimationKinetic.cpp
    platform/ScrollAnimationSmooth.cpp

    platform/generic/KeyedDecoderGeneric.cpp
    platform/generic/KeyedEncoderGeneric.cpp

    platform/graphics/playstation/SystemFontDatabasePlayStation.cpp

    platform/libwpe/PasteboardLibWPE.cpp

    platform/network/playstation/NetworkStateNotifierPlayStation.cpp

    platform/playstation/MIMETypeRegistryPlayStation.cpp
    platform/playstation/PlatformScreenPlayStation.cpp
    platform/playstation/ScrollbarThemePlayStation.cpp
    platform/playstation/ThemePlayStation.cpp

    platform/rustos/CurlSSLHandleRustOS.cpp
    platform/rustos/GraphicsLayerRustOS.cpp
    platform/rustos/PlatformKeyboardEventRustOS.cpp
    platform/rustos/PlatformPasteboardRustOS.cpp
    platform/rustos/UserAgentRustOS.cpp

    platform/text/Hyphenation.cpp
    platform/text/LocaleICU.cpp

    platform/unix/LoggingUnix.cpp
    platform/unix/SharedMemoryUnix.cpp

    rendering/playstation/RenderThemePlayStation.cpp
)

list(APPEND WebCore_PRIVATE_FRAMEWORK_HEADERS
    rendering/playstation/RenderThemePlayStation.h
)
