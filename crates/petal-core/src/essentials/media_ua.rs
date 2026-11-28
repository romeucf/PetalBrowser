//! Standard desktop `User-Agent` metadata and platform hardware video decode flags.

/// Target desktop operating system for `User-Agent` and hardware video decode policies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DesktopPlatform {
    /// Microsoft `Windows` desktop (`x86_64`).
    Windows,
    /// Apple `macOS` desktop.
    MacOs,
    /// Desktop `Linux` (`X11` / `Wayland` `x86_64`).
    Linux,
}

/// A single `User-Agent` Client Hints brand/version pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrandVersion {
    /// Brand identifier (e.g., `"Chromium"` or `"Not:A-Brand"`).
    pub brand: String,
    /// Major or full version string (e.g., `"134"` or `"134.0.6998.88"`).
    pub version: String,
}

/// Reduced, privacy-preserving desktop `User-Agent` and Client Hints metadata `DTO`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserAgentMetadataDto {
    /// Reduced `User-Agent` header string.
    pub user_agent: String,
    /// `Sec-CH-UA` brand/major-version pairs.
    pub brands: Vec<BrandVersion>,
    /// `Sec-CH-UA-Full-Version-List` brand/full-version pairs.
    pub full_version_list: Vec<BrandVersion>,
    /// Full `Chromium` milestone version string.
    pub full_version: String,
    /// Operating system name for `Sec-CH-UA-Platform`.
    pub platform: String,
    /// Operating system version for `Sec-CH-UA-Platform-Version`.
    pub platform_version: String,
    /// `CPU` architecture for `Sec-CH-UA-Arch`.
    pub architecture: String,
    /// Pointer bitness for `Sec-CH-UA-Bitness`.
    pub bitness: String,
    /// Whether the client is a mobile device (`false` on desktop).
    pub mobile: bool,
    /// Whether the process is running under `WOW64` (`false` on native 64-bit).
    pub wow64: bool,
}

/// Tokens that must never appear in Petal's `User-Agent` string or Client Hints metadata.
pub const FORBIDDEN_UA_MARKERS: &[&str] = &[
    "CEF",
    "WebDriver",
    "HeadlessChrome",
    "Headless",
    "Electron",
    "QtWebEngine",
];

const CHROMIUM_MAJOR_VERSION: &str = "134";
const CHROMIUM_FULL_VERSION: &str = "134.0.6998.88";

/// Policy helpers for standard desktop `User-Agent` metadata and hardware video decode flags.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UserAgentPolicy;

impl UserAgentPolicy {
    /// Returns standard `Chromium` `134` desktop metadata matching `embedder_support::GetUserAgentMetadata()`.
    pub fn standard_desktop_metadata(platform: DesktopPlatform) -> UserAgentMetadataDto {
        let (user_agent, platform_name, platform_version) = match platform {
            DesktopPlatform::Windows => (
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.6998.88 Safari/537.36",
                "Windows",
                "10.0.0",
            ),
            DesktopPlatform::MacOs => (
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.6998.88 Safari/537.36",
                "macOS",
                "15.0.0",
            ),
            DesktopPlatform::Linux => (
                "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.6998.88 Safari/537.36",
                "Linux",
                "6.8.0",
            ),
        };

        UserAgentMetadataDto {
            user_agent: user_agent.to_owned(),
            brands: vec![
                BrandVersion {
                    brand: "Chromium".to_owned(),
                    version: CHROMIUM_MAJOR_VERSION.to_owned(),
                },
                BrandVersion {
                    brand: "Not:A-Brand".to_owned(),
                    version: "24".to_owned(),
                },
            ],
            full_version_list: vec![
                BrandVersion {
                    brand: "Chromium".to_owned(),
                    version: CHROMIUM_FULL_VERSION.to_owned(),
                },
                BrandVersion {
                    brand: "Not:A-Brand".to_owned(),
                    version: "24.0.0.0".to_owned(),
                },
            ],
            full_version: CHROMIUM_FULL_VERSION.to_owned(),
            platform: platform_name.to_owned(),
            platform_version: platform_version.to_owned(),
            architecture: "x86".to_owned(),
            bitness: "64".to_owned(),
            mobile: false,
            wow64: false,
        }
    }

    /// Scans `user_agent`, `full_version`, `brands`, and `full_version_list` case-insensitively for [`FORBIDDEN_UA_MARKERS`].
    pub fn contains_forbidden_markers(metadata: &UserAgentMetadataDto) -> bool {
        contains_any_marker(&metadata.user_agent)
            || contains_any_marker(&metadata.full_version)
            || metadata.brands.iter().any(|entry| {
                contains_any_marker(&entry.brand) || contains_any_marker(&entry.version)
            })
            || metadata.full_version_list.iter().any(|entry| {
                contains_any_marker(&entry.brand) || contains_any_marker(&entry.version)
            })
    }

    /// Returns platform-specific hardware video decode flags (`VideoToolbox`, `MediaFoundation`, or `VA-API`).
    pub fn hw_video_decode_flags(platform: DesktopPlatform) -> Vec<&'static str> {
        match platform {
            DesktopPlatform::MacOs => vec![
                "--enable-accelerated-video-decode",
                "--enable-features=VideoToolboxAv1Decoding",
            ],
            DesktopPlatform::Windows => vec![
                "--enable-accelerated-video-decode",
                "--enable-features=MediaFoundationD3D11VideoCapture",
            ],
            DesktopPlatform::Linux => vec![
                "--enable-accelerated-video-decode",
                "--enable-features=VaapiVideoDecoder,VaapiVideoDecodeLinuxGL",
            ],
        }
    }
}

fn contains_any_marker(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    FORBIDDEN_UA_MARKERS
        .iter()
        .any(|marker| lower.contains(&marker.to_ascii_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_desktop_metadata_has_no_forbidden_markers_and_is_not_mobile() {
        for platform in [
            DesktopPlatform::Windows,
            DesktopPlatform::MacOs,
            DesktopPlatform::Linux,
        ] {
            let meta = UserAgentPolicy::standard_desktop_metadata(platform);
            assert!(!meta.mobile);
            assert!(!meta.wow64);
            assert!(meta.user_agent.contains("Chrome/134.0.6998.88"));
            assert!(!UserAgentPolicy::contains_forbidden_markers(&meta));
        }

        assert!(
            UserAgentPolicy::standard_desktop_metadata(DesktopPlatform::Windows)
                .user_agent
                .contains("Windows NT 10.0; Win64; x64")
        );
        assert!(
            UserAgentPolicy::standard_desktop_metadata(DesktopPlatform::MacOs)
                .user_agent
                .contains("Macintosh")
        );
        assert!(
            UserAgentPolicy::standard_desktop_metadata(DesktopPlatform::Linux)
                .user_agent
                .contains("X11; Linux x86_64")
        );
    }

    #[test]
    fn forbidden_markers_detected_case_insensitively_across_fields() {
        let mut meta = UserAgentPolicy::standard_desktop_metadata(DesktopPlatform::Windows);
        meta.user_agent.push_str(" headlesschrome/134");
        assert!(UserAgentPolicy::contains_forbidden_markers(&meta));

        let mut brand_meta = UserAgentPolicy::standard_desktop_metadata(DesktopPlatform::Linux);
        brand_meta.brands.push(BrandVersion {
            brand: "cef".to_owned(),
            version: "134".to_owned(),
        });
        assert!(UserAgentPolicy::contains_forbidden_markers(&brand_meta));

        let mut full_list_meta = UserAgentPolicy::standard_desktop_metadata(DesktopPlatform::MacOs);
        full_list_meta.full_version_list.push(BrandVersion {
            brand: "webdriver".to_owned(),
            version: "1.0".to_owned(),
        });
        assert!(UserAgentPolicy::contains_forbidden_markers(&full_list_meta));

        let mut full_ver_meta =
            UserAgentPolicy::standard_desktop_metadata(DesktopPlatform::Windows);
        full_ver_meta.full_version = "QtWebEngine/6.7".to_owned();
        assert!(UserAgentPolicy::contains_forbidden_markers(&full_ver_meta));
    }

    #[test]
    fn hw_video_decode_flags_match_platform() {
        assert_eq!(
            UserAgentPolicy::hw_video_decode_flags(DesktopPlatform::MacOs),
            vec![
                "--enable-accelerated-video-decode",
                "--enable-features=VideoToolboxAv1Decoding",
            ]
        );
        assert_eq!(
            UserAgentPolicy::hw_video_decode_flags(DesktopPlatform::Windows),
            vec![
                "--enable-accelerated-video-decode",
                "--enable-features=MediaFoundationD3D11VideoCapture",
            ]
        );
        assert_eq!(
            UserAgentPolicy::hw_video_decode_flags(DesktopPlatform::Linux),
            vec![
                "--enable-accelerated-video-decode",
                "--enable-features=VaapiVideoDecoder,VaapiVideoDecodeLinuxGL",
            ]
        );
    }
}
