# Cloud CI Setup: Stripped Chromium `//content` + Cloudflare R2 `sccache`

Petal Browser decouples day-to-day Rust development (on a 512 GB Windows 11 laptop SSD) from heavy Chromium `//content` compilation by building versioned `petal_content_lib` prebuilt bundles in Cloud CI and caching C++ compilation units in **Cloudflare R2** via `sccache`.

---

## 1. Cloudflare R2 Bucket Setup (`sccache`)

Cloudflare R2 offers S3-compatible object storage with **zero egress fees**, making it ideal for distributed C++ compilation caches across Windows, Linux, and macOS CI runners.

1. **Create the Bucket**:
   - Open the Cloudflare Dashboard -> **R2 Object Storage** -> **Create bucket**.
   - Bucket name: `petal-sccache` (or your preferred unique name).
   - Location hint: choose the region closest to your CI runners (e.g., ENAM / WNAM / WEUR).
2. **Add an Object Lifecycle Rule** (recommended to keep storage cost near \$0):
   - Bucket -> **Settings** -> **Object lifecycle rules** -> **Add rule**.
   - Expire objects under prefix `petal-content/` after **30 days**.
3. **Locate Your S3 Endpoint**:
   - Format: `https://<CLOUDFLARE_ACCOUNT_ID>.r2.cloudflarestorage.com`
   - Region is ALWAYS `auto` (`SCCACHE_REGION=auto`).
4. **Create Scoped R2 API Tokens**:
   - **R2** -> **Manage R2 API Tokens** -> **Create API Token**.
   - **Trusted main/release token**: Permission = **Object Read & Write**, scoped strictly to bucket `petal-sccache`.
   - Record the generated **Access Key ID** and **Secret Access Key**.

---

## 2. GitHub Repository Secrets & Variables

Configure these under **GitHub Repository -> Settings -> Secrets and variables -> Actions**.

### Repository Variables (`vars.*`)

| Variable | Example Value | Purpose |
| :--- | :--- | :--- |
| `SCCACHE_BUCKET` | `petal-sccache` | Cloudflare R2 bucket name |
| `SCCACHE_ENDPOINT` | `https://<ACCOUNT_ID>.r2.cloudflarestorage.com` | Cloudflare R2 S3-compatible endpoint |
| `CHROMIUM_TAG` | `134.0.6998.88` | Pinned upstream Chromium tag synced via `--no-history` |
| `WINDOWS_CONTENT_RUNNER` | `warp-windows-2022-x64-16x` (default: `self-hosted`) | Runner label for Windows `//content` builds |
| `LINUX_CONTENT_RUNNER` | `warp-ubuntu-latest-x64-16x` (default: `self-hosted`) | Runner label for Linux `//content` builds |
| `MACOS_CONTENT_RUNNER` | `macos-15-xlarge` (default: `macos-15-xlarge`) | Runner label for macOS arm64 `//content` builds |

### Repository Secrets (`secrets.*`)

| Secret | Scope | Purpose |
| :--- | :--- | :--- |
| `R2_ACCESS_KEY_ID` | Trusted `main` / tag / `workflow_dispatch` only | Cloudflare R2 S3 Access Key ID |
| `R2_SECRET_ACCESS_KEY` | Trusted `main` / tag / `workflow_dispatch` only | Cloudflare R2 S3 Secret Access Key |

### Security Separation (Untrusted PRs vs. Trusted Builds)

`.github/workflows/build-content.yml` enforces strict isolation:

- **Untrusted `pull_request` events**:
  - Run ONLY `pr-content-validate` on ephemeral GitHub-hosted `ubuntu-latest`.
  - Force `SCCACHE_S3_RW_MODE: READ_ONLY` (never poisons the shared R2 cache).
  - Receive **zero** R2 write credentials, **zero** signing secrets, and **never** execute on `self-hosted` runners.
- **Trusted `main` / `content-v*` / `workflow_dispatch` builds**:
  - Run `build-prebuilt-content` with `SCCACHE_S3_RW_MODE: READ_WRITE` and `cc_wrapper = "sccache"` inside generated `args.gn`.
  - Release publishing (`publish-prebuilt-release`) runs in a dedicated `release` GitHub Environment where optional signing secrets can be gated behind manual approval.

---

## 3. Runner Options (Solo Developer Friendly)

Standard free GitHub-hosted runners (`windows-latest` / `ubuntu-latest`) have too little RAM and disk space for a full Chromium `//content` link (~100 GB scratch disk + 32–64 GB RAM). Because `build-content.yml` reads runner labels from `vars.*_CONTENT_RUNNER`, a solo developer on a personal GitHub account has three clean options without needing GitHub Team/Enterprise:

### Option A: WarpBuild (Recommended for Solo Developers)
- Drop-in GitHub Actions runners with high-core x64 NVMe machines, billed strictly per minute with no GitHub Team/Enterprise requirement.
- Set repository variables:
  - `WINDOWS_CONTENT_RUNNER=warp-windows-2022-x64-16x` (or `32x` for faster cold builds)
  - `LINUX_CONTENT_RUNNER=warp-ubuntu-latest-x64-16x`
  - `MACOS_CONTENT_RUNNER=macos-15-xlarge` (or WarpBuild macOS runner label)

### Option B: Self-Hosted Cloud Spot VMs (Lowest Cost)
- Provision an ephemeral 16–32 vCPU / 64 GB RAM / 200 GB NVMe spot instance (Hetzner Cloud, AWS EC2 `c7i.4xlarge`/`c7a.8xlarge` Spot, or GCP Spot) with `depot_tools` and `sccache` preinstalled.
- Register the VM as a `self-hosted` runner (default fallback for `WINDOWS_CONTENT_RUNNER` and `LINUX_CONTENT_RUNNER`).
- **Security rule**: Because `build-prebuilt-content` has `if: github.event_name != 'pull_request'`, untrusted fork PRs will never run on your self-hosted VM.

### Option C: GitHub Team / Enterprise Larger Runners
- If using GitHub Team or Enterprise, create 16–32 core larger runners in GitHub Org settings and set:
  - `WINDOWS_CONTENT_RUNNER=windows-latest-16-cores`
  - `LINUX_CONTENT_RUNNER=ubuntu-latest-16-cores`
  - `MACOS_CONTENT_RUNNER=macos-15-xlarge`

---

## 4. Local Developer Workflow (512 GB Windows 11 SSD)

Developers never need a local Chromium checkout (~100 GB) to build or test Petal:

1. **Validate CI build plan offline**:
   ```powershell
   python scripts/ci/build_content.py --dry-run --target windows-x64
   ```
2. **Fetch and verify the prebuilt `libpetal_content` SDK** (refuses to run if `<10 GB` free on SSD, supports HTTP resume, SHA-256 verification, and atomic extraction):
   ```powershell
   python scripts/fetch_prebuilt_content.py --target windows-x64
   ```
3. **Run offline self-test** (verifies manifest schema, disk-space guard, resume, SHA-256 mismatch rejection, and atomic extraction):
   ```powershell
   python scripts/fetch_prebuilt_content.py --self-test
   ```
4. **Build and test the Rust control plane**:
   ```powershell
   cargo test --workspace
   ```
