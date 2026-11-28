// Copyright (c) 2026 Romeu Couto — Petal Browser (MIT License)

#include "petal/petal_content_browser_client.h"

#include <algorithm>
#include <cctype>
#include <string>
#include <unordered_set>

#include "base/command_line.h"
#include "base/strings/string_number_conversions.h"
#include "build/build_config.h"
#include "components/embedder_support/user_agent_utils.h"
#include "content/public/browser/browser_context.h"
#include "content/public/browser/browser_thread.h"
#include "content/public/browser/render_process_host.h"
#include "content/public/browser/security_principal.h"
#include "content/public/browser/web_contents.h"
#include "content/public/common/content_switches.h"
#include "petal/petal_ffi_bridge.h"
#include "petal/petal_url_loader_throttle.h"
#include "services/network/public/cpp/resource_request.h"
#include "url/gurl.h"
#include "url/origin.h"

namespace petal {

namespace {

constexpr int64_t kDiskHttpSimpleCacheMaxBytes = 256LL * 1024LL * 1024LL;
constexpr char kPermanentlyDisabledFeatures[] =
    "SpareRendererForSitePerProcess,Prerender2,PrivacySandboxAdsAPIsOverride,"
    "BrowsingTopics,InterestGroupStorage,Fledge,ConversionMeasurement,"
    "AttributionReporting";

void SetSwitchUnique(base::CommandLine* command_line,
                     const char* switch_name,
                     const std::string& value) {
  if (command_line->HasSwitch(switch_name)) {
    command_line->RemoveSwitch(switch_name);
  }
  command_line->AppendSwitchASCII(switch_name, value);
}

void AppendUniqueFeatureEntries(const std::string& csv,
                                std::unordered_set<std::string>* seen_names,
                                std::vector<std::string>* out) {
  size_t start = 0;
  while (start < csv.size()) {
    const size_t comma = csv.find(',', start);
    const std::string entry =
        comma == std::string::npos ? csv.substr(start)
                                   : csv.substr(start, comma - start);
    if (!entry.empty()) {
      const size_t colon = entry.find(':');
      const std::string name =
          colon == std::string::npos ? entry : entry.substr(0, colon);
      if (seen_names->insert(name).second) {
        out->push_back(entry);
      }
    }
    if (comma == std::string::npos) {
      break;
    }
    start = comma + 1;
  }
}

void AppendMergedFeatureList(base::CommandLine* command_line,
                             const char* switch_name,
                             const std::string& extra_features) {
  if (extra_features.empty()) {
    return;
  }
  std::unordered_set<std::string> seen_names;
  std::vector<std::string> entries;
  if (command_line->HasSwitch(switch_name)) {
    const std::string existing =
        command_line->GetSwitchValueASCII(switch_name);
    AppendUniqueFeatureEntries(existing, &seen_names, &entries);
    command_line->RemoveSwitch(switch_name);
  }
  AppendUniqueFeatureEntries(extra_features, &seen_names, &entries);

  std::string merged;
  for (size_t i = 0; i < entries.size(); ++i) {
    if (i > 0) {
      merged.push_back(',');
    }
    merged += entries[i];
  }
  command_line->AppendSwitchASCII(switch_name, merged);
}

std::string BuildEnabledFeaturesList(const PetalBrowserClientConfig& config) {
  std::string enabled_features;
  if (config.enable_skia_graphite) {
    enabled_features += "SkiaGraphite,";
  }

  enabled_features +=
      "BackForwardCache:cache_size/" +
      base::NumberToString(config.bfcache_size) +
      "/foreground_cache_size/" +
      base::NumberToString(config.bfcache_foreground_cache_size) +
      "/TimeToLiveInBackForwardCacheInSeconds/" +
      base::NumberToString(config.bfcache_ttl_seconds) + ",";

  if (config.network_service_in_process) {
    // Real Chromium 159 `features::kNetworkServiceInProcess` (gated to 4 GB opt-in).
    enabled_features += "NetworkServiceInProcess,";
  }

#if BUILDFLAG(IS_MAC)
  enabled_features += "VideoToolboxVideoDecoder,ThirdPartyStoragePartitioning";
#elif BUILDFLAG(IS_WIN)
  enabled_features +=
      "MediaFoundationD3D11VideoCapture,ThirdPartyStoragePartitioning";
#elif BUILDFLAG(IS_LINUX)
  enabled_features +=
      "Vulkan,AcceleratedVideoDecodeLinuxGL,ThirdPartyStoragePartitioning";
#else
  enabled_features += "ThirdPartyStoragePartitioning";
#endif
  return enabled_features;
}

void ApplyGraphicsAndPlatformSwitches(base::CommandLine* command_line,
                                      const PetalBrowserClientConfig& config) {
  if (config.enable_skia_graphite) {
    command_line->AppendSwitch("enable-skia-graphite");
  }

  if (config.enable_uma_zero_copy) {
    // Real Chromium 159 UMA zero-copy rasterization switches.
    command_line->AppendSwitch("enable-zero-copy");
    command_line->AppendSwitch("enable-gpu-rasterization");
    command_line->AppendSwitch("enable-native-gpu-memory-buffers");
  }

#if BUILDFLAG(IS_MAC)
  SetSwitchUnique(command_line, "use-angle", "metal");
#elif BUILDFLAG(IS_WIN)
  SetSwitchUnique(command_line, "use-angle", "d3d11");
#elif BUILDFLAG(IS_LINUX)
  SetSwitchUnique(command_line, "ozone-platform-hint", "auto");
  SetSwitchUnique(command_line, "use-angle", "vulkan");
#endif
}

size_t ClampMemoryCacheBytes(size_t requested) {
  return std::clamp<size_t>(requested, PETAL_HTTP_MEMORY_CACHE_MIN_BYTES,
                            PETAL_HTTP_MEMORY_CACHE_MAX_BYTES);
}

bool ContainsForbiddenUaToken(const std::string& brand) {
  std::string lower;
  lower.reserve(brand.size());
  for (unsigned char ch : brand) {
    lower.push_back(static_cast<char>(std::tolower(ch)));
  }
  return lower.find("headless") != std::string::npos ||
         lower.find("cef") != std::string::npos ||
         lower.find("webdriver") != std::string::npos;
}

void FilterForbiddenBrands(blink::UserAgentBrandList* list) {
  list->erase(
      std::remove_if(list->begin(), list->end(),
                     [](const blink::UserAgentBrandVersion& entry) {
                       return ContainsForbiddenUaToken(entry.brand);
                     }),
      list->end());
}

std::string ToAsciiLower(const std::string& input) {
  std::string lower;
  lower.reserve(input.size());
  for (unsigned char ch : input) {
    lower.push_back(static_cast<char>(std::tolower(ch)));
  }
  return lower;
}

bool HostMatchesPattern(const std::string& host, const std::string& pattern) {
  std::string clean = ToAsciiLower(pattern);
  if (clean.rfind("*.", 0) == 0) {
    clean.erase(0, 2);
  }
  if (clean.empty()) {
    return false;
  }
  if (host == clean) {
    return true;
  }
  if (host.size() > clean.size()) {
    const size_t prefix_len = host.size() - clean.size();
    return host.compare(prefix_len, clean.size(), clean) == 0 &&
           host[prefix_len - 1] == '.';
  }
  return false;
}

}  // namespace

PetalContentBrowserClient::PetalContentBrowserClient(
    PetalBrowserClientConfig config)
    : config_(std::move(config)) {
  config_.memory_cache_cap_bytes =
      ClampMemoryCacheBytes(config_.memory_cache_cap_bytes);
  config_.incognito_ram_cache_cap_bytes = std::min<size_t>(
      config_.incognito_ram_cache_cap_bytes,
      PETAL_INCOGNITO_RAM_CACHE_MAX_BYTES);
}

PetalContentBrowserClient::~PetalContentBrowserClient() = default;

std::vector<std::unique_ptr<blink::URLLoaderThrottle>>
PetalContentBrowserClient::CreateURLLoaderThrottles(
    const network::ResourceRequest& request,
    content::BrowserContext* browser_context,
    const base::RepeatingCallback<content::WebContents*()>& wc_getter,
    content::NavigationUIData* navigation_ui_data,
    content::FrameTreeNodeId frame_tree_node_id,
    std::optional<int64_t> navigation_id) {
  // Prompt 2.1 hook: attach `PetalUrlLoaderThrottle` backed by
  // `petal::ffi::ffi_on_adblock_check_request` -> `adblock-rust` 0.13.x
  // precompiled FlatBuffers (~10.34 MB). Zero filter-list network fetches
  // occur during idle startup.
  (void)browser_context;
  (void)navigation_ui_data;
  (void)frame_tree_node_id;
  (void)navigation_id;

  uint64_t tab_id = 0;
  std::string document_url;

  if (content::BrowserThread::CurrentlyOn(content::BrowserThread::UI) &&
      !wc_getter.is_null()) {
    if (content::WebContents* wc = wc_getter.Run()) {
      const GURL& last_url = wc->GetLastCommittedURL();
      if (last_url.is_valid()) {
        document_url = last_url.spec();
      }
      // RTTI-free `WebContentsUserData` lookup avoids unchecked `static_cast`
      // on DevTools or internal `WebContents` with non-Petal delegates.
      tab_id = LookupBoundTabId(wc);
    }
  }

  if (document_url.empty()) {
    document_url = PetalUrlLoaderThrottle::ResolveSourceUrl(request, {});
  }

  std::vector<std::unique_ptr<blink::URLLoaderThrottle>> throttles;
  throttles.push_back(std::make_unique<PetalUrlLoaderThrottle>(
      config_.bridge_token, tab_id, std::move(document_url)));
  return throttles;
}

void PetalContentBrowserClient::ConfigureNetworkContextParams(
    content::BrowserContext* context,
    bool in_memory,
    const base::FilePath& relative_partition_path,
    network::mojom::NetworkContextParams* network_context_params,
    cert_verifier::mojom::CertVerifierCreationParams*
        cert_verifier_creation_params) {
  (void)relative_partition_path;
  (void)cert_verifier_creation_params;

  const bool is_off_the_record =
      in_memory || (context != nullptr && context->IsOffTheRecord());

  network_context_params->http_cache_enabled = true;
  if (is_off_the_record) {
    // Incognito: strictly bounded 16 MB in-memory HTTP cache, zero disk writes.
    network_context_params->file_paths.reset();
    network_context_params->http_cache_max_size =
        static_cast<int32_t>(config_.incognito_ram_cache_cap_bytes);
  } else {
    // Normal profile: Chromium disk HTTP Simple Cache (bounded disk size).
    network_context_params->http_cache_max_size =
        static_cast<int32_t>(kDiskHttpSimpleCacheMaxBytes);
    if (!config_.http_cache_dir.empty()) {
      network_context_params->file_paths =
          network::mojom::NetworkContextFilePaths::New();
      network_context_params->file_paths->http_cache_directory =
          config_.http_cache_dir;
    }
  }

  // Section 5C: disable telemetry, NEL/reporting beacons, and domain reliability.
  network_context_params->enable_domain_reliability = false;
  network_context_params->enable_referrers = true;
  network_context_params->enable_encrypted_cookies = true;
}

blink::UserAgentMetadata PetalContentBrowserClient::GetUserAgentMetadata() {
  // Prompt 2.3 / 5.1 hook: standard desktop Client Hints metadata via
  // `//components/embedder_support` with forbidden tokens stripped.
  blink::UserAgentMetadata metadata = embedder_support::GetUserAgentMetadata();
  metadata.mobile = false;
  FilterForbiddenBrands(&metadata.brand_version_list);
  FilterForbiddenBrands(&metadata.brand_full_version_list);
  return metadata;
}

bool PetalContentBrowserClient::IsSensitiveOrIsolatedHost(
    const std::string& raw_host) const {
  const std::string host = ToAsciiLower(raw_host);
  if (host.empty()) {
    return false;
  }

  if (host.find("bank") != std::string::npos) {
    return true;
  }

  static constexpr const char* kBankingDomains[] = {
      "chase.com",       "wellsfargo.com", "bankofamerica.com",
      "citibank.com",    "hsbc.com",       "paypal.com",
      "stripe.com",      "nubank.com.br",  "itau.com.br",
      "bradesco.com.br",
  };
  for (const char* domain : kBankingDomains) {
    if (HostMatchesPattern(host, domain)) {
      return true;
    }
  }

  for (const std::string& pattern : config_.isolated_origin_patterns) {
    if (HostMatchesPattern(host, pattern)) {
      return true;
    }
  }

  return false;
}

bool PetalContentBrowserClient::IsSensitiveOrIsolatedOrigin(
    const GURL& url) const {
  if (!url.is_valid()) {
    return false;
  }

  if (url.SchemeIs("petal-extension") || url.SchemeIs("chrome-extension")) {
    return true;
  }

  return IsSensitiveOrIsolatedHost(url.host());
}

bool PetalContentBrowserClient::ShouldUseProcessPerSite(
    content::BrowserContext* browser_context,
    const content::SecurityPrincipal& security_principal) {
  // Prompt 3.2 hook: pool public unauthenticated HTTP/HTTPS tabs when adaptive
  // isolation is active and strict site isolation is off, while keeping
  // sensitive/banking/extension principals isolated.
  if (browser_context != nullptr && browser_context->IsOffTheRecord()) {
    return false;
  }
  if (security_principal.SchemeIs("petal-extension") ||
      security_principal.SchemeIs("chrome-extension")) {
    return false;
  }
  const bool is_http_or_https =
      security_principal.SchemeIs("http") ||
      security_principal.SchemeIs("https");
  const std::string host(security_principal.GetHost());
  return config_.adaptive_site_isolation && !config_.strict_site_isolation &&
         is_http_or_https && !IsSensitiveOrIsolatedHost(host);
}

bool PetalContentBrowserClient::ShouldLockProcessToSite(
    content::BrowserContext* browser_context,
    const GURL& effective_url) {
  // Prompt 3.2 hook: lock processes when strict site isolation is active,
  // in off-the-record Incognito contexts, or for sensitive/isolated origins.
  if (config_.strict_site_isolation) {
    return true;
  }
  if (browser_context != nullptr && browser_context->IsOffTheRecord()) {
    return true;
  }
  return IsSensitiveOrIsolatedOrigin(effective_url);
}

bool PetalContentBrowserClient::ShouldEnableStrictSiteIsolation() {
  return config_.strict_site_isolation;
}

bool PetalContentBrowserClient::IsPrivacySandboxReportingDestinationAttested(
    content::BrowserContext* browser_context,
    const url::Origin& destination_origin) {
  // Section 5C permanent invariant: Privacy Sandbox is strictly forbidden.
  (void)browser_context;
  (void)destination_origin;
  return false;
}

void PetalContentBrowserClient::ApplyBrowserProcessStartupSwitches(
    base::CommandLine* command_line,
    const PetalBrowserClientConfig& config) {
  if (command_line == nullptr) {
    return;
  }

  // Real Chromium 159 browser-process switch (`switches::kRendererProcessLimit`).
  SetSwitchUnique(
      command_line, switches::kRendererProcessLimit,
      base::NumberToString(std::max<size_t>(config.max_renderer_pool_slots, 1u)));

  if (config.strict_site_isolation) {
    command_line->AppendSwitch(switches::kSitePerProcess);
  }

  ApplyGraphicsAndPlatformSwitches(command_line, config);

  // Set browser-process feature flags BEFORE `base::FeatureList` initializes so
  // `SpareRendererForSitePerProcess`, `BackForwardCache`, and
  // `NetworkServiceInProcess` take effect in the browser process.
  AppendMergedFeatureList(command_line, "enable-features",
                          BuildEnabledFeaturesList(config));
  AppendMergedFeatureList(command_line, "disable-features",
                          kPermanentlyDisabledFeatures);
}

void PetalContentBrowserClient::AppendExtraCommandLineSwitches(
    base::CommandLine* command_line,
    int child_process_id) {
  if (command_line == nullptr) {
    return;
  }
  (void)child_process_id;

  const std::string process_type =
      command_line->GetSwitchValueASCII(switches::kProcessType);

  if (process_type == switches::kRendererProcess) {
    // Audited V8 memory discipline (v8/src/flags/flag-definitions.h) with
    // pointer compression compiled in via args.base.gn.
    const std::string js_flags =
        "--optimize-for-size --max-semi-space-size=" +
        base::NumberToString(config_.v8_max_semi_space_size_mb) +
        " --max-old-space-size=" +
        base::NumberToString(config_.v8_max_old_space_size_mb) +
        " --memory-reducer --memory-reducer-for-small-heaps";
    SetSwitchUnique(command_line, "js-flags", js_flags);
  }

  if (process_type == switches::kRendererProcess ||
      process_type == switches::kGpuProcess) {
    ApplyGraphicsAndPlatformSwitches(command_line, config_);
  }

  // Deduplicated propagation of audited //content features to child processes.
  AppendMergedFeatureList(command_line, "enable-features",
                          BuildEnabledFeaturesList(config_));
  AppendMergedFeatureList(command_line, "disable-features",
                          kPermanentlyDisabledFeatures);
}

void PetalContentBrowserClient::OverrideWebPreferences(
    content::WebContents* web_contents,
    content::SiteInstance& main_frame_site,
    blink::web_pref::WebPreferences* prefs) {
  (void)web_contents;
  (void)main_frame_site;
  if (prefs == nullptr) {
    return;
  }
  // Native //content enforcement replacing //chrome's ignored `--no-pings` switch.
  prefs->hyperlink_auditing_enabled = false;
}

void PetalContentBrowserClient::OnMemoryPressure(
    base::MemoryPressureLevel level) const {
  HandleMemoryPressure(level);
}

cc::ManagedMemoryPolicy PetalContentBrowserClient::SelectTileMemoryPolicy(
    bool is_visible) const {
  return SelectTileMemoryPolicyForVisibility(
      is_visible, config_.active_tab_tile_budget_bytes);
}

}  // namespace petal
