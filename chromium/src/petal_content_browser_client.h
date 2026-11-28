// Copyright (c) 2026 Romeu Couto — Petal Browser (MIT License)
//
// Public `content::ContentBrowserClient` subclass implementing >95% of Petal's
// Chromium //content integration without modifying Blink, V8, or //chrome.

#ifndef PETAL_CONTENT_PETAL_CONTENT_BROWSER_CLIENT_H_
#define PETAL_CONTENT_PETAL_CONTENT_BROWSER_CLIENT_H_

#include <cstddef>
#include <memory>
#include <string>
#include <vector>

#include "base/files/file_path.h"
#include "base/memory/memory_pressure_level.h"
#include "content/public/browser/content_browser_client.h"
#include "petal/include/petal_content_abi.h"
#include "petal/petal_memory_reclaim.h"
#include "services/network/public/mojom/network_context.mojom.h"
#include "third_party/blink/public/common/loader/url_loader_throttle.h"
#include "third_party/blink/public/common/user_agent/user_agent_metadata.h"
#include "third_party/blink/public/common/web_preferences/web_preferences.h"

namespace base {
class CommandLine;
}

namespace content {
class BrowserContext;
class BrowserMainParts;
class RenderProcessHost;
class SecurityPrincipal;
class SiteInstance;
class WebContents;
}  // namespace content

namespace url {
class Origin;
}

namespace petal {

// Runtime policy configuration passed from Rust (`petal-engine` -> `petal-ffi`).
struct PetalBrowserClientConfig {
  uint64_t bridge_token = 0;
  base::FilePath http_cache_dir;
  size_t memory_cache_cap_bytes = PETAL_HTTP_MEMORY_CACHE_DEFAULT_BYTES;
  size_t incognito_ram_cache_cap_bytes = PETAL_INCOGNITO_RAM_CACHE_MAX_BYTES;
  size_t max_renderer_pool_slots = 4;
  size_t v8_max_semi_space_size_mb = 8;
  size_t v8_max_old_space_size_mb = 512;
  uint32_t bfcache_size = 1;
  uint32_t bfcache_foreground_cache_size = 1;
  uint32_t bfcache_ttl_seconds = 60;
  size_t active_tab_tile_budget_bytes = kActiveTabTileBudgetDefaultBytes;
  bool enable_skia_graphite = true;
  bool enable_uma_zero_copy = true;
  bool adaptive_site_isolation = true;
  bool strict_site_isolation = false;
  bool network_service_in_process = false;
  std::vector<std::string> isolated_origin_patterns;
};

// Petal's public `content::ContentBrowserClient` implementation.
//
// Every extension point below maps directly to a Phase 2–5 milestone while
// keeping PartitionAlloc intact and enforcing Section 5C bloat exclusions.
class PetalContentBrowserClient final : public content::ContentBrowserClient {
 public:
  explicit PetalContentBrowserClient(PetalBrowserClientConfig config);
  ~PetalContentBrowserClient() override;

  PetalContentBrowserClient(const PetalContentBrowserClient&) = delete;
  PetalContentBrowserClient& operator=(const PetalContentBrowserClient&) = delete;

  // ---------------------------------------------------------------------------
  // Hook 1 (Prompt 2.1): Network request filtering via adblock-rust 0.13.x
  // precompiled FlatBuffers mmap (~10.34 MB) bridged across `petal::ffi`.
  // ---------------------------------------------------------------------------
  std::vector<std::unique_ptr<blink::URLLoaderThrottle>>
  CreateURLLoaderThrottles(
      const network::ResourceRequest& request,
      content::BrowserContext* browser_context,
      const base::RepeatingCallback<content::WebContents*()>& wc_getter,
      content::NavigationUIData* navigation_ui_data,
      content::FrameTreeNodeId frame_tree_node_id,
      std::optional<int64_t> navigation_id) override;

  // ---------------------------------------------------------------------------
  // Hook 2 (Prompt 1.2 / 2.2): Configure disk HTTP Simple Cache for Normal
  // profiles, strict 16 MB RAM cache cap for off-the-record Incognito profiles,
  // and zero network reporting / telemetry / domain reliability beacons.
  // ---------------------------------------------------------------------------
  void ConfigureNetworkContextParams(
      content::BrowserContext* context,
      bool in_memory,
      const base::FilePath& relative_partition_path,
      network::mojom::NetworkContextParams* network_context_params,
      cert_verifier::mojom::CertVerifierCreationParams*
          cert_verifier_creation_params) override;

  // ---------------------------------------------------------------------------
  // Hook 3 (Prompt 2.3 / 5.1): Clean reduced User-Agent / Client Hints metadata
  // with zero proprietary browser branding or high-entropy fingerprint bleed.
  // ---------------------------------------------------------------------------
  blink::UserAgentMetadata GetUserAgentMetadata() override;

  // ---------------------------------------------------------------------------
  // Hook 4 (Prompt 3.2): Adaptive site isolation balancing process security
  // against Petal's 192 / 427 / 437 MB PSS targets.
  // ---------------------------------------------------------------------------
  bool ShouldUseProcessPerSite(
      content::BrowserContext* browser_context,
      const content::SecurityPrincipal& security_principal) override;
  bool ShouldLockProcessToSite(content::BrowserContext* browser_context,
                               const GURL& effective_url) override;
  bool ShouldEnableStrictSiteIsolation() override;

  // ---------------------------------------------------------------------------
  // Hook 5 (Section 5C): Permanently disable Privacy Sandbox (Topics, FLEDGE /
  // Protected Audience, Attribution Reporting) by unconditionally returning
  // false for attestation checks.
  // ---------------------------------------------------------------------------
  bool IsPrivacySandboxReportingDestinationAttested(
      content::BrowserContext* browser_context,
      const url::Origin& destination_origin) override;

  // ---------------------------------------------------------------------------
  // Hook 6 (Prompt 1.2 / 3.1 / 3.3): Propagate audited Chromium 159 //content
  // switches (`--js-flags`, `--renderer-process-limit`, UMA zero-copy, Skia
  // Graphite, `BackForwardCache`, `SpareRendererForSitePerProcess` disablement)
  // and enforce native //content `WebPreferences` (`hyperlink_auditing_enabled = false`).
  // ---------------------------------------------------------------------------
  static void ApplyBrowserProcessStartupSwitches(
      base::CommandLine* command_line,
      const PetalBrowserClientConfig& config);

  void AppendExtraCommandLineSwitches(base::CommandLine* command_line,
                                      int child_process_id) override;

  void OverrideWebPreferences(content::WebContents* web_contents,
                              content::SiteInstance& main_frame_site,
                              blink::web_pref::WebPreferences* prefs) override;

  // ---------------------------------------------------------------------------
  // Hook 7 (Prompt 3.3): Forward OS memory pressure into Chromium's public
  // `MemoryPressureListener` + `PartitionAlloc::MemoryReclaimer::ReclaimAll()`
  // and expose the active/hidden `cc::ManagedMemoryPolicy`.
  // ---------------------------------------------------------------------------
  void OnMemoryPressure(base::MemoryPressureLevel level) const;

  cc::ManagedMemoryPolicy SelectTileMemoryPolicy(bool is_visible) const;

  const PetalBrowserClientConfig& config() const { return config_; }

 private:
  bool IsSensitiveOrIsolatedHost(const std::string& host) const;
  bool IsSensitiveOrIsolatedOrigin(const GURL& url) const;

  PetalBrowserClientConfig config_;
};

}  // namespace petal

#endif  // PETAL_CONTENT_PETAL_CONTENT_BROWSER_CLIENT_H_
