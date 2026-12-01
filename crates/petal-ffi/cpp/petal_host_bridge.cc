// Copyright (c) 2026 Romeu Couto — Petal Browser (MIT License)
//
// C++20 `PetalHostBridge` implementation enforcing:
// 1. Strict dual-allocator isolation (C++ std::make_unique / PartitionAlloc vs
//    Rust rust::String / rust::Vec<T> via cxx). Zero raw malloc/free calls.
// 2. Strict BrowserThread::UI affinity on every public entry point.
// 3. Thread-safe UI task marshaling from BrowserThread::IO.
// 4. Value-copied event dispatch AFTER releasing map lookups/iterators so
//    tab-close mid-callback cannot cause UaF or iterator invalidation.

#include "petal_host_bridge.h"

#include <algorithm>
#include <cctype>
#include <cmath>
#include <sstream>
#include <utility>

#if defined(PETAL_CHROMIUM_CONTENT)
#include "base/files/file_path.h"
#include "base/functional/bind.h"
#include "base/memory/memory_pressure_level.h"
#include "base/memory/memory_pressure_listener.h"
#include "content/public/browser/browser_thread.h"
#include "content/public/browser/navigation_controller.h"
#include "content/public/browser/reload_type.h"
#include "content/public/browser/web_contents.h"
#include "petal/petal_browser_context.h"
#include "petal/petal_ffi_bridge.h"
#include "petal/petal_memory_reclaim.h"
#include "petal/petal_web_contents_delegate.h"
#include "ui/base/page_transition_types.h"
#include "url/gurl.h"
#endif

namespace petal::ffi {

namespace {

constexpr double kMinZoomFactor = 0.25;
constexpr double kDefaultZoomFactor = 1.0;
constexpr double kMaxZoomFactor = 5.0;
constexpr double kMinPdfScale = 0.1;
constexpr double kMaxPdfScale = 2.0;
// PDF specification user-unit ceiling (200 in = 14,400 pt); prevents UBSan
// `float-cast-overflow` when converting page dimensions to integer MediaBox points.
constexpr double kMaxPdfDimensionInches = 200.0;

constexpr uint64_t kActiveTabUssBytes = 48ULL * 1024ULL * 1024ULL;
constexpr uint64_t kActiveTabPssBytes = 54ULL * 1024ULL * 1024ULL;
constexpr uint64_t kThrottledTabUssBytes = 34ULL * 1024ULL * 1024ULL;
constexpr uint64_t kThrottledTabPssBytes = 40ULL * 1024ULL * 1024ULL;
constexpr uint64_t kFrozenTabUssBytes = 14ULL * 1024ULL * 1024ULL;
constexpr uint64_t kFrozenTabPssBytes = 18ULL * 1024ULL * 1024ULL;
constexpr uint64_t kDevToolsExtraUssBytes = 12ULL * 1024ULL * 1024ULL;
constexpr uint64_t kExtensionWorkerUssBytes = 8ULL * 1024ULL * 1024ULL;

std::string ToStdString(rust::Str s) {
  return std::string(s.data(), s.size());
}

std::string ToStdString(const rust::String& s) {
  return std::string(s.data(), s.size());
}

rust::String ToRustString(const std::string& s) {
  // Use lossy conversion so C++ builds with `-fno-exceptions` (Chromium //content)
  // never throw or abort on malformed UTF-8 sequences.
  return rust::String::lossy(s);
}

std::string ToLowerAscii(std::string value) {
  for (char& ch : value) {
    ch = static_cast<char>(std::tolower(static_cast<unsigned char>(ch)));
  }
  return value;
}

std::string TrimAscii(const std::string& value) {
  size_t start = 0;
  while (start < value.size() &&
         std::isspace(static_cast<unsigned char>(value[start])) != 0) {
    ++start;
  }
  size_t end = value.size();
  while (end > start &&
         std::isspace(static_cast<unsigned char>(value[end - 1])) != 0) {
    --end;
  }
  return value.substr(start, end - start);
}

FfiStatusResult MakeOkStatus() {
  return FfiStatusResult{FfiStatusCode::Ok, rust::String()};
}

FfiStatusResult MakeErrStatus(FfiStatusCode code, const std::string& msg) {
  return FfiStatusResult{code, ToRustString(msg)};
}

}  // namespace

#if defined(PETAL_CHROMIUM_CONTENT)
struct PetalHostBridge::LiveTab {
  LiveTab(uint64_t tab_id, uint64_t token, uint64_t generation,
          content::BrowserContext& context, std::function<void()> request_close)
      : delegate(tab_id, token, generation, std::move(request_close)),
        contents(delegate.CreateContents(context)) {}

  PetalWebContentsDelegate delegate;
  std::unique_ptr<content::WebContents> contents;
};
#endif

std::unique_ptr<PetalHostBridge> create_petal_host_bridge(
    const FfiRuntimeOptions& options) {
  return std::make_unique<PetalHostBridge>(options);
}

uint32_t petal_host_abi_version() {
  return PETAL_CONTENT_ABI_VERSION;
}

PetalHostBridge::PetalHostBridge(const FfiRuntimeOptions& options)
    : bridge_token_(options.bridge_token),
      ui_thread_id_(std::this_thread::get_id()),
      http_cache_dir_(ToStdString(options.http_cache_dir)),
      memory_cache_cap_bytes_(std::clamp<size_t>(
          options.memory_cache_cap_bytes,
          PETAL_HTTP_MEMORY_CACHE_MIN_BYTES,
          PETAL_HTTP_MEMORY_CACHE_MAX_BYTES)),
      incognito_ram_cache_cap_bytes_(std::min<size_t>(
          options.incognito_ram_cache_cap_bytes,
          PETAL_INCOGNITO_RAM_CACHE_MAX_BYTES)),
      max_renderer_pool_slots_(
          options.max_renderer_pool_slots == 0 ? 16 : options.max_renderer_pool_slots),
      enable_skia_graphite_(options.enable_skia_graphite),
      v8_pointer_compression_(options.v8_pointer_compression),
      ui_channel_(std::make_shared<UiTaskChannel>()) {}

void PetalHostBridge::CloseUiTaskChannel() {
  if (!ui_channel_) {
    return;
  }
  // Atomically mark closed and swap queued tasks out under lock so destroying
  // captured task objects happens strictly OUTSIDE `ui_channel_->mutex`
  // (prevents self-deadlock if a task destructor calls `PostTaskToChannel`).
  std::deque<std::function<void()>> discarded;
  {
    std::lock_guard<std::mutex> lock(ui_channel_->mutex);
    ui_channel_->alive.store(false, std::memory_order_release);
    discarded.swap(ui_channel_->queue);
  }
  discarded.clear();
}

PetalHostBridge::~PetalHostBridge() {
  // Atomically close the shared UI task channel first so any concurrent IO
  // thread posting via `std::weak_ptr<UiTaskChannel>` drops cleanly with zero UaF.
  CloseUiTaskChannel();
  const bool same_os_thread = (std::this_thread::get_id() == ui_thread_id_);
  const bool on_ui = CheckUiThread();
#if defined(PETAL_CHROMIUM_CONTENT)
  const bool late_shutdown_on_ui_thread =
      same_os_thread &&
      !content::BrowserThread::IsThreadInitialized(content::BrowserThread::UI);
  if (!on_ui && !late_shutdown_on_ui_thread) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
  }
  if ((on_ui || late_shutdown_on_ui_thread) && bridge_token_ != 0) {
    ::petal::UnbindAllWebContentsForBridge(bridge_token_);
  }
#else
  (void)same_os_thread;
  if (!on_ui) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
  }
#endif
  tabs_.clear();
  renderers_.clear();
  host_zoom_map_.clear();
  extension_workers_.clear();
  shut_down_ = true;
}

bool PetalHostBridge::CheckUiThread() const {
#if defined(PETAL_CHROMIUM_CONTENT)
  if (!content::BrowserThread::CurrentlyOn(content::BrowserThread::UI)) {
    return false;
  }
#endif
  return std::this_thread::get_id() == ui_thread_id_;
}

bool PetalHostBridge::is_on_ui_thread() const {
  return CheckUiThread();
}

uint64_t PetalHostBridge::ui_thread_violation_count() const {
  return ui_thread_violations_.load(std::memory_order_acquire);
}

size_t PetalHostBridge::effective_memory_cache_cap_bytes() const {
  return memory_cache_cap_bytes_;
}

FfiHostRuntimeInfo PetalHostBridge::runtime_info() const {
  FfiHostRuntimeInfo info{};
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return info;
  }
  info.http_cache_dir = ToRustString(http_cache_dir_);
  info.memory_cache_cap_bytes = memory_cache_cap_bytes_;
  info.incognito_ram_cache_cap_bytes = incognito_ram_cache_cap_bytes_;
  info.max_renderer_pool_slots = max_renderer_pool_slots_;
  info.enable_skia_graphite = enable_skia_graphite_;
  info.v8_pointer_compression = v8_pointer_compression_;
  return info;
}

std::weak_ptr<PetalHostBridge::UiTaskChannel>
PetalHostBridge::GetUiTaskChannel() const {
  return ui_channel_;
}

void PetalHostBridge::PostTaskToChannel(
    const std::weak_ptr<UiTaskChannel>& channel,
    std::function<void()> task) {
  auto locked_channel = channel.lock();
  if (!locked_channel ||
      !locked_channel->alive.load(std::memory_order_acquire)) {
    return;
  }

  auto wrapped = [weak_ch = channel, fn = std::move(task)]() mutable {
    auto ch = weak_ch.lock();
    if (!ch || !ch->alive.load(std::memory_order_acquire)) {
      return;
    }
    fn();
  };

#if defined(PETAL_CHROMIUM_CONTENT)
  if (!content::BrowserThread::IsThreadInitialized(content::BrowserThread::UI)) {
    return;
  }
  content::GetUIThreadTaskRunner({})->PostTask(
      FROM_HERE, base::BindOnce(
                     [](std::function<void()> cb) { cb(); },
                     std::move(wrapped)));
#else
  std::function<void()> rejected;
  {
    std::lock_guard<std::mutex> lock(locked_channel->mutex);
    if (!locked_channel->alive.load(std::memory_order_acquire)) {
      rejected = std::move(wrapped);
    } else if (locked_channel->queue.size() >= kMaxUiTaskQueueDepth) {
      locked_channel->dropped_tasks.fetch_add(1, std::memory_order_relaxed);
      rejected = std::move(wrapped);
    } else {
      locked_channel->queue.push_back(std::move(wrapped));
    }
  }
  // Destroy any rejected task strictly outside `locked_channel->mutex`.
  rejected = nullptr;
#endif
}

void PetalHostBridge::PostTaskToUiThread(std::function<void()> task) {
  PostTaskToChannel(ui_channel_, std::move(task));
}

size_t PetalHostBridge::pump_ui_tasks() {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return 0;
  }
  if (!ui_channel_ || !ui_channel_->alive.load(std::memory_order_acquire)) {
    return 0;
  }

  // Drain under lock into a local deque so callbacks/tasks never run while
  // holding `ui_channel_->mutex` (prevents self-deadlock if a task posts another).
  std::deque<std::function<void()>> local_tasks;
  {
    std::lock_guard<std::mutex> lock(ui_channel_->mutex);
    local_tasks.swap(ui_channel_->queue);
  }

  size_t executed = 0;
  for (auto& task : local_tasks) {
    if (!ui_channel_ || !ui_channel_->alive.load(std::memory_order_acquire)) {
      break;
    }
    if (task) {
      task();
      task = nullptr;
      ++executed;
    }
  }
  // Destroy any remaining cancelled tasks strictly outside `ui_channel_->mutex`.
  local_tasks.clear();
  return executed;
}

FfiEngineEvent PetalHostBridge::MakeBaseEvent(FfiEventKind kind,
                                              uint64_t tab_id,
                                              uint64_t generation) const {
  FfiEngineEvent ev{};
  ev.bridge_token = bridge_token_;
  ev.kind = kind;
  ev.tab_id = tab_id;
  ev.generation = generation;
  ev.profile = FfiProfileMode::Normal;
  ev.nav_kind = FfiNavigationKind::NativeHome;
  ev.from_lifecycle = FfiTabLifecycleState::Active;
  ev.to_lifecycle = FfiTabLifecycleState::Active;
  ev.reload_mode = FfiReloadMode::Normal;
  ev.pressure_level = FfiMemoryPressureLevel::Moderate;
  ev.flag = false;
  ev.focus_through_tab = false;
  ev.has_pid = false;
  ev.pid = 0;
  ev.zoom_factor = kDefaultZoomFactor;
  ev.match_ordinal = 0;
  ev.total_matches = 0;
  ev.reclaimed_bytes = 0;
  ev.discarded_tabs = 0;
  ev.terminated_workers = 0;
  ev.text_primary = rust::String();
  return ev;
}

void PetalHostBridge::EmitEvent(FfiEngineEvent event) const {
  // Strictly enforce BrowserThread::UI on event emission so Rust-allocated
  // `rust::String` payloads are always created and drained on the UI thread.
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return;
  }
  // Always invoke Rust's non-blocking bounded MPSC enqueue callback AFTER all
  // C++ state mutations have completed and no map iterators are held.
  if (is_bridge_token_active(bridge_token_)) {
    on_engine_event(std::move(event));
  }
}

bool PetalHostBridge::IsNativeSurface(FfiNavigationKind kind) {
  return kind == FfiNavigationKind::NativeHome ||
         kind == FfiNavigationKind::NativeBookmarks ||
         kind == FfiNavigationKind::NativeDownloads ||
         kind == FfiNavigationKind::NativeHistory;
}

bool PetalHostBridge::ValidateTarget(FfiNavigationKind kind,
                                     const std::string& url,
                                     std::string* error_out) {
  if (IsNativeSurface(kind)) {
    return true;
  }
  const std::string trimmed = TrimAscii(url);
  if (trimmed.empty()) {
    *error_out = "URL must not be empty";
    return false;
  }
  const std::string lowered = ToLowerAscii(trimmed);
  if (lowered.rfind("chrome://", 0) == 0 ||
      lowered.rfind("chrome-extension://", 0) == 0) {
    *error_out = "forbidden //chrome internal URL scheme";
    return false;
  }
  const bool supported_scheme =
      lowered.rfind("https://", 0) == 0 || lowered.rfind("http://", 0) == 0 ||
      lowered.rfind("about:", 0) == 0 || lowered.rfind("data:", 0) == 0 ||
      lowered.rfind("file://", 0) == 0;
  if (!supported_scheme) {
    *error_out = "unsupported URL scheme: " + trimmed;
    return false;
  }
  return true;
}

std::string PetalHostBridge::ExtractHostKey(FfiNavigationKind kind,
                                            const std::string& url) {
  if (kind == FfiNavigationKind::NativeHome) {
    return "petal://home";
  }
  if (kind == FfiNavigationKind::NativeBookmarks) {
    return "petal://bookmarks";
  }
  if (kind == FfiNavigationKind::NativeDownloads) {
    return "petal://downloads";
  }
  if (kind == FfiNavigationKind::NativeHistory) {
    return "petal://history";
  }
  std::string trimmed = TrimAscii(url);
  const size_t scheme_pos = trimmed.find("://");
  std::string rest =
      scheme_pos == std::string::npos ? trimmed : trimmed.substr(scheme_pos + 3);
  const size_t delim_pos = rest.find_first_of("/?#");
  std::string authority =
      delim_pos == std::string::npos ? rest : rest.substr(0, delim_pos);
  const size_t at_pos = authority.rfind('@');
  if (at_pos != std::string::npos) {
    authority = authority.substr(at_pos + 1);
  }
  return ToLowerAscii(authority);
}

void PetalHostBridge::ComputeTabMemory(const TabRecord& tab,
                                       uint64_t* uss_out,
                                       uint64_t* pss_out) {
  if (!tab.has_renderer_pid || tab.history.empty() ||
      IsNativeSurface(tab.history[tab.history_index].nav_kind)) {
    *uss_out = 0;
    *pss_out = 0;
    return;
  }
  uint64_t uss = 0;
  uint64_t pss = 0;
  switch (tab.lifecycle) {
    case FfiTabLifecycleState::Active:
      uss = kActiveTabUssBytes;
      pss = kActiveTabPssBytes;
      break;
    case FfiTabLifecycleState::BackgroundThrottled:
      uss = kThrottledTabUssBytes;
      pss = kThrottledTabPssBytes;
      break;
    case FfiTabLifecycleState::Frozen:
      uss = kFrozenTabUssBytes;
      pss = kFrozenTabPssBytes;
      break;
    case FfiTabLifecycleState::Discarded:
      uss = 0;
      pss = 0;
      break;
  }
  if (tab.devtools_open && uss > 0) {
    uss += kDevToolsExtraUssBytes;
    pss += kDevToolsExtraUssBytes;
  }
  *uss_out = uss;
  *pss_out = pss;
}

uint32_t PetalHostBridge::AllocateRendererForTab(uint64_t tab_id,
                                                 FfiProfileMode profile,
                                                 bool force_fresh_pid) {
  if (!force_fresh_pid && renderers_.size() >= max_renderer_pool_slots_) {
    // Reuse the least-loaded renderer matching the exact profile (never mix
    // Normal and Incognito storage/process isolation domains).
    RendererSlot* best_slot = nullptr;
    for (auto& [pid, slot] : renderers_) {
      (void)pid;
      if (slot.profile == profile &&
          (best_slot == nullptr ||
           slot.attached_tabs.size() < best_slot->attached_tabs.size())) {
        best_slot = &slot;
      }
    }
    if (best_slot != nullptr) {
      auto& tabs = best_slot->attached_tabs;
      if (std::find(tabs.begin(), tabs.end(), tab_id) == tabs.end()) {
        tabs.push_back(tab_id);
      }
      return best_slot->pid;
    }
  }

  const uint32_t pid = next_pid_++;
  RendererSlot slot;
  slot.pid = pid;
  slot.profile = profile;
  slot.attached_tabs.push_back(tab_id);
  renderers_.emplace(pid, std::move(slot));
  return pid;
}

void PetalHostBridge::DetachTabFromRenderer(TabRecord& tab) {
  if (!tab.has_renderer_pid) {
    return;
  }
  const uint32_t pid = tab.renderer_pid;
  tab.has_renderer_pid = false;
  tab.renderer_pid = 0;

  auto it = renderers_.find(pid);
  if (it != renderers_.end()) {
    auto& tabs = it->second.attached_tabs;
    tabs.erase(std::remove(tabs.begin(), tabs.end(), tab.id), tabs.end());
    if (tabs.empty()) {
      renderers_.erase(it);
    }
  }
}

void PetalHostBridge::EnsureRendererMatchesState(TabRecord& tab,
                                                 bool force_fresh_pid) {
  const bool needs_renderer =
      !tab.history.empty() &&
      !IsNativeSurface(tab.history[tab.history_index].nav_kind) &&
      tab.lifecycle != FfiTabLifecycleState::Discarded;

  if (!needs_renderer) {
    DetachTabFromRenderer(tab);
    return;
  }
  if (force_fresh_pid) {
    DetachTabFromRenderer(tab);
  }
  if (!tab.has_renderer_pid) {
    tab.renderer_pid = AllocateRendererForTab(tab.id, tab.profile, force_fresh_pid);
    tab.has_renderer_pid = true;
  }
}

FfiTabResult PetalHostBridge::create_tab(const FfiCreateTabParams& params) {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return FfiTabResult{FfiStatusCode::WrongThread, 0, 0,
                        ToRustString("create_tab called off BrowserThread::UI")};
  }
  if (shut_down_) {
    return FfiTabResult{FfiStatusCode::EngineShutDown, 0, 0,
                        ToRustString("engine has already shut down")};
  }

  const std::string url = ToStdString(params.url);
  std::string validation_err;
  if (!ValidateTarget(params.nav_kind, url, &validation_err)) {
    return FfiTabResult{FfiStatusCode::InvalidTarget, 0, 0,
                        ToRustString(validation_err)};
  }

  const uint64_t tab_id = next_tab_id_++;
  const uint64_t generation = next_generation_++;

  TabRecord tab;
  tab.id = tab_id;
  tab.generation = generation;
  tab.profile = params.profile;
  tab.lifecycle = FfiTabLifecycleState::Active;
  tab.pinned = params.pinned;
  const std::string host_key = ExtractHostKey(params.nav_kind, url);
  auto zoom_it = host_zoom_map_.find(host_key);
  tab.zoom_factor = zoom_it == host_zoom_map_.end() ? kDefaultZoomFactor : zoom_it->second;

  HistoryRecord initial;
  initial.nav_kind = params.nav_kind;
  initial.url = IsNativeSurface(params.nav_kind) ? std::string() : url;
  initial.title = IsNativeSurface(params.nav_kind) ? host_key : url;
  initial.scroll_y_px = 0;
  tab.history.push_back(std::move(initial));
  tab.history_index = 0;

  const FfiNavigationKind nav_kind = params.nav_kind;
  const FfiProfileMode profile = params.profile;
#if defined(PETAL_CHROMIUM_CONTENT)
  if (!IsNativeSurface(nav_kind)) {
    auto status = NavigateChromiumTab(tab, url);
    if (status.status != FfiStatusCode::Ok) {
      return FfiTabResult{status.status, 0, 0, std::move(status.error_message)};
    }
  }
#else
  EnsureRendererMatchesState(tab, false);
#endif
  tabs_.emplace(tab_id, std::move(tab));

  // Emit value-copied events AFTER map insertion completes.
  FfiEngineEvent created = MakeBaseEvent(FfiEventKind::TabCreated, tab_id, generation);
  created.profile = profile;
  EmitEvent(std::move(created));

#if defined(PETAL_CHROMIUM_CONTENT)
  if (!IsNativeSurface(nav_kind)) {
    return FfiTabResult{FfiStatusCode::Ok, tab_id, generation, rust::String()};
  }
#endif
  FfiEngineEvent committed =
      MakeBaseEvent(FfiEventKind::NavigationCommitted, tab_id, generation);
  committed.nav_kind = nav_kind;
  committed.text_primary = IsNativeSurface(nav_kind) ? rust::String() : ToRustString(url);
  EmitEvent(std::move(committed));

  return FfiTabResult{FfiStatusCode::Ok, tab_id, generation, rust::String()};
}

FfiStatusResult PetalHostBridge::destroy_tab(uint64_t tab_id) {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return MakeErrStatus(FfiStatusCode::WrongThread,
                         "destroy_tab called off BrowserThread::UI");
  }
  if (shut_down_) {
    return MakeErrStatus(FfiStatusCode::EngineShutDown,
                         "engine has already shut down");
  }

  auto it = tabs_.find(tab_id);
  if (it == tabs_.end()) {
    return MakeErrStatus(FfiStatusCode::TabNotFound, "tab not found");
  }

  const uint64_t generation = it->second.generation;
  DetachTabFromRenderer(it->second);
  tabs_.erase(it);
#if defined(PETAL_CHROMIUM_CONTENT)
  if (bridge_token_ != 0) {
    ::petal::UnbindTabWebContents(bridge_token_, tab_id, generation);
  }
#endif

  // Safe: map entry is fully erased before invoking Rust callback.
  EmitEvent(MakeBaseEvent(FfiEventKind::TabDestroyed, tab_id, generation));
  return MakeOkStatus();
}

FfiStatusResult PetalHostBridge::navigate(uint64_t tab_id,
                                          FfiNavigationKind nav_kind,
                                          rust::Str url) {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return MakeErrStatus(FfiStatusCode::WrongThread,
                         "navigate called off BrowserThread::UI");
  }
  if (shut_down_) {
    return MakeErrStatus(FfiStatusCode::EngineShutDown,
                         "engine has already shut down");
  }

  const std::string url_str = ToStdString(url);
  std::string validation_err;
  if (!ValidateTarget(nav_kind, url_str, &validation_err)) {
    return MakeErrStatus(FfiStatusCode::InvalidTarget, validation_err);
  }

  auto it = tabs_.find(tab_id);
  if (it == tabs_.end()) {
    return MakeErrStatus(FfiStatusCode::TabNotFound, "tab not found");
  }

  TabRecord& tab = it->second;
  const uint64_t generation = tab.generation;
#if defined(PETAL_CHROMIUM_CONTENT)
  if (!IsNativeSurface(nav_kind)) {
    return NavigateChromiumTab(tab, url_str);
  }
  tab.live.reset();
  tab.history.clear();
  tab.history_index = 0;
#endif
  const FfiTabLifecycleState prev_lifecycle = tab.lifecycle;
  bool lifecycle_changed = false;
  if (tab.lifecycle == FfiTabLifecycleState::Discarded) {
    tab.lifecycle = FfiTabLifecycleState::Active;
    lifecycle_changed = true;
  }

  if (tab.history_index + 1 < tab.history.size()) {
    tab.history.resize(tab.history_index + 1);
  }
  const std::string host_key = ExtractHostKey(nav_kind, url_str);
  HistoryRecord entry;
  entry.nav_kind = nav_kind;
  entry.url = IsNativeSurface(nav_kind) ? std::string() : url_str;
  entry.title = IsNativeSurface(nav_kind) ? host_key : url_str;
  entry.scroll_y_px = 0;
  tab.history.push_back(std::move(entry));
  tab.history_index = tab.history.size() - 1;
  tab.active_find_query.clear();
  tab.active_find_ordinal = 0;

  auto zoom_it = host_zoom_map_.find(host_key);
  tab.zoom_factor = zoom_it == host_zoom_map_.end() ? kDefaultZoomFactor : zoom_it->second;

  EnsureRendererMatchesState(tab, false);

  if (lifecycle_changed) {
    FfiEngineEvent lc =
        MakeBaseEvent(FfiEventKind::LifecycleChanged, tab_id, generation);
    lc.from_lifecycle = prev_lifecycle;
    lc.to_lifecycle = FfiTabLifecycleState::Active;
    EmitEvent(std::move(lc));
  }

  FfiEngineEvent committed =
      MakeBaseEvent(FfiEventKind::NavigationCommitted, tab_id, generation);
  committed.nav_kind = nav_kind;
  committed.text_primary =
      IsNativeSurface(nav_kind) ? rust::String() : ToRustString(url_str);
  EmitEvent(std::move(committed));

  return MakeOkStatus();
}

#if defined(PETAL_CHROMIUM_CONTENT)
FfiStatusResult PetalHostBridge::NavigateChromiumTab(TabRecord& tab,
                                                    const std::string& url) {
  const GURL target(url);
  if (!target.is_valid() || !target.SchemeIsHTTPOrHTTPS()) {
    return MakeErrStatus(FfiStatusCode::InvalidTarget,
                         "the address must be a valid HTTP or HTTPS URL");
  }
  if (!tab.live) {
    const bool incognito = tab.profile == FfiProfileMode::Incognito;
    auto& context = incognito ? incognito_context_ : normal_context_;
    if (!context) {
      base::FilePath profile_path;
      if (!incognito) {
        const auto cache_dir = base::FilePath::FromUTF8Unsafe(http_cache_dir_);
        if (!cache_dir.IsAbsolute()) {
          return MakeErrStatus(FfiStatusCode::InvalidArgument,
                               "live Chromium needs an absolute cache path");
        }
        // Keep profile data out of the cache directory so cache eviction
        // cannot delete cookies or site storage.
        profile_path = cache_dir.AddExtension(FILE_PATH_LITERAL("profile"));
        if (profile_path.empty()) {
          return MakeErrStatus(FfiStatusCode::InvalidArgument,
                               "cache path must name a dedicated directory");
        }
      }
      context = std::make_unique<PetalBrowserContext>(incognito, profile_path);
    }
    const auto request_close = [this, tab_id = tab.id,
                                generation = tab.generation] {
      // A page can close itself from inside a delegate callback. Defer the
      // destruction until Chromium has returned from that callback.
      PostTaskToUiThread([this, tab_id, generation] {
        auto it = tabs_.find(tab_id);
        if (it != tabs_.end() && it->second.generation == generation &&
            it->second.live && it->second.live->delegate.close_requested()) {
          (void)destroy_tab(tab_id);
        }
      });
    };
    tab.live = std::make_unique<LiveTab>(tab.id, bridge_token_, tab.generation,
                                         *context, request_close);
  }
  content::NavigationController::LoadURLParams params(target);
  params.transition_type = ui::PAGE_TRANSITION_TYPED;
  if (!tab.live->contents->GetController().LoadURLWithParamsForResult(params)) {
    return MakeErrStatus(FfiStatusCode::BackendUnavailable,
                         "Chromium did not start the navigation");
  }
  return MakeOkStatus();
}
#endif

FfiBoolResult PetalHostBridge::go_back(uint64_t tab_id) {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return FfiBoolResult{FfiStatusCode::WrongThread, false,
                         ToRustString("go_back called off BrowserThread::UI")};
  }
  if (shut_down_) {
    return FfiBoolResult{FfiStatusCode::EngineShutDown, false,
                         ToRustString("engine has already shut down")};
  }

  auto it = tabs_.find(tab_id);
  if (it == tabs_.end()) {
    return FfiBoolResult{FfiStatusCode::TabNotFound, false,
                         ToRustString("tab not found")};
  }

  TabRecord& tab = it->second;
#if defined(PETAL_CHROMIUM_CONTENT)
  if (tab.live) {
    auto& controller = tab.live->contents->GetController();
    const bool moved = controller.CanGoBack();
    if (moved) {
      controller.GoBack();
    }
    return FfiBoolResult{FfiStatusCode::Ok, moved, rust::String()};
  }
#endif
  if (tab.history_index == 0) {
    return FfiBoolResult{FfiStatusCode::Ok, false, rust::String()};
  }

  --tab.history_index;
  const uint64_t generation = tab.generation;
  const auto nav_kind = tab.history[tab.history_index].nav_kind;
  const std::string url = tab.history[tab.history_index].url;
  const std::string host_key = ExtractHostKey(nav_kind, url);
  auto zoom_it = host_zoom_map_.find(host_key);
  tab.zoom_factor = zoom_it == host_zoom_map_.end() ? kDefaultZoomFactor : zoom_it->second;
  tab.active_find_query.clear();
  tab.active_find_ordinal = 0;
  EnsureRendererMatchesState(tab, false);

  FfiEngineEvent committed =
      MakeBaseEvent(FfiEventKind::NavigationCommitted, tab_id, generation);
  committed.nav_kind = nav_kind;
  committed.text_primary = ToRustString(url);
  EmitEvent(std::move(committed));

  return FfiBoolResult{FfiStatusCode::Ok, true, rust::String()};
}

FfiBoolResult PetalHostBridge::go_forward(uint64_t tab_id) {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return FfiBoolResult{FfiStatusCode::WrongThread, false,
                         ToRustString("go_forward called off BrowserThread::UI")};
  }
  if (shut_down_) {
    return FfiBoolResult{FfiStatusCode::EngineShutDown, false,
                         ToRustString("engine has already shut down")};
  }

  auto it = tabs_.find(tab_id);
  if (it == tabs_.end()) {
    return FfiBoolResult{FfiStatusCode::TabNotFound, false,
                         ToRustString("tab not found")};
  }

  TabRecord& tab = it->second;
#if defined(PETAL_CHROMIUM_CONTENT)
  if (tab.live) {
    auto& controller = tab.live->contents->GetController();
    const bool moved = controller.CanGoForward();
    if (moved) {
      controller.GoForward();
    }
    return FfiBoolResult{FfiStatusCode::Ok, moved, rust::String()};
  }
#endif
  if (tab.history_index + 1 >= tab.history.size()) {
    return FfiBoolResult{FfiStatusCode::Ok, false, rust::String()};
  }

  ++tab.history_index;
  const uint64_t generation = tab.generation;
  const auto nav_kind = tab.history[tab.history_index].nav_kind;
  const std::string url = tab.history[tab.history_index].url;
  const std::string host_key = ExtractHostKey(nav_kind, url);
  auto zoom_it = host_zoom_map_.find(host_key);
  tab.zoom_factor = zoom_it == host_zoom_map_.end() ? kDefaultZoomFactor : zoom_it->second;
  tab.active_find_query.clear();
  tab.active_find_ordinal = 0;
  EnsureRendererMatchesState(tab, false);

  FfiEngineEvent committed =
      MakeBaseEvent(FfiEventKind::NavigationCommitted, tab_id, generation);
  committed.nav_kind = nav_kind;
  committed.text_primary = ToRustString(url);
  EmitEvent(std::move(committed));

  return FfiBoolResult{FfiStatusCode::Ok, true, rust::String()};
}

FfiSerializedHistory PetalHostBridge::serialize_history(uint64_t tab_id) const {
  FfiSerializedHistory out{};
  out.current_index = 0;
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    out.status = FfiStatusCode::WrongThread;
    out.error_message =
        ToRustString("serialize_history called off BrowserThread::UI");
    return out;
  }
  if (shut_down_) {
    out.status = FfiStatusCode::EngineShutDown;
    out.error_message = ToRustString("engine has already shut down");
    return out;
  }
  auto it = tabs_.find(tab_id);
  if (it == tabs_.end()) {
    out.status = FfiStatusCode::TabNotFound;
    out.error_message = ToRustString("tab not found");
    return out;
  }

  out.status = FfiStatusCode::Ok;
  out.current_index = it->second.history_index;
  for (const auto& rec : it->second.history) {
    FfiHistoryEntry entry{};
    entry.nav_kind = rec.nav_kind;
    entry.url = ToRustString(rec.url);
    entry.title = ToRustString(rec.title);
    entry.scroll_y_px = rec.scroll_y_px;
    out.entries.push_back(std::move(entry));
  }
  return out;
}

FfiStatusResult PetalHostBridge::restore_history(
    uint64_t tab_id,
    const FfiSerializedHistory& history) {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return MakeErrStatus(FfiStatusCode::WrongThread,
                         "restore_history called off BrowserThread::UI");
  }
  if (shut_down_) {
    return MakeErrStatus(FfiStatusCode::EngineShutDown,
                         "engine has already shut down");
  }
  if (history.entries.empty() || history.current_index >= history.entries.size()) {
    return MakeErrStatus(FfiStatusCode::InvalidArgument,
                         "serialized history empty or current_index out of bounds");
  }

  auto it = tabs_.find(tab_id);
  if (it == tabs_.end()) {
    return MakeErrStatus(FfiStatusCode::TabNotFound, "tab not found");
  }

  std::vector<HistoryRecord> validated;
  validated.reserve(history.entries.size());
  for (const auto& entry : history.entries) {
    std::string url_str = ToStdString(entry.url);
    std::string err;
    if (!ValidateTarget(entry.nav_kind, url_str, &err)) {
      return MakeErrStatus(FfiStatusCode::InvalidTarget, err);
    }
    HistoryRecord rec;
    rec.nav_kind = entry.nav_kind;
    rec.url = IsNativeSurface(entry.nav_kind) ? std::string() : std::move(url_str);
    rec.title = ToStdString(entry.title);
    rec.scroll_y_px = entry.scroll_y_px;
    validated.push_back(std::move(rec));
  }

  TabRecord& tab = it->second;
  const uint64_t generation = tab.generation;
  tab.history = std::move(validated);
  tab.history_index = history.current_index;
  const auto nav_kind = tab.history[tab.history_index].nav_kind;
  const std::string url = tab.history[tab.history_index].url;
  const std::string host_key = ExtractHostKey(nav_kind, url);
  auto zoom_it = host_zoom_map_.find(host_key);
  tab.zoom_factor = zoom_it == host_zoom_map_.end() ? kDefaultZoomFactor : zoom_it->second;
  EnsureRendererMatchesState(tab, false);

  FfiEngineEvent committed =
      MakeBaseEvent(FfiEventKind::NavigationCommitted, tab_id, generation);
  committed.nav_kind = nav_kind;
  committed.text_primary = ToRustString(url);
  EmitEvent(std::move(committed));

  return MakeOkStatus();
}

FfiStatusResult PetalHostBridge::set_lifecycle_state(
    uint64_t tab_id,
    FfiTabLifecycleState state) {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return MakeErrStatus(FfiStatusCode::WrongThread,
                         "set_lifecycle_state called off BrowserThread::UI");
  }
  if (shut_down_) {
    return MakeErrStatus(FfiStatusCode::EngineShutDown,
                         "engine has already shut down");
  }

  auto it = tabs_.find(tab_id);
  if (it == tabs_.end()) {
    return MakeErrStatus(FfiStatusCode::TabNotFound, "tab not found");
  }

  TabRecord& tab = it->second;
  if (tab.lifecycle == state) {
    return MakeOkStatus();
  }
  const uint64_t generation = tab.generation;
  const FfiTabLifecycleState prev = tab.lifecycle;
  tab.lifecycle = state;
  if (state == FfiTabLifecycleState::Discarded) {
    tab.devtools_open = false;
    tab.active_find_query.clear();
    tab.active_find_ordinal = 0;
  }
  EnsureRendererMatchesState(tab, false);

  FfiEngineEvent ev =
      MakeBaseEvent(FfiEventKind::LifecycleChanged, tab_id, generation);
  ev.from_lifecycle = prev;
  ev.to_lifecycle = state;
  EmitEvent(std::move(ev));
  return MakeOkStatus();
}

FfiStatusResult PetalHostBridge::reload(uint64_t tab_id, FfiReloadMode mode) {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return MakeErrStatus(FfiStatusCode::WrongThread,
                         "reload called off BrowserThread::UI");
  }
  if (shut_down_) {
    return MakeErrStatus(FfiStatusCode::EngineShutDown,
                         "engine has already shut down");
  }

  auto it = tabs_.find(tab_id);
  if (it == tabs_.end()) {
    return MakeErrStatus(FfiStatusCode::TabNotFound, "tab not found");
  }

  TabRecord& tab = it->second;
#if defined(PETAL_CHROMIUM_CONTENT)
  if (tab.live) {
    if (mode == FfiReloadMode::CleanProcess) {
      return MakeErrStatus(FfiStatusCode::BackendUnavailable,
                           "clean-process reload is not wired for Chromium");
    }
    const auto reload_type = mode == FfiReloadMode::BypassingCache
                                 ? content::ReloadType::BYPASSING_CACHE
                                 : content::ReloadType::NORMAL;
    tab.live->contents->GetController().Reload(reload_type, true);
    return MakeOkStatus();
  }
#endif
  const uint64_t generation = tab.generation;
  const FfiTabLifecycleState prev = tab.lifecycle;
  bool revived = false;
  if (tab.lifecycle == FfiTabLifecycleState::Discarded) {
    tab.lifecycle = FfiTabLifecycleState::Active;
    revived = true;
  }

  const bool force_fresh_pid = mode == FfiReloadMode::CleanProcess;
  EnsureRendererMatchesState(tab, force_fresh_pid);
  const bool has_pid = tab.has_renderer_pid;
  const uint32_t pid = tab.renderer_pid;

  if (revived) {
    FfiEngineEvent lc =
        MakeBaseEvent(FfiEventKind::LifecycleChanged, tab_id, generation);
    lc.from_lifecycle = prev;
    lc.to_lifecycle = FfiTabLifecycleState::Active;
    EmitEvent(std::move(lc));
  }

  FfiEngineEvent reloaded =
      MakeBaseEvent(FfiEventKind::TabReloaded, tab_id, generation);
  reloaded.reload_mode = mode;
  reloaded.has_pid = has_pid;
  reloaded.pid = pid;
  EmitEvent(std::move(reloaded));
  return MakeOkStatus();
}

FfiStatusResult PetalHostBridge::set_audio_muted(uint64_t tab_id, bool muted) {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return MakeErrStatus(FfiStatusCode::WrongThread,
                         "set_audio_muted called off BrowserThread::UI");
  }
  if (shut_down_) {
    return MakeErrStatus(FfiStatusCode::EngineShutDown,
                         "engine has already shut down");
  }
  auto it = tabs_.find(tab_id);
  if (it == tabs_.end()) {
    return MakeErrStatus(FfiStatusCode::TabNotFound, "tab not found");
  }

  if (it->second.audio_muted == muted) {
    return MakeOkStatus();
  }
  it->second.audio_muted = muted;
  const uint64_t generation = it->second.generation;
  FfiEngineEvent ev =
      MakeBaseEvent(FfiEventKind::AudioMuteChanged, tab_id, generation);
  ev.flag = muted;
  EmitEvent(std::move(ev));
  return MakeOkStatus();
}

FfiBoolResult PetalHostBridge::is_audio_muted(uint64_t tab_id) const {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return FfiBoolResult{FfiStatusCode::WrongThread, false,
                         ToRustString("is_audio_muted called off BrowserThread::UI")};
  }
  if (shut_down_) {
    return FfiBoolResult{FfiStatusCode::EngineShutDown, false,
                         ToRustString("engine has already shut down")};
  }
  auto it = tabs_.find(tab_id);
  if (it == tabs_.end()) {
    return FfiBoolResult{FfiStatusCode::TabNotFound, false,
                         ToRustString("tab not found")};
  }
  return FfiBoolResult{FfiStatusCode::Ok, it->second.audio_muted, rust::String()};
}

FfiStatusResult PetalHostBridge::set_zoom_level(uint64_t tab_id,
                                                double zoom_factor) {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return MakeErrStatus(FfiStatusCode::WrongThread,
                         "set_zoom_level called off BrowserThread::UI");
  }
  if (shut_down_) {
    return MakeErrStatus(FfiStatusCode::EngineShutDown,
                         "engine has already shut down");
  }
  if (!std::isfinite(zoom_factor) || zoom_factor < kMinZoomFactor ||
      zoom_factor > kMaxZoomFactor) {
    return MakeErrStatus(FfiStatusCode::InvalidArgument,
                         "zoom_factor must be finite and within [0.25, 5.0]");
  }

  auto it = tabs_.find(tab_id);
  if (it == tabs_.end()) {
    return MakeErrStatus(FfiStatusCode::TabNotFound, "tab not found");
  }
  if (it->second.history.empty() ||
      it->second.history_index >= it->second.history.size()) {
    return MakeErrStatus(FfiStatusCode::InvalidArgument,
                         "tab navigation history is empty");
  }

  const auto& cur = it->second.history[it->second.history_index];
  const std::string host_key = ExtractHostKey(cur.nav_kind, cur.url);
  const uint64_t generation = it->second.generation;
  host_zoom_map_[host_key] = zoom_factor;

  for (auto& [id, tab] : tabs_) {
    (void)id;
    if (tab.history.empty() || tab.history_index >= tab.history.size()) {
      continue;
    }
    const auto& h = tab.history[tab.history_index];
    if (ExtractHostKey(h.nav_kind, h.url) == host_key) {
      tab.zoom_factor = zoom_factor;
    }
  }

  FfiEngineEvent ev =
      MakeBaseEvent(FfiEventKind::ZoomChanged, tab_id, generation);
  ev.zoom_factor = zoom_factor;
  ev.text_primary = ToRustString(host_key);
  EmitEvent(std::move(ev));
  return MakeOkStatus();
}

FfiF64Result PetalHostBridge::zoom_level(uint64_t tab_id) const {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return FfiF64Result{FfiStatusCode::WrongThread, kDefaultZoomFactor,
                        ToRustString("zoom_level called off BrowserThread::UI")};
  }
  if (shut_down_) {
    return FfiF64Result{FfiStatusCode::EngineShutDown, kDefaultZoomFactor,
                        ToRustString("engine has already shut down")};
  }
  auto it = tabs_.find(tab_id);
  if (it == tabs_.end()) {
    return FfiF64Result{FfiStatusCode::TabNotFound, kDefaultZoomFactor,
                        ToRustString("tab not found")};
  }
  return FfiF64Result{FfiStatusCode::Ok, it->second.zoom_factor, rust::String()};
}

FfiFindInPageResult PetalHostBridge::find_in_page(
    uint64_t tab_id,
    rust::Str query,
    const FfiFindInPageOptions& options) {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return FfiFindInPageResult{
        FfiStatusCode::WrongThread, 0, 0,
        ToRustString("find_in_page called off BrowserThread::UI")};
  }
  if (shut_down_) {
    return FfiFindInPageResult{FfiStatusCode::EngineShutDown, 0, 0,
                               ToRustString("engine has already shut down")};
  }

  auto it = tabs_.find(tab_id);
  if (it == tabs_.end()) {
    return FfiFindInPageResult{FfiStatusCode::TabNotFound, 0, 0,
                               ToRustString("tab not found")};
  }

  const std::string query_str = ToStdString(query);
  TabRecord& tab = it->second;
  if (query_str.empty()) {
    tab.active_find_query.clear();
    tab.active_find_ordinal = 0;
    return FfiFindInPageResult{FfiStatusCode::Ok, 0, 0, rust::String()};
  }

  const std::string haystack =
      options.match_case ? tab.document_text : ToLowerAscii(tab.document_text);
  const std::string needle =
      options.match_case ? query_str : ToLowerAscii(query_str);

  uint32_t total = 0;
  size_t pos = 0;
  while ((pos = haystack.find(needle, pos)) != std::string::npos) {
    ++total;
    pos += needle.size();
  }

  if (total == 0) {
    tab.active_find_query = query_str;
    tab.active_find_ordinal = 0;
    return FfiFindInPageResult{FfiStatusCode::Ok, 0, 0, rust::String()};
  }

  uint32_t ordinal = 1;
  if (options.find_next && tab.active_find_query == query_str &&
      tab.active_find_ordinal > 0) {
    if (options.forward) {
      ordinal = (tab.active_find_ordinal % total) + 1;
    } else {
      ordinal =
          tab.active_find_ordinal == 1 ? total : (tab.active_find_ordinal - 1);
    }
  } else {
    ordinal = options.forward ? 1 : total;
  }

  tab.active_find_query = query_str;
  tab.active_find_ordinal = ordinal;
  const uint64_t generation = tab.generation;

  FfiEngineEvent reply =
      MakeBaseEvent(FfiEventKind::FindReply, tab_id, generation);
  reply.match_ordinal = ordinal;
  reply.total_matches = total;
  EmitEvent(std::move(reply));

  return FfiFindInPageResult{FfiStatusCode::Ok, ordinal, total, rust::String()};
}

FfiStatusResult PetalHostBridge::stop_find_in_page(uint64_t tab_id) {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return MakeErrStatus(FfiStatusCode::WrongThread,
                         "stop_find_in_page called off BrowserThread::UI");
  }
  if (shut_down_) {
    return MakeErrStatus(FfiStatusCode::EngineShutDown,
                         "engine has already shut down");
  }
  auto it = tabs_.find(tab_id);
  if (it == tabs_.end()) {
    return MakeErrStatus(FfiStatusCode::TabNotFound, "tab not found");
  }
  it->second.active_find_query.clear();
  it->second.active_find_ordinal = 0;
  return MakeOkStatus();
}

FfiBoolResult PetalHostBridge::toggle_devtools(uint64_t tab_id) {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return FfiBoolResult{FfiStatusCode::WrongThread, false,
                         ToRustString("toggle_devtools called off BrowserThread::UI")};
  }
  if (shut_down_) {
    return FfiBoolResult{FfiStatusCode::EngineShutDown, false,
                         ToRustString("engine has already shut down")};
  }
  auto it = tabs_.find(tab_id);
  if (it == tabs_.end()) {
    return FfiBoolResult{FfiStatusCode::TabNotFound, false,
                         ToRustString("tab not found")};
  }
  if (it->second.lifecycle == FfiTabLifecycleState::Discarded) {
    return FfiBoolResult{
        FfiStatusCode::InvalidArgument, false,
        ToRustString("cannot toggle DevTools on a discarded tab")};
  }

  it->second.devtools_open = !it->second.devtools_open;
  const bool open = it->second.devtools_open;
  const uint64_t generation = it->second.generation;

  FfiEngineEvent ev =
      MakeBaseEvent(FfiEventKind::DevToolsToggled, tab_id, generation);
  ev.flag = open;
  EmitEvent(std::move(ev));

  return FfiBoolResult{FfiStatusCode::Ok, open, rust::String()};
}

FfiPdfResult PetalHostBridge::print_to_pdf(uint64_t tab_id,
                                           const FfiPrintToPdfOptions& options) {
  FfiPdfResult out{};
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    out.status = FfiStatusCode::WrongThread;
    out.error_message =
        ToRustString("print_to_pdf called off BrowserThread::UI");
    return out;
  }
  if (shut_down_) {
    out.status = FfiStatusCode::EngineShutDown;
    out.error_message = ToRustString("engine has already shut down");
    return out;
  }
  if (!std::isfinite(options.scale) || options.scale < kMinPdfScale ||
      options.scale > kMaxPdfScale || !std::isfinite(options.page_width_inches) ||
      options.page_width_inches <= 0.0 ||
      options.page_width_inches > kMaxPdfDimensionInches ||
      !std::isfinite(options.page_height_inches) ||
      options.page_height_inches <= 0.0 ||
      options.page_height_inches > kMaxPdfDimensionInches) {
    out.status = FfiStatusCode::InvalidArgument;
    out.error_message = ToRustString("invalid PrintToPdfOptions dimensions or scale");
    return out;
  }

  auto it = tabs_.find(tab_id);
  if (it == tabs_.end()) {
    out.status = FfiStatusCode::TabNotFound;
    out.error_message = ToRustString("tab not found");
    return out;
  }
  if (it->second.lifecycle == FfiTabLifecycleState::Discarded) {
    out.status = FfiStatusCode::InvalidArgument;
    out.error_message =
        ToRustString("cannot export PDF from a discarded tab");
    return out;
  }

  std::ostringstream pdf;
  pdf << "%PDF-1.4\n"
      << "% Petal headless PDF export (zero WebUI Print Preview)\n"
      << "1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n"
      << "2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj\n"
      << "3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 "
      << static_cast<int>(options.page_width_inches * 72.0) << " "
      << static_cast<int>(options.page_height_inches * 72.0) << "] >> endobj\n"
      << "%% Tab " << tab_id << " Landscape=" << (options.landscape ? 1 : 0)
      << " Scale=" << options.scale << "\n"
      << "%%EOF\n";

  const std::string payload = pdf.str();
  out.status = FfiStatusCode::Ok;
  out.pdf_bytes.reserve(payload.size());
  for (unsigned char ch : payload) {
    out.pdf_bytes.push_back(static_cast<uint8_t>(ch));
  }
  return out;
}

FfiMemoryPurgeReport PetalHostBridge::purge_memory(FfiMemoryPressureLevel level) {
  FfiMemoryPurgeReport report{};
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    report.status = FfiStatusCode::WrongThread;
    report.error_message =
        ToRustString("purge_memory called off BrowserThread::UI");
    return report;
  }
  if (shut_down_) {
    report.status = FfiStatusCode::EngineShutDown;
    report.error_message = ToRustString("engine has already shut down");
    return report;
  }

  std::vector<FfiEngineEvent> pending_events;

  for (auto& [tab_id, tab] : tabs_) {
    uint64_t before_uss = 0;
    uint64_t before_pss = 0;
    ComputeTabMemory(tab, &before_uss, &before_pss);

    if (level == FfiMemoryPressureLevel::Moderate &&
        tab.lifecycle == FfiTabLifecycleState::BackgroundThrottled) {
      const FfiTabLifecycleState prev = tab.lifecycle;
      tab.lifecycle = FfiTabLifecycleState::Frozen;
      EnsureRendererMatchesState(tab, false);
      uint64_t after_uss = 0;
      uint64_t after_pss = 0;
      ComputeTabMemory(tab, &after_uss, &after_pss);
      if (before_uss > after_uss) {
        report.reclaimed_bytes += (before_uss - after_uss);
      }
      FfiEngineEvent ev =
          MakeBaseEvent(FfiEventKind::LifecycleChanged, tab_id, tab.generation);
      ev.from_lifecycle = prev;
      ev.to_lifecycle = FfiTabLifecycleState::Frozen;
      pending_events.push_back(std::move(ev));
    } else if (level == FfiMemoryPressureLevel::Critical && !tab.pinned &&
               (tab.lifecycle == FfiTabLifecycleState::BackgroundThrottled ||
                tab.lifecycle == FfiTabLifecycleState::Frozen)) {
      const FfiTabLifecycleState prev = tab.lifecycle;
      tab.lifecycle = FfiTabLifecycleState::Discarded;
      tab.devtools_open = false;
      tab.active_find_query.clear();
      tab.active_find_ordinal = 0;
      EnsureRendererMatchesState(tab, false);
      report.reclaimed_bytes += before_uss;
      ++report.discarded_tabs;
      FfiEngineEvent ev =
          MakeBaseEvent(FfiEventKind::LifecycleChanged, tab_id, tab.generation);
      ev.from_lifecycle = prev;
      ev.to_lifecycle = FfiTabLifecycleState::Discarded;
      pending_events.push_back(std::move(ev));
    }
  }

  if (level == FfiMemoryPressureLevel::Critical && !extension_workers_.empty()) {
    std::vector<std::string> workers(extension_workers_.begin(),
                                     extension_workers_.end());
    extension_workers_.clear();
    for (const auto& ext_id : workers) {
      ++report.terminated_workers;
      report.reclaimed_bytes += kExtensionWorkerUssBytes;
      FfiEngineEvent ev =
          MakeBaseEvent(FfiEventKind::ExtensionWorkerTerminated, 0, 0);
      ev.text_primary = ToRustString(ext_id);
      pending_events.push_back(std::move(ev));
    }
  }

#if defined(PETAL_CHROMIUM_CONTENT)
  ::petal::HandleMemoryPressure(level == FfiMemoryPressureLevel::Critical
                                    ? base::MEMORY_PRESSURE_LEVEL_CRITICAL
                                    : base::MEMORY_PRESSURE_LEVEL_MODERATE);
#endif

  for (auto& ev : pending_events) {
    EmitEvent(std::move(ev));
  }

  FfiEngineEvent purged = MakeBaseEvent(FfiEventKind::MemoryPurged, 0, 0);
  purged.pressure_level = level;
  purged.reclaimed_bytes = report.reclaimed_bytes;
  purged.discarded_tabs = report.discarded_tabs;
  purged.terminated_workers = report.terminated_workers;
  EmitEvent(std::move(purged));

  report.status = FfiStatusCode::Ok;
  return report;
}

uint32_t PetalHostBridge::active_renderer_count() const {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return 0;
  }
  return static_cast<uint32_t>(renderers_.size());
}

rust::Vec<FfiRendererProcessInfo> PetalHostBridge::renderer_processes() const {
  rust::Vec<FfiRendererProcessInfo> out;
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return out;
  }
  for (const auto& [pid, slot] : renderers_) {
    FfiRendererProcessInfo info{};
    info.pid = pid;
    info.profile = slot.profile;
    uint64_t total_uss = 0;
    uint64_t total_pss = 0;
    for (uint64_t tab_id : slot.attached_tabs) {
      info.attached_tabs.push_back(tab_id);
      auto tab_it = tabs_.find(tab_id);
      if (tab_it != tabs_.end()) {
        uint64_t u = 0;
        uint64_t p = 0;
        ComputeTabMemory(tab_it->second, &u, &p);
        total_uss += u;
        total_pss += p;
      }
    }
    info.uss_bytes = total_uss;
    info.pss_bytes = total_pss;
    out.push_back(std::move(info));
  }
  return out;
}

FfiTabSnapshot PetalHostBridge::tab_snapshot(uint64_t tab_id) const {
  FfiTabSnapshot snap{};
  snap.found = false;
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return snap;
  }
  auto it = tabs_.find(tab_id);
  if (it == tabs_.end()) {
    return snap;
  }
  const TabRecord& tab = it->second;
  if (tab.history.empty() || tab.history_index >= tab.history.size()) {
    return snap;
  }
  const auto& cur = tab.history[tab.history_index];
  uint64_t uss = 0;
  uint64_t pss = 0;
  ComputeTabMemory(tab, &uss, &pss);

  snap.found = true;
  snap.tab_id = tab.id;
  snap.generation = tab.generation;
  snap.profile = tab.profile;
  snap.nav_kind = cur.nav_kind;
  snap.url = ToRustString(cur.url);
  snap.lifecycle = tab.lifecycle;
  snap.pinned = tab.pinned;
  snap.audio_muted = tab.audio_muted;
  snap.zoom_factor = tab.zoom_factor;
  snap.devtools_open = tab.devtools_open;
  snap.has_renderer_pid = tab.has_renderer_pid;
  snap.renderer_pid = tab.renderer_pid;
  snap.can_go_back = tab.history_index > 0;
  snap.can_go_forward = tab.history_index + 1 < tab.history.size();
  snap.uss_bytes = uss;
  snap.pss_bytes = pss;
#if defined(PETAL_CHROMIUM_CONTENT)
  if (tab.live) {
    auto& contents = *tab.live->contents;
    auto& controller = contents.GetController();
    snap.nav_kind = FfiNavigationKind::WebUrl;
    snap.url = ToRustString(contents.GetVisibleURL().spec());
    snap.can_go_back = controller.CanGoBack();
    snap.can_go_forward = controller.CanGoForward();
  }
#endif
  return snap;
}

FfiStatusResult PetalHostBridge::set_web_accessibility(uint64_t tab_id,
                                                        bool enabled) {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return MakeErrStatus(FfiStatusCode::WrongThread, "must run on the UI thread");
  }
  if (shut_down_)
    return MakeErrStatus(FfiStatusCode::EngineShutDown, "engine is shut down");
  const auto it = tabs_.find(tab_id);
  if (it == tabs_.end())
    return MakeErrStatus(FfiStatusCode::TabNotFound, "tab not found");
  const uint64_t generation = it->second.generation;
#if defined(PETAL_CHROMIUM_CONTENT)
  if (petal::SetWebAccessibilityForTab(bridge_token_, tab_id, generation,
                                       enabled))
    return MakeOkStatus();
#else
  (void)generation;
  if (!enabled)
    return MakeOkStatus();
#endif
  return MakeErrStatus(FfiStatusCode::BackendUnavailable,
                       "tab has no live WebContents accessibility provider");
}

FfiStatusResult PetalHostBridge::focus_web_content(uint64_t tab_id,
                                                  bool through_tab,
                                                  bool reverse) {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return MakeErrStatus(FfiStatusCode::WrongThread, "must run on the UI thread");
  }
  if (shut_down_)
    return MakeErrStatus(FfiStatusCode::EngineShutDown, "engine is shut down");
  const auto it = tabs_.find(tab_id);
  if (it == tabs_.end())
    return MakeErrStatus(FfiStatusCode::TabNotFound, "tab not found");
  const uint64_t generation = it->second.generation;
#if defined(PETAL_CHROMIUM_CONTENT)
  if (petal::FocusWebContentsForTab(bridge_token_, tab_id, generation,
                                   through_tab, reverse))
    return MakeOkStatus();
#else
  (void)generation;
  (void)through_tab;
  (void)reverse;
#endif
  return MakeErrStatus(FfiStatusCode::BackendUnavailable,
                       "tab has no focusable WebContents");
}

FfiBoolResult PetalHostBridge::terminate_extension_service_worker(
    rust::Str extension_id) {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return FfiBoolResult{
        FfiStatusCode::WrongThread, false,
        ToRustString("terminate_extension_service_worker called off BrowserThread::UI")};
  }
  if (shut_down_) {
    return FfiBoolResult{FfiStatusCode::EngineShutDown, false,
                         ToRustString("engine has already shut down")};
  }
  const std::string ext = ToStdString(extension_id);
  if (extension_workers_.erase(ext) == 0) {
    return FfiBoolResult{FfiStatusCode::Ok, false, rust::String()};
  }

  FfiEngineEvent ev =
      MakeBaseEvent(FfiEventKind::ExtensionWorkerTerminated, 0, 0);
  ev.text_primary = ToRustString(ext);
  EmitEvent(std::move(ev));
  return FfiBoolResult{FfiStatusCode::Ok, true, rust::String()};
}

FfiStatusResult PetalHostBridge::shutdown() {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return MakeErrStatus(FfiStatusCode::WrongThread,
                         "shutdown called off BrowserThread::UI");
  }
  if (shut_down_) {
    return MakeOkStatus();
  }

  std::vector<std::pair<uint64_t, uint64_t>> destroyed;
  destroyed.reserve(tabs_.size());
  for (const auto& [tab_id, tab] : tabs_) {
    destroyed.emplace_back(tab_id, tab.generation);
  }
  std::vector<std::string> workers(extension_workers_.begin(),
                                   extension_workers_.end());
  tabs_.clear();
  renderers_.clear();
  extension_workers_.clear();
  CloseUiTaskChannel();
#if defined(PETAL_CHROMIUM_CONTENT)
  incognito_context_.reset();
  normal_context_.reset();
  if (bridge_token_ != 0) {
    ::petal::UnbindAllWebContentsForBridge(bridge_token_);
  }
#endif
  shut_down_ = true;

  for (const auto& [tab_id, generation] : destroyed) {
    EmitEvent(MakeBaseEvent(FfiEventKind::TabDestroyed, tab_id, generation));
  }
  for (const auto& ext_id : workers) {
    FfiEngineEvent ev =
        MakeBaseEvent(FfiEventKind::ExtensionWorkerTerminated, 0, 0);
    ev.text_primary = ToRustString(ext_id);
    EmitEvent(std::move(ev));
  }
  EmitEvent(MakeBaseEvent(FfiEventKind::EngineShutdown, 0, 0));
  return MakeOkStatus();
}

FfiStatusResult PetalHostBridge::set_document_text_for_test(uint64_t tab_id,
                                                            rust::Str text) {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return MakeErrStatus(FfiStatusCode::WrongThread,
                         "set_document_text_for_test called off BrowserThread::UI");
  }
  if (shut_down_) {
    return MakeErrStatus(FfiStatusCode::EngineShutDown,
                         "engine has already shut down");
  }
  auto it = tabs_.find(tab_id);
  if (it == tabs_.end()) {
    return MakeErrStatus(FfiStatusCode::TabNotFound, "tab not found");
  }
  it->second.document_text = ToStdString(text);
  it->second.active_find_query.clear();
  it->second.active_find_ordinal = 0;
  return MakeOkStatus();
}

FfiStatusResult PetalHostBridge::register_extension_worker_for_test(
    rust::Str extension_id) {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return MakeErrStatus(
        FfiStatusCode::WrongThread,
        "register_extension_worker_for_test called off BrowserThread::UI");
  }
  if (shut_down_) {
    return MakeErrStatus(FfiStatusCode::EngineShutDown,
                         "engine has already shut down");
  }
  extension_workers_.insert(ToStdString(extension_id));
  return MakeOkStatus();
}

FfiStatusResult PetalHostBridge::simulate_mid_callback_tab_close_for_test(
    uint64_t tab_id) {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return MakeErrStatus(FfiStatusCode::WrongThread,
                         "simulate_mid_callback_tab_close_for_test off UI");
  }
  if (shut_down_) {
    return MakeErrStatus(FfiStatusCode::EngineShutDown,
                         "engine has already shut down");
  }
  auto it = tabs_.find(tab_id);
  if (it == tabs_.end()) {
    return MakeErrStatus(FfiStatusCode::TabNotFound, "tab not found");
  }

  // Copy everything by value and release the map iterator BEFORE invoking Rust!
  const uint64_t generation = it->second.generation;
  FfiEngineEvent loading =
      MakeBaseEvent(FfiEventKind::LoadingStateChanged, tab_id, generation);
  loading.flag = true;
  EmitEvent(std::move(loading));

  // Re-lookup tab cleanly and close it within the same C++ call frame.
  auto close_it = tabs_.find(tab_id);
  if (close_it != tabs_.end()) {
    DetachTabFromRenderer(close_it->second);
    tabs_.erase(close_it);
#if defined(PETAL_CHROMIUM_CONTENT)
    if (bridge_token_ != 0) {
      ::petal::UnbindTabWebContents(bridge_token_, tab_id, generation);
    }
#endif
    EmitEvent(MakeBaseEvent(FfiEventKind::TabDestroyed, tab_id, generation));
  }
  return MakeOkStatus();
}

FfiStatusResult PetalHostBridge::simulate_stale_event_for_test(
    uint64_t tab_id,
    uint64_t stale_generation,
    rust::Str url) {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return MakeErrStatus(FfiStatusCode::WrongThread,
                         "simulate_stale_event_for_test off UI");
  }
  if (shut_down_) {
    return MakeErrStatus(FfiStatusCode::EngineShutDown,
                         "engine has already shut down");
  }
  FfiEngineEvent ev =
      MakeBaseEvent(FfiEventKind::NavigationCommitted, tab_id, stale_generation);
  ev.nav_kind = FfiNavigationKind::WebUrl;
  ev.text_primary = ToRustString(ToStdString(url));
  EmitEvent(std::move(ev));
  return MakeOkStatus();
}

FfiThrottleDecision
PetalHostBridge::simulate_io_thread_marshal_and_throttle_for_test(
    uint64_t tab_id,
    rust::Str request_url,
    rust::Str source_url,
    rust::Str resource_type) {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return FfiThrottleDecision::Cancel;
  }
  // Copy borrowed rust::Str slices into owned std::strings BEFORE crossing threads.
  const std::string req_url = ToStdString(request_url);
  const std::string src_url = ToStdString(source_url);
  const std::string res_type = ToStdString(resource_type);
  const uint64_t token = bridge_token_;
  const std::weak_ptr<UiTaskChannel> weak_channel = GetUiTaskChannel();

  uint64_t generation = 0;
  auto it = tabs_.find(tab_id);
  if (it != tabs_.end()) {
    generation = it->second.generation;
  }

  FfiThrottleDecision observed = FfiThrottleDecision::Cancel;
  std::thread io_thread([this, weak_channel, token, tab_id, generation,
                         &req_url, &src_url, &res_type, &observed]() {
    // 1. Evaluate URL throttle on simulated BrowserThread::IO without touching
    //    UI-thread-owned `PetalHostBridge` fields.
    FfiUrlThrottleRequest req{};
    req.bridge_token = token;
    req.tab_id = tab_id;
    req.url = ToRustString(req_url);
    req.source_url = ToRustString(src_url);
    req.resource_type = ToRustString(res_type);
    observed = on_url_throttle_check(req);

    // 2. Marshal UI-thread event via weak `UiTaskChannel` (never dereferences
    //    `this` on the IO thread, and becomes a no-op if shut down, destroyed,
    //    or if the target tab was closed before `pump_ui_tasks()` executes).
    PostTaskToChannel(weak_channel, [this, tab_id, generation]() {
      if (!CheckUiThread() || shut_down_) {
        return;
      }
      if (tab_id != 0) {
        auto live_it = tabs_.find(tab_id);
        if (live_it == tabs_.end() || live_it->second.generation != generation) {
          return;
        }
      }
      FfiEngineEvent ev =
          MakeBaseEvent(FfiEventKind::LoadingStateChanged, tab_id, generation);
      ev.flag = false;
      EmitEvent(std::move(ev));
    });
  });
  io_thread.join();
  return observed;
}

FfiStatusCode PetalHostBridge::simulate_wrong_thread_call_for_test(
    uint64_t tab_id) {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return FfiStatusCode::WrongThread;
  }
  FfiStatusCode observed = FfiStatusCode::Ok;
  std::thread wrong_thread([this, tab_id, &observed]() {
    auto res = this->navigate(tab_id, FfiNavigationKind::WebUrl,
                              rust::Str("https://off-thread.invalid"));
    observed = res.status;
  });
  wrong_thread.join();
  return observed;
}

uint32_t PetalHostBridge::simulate_event_burst_for_test(uint64_t tab_id,
                                                        uint32_t count) {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return 0;
  }
  if (shut_down_) {
    return 0;
  }
  uint64_t generation = 0;
  auto it = tabs_.find(tab_id);
  if (it != tabs_.end()) {
    generation = it->second.generation;
  }
  for (uint32_t i = 0; i < count; ++i) {
    FfiEngineEvent ev =
        MakeBaseEvent(FfiEventKind::LoadingStateChanged, tab_id, generation);
    ev.flag = (i % 2) == 0;
    EmitEvent(std::move(ev));
  }
  return count;
}

FfiThrottleDecision PetalHostBridge::simulate_adblock_check_request_for_test(
    uint64_t tab_id,
    rust::Str request_url,
    rust::Str source_url,
    rust::Str resource_type) const {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return FfiThrottleDecision::Cancel;
  }
  const std::string req_url = ToStdString(request_url);
  const std::string src_url = ToStdString(source_url);
  const std::string res_type = ToStdString(resource_type);
  const uint64_t token = bridge_token_;

  FfiThrottleDecision observed = FfiThrottleDecision::Cancel;
  std::thread io_thread(
      [token, tab_id, &req_url, &src_url, &res_type, &observed]() {
        observed = ffi_on_adblock_check_request(
            token, tab_id, rust::Str(req_url), rust::Str(src_url),
            rust::Str(res_type));
      });
  io_thread.join();
  return observed;
}

bool PetalHostBridge::simulate_ui_channel_reentrant_destructor_on_shutdown_for_test() {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return false;
  }

  auto destructor_ran = std::make_shared<std::atomic<bool>>(false);
  struct ReentrantGuard {
    std::weak_ptr<UiTaskChannel> weak_channel;
    std::shared_ptr<std::atomic<bool>> ran;
    ~ReentrantGuard() {
      // Re-entrantly touches `PostTaskToChannel` during `CloseUiTaskChannel()`.
      // Deadlocks if `ui_channel_->mutex` is still held while clearing the queue.
      PostTaskToChannel(weak_channel, []() {});
      if (ran) {
        ran->store(true, std::memory_order_release);
      }
    }
  };

  auto guard = std::make_shared<ReentrantGuard>(
      ReentrantGuard{GetUiTaskChannel(), destructor_ran});
  PostTaskToUiThread([guard = std::move(guard)]() { (void)guard; });

  (void)shutdown();
  return destructor_ran->load(std::memory_order_acquire);
}

uint32_t PetalHostBridge::simulate_concurrent_io_race_with_tab_close_and_shutdown_for_test(
    uint64_t tab_id,
    uint32_t iterations) {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return 0;
  }

  uint64_t generation = 0;
  if (auto it = tabs_.find(tab_id); it != tabs_.end()) {
    generation = it->second.generation;
  }
  const uint64_t token = bridge_token_;
  const std::weak_ptr<UiTaskChannel> weak_channel = GetUiTaskChannel();
  std::atomic<bool> start_flag{false};
  std::atomic<uint32_t> completed{0};

  auto worker = [this, weak_channel, token, tab_id, generation, iterations,
                 &start_flag, &completed](uint32_t worker_idx) {
    while (!start_flag.load(std::memory_order_acquire)) {
      std::this_thread::yield();
    }
    const std::string req_url =
        worker_idx == 0 ? "https://cdn.tracker.invalid/race.js"
                        : "https://petal.dev/race.js";
    const std::string src_url = "https://petal.dev/concurrent";
    const std::string res_type = "script";

    for (uint32_t i = 0; i < iterations; ++i) {
      (void)ffi_on_adblock_check_request(token, tab_id, rust::Str(req_url),
                                         rust::Str(src_url),
                                         rust::Str(res_type));
      FfiUrlThrottleRequest req{};
      req.bridge_token = token;
      req.tab_id = tab_id;
      req.url = ToRustString(req_url);
      req.source_url = ToRustString(src_url);
      req.resource_type = ToRustString(res_type);
      (void)on_url_throttle_check(req);

      PostTaskToChannel(weak_channel, [this, tab_id, generation]() {
        if (!CheckUiThread() || shut_down_) {
          return;
        }
        auto live_it = tabs_.find(tab_id);
        if (live_it == tabs_.end() || live_it->second.generation != generation) {
          return;
        }
        FfiEngineEvent ev =
            MakeBaseEvent(FfiEventKind::LoadingStateChanged, tab_id, generation);
        ev.flag = true;
        EmitEvent(std::move(ev));
      });
      completed.fetch_add(1, std::memory_order_relaxed);
    }
  };

  std::thread io_a(worker, 0u);
  std::thread io_b(worker, 1u);
  start_flag.store(true, std::memory_order_release);

  // Race UI-thread pumping, tab destruction, and full bridge shutdown against
  // both active IO worker threads.
  for (int step = 0; step < 8; ++step) {
    (void)pump_ui_tasks();
    if (step == 3) {
      (void)destroy_tab(tab_id);
    }
    if (step == 6) {
      (void)shutdown();
    }
    std::this_thread::yield();
  }

  io_a.join();
  io_b.join();
  return completed.load(std::memory_order_acquire);
}

size_t PetalHostBridge::simulate_stale_io_marshal_after_tab_close_for_test(
    uint64_t tab_id) {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return 0;
  }
  uint64_t generation = 0;
  if (auto it = tabs_.find(tab_id); it != tabs_.end()) {
    generation = it->second.generation;
  } else {
    return 0;
  }

  const std::weak_ptr<UiTaskChannel> weak_channel = GetUiTaskChannel();
  std::thread io_thread([this, weak_channel, tab_id, generation]() {
    PostTaskToChannel(weak_channel, [this, tab_id, generation]() {
      if (!CheckUiThread() || shut_down_) {
        return;
      }
      auto live_it = tabs_.find(tab_id);
      if (live_it == tabs_.end() || live_it->second.generation != generation) {
        return;
      }
      FfiEngineEvent ev =
          MakeBaseEvent(FfiEventKind::LoadingStateChanged, tab_id, generation);
      ev.flag = true;
      EmitEvent(std::move(ev));
    });
  });
  io_thread.join();

  // Destroy the tab BEFORE pumping the marshaled UI task; the C++ task MUST
  // observe the missing tab and drop cleanly without emitting a stale event.
  (void)destroy_tab(tab_id);
  return pump_ui_tasks();
}

bool PetalHostBridge::simulate_wrong_thread_runtime_info_for_test() const {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return false;
  }
  const uint64_t before = ui_thread_violations_.load(std::memory_order_acquire);
  bool runtime_info_empty = false;
  bool adblock_failed_closed = false;

  std::thread wrong_thread([this, &runtime_info_empty, &adblock_failed_closed]() {
    auto info = this->runtime_info();
    runtime_info_empty = info.http_cache_dir.empty() &&
                         info.memory_cache_cap_bytes == 0;
    auto decision = this->simulate_adblock_check_request_for_test(
        0, rust::Str("https://petal.dev/x.js"), rust::Str("https://petal.dev/"),
        rust::Str("script"));
    adblock_failed_closed = (decision == FfiThrottleDecision::Cancel);
  });
  wrong_thread.join();

  const uint64_t after = ui_thread_violations_.load(std::memory_order_acquire);
  return runtime_info_empty && adblock_failed_closed && (after >= before + 2);
}

size_t
PetalHostBridge::simulate_mid_pump_shutdown_cancels_remaining_tasks_for_test() {
  if (!CheckUiThread()) {
    ui_thread_violations_.fetch_add(1, std::memory_order_relaxed);
    return 0;
  }

  auto post_shutdown_ran = std::make_shared<std::atomic<uint32_t>>(0);
  PostTaskToUiThread([this]() { (void)this->shutdown(); });
  for (int i = 0; i < 3; ++i) {
    PostTaskToUiThread([post_shutdown_ran]() {
      post_shutdown_ran->fetch_add(1, std::memory_order_relaxed);
    });
  }

  const size_t executed = pump_ui_tasks();
  if (post_shutdown_ran->load(std::memory_order_acquire) != 0) {
    // Return sentinel > 1 so tests catch any execution of post-shutdown tasks.
    return executed + post_shutdown_ran->load(std::memory_order_acquire);
  }
  return executed;
}

FfiThrottleDecision simulate_global_adblock_check_for_test(
    rust::Str request_url,
    rust::Str source_url,
    rust::Str resource_type) {
  const std::string req_url = ToStdString(request_url);
  const std::string src_url = ToStdString(source_url);
  const std::string res_type = ToStdString(resource_type);

  FfiThrottleDecision observed = FfiThrottleDecision::Cancel;
  std::thread io_thread([&req_url, &src_url, &res_type, &observed]() {
    observed = ffi_on_adblock_check_request(
        0, 0, rust::Str(req_url), rust::Str(src_url), rust::Str(res_type));
  });
  io_thread.join();
  return observed;
}

uint32_t simulate_io_race_across_bridge_destruction_for_test(
    const FfiRuntimeOptions& options,
    uint32_t iterations) {
  auto bridge = create_petal_host_bridge(options);
  if (!bridge) {
    return 0;
  }

  FfiCreateTabParams params{};
  params.profile = FfiProfileMode::Normal;
  params.nav_kind = FfiNavigationKind::WebUrl;
  params.url = ToRustString("https://petal.dev/destroy-race");
  params.pinned = false;
  const FfiTabResult created = bridge->create_tab(params);
  if (created.status != FfiStatusCode::Ok) {
    return 0;
  }

  const uint64_t token = options.bridge_token;
  const uint64_t tab_id = created.tab_id;
  const uint64_t generation = created.generation;
  const std::weak_ptr<PetalHostBridge::UiTaskChannel> weak_channel =
      bridge->GetUiTaskChannel();
  // Raw pointer captured ONLY inside UI-marshaled closures gated by `weak_channel`
  // + `alive`. Must NEVER be dereferenced once `bridge.reset()` deletes the object.
  PetalHostBridge* raw_bridge = bridge.get();

  std::atomic<bool> start_flag{false};
  std::atomic<uint32_t> completed{0};

  auto worker = [raw_bridge, weak_channel, token, tab_id, generation,
                 iterations, &start_flag, &completed](uint32_t worker_idx) {
    while (!start_flag.load(std::memory_order_acquire)) {
      std::this_thread::yield();
    }
    const std::string req_url =
        worker_idx == 0 ? "https://cdn.tracker.invalid/dtor-race.js"
                        : "https://petal.dev/dtor-race.js";
    const std::string src_url = "https://petal.dev/destroy-race";
    const std::string res_type = "script";

    for (uint32_t i = 0; i < iterations; ++i) {
      (void)is_bridge_token_active(token);
      (void)ffi_on_adblock_check_request(token, tab_id, rust::Str(req_url),
                                         rust::Str(src_url),
                                         rust::Str(res_type));
      FfiUrlThrottleRequest req{};
      req.bridge_token = token;
      req.tab_id = tab_id;
      req.url = ToRustString(req_url);
      req.source_url = ToRustString(src_url);
      req.resource_type = ToRustString(res_type);
      (void)on_url_throttle_check(req);

      PetalHostBridge::PostTaskToChannel(
          weak_channel, [raw_bridge, tab_id, generation]() {
            // Only runs on UI thread while `UiTaskChannel::alive == true`, which
            // is strictly BEFORE `~PetalHostBridge()` deletes `raw_bridge`.
            if (!raw_bridge->is_on_ui_thread()) {
              return;
            }
            const auto snap = raw_bridge->tab_snapshot(tab_id);
            (void)snap;
            (void)generation;
          });
      completed.fetch_add(1, std::memory_order_relaxed);
    }
  };

  std::thread io_a(worker, 0u);
  std::thread io_b(worker, 1u);
  start_flag.store(true, std::memory_order_release);

  for (int step = 0; step < 6; ++step) {
    if (bridge) {
      (void)bridge->pump_ui_tasks();
      if (step == 2) {
        (void)bridge->destroy_tab(tab_id);
      }
      if (step == 4) {
        // Destroy & `delete` the C++ `PetalHostBridge` heap allocation WHILE
        // both IO threads are actively hammering `PostTaskToChannel` and FFI!
        bridge.reset();
      }
    }
    std::this_thread::yield();
  }
  bridge.reset();

  io_a.join();
  io_b.join();
  return completed.load(std::memory_order_acquire);
}

}  // namespace petal::ffi
