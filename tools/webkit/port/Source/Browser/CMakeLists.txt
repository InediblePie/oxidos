# rust_os (docs/BROWSER.md): the web browser. It is the UI process and, run again by the
# engine, the web and network processes. Built on request:
#   ENABLE_WEBKIT=ON tools/webkit/build-webkit.sh browser
add_executable(browser EXCLUDE_FROM_ALL main.cpp Crash.cpp Privileges.cpp Window.cpp Gui.cpp)
# WTF and bmalloc are object libraries here: only a direct link brings them in.
target_link_libraries(browser PRIVATE WebKit WebCore PAL JavaScriptCore WTF bmalloc Cairo::Cairo)
target_include_directories(browser PRIVATE ${CMAKE_CURRENT_SOURCE_DIR} ${WEBKIT_DIR}/UIProcess/rustos)
