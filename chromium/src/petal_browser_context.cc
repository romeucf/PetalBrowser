// Copyright (c) 2026 Romeu Couto — Petal Browser (MIT License)

#include "petal/petal_browser_context.h"

#include "content/public/browser/zoom_level_delegate.h"

namespace petal {

PetalBrowserContext::PetalBrowserContext(bool off_the_record,
                                         base::FilePath storage_path)
    : off_the_record_(off_the_record), storage_path_(std::move(storage_path)) {}

PetalBrowserContext::~PetalBrowserContext() {
  NotifyWillBeDestroyed();
  ShutdownStoragePartitions();
}

base::FilePath PetalBrowserContext::GetPath() const {
  return off_the_record_ ? base::FilePath() : storage_path_;
}

std::unique_ptr<content::ZoomLevelDelegate>
PetalBrowserContext::CreateZoomLevelDelegate(
    const base::FilePath& partition_path) {
  (void)partition_path;
  return nullptr;
}

bool PetalBrowserContext::IsOffTheRecord() {
  return off_the_record_;
}

content::DownloadManagerDelegate*
PetalBrowserContext::GetDownloadManagerDelegate() {
  return nullptr;
}

content::BrowserPluginGuestManager* PetalBrowserContext::GetGuestManager() {
  return nullptr;
}

storage::SpecialStoragePolicy*
PetalBrowserContext::GetSpecialStoragePolicy() {
  return nullptr;
}

content::PlatformNotificationService*
PetalBrowserContext::GetPlatformNotificationService() {
  return nullptr;
}

content::PushMessagingService*
PetalBrowserContext::GetPushMessagingService() {
  return nullptr;
}

content::StorageNotificationService*
PetalBrowserContext::GetStorageNotificationService() {
  return nullptr;
}

content::SSLHostStateDelegate*
PetalBrowserContext::GetSSLHostStateDelegate() {
  return nullptr;
}

content::PermissionControllerDelegate*
PetalBrowserContext::GetPermissionControllerDelegate() {
  return nullptr;
}

content::ReduceAcceptLanguageControllerDelegate*
PetalBrowserContext::GetReduceAcceptLanguageControllerDelegate() {
  return nullptr;
}

content::ClientHintsControllerDelegate*
PetalBrowserContext::GetClientHintsControllerDelegate() {
  return nullptr;
}

content::BackgroundFetchDelegate*
PetalBrowserContext::GetBackgroundFetchDelegate() {
  return nullptr;
}

content::BackgroundSyncController*
PetalBrowserContext::GetBackgroundSyncController() {
  return nullptr;
}

content::BrowsingDataRemoverDelegate*
PetalBrowserContext::GetBrowsingDataRemoverDelegate() {
  return nullptr;
}

}  // namespace petal
