# CMake toolchain file for cross-building WebKit for rust_os (docs/BROWSER.md): a static Unix-like
# x86_64 system whose compiler is tools/webkit/rustos-cc.
set(CMAKE_SYSTEM_NAME Generic)
set(CMAKE_SYSTEM_PROCESSOR x86_64)
set(UNIX 1 CACHE BOOL "" FORCE)
set(_tools ${CMAKE_CURRENT_LIST_DIR})
set(CMAKE_C_COMPILER ${_tools}/rustos-cc)
set(CMAKE_CXX_COMPILER ${_tools}/rustos-c++)
set(CMAKE_ASM_COMPILER ${_tools}/rustos-cc)
set(CMAKE_AR /usr/local/bin/llvm-ar CACHE FILEPATH "")
set(CMAKE_RANLIB /usr/local/bin/llvm-ranlib CACHE FILEPATH "")
set(CMAKE_FIND_ROOT_PATH_MODE_PROGRAM NEVER)
set(CMAKE_FIND_ROOT_PATH_MODE_LIBRARY ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_INCLUDE ONLY)
