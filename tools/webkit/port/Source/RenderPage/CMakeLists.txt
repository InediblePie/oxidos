# rust_os: `renderpage`, HTML file in, PNG out (docs/BROWSER.md). Built on request:
#   tools/webkit/build-webkit.sh renderpage
add_executable(renderpage EXCLUDE_FROM_ALL RenderPage.cpp)
target_link_libraries(renderpage PRIVATE WebCore PAL JavaScriptCore WTF bmalloc)
target_compile_definitions(renderpage PRIVATE BUILDING_WEBKIT=1)
target_include_directories(renderpage PRIVATE ${CMAKE_CURRENT_SOURCE_DIR} ${CMAKE_BINARY_DIR} ${WebCore_PRIVATE_FRAMEWORK_HEADERS_DIR}
    ${PAL_FRAMEWORK_HEADERS_DIR} ${JavaScriptCore_FRAMEWORK_HEADERS_DIR} ${JavaScriptCore_PRIVATE_FRAMEWORK_HEADERS_DIR} ${WTF_FRAMEWORK_HEADERS_DIR})
