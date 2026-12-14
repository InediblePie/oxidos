# rust_os (docs/BROWSER.md): WebKit's web, network and UI processes are all the browser
# program; pages are painted by the CPU into shared memory and drawn with Cairo.
include(Headers.cmake)
include(Platform/Curl.cmake)
include(Platform/Cairo.cmake)

list(APPEND WebKit_SOURCES
    NetworkProcess/NetworkDataTaskDataURL.cpp

    NetworkProcess/Classifier/WebResourceLoadStatisticsStore.cpp

    Platform/IPC/unix/ArgumentCodersUnix.cpp
    Platform/IPC/unix/ConnectionUnix.cpp
    Platform/IPC/unix/IPCSemaphoreUnix.cpp
    Platform/IPC/unix/IPCUtilitiesUnix.cpp

    Platform/classifier/ResourceLoadStatisticsClassifier.cpp

    Platform/unix/LoggingUnix.cpp
    Platform/unix/ModuleUnix.cpp

    Shared/unix/AuxiliaryProcessMain.cpp

    UIProcess/DefaultUndoController.cpp
    UIProcess/LegacySessionStateCodingNone.cpp
    UIProcess/WebGrammarDetail.cpp
    UIProcess/WebMemoryPressureHandler.cpp
    UIProcess/WebViewportAttributes.cpp

    UIProcess/API/C/WKUserScriptRef.cpp
    UIProcess/API/C/WKViewportAttributes.cpp

    UIProcess/CoordinatedGraphics/DrawingAreaProxyCoordinatedGraphics.cpp

    UIProcess/cairo/BackingStoreCairo.cpp

    UIProcess/Launcher/rustos/ProcessLauncherRustOS.cpp

    UIProcess/WebsiteData/rustos/WebsiteDataStoreRustOS.cpp

    UIProcess/rustos/BrowserView.cpp
    UIProcess/rustos/PageClientImpl.cpp
    UIProcess/rustos/WebPageProxyRustOS.cpp
    UIProcess/rustos/WebPasteboardProxyRustOS.cpp
    UIProcess/rustos/WebPreferencesRustOS.cpp
    UIProcess/rustos/WebProcessPoolRustOS.cpp

    WebProcess/InjectedBundle/rustos/InjectedBundleRustOS.cpp

    WebProcess/WebPage/CoordinatedGraphics/DrawingAreaCoordinatedGraphics.cpp

    WebProcess/WebPage/rustos/WebPageRustOS.cpp

    WebProcess/rustos/WebProcessMainRustOS.cpp
    WebProcess/rustos/WebProcessRustOS.cpp
)

list(APPEND WebKit_PRIVATE_INCLUDE_DIRECTORIES
    "${WEBKIT_DIR}/NetworkProcess"
    "${WEBKIT_DIR}/Platform/IPC/unix"
    "${WEBKIT_DIR}/Platform/classifier"
    "${WEBKIT_DIR}/Platform/generic"
    "${WEBKIT_DIR}/UIProcess/CoordinatedGraphics"
    "${WEBKIT_DIR}/UIProcess/rustos"
    "${WEBKIT_DIR}/WebProcess/WebPage/CoordinatedGraphics"
    "${WEBKIT_DIR}/WebProcess/WebPage/rustos"
)

list(APPEND WebKit_LIBRARIES
    Freetype::Freetype
)
