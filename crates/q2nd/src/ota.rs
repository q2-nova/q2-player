#![forbid(unsafe_code)]
//! Runtime OTA updates from public GitHub Releases (`q2-nova/q2-player`).
//!
//! Supports both:
//! - **Full OS + App updates** (`update.tar`): downloaded to the SD card,
//!   verified against `SHA256SUMS` + `result.json` + GitHub asset digests,
//!   staged with `/sbin/q2-hw-update stage`, and applied cleanly via
//!   `/sbin/q2-ota-apply` (falling back to `/sbin/q2-hw-update apply`).
//! - **App-only updates** (`q2-app.squashfs` + `q2-app.manifest`): verified
//!   against `SHA256SUMS` + `app-update.json` + platform ABI compatibility,
//!   staged with `/usr/sbin/q2-app-update stage`, applied with transactional
//!   trial launch (`q2-app-update apply`), and auto-confirmed once the new
//!   process passes the supervisor health window.

use crate::sysinfo::InstalledRelease;
use ring::digest::{Context, SHA256};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub const DEFAULT_API_BASE: &str = "https://api.github.com/repos/q2-nova/q2-player";
pub const MIN_SYSTEM_UPDATE_BATTERY: u8 = 25;
const MAX_APP_IMAGE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_SYSTEM_ARCHIVE_BYTES: u64 = 82 * 1024 * 1024;
const MAX_METADATA_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone)]
pub struct OtaConfig {
    pub api_base: String,
    pub allow_insecure_hosts: bool,
    pub card_root: PathBuf,
    pub hw_update_bin: PathBuf,
    pub ota_apply_bin: PathBuf,
    pub app_update_bin: PathBuf,
    pub runtime_dir: PathBuf,
    pub state_app_dir: PathBuf,
}

impl Default for OtaConfig {
    fn default() -> Self {
        Self {
            api_base: DEFAULT_API_BASE.into(),
            allow_insecure_hosts: false,
            card_root: PathBuf::from("/mnt/mmc"),
            hw_update_bin: PathBuf::from("/sbin/q2-hw-update"),
            ota_apply_bin: PathBuf::from("/sbin/q2-ota-apply"),
            app_update_bin: PathBuf::from("/usr/sbin/q2-app-update"),
            runtime_dir: PathBuf::from("/run/q2nd"),
            state_app_dir: PathBuf::from("/state/app-updates"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateKind {
    App {
        tag: String,
        app_version: String,
        player_commit: String,
        image_url: String,
        image_sha256: String,
        image_bytes: u64,
        manifest_url: String,
        manifest_sha256: String,
    },
    System {
        tag: String,
        os_version: String,
        player_commit: String,
        archive_url: String,
        archive_sha256: String,
        archive_bytes: u64,
    },
}

impl UpdateKind {
    pub fn label(&self) -> String {
        match self {
            Self::App { app_version, .. } => format!("App Update · {app_version}"),
            Self::System { tag, os_version, .. } => format!("System Update · {tag} ({os_version})"),
        }
    }

    pub fn size_bytes(&self) -> u64 {
        match self {
            Self::App { image_bytes, .. } => *image_bytes,
            Self::System { archive_bytes, .. } => *archive_bytes,
        }
    }

    pub fn is_system(&self) -> bool {
        matches!(self, Self::System { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    UpToDate {
        latest_tag: String,
        latest_os: Option<String>,
        latest_app: Option<String>,
    },
    Available(UpdateKind),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StagedUpdate {
    App {
        tag: String,
        app_version: String,
        image_sha256: String,
    },
    System {
        tag: String,
        os_version: String,
        archive_sha256: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppOverlayStatus {
    pub active: String,
    pub previous: String,
    pub staged: String,
    pub phase: String,
}

impl AppOverlayStatus {
    pub fn is_overlay_active(&self) -> bool {
        self.active != "builtin" && is_hex(&self.active, 64)
    }

    pub fn can_rollback(&self) -> bool {
        self.phase == "stable" && self.is_overlay_active() && self.previous != self.active
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum StagePhase {
    Downloading = 0,
    Verifying = 1,
    Staging = 2,
}

pub struct DownloadProgress {
    downloaded: AtomicU32,
    total: AtomicU32,
    phase: AtomicU8,
    cancelled: AtomicBool,
}

impl DownloadProgress {
    pub fn new(total: u64) -> Arc<Self> {
        Arc::new(Self {
            downloaded: AtomicU32::new(0),
            total: AtomicU32::new(total.min(u32::MAX as u64) as u32),
            phase: AtomicU8::new(StagePhase::Downloading as u8),
            cancelled: AtomicBool::new(false),
        })
    }

    pub fn snapshot(&self) -> (u64, u64, StagePhase) {
        let phase = match self.phase.load(Ordering::Acquire) {
            1 => StagePhase::Verifying,
            2 => StagePhase::Staging,
            _ => StagePhase::Downloading,
        };
        (
            u64::from(self.downloaded.load(Ordering::Acquire)),
            u64::from(self.total.load(Ordering::Acquire)),
            phase,
        )
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    fn set_phase(&self, phase: StagePhase) {
        self.phase.store(phase as u8, Ordering::Release);
    }

    fn set_total(&self, total: u64) {
        if total > 0 {
            self.total.store(total.min(u32::MAX as u64) as u32, Ordering::Release);
        }
    }

    fn add_bytes(&self, n: u64) {
        let inc = n.min(u32::MAX as u64) as u32;
        self.downloaded.fetch_add(inc, Ordering::Release);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceCapabilities {
    pub system_ota: bool,
    pub app_ota: bool,
    pub app_status: Option<AppOverlayStatus>,
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn parse_app_status(line: &str) -> Option<AppOverlayStatus> {
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() != 5 || parts[0] != "Q2STATE1" {
        return None;
    }
    Some(AppOverlayStatus {
        active: parts[1].into(),
        previous: parts[2].into(),
        staged: parts[3].into(),
        phase: parts[4].into(),
    })
}

pub fn probe_capabilities(_blocking: &crate::rt::Blocking, cfg: &OtaConfig) -> DeviceCapabilities {
    let system_ota = is_executable(&cfg.hw_update_bin);
    let mut app_ota = false;
    let mut app_status = None;
    if is_executable(&cfg.app_update_bin) {
        if let Ok(cap) = std::process::Command::new(&cfg.app_update_bin)
            .arg("capability")
            .env_clear()
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
            .output()
        {
            if cap.status.success() {
                let text = String::from_utf8_lossy(&cap.stdout);
                app_ota = text.starts_with("Q2APP2 ");
            }
        }
        if let Ok(st) = std::process::Command::new(&cfg.app_update_bin)
            .arg("status")
            .env_clear()
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
            .output()
        {
            if st.status.success() {
                app_status = parse_app_status(&String::from_utf8_lossy(&st.stdout));
            }
        }
    }
    DeviceCapabilities { system_ota, app_ota, app_status }
}

fn allowed_url(url: &str, allow_insecure: bool) -> Result<(), String> {
    if allow_insecure {
        if url.starts_with("http://127.0.0.1:") || url.starts_with("https://") {
            return Ok(());
        }
        return Err("Update address is not allowed".into());
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return Err("Update address must use HTTPS".into());
    };
    let host = rest.split('/').next().unwrap_or("").split(':').next().unwrap_or("");
    let ok = host == "api.github.com"
        || host == "github.com"
        || host.ends_with(".githubusercontent.com");
    if !ok {
        return Err("Update address is outside GitHub".into());
    }
    Ok(())
}

fn ota_agent(read_timeout: Duration) -> subsonic::http::Agent {
    subsonic::http::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(read_timeout)
        .redirects(5)
        .build()
}

fn user_agent() -> String {
    format!("q2nd/{}", env!("CARGO_PKG_VERSION"))
}

async fn get_bytes(
    agent: &subsonic::http::Agent,
    url: &str,
    limit: usize,
    github_api: bool,
    allow_insecure: bool,
) -> Result<Vec<u8>, String> {
    allowed_url(url, allow_insecure)?;
    let mut req = agent.get(url).set("User-Agent", &user_agent());
    if github_api {
        req = req
            .set("Accept", "application/vnd.github+json")
            .set("X-GitHub-Api-Version", "2022-11-28");
    }
    let resp = req.send(Default::default()).await.map_err(|_| "Could not reach GitHub".to_string())?;
    let status = resp.status();
    if status == 403 || status == 429 {
        return Err("GitHub rate limit reached; try again later".into());
    }
    if !(200..300).contains(&status) {
        return Err("Could not read release information from GitHub".into());
    }
    allowed_url(resp.get_url(), allow_insecure)?;
    resp.bytes(limit).await.map_err(|_| "Release information was interrupted".into())
}

#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Debug, Deserialize)]
struct GhAsset {
    name: String,
    size: u64,
    browser_download_url: String,
    digest: Option<String>,
}

#[derive(Debug, Deserialize)]
struct StockResult {
    version: String,
    player_commit: String,
    update_tar_sha256: String,
    #[serde(default)]
    components: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct AppUpdateMeta {
    schema: u32,
    format: String,
    app_version: String,
    player_commit: String,
    app_sha256: String,
    image_sha256: String,
    image_bytes: u64,
    manifest_sha256: String,
    platform_library_sha256: String,
    portal_protocol: u32,
}

fn parse_sha256sums(raw: &[u8]) -> Result<BTreeMap<String, String>, String> {
    let text = std::str::from_utf8(raw).map_err(|_| "Release checksums are invalid")?;
    let mut map = BTreeMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let hash = parts.next().unwrap_or("");
        let name = parts.next().unwrap_or("").trim().trim_start_matches('*');
        if !is_hex(hash, 64) || name.is_empty() || map.insert(name.to_string(), hash.to_string()).is_some() {
            return Err("Release checksums are malformed".into());
        }
    }
    Ok(map)
}

fn verify_asset_digest(asset: &GhAsset, expected_sha: &str) -> Result<(), String> {
    if let Some(digest) = &asset.digest {
        let Some(hex) = digest.strip_prefix("sha256:") else {
            return Err("Unexpected release digest format".into());
        };
        if hex != expected_sha {
            return Err("Release checksum does not match GitHub metadata".into());
        }
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut ctx = Context::new(&SHA256);
    ctx.update(bytes);
    hex_encode(ctx.finish().as_ref())
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xf) as usize] as char);
    }
    out
}

fn parse_semver(v: &str) -> Option<(u32, u32, u32)> {
    let trimmed = v.strip_prefix('v').unwrap_or(v);
    let mut it = trimmed.split('.');
    let major = it.next()?.parse().ok()?;
    let minor = it.next()?.parse().ok()?;
    let patch = it.next()?.parse().ok()?;
    if it.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn parse_os_tag(v: &str) -> Option<(u32, u32)> {
    let rest = v.strip_prefix('V')?;
    let (maj, min) = rest.split_once('.')?;
    Some((maj.parse().ok()?, min.parse().ok()?))
}

fn os_update_needed(installed: Option<&InstalledRelease>, candidate_os: &str, candidate_linux: Option<&str>) -> bool {
    let Some(inst) = installed else {
        return true;
    };
    if inst.release_tag == candidate_os {
        return false;
    }
    if let (Some(cand), Some(curr)) = (parse_os_tag(candidate_os), parse_os_tag(&inst.release_tag)) {
        if cand < curr {
            return false;
        }
        return cand > curr;
    }
    // Non-standard dev tag (e.g. V026g): treat any mismatching official release as updateable
    // unless the exact kernel commit already matches and version strings aren't comparable.
    candidate_linux.is_none_or(|c| inst.kernel_source_commit.as_deref() != Some(c))
}

fn app_abi_compatible(installed: Option<&InstalledRelease>, meta: &AppUpdateMeta) -> bool {
    let Some(inst) = installed else {
        return false;
    };
    inst.platform_library_sha256.as_deref() == Some(meta.platform_library_sha256.as_str())
        && inst.portal_protocol == Some(meta.portal_protocol)
}

fn app_update_needed(
    current_version: &str,
    installed: Option<&InstalledRelease>,
    app_status: Option<&AppOverlayStatus>,
    meta: &AppUpdateMeta,
) -> bool {
    let Some(cand) = parse_semver(&meta.app_version) else {
        return false;
    };
    let Some(curr) = parse_semver(current_version) else {
        return false;
    };
    if cand < curr {
        return false;
    }
    if app_status.is_some_and(|st| st.active == meta.image_sha256) {
        return false;
    }
    if cand > curr {
        return true;
    }
    // Same semver: only offer if running builtin and app binary SHA differs.
    if app_status.is_some_and(AppOverlayStatus::is_overlay_active) {
        return false;
    }
    installed
        .and_then(|i| i.app_sha256.as_deref())
        .is_some_and(|sha| sha != meta.app_sha256)
}

/// Checks public stable releases on GitHub and selects the best available update
/// (fast app-only overlay when OS is current and ABI matches, or full system
/// `update.tar` when the OS/kernel needs updating).
pub async fn check_for_updates(
    cfg: &OtaConfig,
    installed: Option<&InstalledRelease>,
    current_app_version: &str,
    caps: &DeviceCapabilities,
) -> Result<CheckOutcome, String> {
    let agent = ota_agent(Duration::from_secs(15));
    let url = format!("{}/releases?per_page=10", cfg.api_base.trim_end_matches('/'));
    let raw = get_bytes(&agent, &url, MAX_METADATA_BYTES, true, cfg.allow_insecure_hosts).await?;
    let releases: Vec<GhRelease> =
        serde_json::from_slice(&raw).map_err(|_| "Could not read GitHub releases list")?;

    let stable: Vec<&GhRelease> = releases.iter().filter(|r| !r.draft && !r.prerelease).collect();
    if stable.is_empty() {
        return Err("No stable releases found".into());
    }

    let mut latest_system: Option<(String, StockResult, String, u64)> = None;
    let mut latest_app: Option<(String, AppUpdateMeta, String, String)> = None;
    let mut latest_tag_seen = stable[0].tag_name.clone();

    for rel in stable {
        let asset = |name: &str| rel.assets.iter().find(|a| a.name == name);
        let Some(sums_asset) = asset("SHA256SUMS") else {
            continue;
        };
        let has_system = asset("update.tar").is_some() && asset("result.json").is_some();
        let has_app = asset("q2-app.squashfs").is_some()
            && asset("q2-app.manifest").is_some()
            && asset("app-update.json").is_some();
        if (!has_system || latest_system.is_some()) && (!has_app || latest_app.is_some()) {
            continue;
        }
        let sums_raw = get_bytes(
            &agent,
            &sums_asset.browser_download_url,
            64 * 1024,
            false,
            cfg.allow_insecure_hosts,
        )
        .await?;
        let sums = parse_sha256sums(&sums_raw)?;

        if has_system && latest_system.is_none() {
            let tar_asset = asset("update.tar").unwrap();
            let res_asset = asset("result.json").unwrap();
            if let (Some(tar_sha), Some(res_sha)) = (sums.get("update.tar"), sums.get("result.json")) {
                if tar_asset.size > 0 && tar_asset.size <= MAX_SYSTEM_ARCHIVE_BYTES {
                    verify_asset_digest(tar_asset, tar_sha)?;
                    verify_asset_digest(res_asset, res_sha)?;
                    let res_raw = get_bytes(
                        &agent,
                        &res_asset.browser_download_url,
                        64 * 1024,
                        false,
                        cfg.allow_insecure_hosts,
                    )
                    .await?;
                    if sha256_hex(&res_raw) != *res_sha {
                        return Err("Release metadata checksum mismatch".into());
                    }
                    let stock: StockResult = serde_json::from_slice(&res_raw)
                        .map_err(|_| "Release metadata is invalid")?;
                    if stock.update_tar_sha256 != *tar_sha {
                        return Err("Release archive checksum mismatch".into());
                    }
                    latest_tag_seen = rel.tag_name.clone();
                    latest_system = Some((
                        rel.tag_name.clone(),
                        stock,
                        tar_asset.browser_download_url.clone(),
                        tar_asset.size,
                    ));
                }
            }
        }

        if has_app && latest_app.is_none() {
            let img_asset = asset("q2-app.squashfs").unwrap();
            let man_asset = asset("q2-app.manifest").unwrap();
            let meta_asset = asset("app-update.json").unwrap();
            if let (Some(img_sha), Some(man_sha), Some(meta_sha)) = (
                sums.get("q2-app.squashfs"),
                sums.get("q2-app.manifest"),
                sums.get("app-update.json"),
            ) {
                if img_asset.size > 0 && img_asset.size <= MAX_APP_IMAGE_BYTES {
                    verify_asset_digest(img_asset, img_sha)?;
                    verify_asset_digest(man_asset, man_sha)?;
                    verify_asset_digest(meta_asset, meta_sha)?;
                    let meta_raw = get_bytes(
                        &agent,
                        &meta_asset.browser_download_url,
                        32 * 1024,
                        false,
                        cfg.allow_insecure_hosts,
                    )
                    .await?;
                    if sha256_hex(&meta_raw) != *meta_sha {
                        return Err("App update metadata checksum mismatch".into());
                    }
                    let meta: AppUpdateMeta = serde_json::from_slice(&meta_raw)
                        .map_err(|_| "App update metadata is invalid")?;
                    if meta.schema != 1
                        || meta.format != "Q2APP2"
                        || meta.image_sha256 != *img_sha
                        || meta.manifest_sha256 != *man_sha
                        || meta.image_bytes != img_asset.size
                        || meta.image_bytes > MAX_APP_IMAGE_BYTES
                    {
                        return Err("App update metadata does not match release assets".into());
                    }
                    latest_app = Some((
                        rel.tag_name.clone(),
                        meta,
                        img_asset.browser_download_url.clone(),
                        man_asset.browser_download_url.clone(),
                    ));
                }
            }
        }

        if latest_system.is_some() && latest_app.is_some() {
            break;
        }
    }

    let system_needed = latest_system.as_ref().is_some_and(|(_, stock, _, _)| {
        os_update_needed(installed, &stock.version, stock.components.get("linux").map(String::as_str))
    });

    // Prefer fast app-only overlay when OS is up to date (or no newer OS exists)
    // and the device supports Q2APP2 with matching platform ABI.
    if !system_needed && caps.app_ota {
        if let Some((tag, meta, image_url, manifest_url)) = &latest_app {
            if app_abi_compatible(installed, meta)
                && app_update_needed(current_app_version, installed, caps.app_status.as_ref(), meta)
            {
                return Ok(CheckOutcome::Available(UpdateKind::App {
                    tag: tag.clone(),
                    app_version: meta.app_version.clone(),
                    player_commit: meta.player_commit.clone(),
                    image_url: image_url.clone(),
                    image_sha256: meta.image_sha256.clone(),
                    image_bytes: meta.image_bytes,
                    manifest_url: manifest_url.clone(),
                    manifest_sha256: meta.manifest_sha256.clone(),
                }));
            }
        }
    }

    if system_needed {
        if let Some((tag, stock, archive_url, archive_bytes)) = latest_system {
            return Ok(CheckOutcome::Available(UpdateKind::System {
                tag,
                os_version: stock.version,
                player_commit: stock.player_commit,
                archive_url,
                archive_sha256: stock.update_tar_sha256,
                archive_bytes,
            }));
        }
    }

    Ok(CheckOutcome::UpToDate {
        latest_tag: latest_system
            .as_ref()
            .map(|(t, _, _, _)| t.clone())
            .or_else(|| latest_app.as_ref().map(|(t, _, _, _)| t.clone()))
            .unwrap_or(latest_tag_seen),
        latest_os: latest_system.map(|(_, s, _, _)| s.version),
        latest_app: latest_app.map(|(_, m, _, _)| m.app_version),
    })
}

async fn download_verified_file(
    agent: &subsonic::http::Agent,
    url: &str,
    dest: &Path,
    expected_sha256: &str,
    max_bytes: u64,
    allow_insecure: bool,
    progress: Option<&Arc<DownloadProgress>>,
) -> Result<u64, String> {
    allowed_url(url, allow_insecure)?;
    let resp = agent
        .get(url)
        .set("User-Agent", &user_agent())
        .send(Default::default())
        .await
        .map_err(|_| "Download connection failed".to_string())?;
    if !(200..300).contains(&resp.status()) {
        return Err("Update file is unavailable on GitHub".into());
    }
    allowed_url(resp.get_url(), allow_insecure)?;
    if let Some(len) = resp.header("content-length").and_then(|s| s.parse::<u64>().ok()) {
        if len > max_bytes {
            return Err("Update file exceeds size limit".into());
        }
        if let Some(p) = progress {
            p.set_total(len);
        }
    }

    let create_path = dest.to_path_buf();
    let mut file = Some(
        crate::rt::spawn_blocking(move |_| {
            if let Some(parent) = create_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let _ = std::fs::remove_file(&create_path);
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&create_path)
        })
        .await
        .map_err(|_| "Storage worker stopped".to_string())?
        .map_err(|_| "Could not create update file on storage".to_string())?,
    );

    let mut body = resp.into_decoded();
    let mut hasher = Context::new(&SHA256);
    let mut written: u64 = 0;

    while let Some(chunk) = body.chunk().await {
        if progress.is_some_and(|p| p.is_cancelled()) {
            let f = file.take();
            let p = dest.to_path_buf();
            let _ = crate::rt::spawn_blocking(move |_| {
                drop(f);
                let _ = std::fs::remove_file(p);
            })
            .await;
            return Err("Download cancelled".into());
        }
        let chunk = match chunk {
            Ok(c) => c,
            Err(_) => {
                let f = file.take();
                let p = dest.to_path_buf();
                let _ = crate::rt::spawn_blocking(move |_| {
                    drop(f);
                    let _ = std::fs::remove_file(p);
                })
                .await;
                return Err("Download interrupted".into());
            }
        };
        let chunk_len = chunk.len() as u64;
        let next = written.saturating_add(chunk_len);
        if next > max_bytes {
            let f = file.take();
            let p = dest.to_path_buf();
            let _ = crate::rt::spawn_blocking(move |_| {
                drop(f);
                let _ = std::fs::remove_file(p);
            })
            .await;
            return Err("Update file exceeds size limit".into());
        }
        hasher.update(&chunk);
        let mut owned = file.take().expect("open download file");
        let write_res = crate::rt::spawn_blocking(move |_| {
            let res = owned.write_all(&chunk);
            (owned, res)
        })
        .await
        .map_err(|_| "Storage worker stopped".to_string())?;
        file = Some(write_res.0);
        if write_res.1.is_err() {
            let f = file.take();
            let p = dest.to_path_buf();
            let _ = crate::rt::spawn_blocking(move |_| {
                drop(f);
                let _ = std::fs::remove_file(p);
            })
            .await;
            return Err("Could not write update file (check free space)".into());
        }
        written = next;
        if let Some(p) = progress {
            p.add_bytes(chunk_len);
        }
    }

    if let Some(p) = progress {
        p.set_phase(StagePhase::Verifying);
    }
    let sync_file = file.take().expect("open download file");
    let sync_ok = crate::rt::spawn_blocking(move |_| sync_file.sync_all())
        .await
        .map_err(|_| "Storage worker stopped".to_string())?;
    if sync_ok.is_err() {
        let p = dest.to_path_buf();
        let _ = crate::rt::spawn_blocking(move |_| { let _ = std::fs::remove_file(p); }).await;
        return Err("Could not save update file".into());
    }

    let actual_sha = hex_encode(hasher.finish().as_ref());
    if actual_sha != expected_sha256 {
        let p = dest.to_path_buf();
        let _ = crate::rt::spawn_blocking(move |_| { let _ = std::fs::remove_file(p); }).await;
        return Err("Downloaded file failed checksum verification".into());
    }
    Ok(written)
}

fn prune_old_system_stages(card_root: &Path, keep_sha: &str) {
    let store = card_root.join(".q2-update");
    let Ok(entries) = std::fs::read_dir(&store) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if is_hex(name, 64) && name != keep_sha {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Downloads, checksum-verifies, and stages an update via the OS helper.
pub async fn download_and_stage(
    cfg: &OtaConfig,
    update: &UpdateKind,
    progress: Arc<DownloadProgress>,
) -> Result<StagedUpdate, String> {
    let agent = ota_agent(Duration::from_secs(30));
    match update {
        UpdateKind::System {
            tag,
            os_version,
            archive_url,
            archive_sha256,
            ..
        } => {
            let card = cfg.card_root.clone();
            let sha_keep = archive_sha256.clone();
            let hw_bin = cfg.hw_update_bin.clone();
            crate::rt::spawn_blocking(move |_| {
                if !is_executable(&hw_bin) {
                    return Err("System updater is unavailable on this device".to_string());
                }
                if card.join("recovery-update").exists() {
                    return Err("An unapplied recovery-update folder already exists on the card".to_string());
                }
                prune_old_system_stages(&card, &sha_keep);
                Ok(())
            })
            .await
            .map_err(|_| "Storage worker stopped".to_string())??;

            let incoming = cfg.card_root.join(".q2-update").join("incoming.tar");
            download_verified_file(
                &agent,
                archive_url,
                &incoming,
                archive_sha256,
                MAX_SYSTEM_ARCHIVE_BYTES,
                cfg.allow_insecure_hosts,
                Some(&progress),
            )
            .await?;

            if progress.is_cancelled() {
                let p = incoming.clone();
                let _ = crate::rt::spawn_blocking(move |_| { let _ = std::fs::remove_file(p); }).await;
                return Err("Download cancelled".into());
            }
            progress.set_phase(StagePhase::Staging);

            let hw_bin = cfg.hw_update_bin.clone();
            let card = cfg.card_root.clone();
            let sha = archive_sha256.clone();
            let incoming_clone = incoming.clone();
            let out = crate::rt::spawn_blocking(move |_| {
                let res = std::process::Command::new(&hw_bin)
                    .arg("stage")
                    .arg(&incoming_clone)
                    .arg(&sha)
                    .arg(&card)
                    .env_clear()
                    .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
                    .output();
                let _ = std::fs::remove_file(&incoming_clone);
                res
            })
            .await
            .map_err(|_| "Staging worker stopped".to_string())?
            .map_err(|_| "Could not start system update verifier".to_string())?;

            if !out.status.success() {
                log::warn!("q2-hw-update stage failed: {}", String::from_utf8_lossy(&out.stderr).trim());
                return Err("Update verification failed (check card space)".into());
            }

            Ok(StagedUpdate::System {
                tag: tag.clone(),
                os_version: os_version.clone(),
                archive_sha256: archive_sha256.clone(),
            })
        }
        UpdateKind::App {
            tag,
            app_version,
            image_url,
            image_sha256,
            manifest_url,
            manifest_sha256,
            ..
        } => {
            let app_bin = cfg.app_update_bin.clone();
            let card = cfg.card_root.clone();
            let state_dir = cfg.state_app_dir.clone();
            let tmp_dir = crate::rt::spawn_blocking(move |_| {
                if !is_executable(&app_bin) {
                    return Err("App updater is unavailable on this device".to_string());
                }
                // Prefer SD card temp storage to avoid touching UBIFS or RAM tmpfs
                // before staging; fall back to /state/app-updates/.incoming if no card.
                let dir = if card.is_dir() && std::fs::create_dir_all(card.join(".q2-update/app-tmp")).is_ok() {
                    card.join(".q2-update/app-tmp")
                } else {
                    let fallback = state_dir.join(".incoming");
                    std::fs::create_dir_all(&fallback)
                        .map_err(|_| "Could not prepare storage for app update".to_string())?;
                    fallback
                };
                Ok(dir)
            })
            .await
            .map_err(|_| "Storage worker stopped".to_string())??;

            let img_path = tmp_dir.join("q2-app.squashfs");
            let man_path = tmp_dir.join("q2-app.manifest");
            download_verified_file(
                &agent,
                image_url,
                &img_path,
                image_sha256,
                MAX_APP_IMAGE_BYTES,
                cfg.allow_insecure_hosts,
                Some(&progress),
            )
            .await?;
            download_verified_file(
                &agent,
                manifest_url,
                &man_path,
                manifest_sha256,
                4096,
                cfg.allow_insecure_hosts,
                None,
            )
            .await?;

            if progress.is_cancelled() {
                let cleanup = tmp_dir.clone();
                let _ = crate::rt::spawn_blocking(move |_| { let _ = std::fs::remove_dir_all(cleanup); }).await;
                return Err("Download cancelled".into());
            }
            progress.set_phase(StagePhase::Staging);

            let app_bin = cfg.app_update_bin.clone();
            let img_c = img_path.clone();
            let man_c = man_path.clone();
            let cleanup = tmp_dir.clone();
            let out = crate::rt::spawn_blocking(move |_| {
                // Discard any older unapplied staged candidate first.
                let _ = std::process::Command::new(&app_bin)
                    .arg("clear-staged")
                    .env_clear()
                    .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
                    .output();
                let res = std::process::Command::new(&app_bin)
                    .arg("stage")
                    .arg(&img_c)
                    .arg(&man_c)
                    .env_clear()
                    .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
                    .output();
                let _ = std::fs::remove_dir_all(&cleanup);
                res
            })
            .await
            .map_err(|_| "Staging worker stopped".to_string())?
            .map_err(|_| "Could not start app update verifier".to_string())?;

            if !out.status.success() {
                log::warn!("q2-app-update stage failed: {}", String::from_utf8_lossy(&out.stderr).trim());
                return Err("App update is incompatible or failed verification".into());
            }

            Ok(StagedUpdate::App {
                tag: tag.clone(),
                app_version: app_version.clone(),
                image_sha256: image_sha256.clone(),
            })
        }
    }
}

/// Spawns a detached helper to apply a staged update (or roll back an app update).
/// The caller must already have quiesced audio playback and saved config/library DB.
pub fn spawn_detached_apply(
    blocking: &crate::rt::Blocking,
    cfg: &OtaConfig,
    staged: &StagedUpdate,
) -> Result<(), String> {
    use std::process::{Command, Stdio};
    let mut cmd = match staged {
        StagedUpdate::System { archive_sha256, .. } => {
            if is_executable(&cfg.ota_apply_bin) {
                let mut c = Command::new(&cfg.ota_apply_bin);
                c.arg(archive_sha256).arg(&cfg.card_root);
                c
            } else if is_executable(&cfg.hw_update_bin) {
                let mut c = Command::new(&cfg.hw_update_bin);
                c.arg("apply").arg(archive_sha256).arg(&cfg.card_root);
                c
            } else {
                return Err("System updater is unavailable".into());
            }
        }
        StagedUpdate::App { .. } => {
            if !is_executable(&cfg.app_update_bin) {
                return Err("App updater is unavailable".into());
            }
            let mut c = Command::new(&cfg.app_update_bin);
            c.arg("apply");
            c
        }
    };
    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("/run/log/ota-apply.log")
        .or_else(|_| std::fs::OpenOptions::new().write(true).open("/dev/null"))
        .map_err(|_| "Could not open update log".to_string())?;
    let err_file = log_file.try_clone().map_err(|_| "Could not clone update log".to_string())?;
    cmd.current_dir("/")
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .stdin(Stdio::null())
        .stdout(log_file)
        .stderr(err_file);
    crate::platform::process::detached_handoff(&mut cmd);
    let _child = crate::platform::process::spawn_reactor_child(blocking, cmd.into())
        .map_err(|_| "Could not launch update installer".to_string())?;
    Ok(())
}

pub fn spawn_detached_rollback(blocking: &crate::rt::Blocking, cfg: &OtaConfig) -> Result<(), String> {
    use std::process::{Command, Stdio};
    if !is_executable(&cfg.app_update_bin) {
        return Err("App updater is unavailable".into());
    }
    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("/run/log/ota-apply.log")
        .or_else(|_| std::fs::OpenOptions::new().write(true).open("/dev/null"))
        .map_err(|_| "Could not open update log".to_string())?;
    let err_file = log_file.try_clone().map_err(|_| "Could not clone update log".to_string())?;
    let mut cmd = Command::new(&cfg.app_update_bin);
    cmd.arg("rollback")
        .current_dir("/")
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .stdin(Stdio::null())
        .stdout(log_file)
        .stderr(err_file);
    crate::platform::process::detached_handoff(&mut cmd);
    let _child = crate::platform::process::spawn_reactor_child(blocking, cmd.into())
        .map_err(|_| "Could not launch app rollback".to_string())?;
    Ok(())
}

pub fn discard_staged(blocking: &crate::rt::Blocking, cfg: &OtaConfig, staged: &StagedUpdate) {
    let _ = blocking;
    match staged {
        StagedUpdate::System { archive_sha256, .. } => {
            let dir = cfg.card_root.join(".q2-update").join(archive_sha256);
            let _ = std::fs::remove_dir_all(dir);
        }
        StagedUpdate::App { .. } => {
            if is_executable(&cfg.app_update_bin) {
                let _ = std::process::Command::new(&cfg.app_update_bin)
                    .arg("clear-staged")
                    .env_clear()
                    .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
                    .output();
            }
        }
    }
}

fn parse_proc_start_ticks(stat: &str) -> Option<String> {
    let (_, rest) = stat.rsplit_once(") ")?;
    let field = rest.split_whitespace().nth(19)?;
    if !field.is_empty() && field.bytes().all(|b| b.is_ascii_digit()) && field != "0" {
        Some(field.to_string())
    } else {
        None
    }
}

/// Runs in the background after first frame on mainline: if this process was
/// launched as a trial app overlay (`/run/q2nd/app-image` is a 64-hex SHA),
/// waits until `player-supervisor` writes `/run/q2nd/healthy` for our PID and
/// then runs `q2-app-update confirm` so the trial becomes permanently active.
pub fn start_trial_confirmation() {
    crate::rt::io().spawn(async {
        let cfg = OtaConfig::default();
        let app_image_path = cfg.runtime_dir.join("app-image");
        let app_bin = cfg.app_update_bin.clone();
        let Some(image_sha) = crate::rt::spawn_blocking(move |_| {
            if !is_executable(&app_bin) {
                return None;
            }
            let raw = std::fs::read_to_string(&app_image_path).ok()?;
            let sha = raw.trim().to_string();
            is_hex(&sha, 64).then_some(sha)
        })
        .await
        .ok()
        .flatten() else {
            return;
        };

        // Check if q2-app-update is currently in `running` trial phase for this image.
        let status_bin = cfg.app_update_bin.clone();
        let expected_sha = image_sha.clone();
        let in_trial = crate::rt::spawn_blocking(move |_| {
            let out = std::process::Command::new(&status_bin)
                .arg("status")
                .env_clear()
                .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
            let st = parse_app_status(&String::from_utf8_lossy(&out.stdout))?;
            Some(st.phase == "running" && st.staged == expected_sha)
        })
        .await
        .ok()
        .flatten()
        .unwrap_or(false);
        if !in_trial {
            return;
        }

        let pid_str = std::process::id().to_string();
        let healthy_path = cfg.runtime_dir.join("healthy");
        for _ in 0..30 {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let hp = healthy_path.clone();
            let expected_pid = pid_str.clone();
            let healthy = crate::rt::spawn_blocking(move |_| {
                std::fs::read_to_string(&hp)
                    .ok()
                    .is_some_and(|s| s.trim() == expected_pid)
            })
            .await
            .unwrap_or(false);
            if !healthy {
                continue;
            }
            let confirm_bin = cfg.app_update_bin.clone();
            let pid_arg = pid_str.clone();
            let sha_arg = image_sha.clone();
            let confirmed = crate::rt::spawn_blocking(move |_| {
                let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
                let ticks = parse_proc_start_ticks(&stat)?;
                let out = std::process::Command::new(&confirm_bin)
                    .arg("confirm")
                    .arg(&pid_arg)
                    .arg(&ticks)
                    .arg(&sha_arg)
                    .env_clear()
                    .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
                    .output()
                    .ok()?;
                Some((out.status.success(), String::from_utf8_lossy(&out.stderr).into_owned()))
            })
            .await
            .ok()
            .flatten();
            match confirmed {
                Some((true, _)) => log::info!("Confirmed app OTA trial {image_sha}"),
                Some((false, err)) => log::warn!("App OTA confirmation failed: {}", err.trim()),
                None => log::warn!("App OTA confirmation could not read process identity"),
            }
            return;
        }
        log::warn!("App OTA trial did not become healthy within 30 s; supervisor rollback will apply");
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write as IoWrite};
    use std::net::TcpListener;

    fn installed(tag: &str, kernel: &str, platform: &str, app_sha: &str) -> InstalledRelease {
        InstalledRelease {
            release_tag: tag.into(),
            kernel_source_commit: Some(kernel.into()),
            app_source_commit: Some("a".repeat(40)),
            app_sha256: Some(app_sha.into()),
            platform_library_sha256: Some(platform.into()),
            portal_protocol: Some(1),
        }
    }

    #[test]
    fn host_allowlist_blocks_non_github_and_http_in_production() {
        assert!(allowed_url("https://api.github.com/repos/q2-nova/q2-player/releases", false).is_ok());
        assert!(allowed_url("https://github.com/q2-nova/q2-player/releases/download/v0.1.1/update.tar", false).is_ok());
        assert!(allowed_url("https://objects.githubusercontent.com/some/blob", false).is_ok());
        assert!(allowed_url("http://github.com/q2-nova/q2-player/releases", false).is_err());
        assert!(allowed_url("https://evil.example/update.tar", false).is_err());
        assert!(allowed_url("http://127.0.0.1:8080/releases", true).is_ok());
    }

    #[test]
    fn parses_proc_stat_start_ticks_even_with_parens_in_comm() {
        let stat = "1234 (q2nd (test)) S 1 1 1 0 -1 4194304 100 0 0 0 1 2 0 0 20 0 4 0 987654 12345 100";
        assert_eq!(parse_proc_start_ticks(stat).as_deref(), Some("987654"));
    }

    #[test]
    fn check_for_updates_selects_system_update_when_os_newer() {
        let tar_bytes = b"synthetic-update-tar";
        let tar_sha = sha256_hex(tar_bytes);
        let result_json = format!(
            r#"{{"version":"V0.16","player_commit":"{}","update_tar_sha256":"{}","components":{{"linux":"{}"}}}}"#,
            "b".repeat(40), tar_sha, "c".repeat(40)
        ).into_bytes();
        let res_sha = sha256_hex(&result_json);
        let sums = format!("{tar_sha}  update.tar\n{res_sha}  result.json\n").into_bytes();

        let (base, server) = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let rel = format!(
                r#"[{{"tag_name":"v0.1.2","draft":false,"prerelease":false,"assets":[
                    {{"name":"update.tar","size":{},"browser_download_url":"{base}/dl/update.tar","digest":"sha256:{tar_sha}"}},
                    {{"name":"result.json","size":{},"browser_download_url":"{base}/dl/result.json","digest":"sha256:{res_sha}"}},
                    {{"name":"SHA256SUMS","size":{},"browser_download_url":"{base}/dl/SHA256SUMS"}}
                ]}}]"#,
                tar_bytes.len(), result_json.len(), sums.len()
            ).into_bytes();
            let routes = vec![
                ("/releases?per_page=10".to_string(), rel),
                ("/dl/SHA256SUMS".to_string(), sums),
                ("/dl/result.json".to_string(), result_json),
            ];
            let handle = std::thread::spawn(move || {
                for _ in 0..routes.len() {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut req_line = String::new();
                    reader.read_line(&mut req_line).unwrap();
                    let path = req_line.split_whitespace().nth(1).unwrap_or("").to_string();
                    loop {
                        let mut h = String::new();
                        reader.read_line(&mut h).unwrap();
                        if h == "\r\n" || h.is_empty() { break; }
                    }
                    let (_, body) = routes.iter().find(|(p, _)| *p == path).unwrap();
                    let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                    stream.write_all(hdr.as_bytes()).unwrap();
                    stream.write_all(body).unwrap();
                }
            });
            (base, handle)
        };

        let cfg = OtaConfig { api_base: base, allow_insecure_hosts: true, ..Default::default() };
        let inst = installed("V0.15", &"1".repeat(40), &"2".repeat(64), &"3".repeat(64));
        let caps = DeviceCapabilities { system_ota: true, app_ota: true, app_status: None };
        let outcome = crate::rt::Ui::new()
            .unwrap()
            .block_on(check_for_updates(&cfg, Some(&inst), "0.136.0", &caps))
            .unwrap();
        server.join().unwrap();
        assert!(matches!(
            outcome,
            CheckOutcome::Available(UpdateKind::System { tag, os_version, archive_sha256, .. })
                if tag == "v0.1.2" && os_version == "V0.16" && archive_sha256 == tar_sha
        ));
    }

    #[test]
    fn check_for_updates_selects_app_overlay_when_os_current_and_abi_matches() {
        let platform_sha = "2".repeat(64);
        let img_bytes = b"hsqs-fake-app-image";
        let img_sha = sha256_hex(img_bytes);
        let app_sha = "9".repeat(64);
        let manifest_bytes = format!("Q2APP2 0.137.0 {app_sha} {img_sha} {platform_sha} 1\n").into_bytes();
        let man_sha = sha256_hex(&manifest_bytes);
        let app_meta = format!(
            r#"{{"schema":1,"format":"Q2APP2","app_version":"0.137.0","player_commit":"{}","app_sha256":"{app_sha}","image_sha256":"{img_sha}","image_bytes":{},"manifest_sha256":"{man_sha}","platform_library_sha256":"{platform_sha}","portal_protocol":1}}"#,
            "e".repeat(40), img_bytes.len()
        ).into_bytes();
        let meta_sha = sha256_hex(&app_meta);
        let sums = format!(
            "{img_sha}  q2-app.squashfs\n{man_sha}  q2-app.manifest\n{meta_sha}  app-update.json\n"
        ).into_bytes();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let rel = format!(
            r#"[{{"tag_name":"app-v0.1.2","draft":false,"prerelease":false,"assets":[
                {{"name":"q2-app.squashfs","size":{},"browser_download_url":"{base}/dl/q2-app.squashfs","digest":"sha256:{img_sha}"}},
                {{"name":"q2-app.manifest","size":{},"browser_download_url":"{base}/dl/q2-app.manifest","digest":"sha256:{man_sha}"}},
                {{"name":"app-update.json","size":{},"browser_download_url":"{base}/dl/app-update.json","digest":"sha256:{meta_sha}"}},
                {{"name":"SHA256SUMS","size":{},"browser_download_url":"{base}/dl/SHA256SUMS"}}
            ]}}]"#,
            img_bytes.len(), manifest_bytes.len(), app_meta.len(), sums.len()
        ).into_bytes();
        let routes = vec![
            ("/releases?per_page=10".to_string(), rel),
            ("/dl/SHA256SUMS".to_string(), sums),
            ("/dl/app-update.json".to_string(), app_meta),
        ];
        let server = std::thread::spawn(move || {
            for _ in 0..routes.len() {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                reader.read_line(&mut req_line).unwrap();
                let path = req_line.split_whitespace().nth(1).unwrap_or("").to_string();
                loop {
                    let mut h = String::new();
                    reader.read_line(&mut h).unwrap();
                    if h == "\r\n" || h.is_empty() { break; }
                }
                let (_, body) = routes.iter().find(|(p, _)| *p == path).unwrap();
                let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                stream.write_all(hdr.as_bytes()).unwrap();
                stream.write_all(body).unwrap();
            }
        });

        let cfg = OtaConfig { api_base: base, allow_insecure_hosts: true, ..Default::default() };
        let inst = installed("V0.15", &"1".repeat(40), &platform_sha, &"3".repeat(64));
        let caps = DeviceCapabilities { system_ota: true, app_ota: true, app_status: None };
        let outcome = crate::rt::Ui::new()
            .unwrap()
            .block_on(check_for_updates(&cfg, Some(&inst), "0.136.0", &caps))
            .unwrap();
        server.join().unwrap();
        assert!(matches!(
            outcome,
            CheckOutcome::Available(UpdateKind::App { tag, app_version, image_sha256, .. })
                if tag == "app-v0.1.2" && app_version == "0.137.0" && image_sha256 == img_sha
        ));
    }

    #[test]
    fn check_for_updates_reports_up_to_date_when_os_and_app_match() {
        let tar_bytes = b"synthetic-update-tar";
        let tar_sha = sha256_hex(tar_bytes);
        let result_json = format!(
            r#"{{"version":"V0.15","player_commit":"{}","update_tar_sha256":"{}","components":{{"linux":"{}"}}}}"#,
            "a".repeat(40), tar_sha, "1".repeat(40)
        ).into_bytes();
        let res_sha = sha256_hex(&result_json);
        let sums = format!("{tar_sha}  update.tar\n{res_sha}  result.json\n").into_bytes();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let rel = format!(
            r#"[{{"tag_name":"v0.1.1","draft":false,"prerelease":false,"assets":[
                {{"name":"update.tar","size":{},"browser_download_url":"{base}/dl/update.tar","digest":"sha256:{tar_sha}"}},
                {{"name":"result.json","size":{},"browser_download_url":"{base}/dl/result.json","digest":"sha256:{res_sha}"}},
                {{"name":"SHA256SUMS","size":{},"browser_download_url":"{base}/dl/SHA256SUMS"}}
            ]}}]"#,
            tar_bytes.len(), result_json.len(), sums.len()
        ).into_bytes();
        let routes = vec![
            ("/releases?per_page=10".to_string(), rel),
            ("/dl/SHA256SUMS".to_string(), sums),
            ("/dl/result.json".to_string(), result_json),
        ];
        let server = std::thread::spawn(move || {
            for _ in 0..routes.len() {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                reader.read_line(&mut req_line).unwrap();
                let path = req_line.split_whitespace().nth(1).unwrap_or("").to_string();
                loop {
                    let mut h = String::new();
                    reader.read_line(&mut h).unwrap();
                    if h == "\r\n" || h.is_empty() { break; }
                }
                let (_, body) = routes.iter().find(|(p, _)| *p == path).unwrap();
                let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                stream.write_all(hdr.as_bytes()).unwrap();
                stream.write_all(body).unwrap();
            }
        });

        let cfg = OtaConfig { api_base: base, allow_insecure_hosts: true, ..Default::default() };
        let inst = installed("V0.15", &"1".repeat(40), &"2".repeat(64), &"3".repeat(64));
        let caps = DeviceCapabilities { system_ota: true, app_ota: true, app_status: None };
        let outcome = crate::rt::Ui::new()
            .unwrap()
            .block_on(check_for_updates(&cfg, Some(&inst), "0.136.0", &caps))
            .unwrap();
        server.join().unwrap();
        assert!(matches!(outcome, CheckOutcome::UpToDate { latest_tag, .. } if latest_tag == "v0.1.1"));
    }

    #[test]
    fn download_and_stage_verifies_checksum_and_invokes_helper() {
        use std::os::unix::fs::PermissionsExt;
        let payload = b"verified-ota-payload-bytes".to_vec();
        let good_sha = sha256_hex(&payload);
        let root = crate::library::generated_test_directory("ota-stage");
        let card = root.join("card");
        std::fs::create_dir_all(&card).unwrap();
        let marker = root.join("staged.log");
        let helper = root.join("fake-hw-update");
        std::fs::write(
            &helper,
            format!("#!/bin/sh\nprintf '%s|%s|%s\\n' \"$1\" \"$3\" \"$4\" > \"{}\"\n", marker.display()),
        ).unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let body_good = payload.clone();
        let body_bad = b"corrupted-ota-payload".to_vec();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                reader.read_line(&mut req_line).unwrap();
                let path = req_line.split_whitespace().nth(1).unwrap_or("").to_string();
                loop {
                    let mut h = String::new();
                    reader.read_line(&mut h).unwrap();
                    if h == "\r\n" || h.is_empty() { break; }
                }
                let body = if path == "/good.tar" { &body_good } else { &body_bad };
                let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                stream.write_all(hdr.as_bytes()).unwrap();
                stream.write_all(body).unwrap();
            }
        });

        let cfg = OtaConfig {
            api_base: base.clone(),
            allow_insecure_hosts: true,
            card_root: card.clone(),
            hw_update_bin: helper,
            ..Default::default()
        };
        let ui = crate::rt::Ui::new().unwrap();

        let bad_update = UpdateKind::System {
            tag: "v0.1.2".into(),
            os_version: "V0.16".into(),
            player_commit: "b".repeat(40),
            archive_url: format!("{base}/bad.tar"),
            archive_sha256: good_sha.clone(),
            archive_bytes: payload.len() as u64,
        };
        let bad_res = ui.block_on(download_and_stage(&cfg, &bad_update, DownloadProgress::new(payload.len() as u64)));
        assert!(bad_res.is_err());
        assert!(!marker.exists(), "corrupted payload must never reach stage helper");

        let good_update = UpdateKind::System {
            tag: "v0.1.2".into(),
            os_version: "V0.16".into(),
            player_commit: "b".repeat(40),
            archive_url: format!("{base}/good.tar"),
            archive_sha256: good_sha.clone(),
            archive_bytes: payload.len() as u64,
        };
        let staged = ui
            .block_on(download_and_stage(&cfg, &good_update, DownloadProgress::new(payload.len() as u64)))
            .unwrap();
        server.join().unwrap();
        assert!(matches!(staged, StagedUpdate::System { archive_sha256, .. } if archive_sha256 == good_sha));
        assert_eq!(std::fs::read_to_string(&marker).unwrap().trim(), format!("stage|{good_sha}|{}", card.display()));
    }
}
