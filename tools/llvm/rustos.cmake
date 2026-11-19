# CMake toolchain description of rust_os for cross-building LLVM: a freestanding x86_64 ELF
# target that behaves like a Unix (rlibc is the C library).
set(CMAKE_SYSTEM_NAME Generic)
set(CMAKE_SYSTEM_PROCESSOR x86_64)
set(UNIX 1 CACHE BOOL "" FORCE)
