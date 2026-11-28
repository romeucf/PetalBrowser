// Copyright (c) 2026 Romeu Couto — Petal Browser (MIT License)
//
// Public //content, //cc, //base, and //partition_alloc memory-reclamation hooks
// for Petal Browser:
//   1. Hidden-tab compositor tile eviction (`cc::ManagedMemoryPolicy` = 0 bytes,
//      `CUTOFF_ALLOW_NOTHING`, 0 resources) + `content::WebContents` visibility/freeze.
//   2. `partition_alloc::MemoryReclaimer::Instance()->ReclaimAll()` / `ReclaimNormal()`
//      across browser and renderer processes without modifying Blink or V8 internals.

#ifndef PETAL_CONTENT_PETAL_MEMORY_RECLAIM_H_
#define PETAL_CONTENT_PETAL_MEMORY_RECLAIM_H_

#include <cstddef>
#include <memory>

#include "base/memory/memory_pressure_level.h"
#include "base/memory/memory_pressure_listener.h"
#include "cc/trees/managed_memory_policy.h"
#include "content/public/renderer/content_renderer_client.h"

namespace content {
class WebContents;
}  // namespace content

namespace petal {

// Hidden/background tabs enforce a strict 0-byte compositor tile budget so
// off-screen tabs retain zero GPU/UMA rasterized tile memory.
inline constexpr size_t kHiddenTabTileBytesLimit = 0u;
inline constexpr size_t kHiddenTabTileNumResourcesLimit = 0u;

// Default tier-bounded active visible tab tile budgets mirroring Rust's
// `petal_core::chromium_flags::TileMemoryPolicySpec`.
inline constexpr size_t kActiveTabTileBudgetMinBytes = 32u * 1024u * 1024u;
inline constexpr size_t kActiveTabTileBudgetDefaultBytes = 64u * 1024u * 1024u;
inline constexpr size_t kActiveTabTileBudgetMaxBytes = 128u * 1024u * 1024u;

// Builds the strict 0-MB `cc::ManagedMemoryPolicy` for hidden/background tabs.
cc::ManagedMemoryPolicy BuildHiddenTabTileMemoryPolicy();

// Builds a bounded `cc::ManagedMemoryPolicy` for an active visible tab, clamped
// to `[32 MiB, 128 MiB]`.
cc::ManagedMemoryPolicy BuildActiveTabTileMemoryPolicy(size_t active_bytes_limit);

// Selects the compositor `cc::ManagedMemoryPolicy` for a tab's visibility state:
// hidden tabs strictly receive `BuildHiddenTabTileMemoryPolicy()` (0 bytes,
// `CUTOFF_ALLOW_NOTHING`, 0 resources); visible tabs receive the bounded active budget.
cc::ManagedMemoryPolicy SelectTileMemoryPolicyForVisibility(
    bool is_visible,
    size_t active_bytes_limit);

// Transitions `web_contents` to `content::Visibility::HIDDEN` to trigger
// compositor frame & tile eviction (0 MB), optionally freezes the hidden page,
// and runs a normal PartitionAlloc reclamation pass.
//
// Must be invoked on `content::BrowserThread::UI`.
void EvictHiddenTabTilesAndReclaim(content::WebContents* web_contents,
                                   bool freeze_page);

// Triggers `partition_alloc::MemoryReclaimer::Instance()` in the current process:
//   - `aggressive == true`:  `ReclaimAll()` (decommits all empty slot spans).
//   - `aggressive == false`: `ReclaimNormal()` (bounded low-latency reclaim).
//
// PartitionAlloc remains preserved untouched across all //content processes.
void ReclaimPartitionAllocMemory(bool aggressive);

// Broadcasts Chromium's public `base::MemoryPressureListener::NotifyMemoryPressure`
// signal and invokes `ReclaimPartitionAllocMemory` (`ReclaimAll()` on CRITICAL,
// `ReclaimNormal()` on MODERATE).
void HandleMemoryPressure(base::MemoryPressureLevel level);

// Minimal public `content::ContentRendererClient` subclass hooking renderer-side
// `base::MemoryPressureListener` notifications directly into
// `partition_alloc::MemoryReclaimer::Instance()->ReclaimAll()` / `ReclaimNormal()`
// with zero Blink or V8 core modifications.
class PetalContentRendererClient final
    : public content::ContentRendererClient,
      public base::MemoryPressureListener {
 public:
  PetalContentRendererClient();
  ~PetalContentRendererClient() override;

  PetalContentRendererClient(const PetalContentRendererClient&) = delete;
  PetalContentRendererClient& operator=(const PetalContentRendererClient&) =
      delete;

  void RenderThreadStarted() override;

 private:
  void OnMemoryPressure(base::MemoryPressureLevel level) override;

  std::unique_ptr<base::MemoryPressureListenerRegistration>
      memory_pressure_registration_;
};

}  // namespace petal

#endif  // PETAL_CONTENT_PETAL_MEMORY_RECLAIM_H_
