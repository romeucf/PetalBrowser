// Copyright (c) 2026 Romeu Couto — Petal Browser (MIT License)

#include "petal/petal_memory_reclaim.h"

#include <algorithm>

#include "base/check.h"
#include "base/check_op.h"
#include "base/functional/bind.h"
#include "base/location.h"
#include "content/public/browser/browser_thread.h"
#include "content/public/browser/visibility.h"
#include "content/public/browser/web_contents.h"
#include "gpu/command_buffer/common/gpu_memory_allocation.h"
#include "partition_alloc/buildflags.h"

#if PA_BUILDFLAG(USE_PARTITION_ALLOC)
#include "partition_alloc/memory_reclaimer.h"
#endif

namespace petal {

cc::ManagedMemoryPolicy BuildHiddenTabTileMemoryPolicy() {
  return cc::ManagedMemoryPolicy(kHiddenTabTileBytesLimit,
                                 gpu::MemoryAllocation::CUTOFF_ALLOW_NOTHING,
                                 kHiddenTabTileNumResourcesLimit);
}

cc::ManagedMemoryPolicy BuildActiveTabTileMemoryPolicy(
    size_t active_bytes_limit) {
  const size_t clamped = std::clamp<size_t>(
      active_bytes_limit, kActiveTabTileBudgetMinBytes,
      kActiveTabTileBudgetMaxBytes);
  return cc::ManagedMemoryPolicy(
      clamped, gpu::MemoryAllocation::CUTOFF_ALLOW_NICE_TO_HAVE,
      cc::ManagedMemoryPolicy::kDefaultNumResourcesLimit);
}

cc::ManagedMemoryPolicy SelectTileMemoryPolicyForVisibility(
    bool is_visible,
    size_t active_bytes_limit) {
  if (!is_visible) {
    return BuildHiddenTabTileMemoryPolicy();
  }
  return BuildActiveTabTileMemoryPolicy(active_bytes_limit);
}

void EvictHiddenTabTilesAndReclaim(content::WebContents* web_contents,
                                   bool freeze_page) {
  DCHECK_CURRENTLY_ON(content::BrowserThread::UI);
  if (web_contents == nullptr || web_contents->IsBeingDestroyed()) {
    return;
  }

  // Verify the strict 0-MB hidden policy contract matches this eviction path.
  const cc::ManagedMemoryPolicy hidden_policy =
      SelectTileMemoryPolicyForVisibility(/*is_visible=*/false,
                                          kActiveTabTileBudgetDefaultBytes);
  DCHECK_EQ(hidden_policy.bytes_limit_when_visible, kHiddenTabTileBytesLimit);
  DCHECK_EQ(hidden_policy.num_resources_limit, kHiddenTabTileNumResourcesLimit);

  // Transitioning WebContents visibility to HIDDEN triggers DelegatedFrameHost
  // surface eviction and signals the renderer compositor to drop tile memory to
  // 0 bytes (`CUTOFF_ALLOW_NOTHING`).
  web_contents->UpdateWebContentsVisibility(content::Visibility::HIDDEN);

  // Guard against active screen-capture/painting overrides: Chromium's
  // `WebContentsImpl::SetPageFrozen` DCHECKs `GetVisibility() != VISIBLE`.
  if (freeze_page &&
      web_contents->GetVisibility() == content::Visibility::HIDDEN) {
    // Public //content freeze API halts background timers & rAF and allows V8's
    // memory reducer to compact the isolate heap without Blink/V8 patches.
    web_contents->SetPageFrozen(true);
  }

  ReclaimPartitionAllocMemory(/*aggressive=*/false);
}

void ReclaimPartitionAllocMemory(bool aggressive) {
#if PA_BUILDFLAG(USE_PARTITION_ALLOC)
  if (auto* reclaimer = partition_alloc::MemoryReclaimer::Instance()) {
    if (aggressive) {
      reclaimer->ReclaimAll();
    } else {
      reclaimer->ReclaimNormal();
    }
  }
#else
  (void)aggressive;
#endif
}

void HandleMemoryPressure(
    base::MemoryPressureListener::MemoryPressureLevel level) {
  if (level == base::MemoryPressureListener::MEMORY_PRESSURE_LEVEL_NONE) {
    return;
  }

  // Notify Chromium's public MemoryPressureListener registry (cc::TileManager,
  // Blink caches, V8 Isolate::MemoryPressureNotification, GPU channels).
  base::MemoryPressureListener::NotifyMemoryPressure(level);

  const bool aggressive =
      (level == base::MemoryPressureListener::MEMORY_PRESSURE_LEVEL_CRITICAL);
  ReclaimPartitionAllocMemory(aggressive);
}

PetalContentRendererClient::PetalContentRendererClient() = default;
PetalContentRendererClient::~PetalContentRendererClient() = default;

void PetalContentRendererClient::RenderThreadStarted() {
  memory_pressure_listener_ = std::make_unique<base::MemoryPressureListener>(
      FROM_HERE,
      base::BindRepeating(&PetalContentRendererClient::OnMemoryPressure,
                          base::Unretained(this)));
}

void PetalContentRendererClient::OnMemoryPressure(
    base::MemoryPressureListener::MemoryPressureLevel level) {
  if (level == base::MemoryPressureListener::MEMORY_PRESSURE_LEVEL_CRITICAL) {
    ReclaimPartitionAllocMemory(/*aggressive=*/true);
  } else if (level ==
             base::MemoryPressureListener::MEMORY_PRESSURE_LEVEL_MODERATE) {
    ReclaimPartitionAllocMemory(/*aggressive=*/false);
  }
}

}  // namespace petal
