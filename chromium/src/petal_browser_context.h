// Copyright (c) 2026 Romeu Couto — Petal Browser (MIT License)
//
// Thin `content::BrowserContext` supporting Normal (persistent Simple Cache)
// and off-the-record Incognito (16 MB RAM cache, zero disk persistence) profiles.

#ifndef PETAL_CONTENT_PETAL_BROWSER_CONTEXT_H_
#define PETAL_CONTENT_PETAL_BROWSER_CONTEXT_H_

#include <memory>

#include "base/files/file_path.h"
#include "content/public/browser/browser_context.h"

namespace petal {

class PetalBrowserContext final : public content::BrowserContext {
 public:
  PetalBrowserContext(bool off_the_record, base::FilePath storage_path);
  ~PetalBrowserContext() override;

  PetalBrowserContext(const PetalBrowserContext&) = delete;
  PetalBrowserContext& operator=(const PetalBrowserContext&) = delete;

  base::FilePath GetPath() const override;
  std::unique_ptr<content::ZoomLevelDelegate> CreateZoomLevelDelegate(
      const base::FilePath& partition_path) override;
  bool IsOffTheRecord() override;
  content::DownloadManagerDelegate* GetDownloadManagerDelegate() override;
  content::BrowserPluginGuestManager* GetGuestManager() override;
  storage::SpecialStoragePolicy* GetSpecialStoragePolicy() override;
  content::PlatformNotificationService* GetPlatformNotificationService() override;
  content::PushMessagingService* GetPushMessagingService() override;
  content::StorageNotificationService* GetStorageNotificationService() override;
  content::SSLHostStateDelegate* GetSSLHostStateDelegate() override;
  content::PermissionControllerDelegate* GetPermissionControllerDelegate() override;
  content::ReduceAcceptLanguageControllerDelegate*
  GetReduceAcceptLanguageControllerDelegate() override;
  content::ClientHintsControllerDelegate* GetClientHintsControllerDelegate() override;
  content::BackgroundFetchDelegate* GetBackgroundFetchDelegate() override;
  content::BackgroundSyncController* GetBackgroundSyncController() override;
  content::BrowsingDataRemoverDelegate* GetBrowsingDataRemoverDelegate() override;

 private:
  bool off_the_record_;
  base::FilePath storage_path_;
};

}  // namespace petal

#endif  // PETAL_CONTENT_PETAL_BROWSER_CONTEXT_H_
