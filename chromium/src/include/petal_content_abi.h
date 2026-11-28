// Copyright (c) 2026 Romeu Couto — Petal Browser (MIT License)
//
// Minimal public C++ / C ABI header exported by the prebuilt `petal_content`
// library bundle. Contains zero Chromium internal headers so downstream Rust
// FFI (`petal-ffi`) compiles cleanly against prebuilt SDK archives.

#ifndef PETAL_CONTENT_INCLUDE_PETAL_CONTENT_ABI_H_
#define PETAL_CONTENT_INCLUDE_PETAL_CONTENT_ABI_H_

#include <stddef.h>
#include <stdint.h>

#if defined(_WIN32)
#if defined(PETAL_CONTENT_IMPLEMENTATION)
#define PETAL_CONTENT_EXPORT __declspec(dllexport)
#else
#define PETAL_CONTENT_EXPORT __declspec(dllimport)
#endif
#else
#define PETAL_CONTENT_EXPORT __attribute__((visibility("default")))
#endif

#ifdef __cplusplus
extern "C" {
#endif

// Monotonic ABI version checked by `petal-ffi` at startup.
#define PETAL_CONTENT_ABI_VERSION 1u

// Hard HTTP MemoryCache bounds enforced by Petal's architectural constitution.
#define PETAL_HTTP_MEMORY_CACHE_MIN_BYTES (8u * 1024u * 1024u)
#define PETAL_HTTP_MEMORY_CACHE_DEFAULT_BYTES (8u * 1024u * 1024u)
#define PETAL_HTTP_MEMORY_CACHE_MAX_BYTES (16u * 1024u * 1024u)

// Incognito (off-the-record) RAM HTTP cache hard ceiling (16 MiB).
#define PETAL_INCOGNITO_RAM_CACHE_MAX_BYTES (16u * 1024u * 1024u)

typedef struct PetalRuntimeOptions {
  uint32_t abi_version;
  const char* profile_dir_utf8;
  const char* http_cache_dir_utf8;
  size_t memory_cache_cap_bytes;
  uint8_t enable_skia_graphite;
  uint8_t preserve_v8_pointer_compression;
} PetalRuntimeOptions;

PETAL_CONTENT_EXPORT uint32_t petal_content_abi_version(void);

#ifdef __cplusplus
}  // extern "C"
#endif

#endif  // PETAL_CONTENT_INCLUDE_PETAL_CONTENT_ABI_H_
