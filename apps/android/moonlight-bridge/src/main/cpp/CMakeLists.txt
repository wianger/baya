# Moonlight's streaming core for the phone: moonlight-common-c (vendored,
# see UPSTREAM.md), its crypto from TF-PSA-Crypto and its audio from Opus,
# both built from their release tarballs, pinned by SHA-256. Nothing
# prebuilt enters the APK.
cmake_minimum_required(VERSION 4.1)
project(moonlight-bridge LANGUAGES C)

set(CMAKE_C_STANDARD 11)
set(CMAKE_C_STANDARD_REQUIRED ON)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)

include(FetchContent)

set(ENABLE_PROGRAMS OFF CACHE BOOL "" FORCE)
set(ENABLE_TESTING OFF CACHE BOOL "" FORCE)
set(TF_PSA_CRYPTO_FATAL_WARNINGS OFF CACHE BOOL "" FORCE)
set(USE_SHARED_TF_PSA_CRYPTO_LIBRARY OFF CACHE BOOL "" FORCE)
FetchContent_Declare(
    tfpsacrypto
    URL https://github.com/Mbed-TLS/TF-PSA-Crypto/releases/download/tf-psa-crypto-1.3.0/tf-psa-crypto-1.3.0.tar.bz2
    URL_HASH SHA256=857ce5a1664a4acd8818fe3588ea8d8b437765bd5181d00bd8254fe02198ee26
    DOWNLOAD_EXTRACT_TIMESTAMP ON
    EXCLUDE_FROM_ALL
)

set(OPUS_BUILD_PROGRAMS OFF CACHE BOOL "" FORCE)
set(OPUS_BUILD_TESTING OFF CACHE BOOL "" FORCE)
set(OPUS_INSTALL_PKG_CONFIG_MODULE OFF CACHE BOOL "" FORCE)
set(OPUS_INSTALL_CMAKE_CONFIG_MODULE OFF CACHE BOOL "" FORCE)
FetchContent_Declare(
    opus
    URL https://downloads.xiph.org/releases/opus/opus-1.5.2.tar.gz
    URL_HASH SHA256=65c1d2f78b9f2fb20082c38cbe47c951ad5839345876e46941612ee87f9a7ce1
    DOWNLOAD_EXTRACT_TIMESTAMP ON
    EXCLUDE_FROM_ALL
)

FetchContent_MakeAvailable(tfpsacrypto opus)

set(COMMON ${CMAKE_CURRENT_SOURCE_DIR}/moonlight-common-c)

# ENet as moonlight-common-c's build configures it for Bionic, which has
# every function it probes for but the reentrant resolvers.
add_library(enet STATIC
    ${COMMON}/enet/callbacks.c
    ${COMMON}/enet/compress.c
    ${COMMON}/enet/host.c
    ${COMMON}/enet/list.c
    ${COMMON}/enet/packet.c
    ${COMMON}/enet/peer.c
    ${COMMON}/enet/protocol.c
    ${COMMON}/enet/unix.c
)
target_include_directories(enet PUBLIC ${COMMON}/enet/include)
target_compile_definitions(enet PRIVATE
    HAS_FCNTL=1
    HAS_IOCTL=1
    HAS_POLL=1
    HAS_GETADDRINFO=1
    HAS_GETNAMEINFO=1
    HAS_INET_PTON=1
    HAS_INET_NTOP=1
    HAS_MSGHDR_FLAGS=1
    HAS_SOCKLEN_T=1
)

file(GLOB COMMON_SOURCES CONFIGURE_DEPENDS ${COMMON}/src/*.c)
add_library(moonlight-common-c STATIC
    ${COMMON_SOURCES}
    ${COMMON}/nanors/rs.c
    ${COMMON}/nanors/deps/obl/oblas_common.c
    ${COMMON}/nanors/deps/obl/oblas_lite.c
)
target_include_directories(moonlight-common-c PUBLIC ${COMMON}/src)
target_include_directories(moonlight-common-c PRIVATE ${COMMON}/nanors ${COMMON}/nanors/deps/obl)
target_compile_definitions(moonlight-common-c PRIVATE USE_PSA_CRYPTO HAS_SOCKLEN_T HAVE_CLOCK_GETTIME NDEBUG)
target_compile_options(moonlight-common-c PRIVATE -Wall -Wextra -Wno-unused-parameter -Werror)
target_link_libraries(moonlight-common-c PRIVATE enet tfpsacrypto)

# The JNI side, held to more warnings than upstream's.
add_library(moonlight-bridge SHARED bridge.c)
target_compile_options(moonlight-bridge PRIVATE
    -Wall -Wextra -Wconversion -Wshadow -Wstrict-prototypes -Wno-unused-parameter -Werror
)
target_link_libraries(moonlight-bridge PRIVATE moonlight-common-c opus log)
# The core's termination thread is created through the bridge (bridge.c,
# __wrap_PltCreateThread), which keeps it to the connection that made it.
target_link_options(moonlight-bridge PRIVATE -Wl,--exclude-libs,ALL -Wl,--wrap=PltCreateThread)
