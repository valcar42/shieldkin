# x64 Windows static, clang-cl (MSVC ABI)

set(VCPKG_TARGET_ARCHITECTURE x64)
set(VCPKG_CRT_LINKAGE static)  # matches /MT in the toolchain
set(VCPKG_LIBRARY_LINKAGE static)
# Release-only deps — halves build time; plugin can still build in Debug
set(VCPKG_BUILD_TYPE release)

set(VCPKG_CMAKE_SYSTEM_NAME Windows)

# Keep the pre-14.40 std::mutex ABI in every dependency (spdlog/fmt hold mutexes): players
# often have an old msvcp140.dll, and the constexpr mutex constructor null-derefs in _Mtx_* there.
set(VCPKG_CXX_FLAGS "/D_DISABLE_CONSTEXPR_MUTEX_CONSTRUCTOR")
set(VCPKG_C_FLAGS "/D_DISABLE_CONSTEXPR_MUTEX_CONSTRUCTOR")

set(VCPKG_CHAINLOAD_TOOLCHAIN_FILE "${CMAKE_CURRENT_LIST_DIR}/../toolchains/clang-cl-cross.cmake")

set(VCPKG_ENV_PASSTHROUGH PATH HOME)
