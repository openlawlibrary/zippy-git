# Used by build.py on Windows. zlib-ng is built with CMake, whose own default
# (the C++ runtime as a DLL) would override what the Rust build asks for.
set(CMAKE_MSVC_RUNTIME_LIBRARY "MultiThreaded")
