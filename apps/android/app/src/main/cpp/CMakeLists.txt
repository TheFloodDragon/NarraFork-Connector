cmake_minimum_required(VERSION 3.22.1)
project(nf_connector_jni LANGUAGES C)

# The NDK toolchain sets CMAKE_SYSTEM_VERSION to 1 to disable CMake's own NDK
# handling. ANDROID_PLATFORM_LEVEL is the actual API level selected by Gradle.
if(NOT CMAKE_SYSTEM_NAME STREQUAL "Android" OR NOT ANDROID_PLATFORM_LEVEL EQUAL 26)
    message(FATAL_ERROR "Expected Android API 26; got ${CMAKE_SYSTEM_NAME}/${ANDROID_PLATFORM_LEVEL}")
endif()
get_filename_component(ROOT "${CMAKE_CURRENT_SOURCE_DIR}/../../../../../.." ABSOLUTE)
# Rust and Clang use different spellings for the 32-bit ARMv7 target.
if(ANDROID_ABI STREQUAL "arm64-v8a")
    set(TRIPLE aarch64-linux-android)
    set(CLANG_TRIPLE aarch64-linux-android)
elseif(ANDROID_ABI STREQUAL "armeabi-v7a")
    set(TRIPLE armv7-linux-androideabi)
    set(CLANG_TRIPLE armv7a-linux-androideabi)
elseif(ANDROID_ABI STREQUAL "x86_64")
    set(TRIPLE x86_64-linux-android)
    set(CLANG_TRIPLE x86_64-linux-android)
else()
    message(FATAL_ERROR "Unsupported Android ABI: ${ANDROID_ABI}")
endif()
set(ANDROID_TARGET "${CLANG_TRIPLE}${ANDROID_PLATFORM_LEVEL}")
string(REPLACE "-" "_" CARGO_TRIPLE "${TRIPLE}")
string(TOUPPER "${CARGO_TRIPLE}" CARGO_TRIPLE_UPPER)
find_program(CARGO cargo REQUIRED NO_CMAKE_FIND_ROOT_PATH)
find_program(RUSTC rustc REQUIRED NO_CMAKE_FIND_ROOT_PATH)
file(STRINGS "${ROOT}/rust-toolchain.toml" TOOLCHAIN REGEX "^channel = ")
string(REGEX MATCH "[0-9]+[.][0-9]+[.][0-9]+" RUST_VERSION "${TOOLCHAIN}")
if(NOT RUST_VERSION)
    message(FATAL_ERROR "An exact Rust release must be pinned in rust-toolchain.toml")
endif()
execute_process(COMMAND "${RUSTC}" --version WORKING_DIRECTORY "${ROOT}"
                OUTPUT_VARIABLE ACTUAL_RUST OUTPUT_STRIP_TRAILING_WHITESPACE COMMAND_ERROR_IS_FATAL ANY)
string(FIND "${ACTUAL_RUST}" "rustc ${RUST_VERSION} " PIN_OFFSET)
if(NOT PIN_OFFSET EQUAL 0)
    message(FATAL_ERROR "Expected rustc ${RUST_VERSION}, found ${ACTUAL_RUST}")
endif()

# Debug APKs retain Android debugging/signing, but ship the same optimized native core.
# The independent probe and JVM tests do not use this Cargo profile.
set(PROFILE release)
set(PROFILE_FLAGS --release)
if(NF_CARGO_OFFLINE)
    set(OFFLINE_FLAG --offline)
endif()
set(CARGO_DIR "${CMAKE_BINARY_DIR}/rust")
set(RUST_SO "${CARGO_DIR}/${TRIPLE}/${PROFILE}/libconnector_app.so")
get_filename_component(LLVM_BIN "${CMAKE_C_COMPILER}" DIRECTORY)
set(CLANGXX "${LLVM_BIN}/clang++${CMAKE_HOST_EXECUTABLE_SUFFIX}")
if(CMAKE_HOST_WIN32)
    set(CLANGXX "${LLVM_BIN}/clang++.exe")
endif()

# Cargo owns its own incremental dependency graph; never copy an ambient/prebuilt core.
# BYPRODUCTS also establishes the Ninja dependency for the IMPORTED runtime library.
add_custom_target(build_connector_rust
    COMMAND "${CMAKE_COMMAND}" -E env --unset=CARGO_ENCODED_RUSTFLAGS
        "CARGO_TARGET_DIR=${CARGO_DIR}" "CARGO_TARGET_${CARGO_TRIPLE_UPPER}_LINKER=${CMAKE_C_COMPILER}"
        "CC_${CARGO_TRIPLE}=${CMAKE_C_COMPILER}" "CXX_${CARGO_TRIPLE}=${CLANGXX}"
        "AR_${CARGO_TRIPLE}=${CMAKE_AR}" "RANLIB_${CARGO_TRIPLE}=${CMAKE_RANLIB}"
        "CFLAGS_${CARGO_TRIPLE}=--target=${ANDROID_TARGET}"
        "CXXFLAGS_${CARGO_TRIPLE}=--target=${ANDROID_TARGET}"
        "RUSTFLAGS=-C link-arg=--target=${ANDROID_TARGET} -C link-arg=-Wl,-z,max-page-size=16384"
        "${CARGO}" rustc --locked ${OFFLINE_FLAG} ${PROFILE_FLAGS} --package connector-app --lib
        --target ${TRIPLE} -- -C link-arg=-Wl,-soname,libconnector_app.so
    BYPRODUCTS "${RUST_SO}"
    WORKING_DIRECTORY "${ROOT}" VERBATIM)

add_library(connector_app SHARED IMPORTED)
set_target_properties(connector_app PROPERTIES IMPORTED_LOCATION "${RUST_SO}")
add_library(nf_connector_jni SHARED bridge.c)
add_dependencies(nf_connector_jni build_connector_rust)
target_include_directories(nf_connector_jni PRIVATE "${ROOT}/crates/connector-app/include" "${ROOT}/crates/service/include")
target_compile_features(nf_connector_jni PRIVATE c_std_11)
target_compile_options(nf_connector_jni PRIVATE -Wall -Wextra -Werror -fvisibility=hidden)
target_link_options(nf_connector_jni PRIVATE -Wl,-z,max-page-size=16384 -Wl,-z,defs)
target_link_libraries(nf_connector_jni PRIVATE connector_app)
