// Copyright (c) 2026 Romeu Couto — Petal Browser (MIT License)
//
// C++20 opaque host bridge (`petal::ffi::PetalHostBridge`) paired with the
// workspace's sole `#[cxx::bridge(namespace = "petal::ffi")]`.
//
// Allocator & Threading Contract:
// - `PetalHostBridge` and all internal C++ containers live exclusively on C++'s
//   allocator (`PartitionAlloc` inside Chromium //content). Zero raw malloc/free.
// - All `rust::String` and `rust::Vec<T>` values returned to or received from
//   Rust are allocated and freed strictly by Rust's global allocator (`mimalloc`).
// - Every mutating and read entry point enforces `BrowserThread::UI` affinity.
// - Cross-thread work from `BrowserThread::IO` marshals through `PostTaskToUiThread`
//   and emits callbacks to Rust's bounded non-blocking MPSC channel.

#ifndef PETAL_FFI_CPP_PETAL_HOST_BRIDGE_H_
#define PETAL_FFI_CPP_PETAL_HOST_BRIDGE_H_

#include <atomic>
#include <cstddef>
#include <cstdint>
#include <deque>
#include <functional>
#include <map>
#include <memory>
#include <mutex>
#include <set>
#include <string>
#include <thread>
#include <unordered_map>
#include <vector>

#include "petal_content_abi.h"
#include "rust/cxx.h"

namespace petal::ffi {
class PetalHostBridge;
}  // namespace petal::ffi

#if defined(PETAL_CHROMIUM_CONTENT)
namespace petal {
class PetalBrowserContext;
}

#include "petal/crates/petal-ffi/src/bridge.rs.h"
#else
#include "petal-ffi/src/bridge.rs.h"
#endif

namespace petal::ffi {

class PetalHostBridge final {
 public:
  explicit PetalHostBridge(const FfiRuntimeOptions& options);
  ~PetalHostBridge();

  PetalHostBridge(const PetalHostBridge&) = delete;
  PetalHostBridge& operator=(const PetalHostBridge&) = delete;
  PetalHostBridge(PetalHostBridge&&) = delete;
  PetalHostBridge& operator=(PetalHostBridge&&) = delete;

  // Core Phase 1-4 EngineAdapter methods (strictly BrowserThread::UI).
  FfiTabResult create_tab(const FfiCreateTabParams& params);
  FfiStatusResult destroy_tab(uint64_t tab_id);
  FfiStatusResult navigate(uint64_t tab_id,
                           FfiNavigationKind nav_kind,
                           rust::Str url);
  FfiBoolResult go_back(uint64_t tab_id);
  FfiBoolResult go_forward(uint64_t tab_id);
  FfiSerializedHistory serialize_history(uint64_t tab_id) const;
  FfiStatusResult restore_history(uint64_t tab_id,
                                  const FfiSerializedHistory& history);
  FfiStatusResult set_lifecycle_state(uint64_t tab_id,
                                      FfiTabLifecycleState state);
  FfiStatusResult reload(uint64_t tab_id, FfiReloadMode mode);
  FfiStatusResult set_audio_muted(uint64_t tab_id, bool muted);
  FfiBoolResult is_audio_muted(uint64_t tab_id) const;
  FfiStatusResult set_zoom_level(uint64_t tab_id, double zoom_factor);
  FfiF64Result zoom_level(uint64_t tab_id) const;
  FfiFindInPageResult find_in_page(uint64_t tab_id,
                                   rust::Str query,
                                   const FfiFindInPageOptions& options);
  FfiStatusResult stop_find_in_page(uint64_t tab_id);
  FfiBoolResult toggle_devtools(uint64_t tab_id);
  FfiPdfResult print_to_pdf(uint64_t tab_id,
                            const FfiPrintToPdfOptions& options);
  FfiMemoryPurgeReport purge_memory(FfiMemoryPressureLevel level);
  uint32_t active_renderer_count() const;
  rust::Vec<FfiRendererProcessInfo> renderer_processes() const;
  FfiTabSnapshot tab_snapshot(uint64_t tab_id) const;
  FfiStatusResult set_web_accessibility(uint64_t tab_id, bool enabled);
  FfiStatusResult focus_web_content(uint64_t tab_id, bool through_tab, bool reverse);
  FfiBoolResult terminate_extension_service_worker(rust::Str extension_id);

  // Thread-safe UI-thread task pump & shutdown.
  size_t pump_ui_tasks();
  FfiStatusResult shutdown();

  // Thread-model & budget diagnostics.
  bool is_on_ui_thread() const;
  uint64_t ui_thread_violation_count() const;
  size_t effective_memory_cache_cap_bytes() const;
  FfiHostRuntimeInfo runtime_info() const;

  // Deterministic C++ <-> Rust integration test hooks.
  FfiStatusResult set_document_text_for_test(uint64_t tab_id, rust::Str text);
  FfiStatusResult register_extension_worker_for_test(rust::Str extension_id);
  FfiStatusResult simulate_mid_callback_tab_close_for_test(uint64_t tab_id);
  FfiStatusResult simulate_stale_event_for_test(uint64_t tab_id,
                                                uint64_t stale_generation,
                                                rust::Str url);
  FfiThrottleDecision simulate_io_thread_marshal_and_throttle_for_test(
      uint64_t tab_id,
      rust::Str request_url,
      rust::Str source_url,
      rust::Str resource_type);
  FfiStatusCode simulate_wrong_thread_call_for_test(uint64_t tab_id);
  uint32_t simulate_event_burst_for_test(uint64_t tab_id, uint32_t count);
  FfiThrottleDecision simulate_adblock_check_request_for_test(
      uint64_t tab_id,
      rust::Str request_url,
      rust::Str source_url,
      rust::Str resource_type) const;
  bool simulate_ui_channel_reentrant_destructor_on_shutdown_for_test();
  uint32_t simulate_concurrent_io_race_with_tab_close_and_shutdown_for_test(
      uint64_t tab_id,
      uint32_t iterations);
  size_t simulate_stale_io_marshal_after_tab_close_for_test(uint64_t tab_id);
  bool simulate_wrong_thread_runtime_info_for_test() const;
  size_t simulate_mid_pump_shutdown_cancels_remaining_tasks_for_test();

  // Bounded depth for locally queued IO->UI marshaled tasks (matches Rust MPSC bound).
  static constexpr size_t kMaxUiTaskQueueDepth = 1024;

  // Thread-safe cross-thread UI task channel shared weakly with IO workers so
  // off-thread callers NEVER hold a raw `PetalHostBridge*` during teardown.
  struct UiTaskChannel {
    std::atomic<bool> alive{true};
    std::atomic<uint64_t> dropped_tasks{0};
    std::mutex mutex;
    std::deque<std::function<void()>> queue;
  };

  // Returns a weak handle safe to capture on `BrowserThread::IO`.
  std::weak_ptr<UiTaskChannel> GetUiTaskChannel() const;

  // Posts a UI-thread task safely from any thread without dereferencing `this`.
  static void PostTaskToChannel(const std::weak_ptr<UiTaskChannel>& channel,
                                std::function<void()> task);

  // Convenience UI-thread-marshaling wrapper delegating to `PostTaskToChannel`.
  void PostTaskToUiThread(std::function<void()> task);

 private:
  struct HistoryRecord {
    FfiNavigationKind nav_kind = FfiNavigationKind::NativeHome;
    std::string url;
    std::string title;
    uint32_t scroll_y_px = 0;
  };

#if defined(PETAL_CHROMIUM_CONTENT)
  struct LiveTab;
#endif

  struct TabRecord {
    uint64_t id = 0;
    uint64_t generation = 0;
    FfiProfileMode profile = FfiProfileMode::Normal;
    FfiTabLifecycleState lifecycle = FfiTabLifecycleState::Active;
    bool pinned = false;
    bool audio_muted = false;
    double zoom_factor = 1.0;
    bool devtools_open = false;
    bool has_renderer_pid = false;
    uint32_t renderer_pid = 0;
    std::vector<HistoryRecord> history;
    size_t history_index = 0;
    std::string document_text;
    std::string active_find_query;
    uint32_t active_find_ordinal = 0;
#if defined(PETAL_CHROMIUM_CONTENT)
    std::unique_ptr<LiveTab> live;
#endif
  };

  struct RendererSlot {
    uint32_t pid = 0;
    FfiProfileMode profile = FfiProfileMode::Normal;
    std::vector<uint64_t> attached_tabs;
  };

  bool CheckUiThread() const;
  void CloseUiTaskChannel();
  void EmitEvent(FfiEngineEvent event) const;
  FfiEngineEvent MakeBaseEvent(FfiEventKind kind,
                               uint64_t tab_id,
                               uint64_t generation) const;

  static bool ValidateTarget(FfiNavigationKind kind,
                             const std::string& url,
                             std::string* error_out);
  static std::string ExtractHostKey(FfiNavigationKind kind,
                                    const std::string& url);
  static void ComputeTabMemory(const TabRecord& tab,
                               uint64_t* uss_out,
                               uint64_t* pss_out);
  static bool IsNativeSurface(FfiNavigationKind kind);

  uint32_t AllocateRendererForTab(uint64_t tab_id,
                                  FfiProfileMode profile,
                                  bool force_fresh_pid);
  void DetachTabFromRenderer(TabRecord& tab);
  void EnsureRendererMatchesState(TabRecord& tab, bool force_fresh_pid);
#if defined(PETAL_CHROMIUM_CONTENT)
  FfiStatusResult NavigateChromiumTab(TabRecord& tab, const std::string& url);
#endif

  uint64_t bridge_token_;
  std::thread::id ui_thread_id_;
  std::string http_cache_dir_;
  size_t memory_cache_cap_bytes_;
  size_t incognito_ram_cache_cap_bytes_;
  size_t max_renderer_pool_slots_;
  bool enable_skia_graphite_;
  bool v8_pointer_compression_;

  bool shut_down_ = false;
  uint64_t next_tab_id_ = 1;
  uint64_t next_generation_ = 1;
  uint32_t next_pid_ = 20000;

#if defined(PETAL_CHROMIUM_CONTENT)
  // The contexts outlive every WebContents in tabs_.
  std::unique_ptr<PetalBrowserContext> normal_context_;
  std::unique_ptr<PetalBrowserContext> incognito_context_;
#endif
  std::map<uint64_t, TabRecord> tabs_;
  std::map<uint32_t, RendererSlot> renderers_;
  std::unordered_map<std::string, double> host_zoom_map_;
  std::set<std::string> extension_workers_;

  // Shared channel owned strongly by `PetalHostBridge` and weakly by IO workers.
  // Shutdown and destruction atomically mark `alive = false` and clear queued
  // tasks under `mutex` so off-thread posts never UaF a destroyed bridge.
  std::shared_ptr<UiTaskChannel> ui_channel_;
  mutable std::atomic<uint64_t> ui_thread_violations_{0};
};

std::unique_ptr<PetalHostBridge> create_petal_host_bridge(
    const FfiRuntimeOptions& options);

uint32_t petal_host_abi_version();

FfiThrottleDecision simulate_global_adblock_check_for_test(
    rust::Str request_url,
    rust::Str source_url,
    rust::Str resource_type);

uint32_t simulate_io_race_across_bridge_destruction_for_test(
    const FfiRuntimeOptions& options,
    uint32_t iterations);

}  // namespace petal::ffi

#endif  // PETAL_FFI_CPP_PETAL_HOST_BRIDGE_H_
