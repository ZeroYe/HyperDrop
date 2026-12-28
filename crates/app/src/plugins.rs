//! Extension plugin manager for HyperDrop.
//!
//! Responsibilities:
//! - Maintains the built-in plugin catalog (`mirror` active + `camera` planned) and merges
//!   updates from the rate-limit-free `plugins-v1` GitHub Release (`plugins-manifest.json` +
//!   `SHA256SUMS.txt`).
//! - Discovers both installed plugins under `%LOCALAPPDATA%\zeroye\hyperdrop\plugins\<id>\`
//!   and sibling development/portable executables next to `hyperdrop.exe`.
//! - Streams remote `.zip` bundles with strict SHA-256 verification and zip-slip-safe
//!   extraction, plus offline local `.zip` import and clean uninstall.

use crate::updater::{
    REPO_SLUG, current_version, is_newer_version, is_trusted_github_url, now_unix_secs,
    parse_sha256_for_asset, resolve_github_token,
};
use anyhow::{Context, Result, anyhow, bail};
use hyperdrop_core::paths;
use hyperdrop_plugin_ipc::{
    CAMERA_PLUGIN_ID, MIRROR_PLUGIN_ID, PluginCatalogEntry, PluginCatalogManifest, PluginManifest,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub const PLUGINS_RELEASE_TAG: &str = "plugins-v1";
pub const PLUGINS_MANIFEST_ASSET: &str = "plugins-manifest.json";
pub const PLUGINS_CHECKSUM_ASSET: &str = "SHA256SUMS.txt";
pub const PLUGINS_RELEASE_PAGE_URL: &str =
    "https://github.com/ZeroYe/HyperDrop/releases/tag/plugins-v1";

const MAX_PLUGIN_ZIP_BYTES: u64 = 150 * 1024 * 1024;
const MAX_EXTRACTED_BYTES: u64 = 256 * 1024 * 1024;
const MAX_ZIP_ENTRIES: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PluginInstallState {
    NotInstalled,
    Downloading {
        downloaded_bytes: u64,
        total_bytes: u64,
    },
    Installing,
    Installed {
        version: String,
        local_bundled: bool,
    },
    UpdateAvailable {
        installed_version: String,
        latest_version: String,
        local_bundled: bool,
    },
    Planned,
    Failed {
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginItemSnapshot {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub description: String,
    pub latest_version: String,
    pub installed_version: Option<String>,
    pub entry_exe: String,
    pub asset_name: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub capabilities: Vec<String>,
    pub available: bool,
    pub install_dir: PathBuf,
    pub executable_path: Option<PathBuf>,
    pub state: PluginInstallState,
}

impl PluginItemSnapshot {
    pub fn is_ready(&self) -> bool {
        self.executable_path.is_some()
            && matches!(
                self.state,
                PluginInstallState::Installed { .. } | PluginInstallState::UpdateAvailable { .. }
            )
    }

    pub fn is_busy(&self) -> bool {
        matches!(
            self.state,
            PluginInstallState::Downloading { .. } | PluginInstallState::Installing
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PluginCenterSnapshot {
    pub plugins_dir: PathBuf,
    pub release_tag: String,
    pub release_url: String,
    pub refreshing: bool,
    pub last_checked_secs: Option<u64>,
    pub notice: Option<(bool, String)>,
    pub items: Vec<PluginItemSnapshot>,
}

impl Default for PluginCenterSnapshot {
    fn default() -> Self {
        Self::scan_local(&builtin_catalog(), None, None)
    }
}

impl PluginCenterSnapshot {
    pub fn is_plugin_ready(&self, plugin_id: &str) -> bool {
        self.items
            .iter()
            .find(|p| p.id == plugin_id)
            .is_some_and(PluginItemSnapshot::is_ready)
    }

    pub fn find_mut(&mut self, plugin_id: &str) -> Option<&mut PluginItemSnapshot> {
        self.items.iter_mut().find(|p| p.id == plugin_id)
    }

    pub fn scan_local(
        catalog: &[PluginCatalogEntry],
        last_checked_secs: Option<u64>,
        notice: Option<(bool, String)>,
    ) -> Self {
        let base_dir = paths::plugins_dir();
        let items = catalog
            .iter()
            .map(|entry| build_item_snapshot(entry, &base_dir))
            .collect();
        Self {
            plugins_dir: base_dir,
            release_tag: PLUGINS_RELEASE_TAG.to_string(),
            release_url: PLUGINS_RELEASE_PAGE_URL.to_string(),
            refreshing: false,
            last_checked_secs,
            notice,
            items,
        }
    }

    /// Synthetic snapshot for `--preview-step 10` UI inspection.
    pub fn demo_preview() -> Self {
        let base_dir = paths::plugins_dir();
        let cur = current_version().to_string();
        let mirror_exe = platform_exe_name("hyperdrop-mirror");
        let camera_exe = platform_exe_name("hyperdrop-camera");
        Self {
            plugins_dir: base_dir.clone(),
            release_tag: PLUGINS_RELEASE_TAG.to_string(),
            release_url: PLUGINS_RELEASE_PAGE_URL.to_string(),
            refreshing: false,
            last_checked_secs: Some(now_unix_secs().saturating_sub(300)),
            notice: Some((
                true,
                "已连接到官方插件索引（plugins-v1），扩展以独立进程运行并经过本地挑战-响应认证。".into(),
            )),
            items: vec![
                PluginItemSnapshot {
                    id: MIRROR_PLUGIN_ID.to_string(),
                    name: "妙享桌面 · 手机投屏".into(),
                    summary: "低延迟 H.264 手机桌面与独立应用投屏，支持键鼠反控与文本输入".into(),
                    description: "独立进程运行，通过主程序本地认证 IPC 复用已建立的小米互联通道。内置纯 Rust WFD RTSP/RTP、MPEG-2 TS 解复用与 OpenH264 实时解码，支持手机主屏投屏、最近应用独立小窗与媒体音量控制；插件异常退出绝不影响主程序文件传输与剪贴板同步。".into(),
                    latest_version: cur.clone(),
                    installed_version: Some(cur.clone()),
                    entry_exe: mirror_exe.clone(),
                    asset_name: format!("HyperDrop-v{cur}-plugin-mirror-win64.zip"),
                    size_bytes: 14_800_000,
                    sha256: "e3b0c44298fc1c149afbf4c8996fb924".into(),
                    capabilities: vec![
                        "手机全屏镜像".into(),
                        "应用独立小窗".into(),
                        "键鼠反控输入".into(),
                        "进程崩溃隔离".into(),
                    ],
                    available: true,
                    install_dir: base_dir.join(MIRROR_PLUGIN_ID),
                    executable_path: Some(base_dir.join(MIRROR_PLUGIN_ID).join(&mirror_exe)),
                    state: PluginInstallState::Installed {
                        version: cur,
                        local_bundled: false,
                    },
                },
                PluginItemSnapshot {
                    id: CAMERA_PLUGIN_ID.to_string(),
                    name: "跨设备无线相机".into(),
                    summary: "调用小米手机高清摄像头作为电脑虚拟摄像头，用于会议与直播（二期规划）".into(),
                    description: "计划于第二期推出的独立扩展插件：复用主程序设备连接通道，将手机前后摄像头低延迟串流为电脑虚拟摄像头设备，按需安装不增加主程序体积与常驻内存。".into(),
                    latest_version: "规划中".into(),
                    installed_version: None,
                    entry_exe: camera_exe,
                    asset_name: "HyperDrop-plugin-camera-win64.zip".into(),
                    size_bytes: 0,
                    sha256: String::new(),
                    capabilities: vec![
                        "手机高清镜头".into(),
                        "虚拟摄像头".into(),
                        "独立进程隔离".into(),
                        "二期规划".into(),
                    ],
                    available: false,
                    install_dir: base_dir.join(CAMERA_PLUGIN_ID),
                    executable_path: None,
                    state: PluginInstallState::Planned,
                },
            ],
        }
    }
}

pub fn platform_exe_name(stem: &str) -> String {
    if cfg!(target_os = "windows") {
        format!("{stem}.exe")
    } else {
        stem.to_string()
    }
}

pub fn builtin_catalog() -> Vec<PluginCatalogEntry> {
    let ver = current_version().to_string();
    vec![
        PluginCatalogEntry {
            id: MIRROR_PLUGIN_ID.to_string(),
            name: "妙享桌面 · 手机投屏".into(),
            version: ver.clone(),
            summary: "低延迟 H.264 手机桌面与独立应用投屏，支持键鼠反控与文本输入".into(),
            description: "以独立进程运行，通过主程序本地挑战-响应认证 IPC 复用已建立的小米互联会话。内置纯 Rust WFD RTSP/RTP、MPEG-2 TS 解复用与 OpenH264 实时解码，支持手机主屏镜像、最近应用独立小窗、键鼠反控与音量调节；插件异常退出不影响主程序的文件传输与剪贴板同步。".into(),
            entry_exe: platform_exe_name("hyperdrop-mirror"),
            min_host_version: "1.1.0".into(),
            asset_name: format!("HyperDrop-v{ver}-plugin-mirror-win64.zip"),
            size_bytes: 0,
            sha256: String::new(),
            capabilities: vec![
                "手机全屏镜像".into(),
                "应用独立小窗".into(),
                "键鼠反控输入".into(),
                "进程崩溃隔离".into(),
            ],
            available: true,
        },
        PluginCatalogEntry {
            id: CAMERA_PLUGIN_ID.to_string(),
            name: "跨设备无线相机".into(),
            version: "规划中".into(),
            summary: "将小米手机/平板摄像头作为电脑虚拟摄像头，用于视频会议与直播（二期规划）".into(),
            description: "计划于第二期推出的独立扩展插件：复用主程序设备连接与账号鉴权，将手机摄像头低延迟串流至电脑虚拟摄像头，按需下载安装，不增加主程序体积与常驻内存。".into(),
            entry_exe: platform_exe_name("hyperdrop-camera"),
            min_host_version: "1.1.0".into(),
            asset_name: "HyperDrop-plugin-camera-win64.zip".into(),
            size_bytes: 0,
            sha256: String::new(),
            capabilities: vec![
                "手机高清镜头".into(),
                "虚拟摄像头".into(),
                "独立进程隔离".into(),
                "二期规划".into(),
            ],
            available: false,
        },
    ]
}

pub fn validate_plugin_id(plugin_id: &str) -> Result<()> {
    if plugin_id.is_empty()
        || plugin_id.len() > 32
        || !plugin_id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        bail!("非法的插件标识：{plugin_id:?}");
    }
    Ok(())
}

fn read_installed_manifest(plugin_dir: &Path) -> Option<PluginManifest> {
    let bytes = std::fs::read(plugin_dir.join("plugin.json")).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn find_sibling_executable(entry_exe: &str) -> Option<PathBuf> {
    let cur_exe = std::env::current_exe().ok()?;
    let dir = cur_exe.parent()?;
    let direct = dir.join(entry_exe);
    if direct.is_file() {
        return Some(direct);
    }
    // Also tolerate `.exe` suffix differences in manifests written on Windows vs Linux.
    let stem = entry_exe.strip_suffix(".exe").unwrap_or(entry_exe);
    let native = dir.join(platform_exe_name(stem));
    if native.is_file() {
        return Some(native);
    }
    None
}

fn find_installed_executable(plugin_dir: &Path, entry_exe: &str) -> Option<PathBuf> {
    let direct = plugin_dir.join(entry_exe);
    if direct.is_file() {
        return Some(direct);
    }
    let stem = entry_exe.strip_suffix(".exe").unwrap_or(entry_exe);
    let native = plugin_dir.join(platform_exe_name(stem));
    if native.is_file() {
        return Some(native);
    }
    None
}

/// Resolve the runnable binary path for `plugin_id`, preferring installed plugin dir then sibling exe.
pub fn resolve_plugin_executable(plugin_id: &str) -> Option<PathBuf> {
    validate_plugin_id(plugin_id).ok()?;
    let plugin_dir = paths::plugins_dir().join(plugin_id);
    let manifest_exe = read_installed_manifest(&plugin_dir).map(|m| m.entry_exe);
    let default_exe = builtin_catalog()
        .into_iter()
        .find(|e| e.id == plugin_id)
        .map(|e| e.entry_exe)
        .unwrap_or_else(|| platform_exe_name(&format!("hyperdrop-{plugin_id}")));
    let entry_exe = manifest_exe.as_deref().unwrap_or(&default_exe);
    find_installed_executable(&plugin_dir, entry_exe)
        .or_else(|| find_sibling_executable(entry_exe))
}

fn build_item_snapshot(entry: &PluginCatalogEntry, base_dir: &Path) -> PluginItemSnapshot {
    let install_dir = base_dir.join(&entry.id);
    if !entry.available {
        return PluginItemSnapshot {
            id: entry.id.clone(),
            name: entry.name.clone(),
            summary: entry.summary.clone(),
            description: entry.description.clone(),
            latest_version: entry.version.clone(),
            installed_version: None,
            entry_exe: entry.entry_exe.clone(),
            asset_name: entry.asset_name.clone(),
            size_bytes: entry.size_bytes,
            sha256: entry.sha256.clone(),
            capabilities: entry.capabilities.clone(),
            available: false,
            install_dir,
            executable_path: None,
            state: PluginInstallState::Planned,
        };
    }

    let manifest = read_installed_manifest(&install_dir);
    let expected_exe = manifest
        .as_ref()
        .map(|m| m.entry_exe.as_str())
        .unwrap_or(entry.entry_exe.as_str());

    let (executable_path, installed_version, local_bundled) =
        if let Some(exe) = find_installed_executable(&install_dir, expected_exe) {
            let ver = manifest
                .as_ref()
                .map(|m| m.version.clone())
                .unwrap_or_else(|| entry.version.clone());
            (Some(exe), Some(ver), false)
        } else if let Some(sibling) = find_sibling_executable(expected_exe) {
            (Some(sibling), Some(current_version().to_string()), true)
        } else {
            (None, None, false)
        };

    let state = match &installed_version {
        Some(inst_ver) => {
            if !entry.sha256.is_empty() && is_newer_version(&entry.version, inst_ver) {
                PluginInstallState::UpdateAvailable {
                    installed_version: inst_ver.clone(),
                    latest_version: entry.version.clone(),
                    local_bundled,
                }
            } else {
                PluginInstallState::Installed {
                    version: inst_ver.clone(),
                    local_bundled,
                }
            }
        }
        None => PluginInstallState::NotInstalled,
    };

    PluginItemSnapshot {
        id: entry.id.clone(),
        name: entry.name.clone(),
        summary: entry.summary.clone(),
        description: entry.description.clone(),
        latest_version: entry.version.clone(),
        installed_version,
        entry_exe: expected_exe.to_string(),
        asset_name: entry.asset_name.clone(),
        size_bytes: entry.size_bytes,
        sha256: entry.sha256.clone(),
        capabilities: entry.capabilities.clone(),
        available: entry.available,
        install_dir,
        executable_path,
        state,
    }
}

pub fn merge_remote_catalog(
    builtin: &[PluginCatalogEntry],
    remote: &PluginCatalogManifest,
    sums_text: Option<&str>,
) -> Vec<PluginCatalogEntry> {
    let mut remote_by_id: HashMap<&str, &PluginCatalogEntry> = HashMap::new();
    for entry in &remote.plugins {
        remote_by_id.insert(entry.id.as_str(), entry);
    }

    let mut merged = Vec::with_capacity(builtin.len().max(remote.plugins.len()));
    let mut seen = std::collections::HashSet::new();

    for base in builtin {
        seen.insert(base.id.clone());
        if let Some(rem) = remote_by_id.get(base.id.as_str()) {
            let mut combined = (*rem).clone();
            if combined.capabilities.is_empty() {
                combined.capabilities = base.capabilities.clone();
            }
            if combined.description.is_empty() {
                combined.description = base.description.clone();
            }
            if combined.summary.is_empty() {
                combined.summary = base.summary.clone();
            }
            if let Some(sums) = sums_text
                && let Some(sum) = parse_sha256_for_asset(sums, &combined.asset_name)
            {
                combined.sha256 = sum;
            }
            merged.push(combined);
        } else {
            merged.push(base.clone());
        }
    }

    for rem in &remote.plugins {
        if !seen.contains(&rem.id) {
            let mut extra = rem.clone();
            if let Some(sums) = sums_text
                && let Some(sum) = parse_sha256_for_asset(sums, &extra.asset_name)
            {
                extra.sha256 = sum;
            }
            merged.push(extra);
        }
    }

    merged
}

fn build_http_client(timeout_secs: u64) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(format!("HyperDrop/{}", current_version()))
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(timeout_secs))
        .build()
        .context("创建插件下载 HTTP 客户端失败")
}

/// Fetch `plugins-manifest.json` + `SHA256SUMS.txt` from the `plugins-v1` GitHub Release
/// via rate-limit-free direct download URLs (with optional GitHub token API fallback).
pub async fn fetch_remote_catalog(
    configured_github_token: Option<&str>,
) -> Result<(Vec<PluginCatalogEntry>, Option<String>)> {
    let builtin = builtin_catalog();
    let client = build_http_client(20)?;
    let manifest_url = format!(
        "https://github.com/{REPO_SLUG}/releases/download/{PLUGINS_RELEASE_TAG}/{PLUGINS_MANIFEST_ASSET}"
    );
    let sums_url = format!(
        "https://github.com/{REPO_SLUG}/releases/download/{PLUGINS_RELEASE_TAG}/{PLUGINS_CHECKSUM_ASSET}"
    );

    if !is_trusted_github_url(&manifest_url) || !is_trusted_github_url(&sums_url) {
        bail!("插件目录地址不受信任");
    }

    let manifest_resp = client
        .get(&manifest_url)
        .send()
        .await
        .context("连接 GitHub 获取插件目录失败，请检查网络或代理设置")?;

    if manifest_resp.status() == reqwest::StatusCode::NOT_FOUND {
        // Optional API fallback if user configured a token and release tag exists under API.
        if let Some(tok) = resolve_github_token(configured_github_token)
            && let Ok(Some(api_catalog)) = fetch_catalog_via_api(&client, &tok, &builtin).await
        {
            return Ok((api_catalog, None));
        }
        return Ok((
            builtin,
            Some(
                "云端尚未发布 plugins-v1 插件仓库（404）；你可以先点击「导入本地插件包」或将 hyperdrop-mirror 放在主程序同目录直接使用。"
                    .into(),
            ),
        ));
    }

    let remote: PluginCatalogManifest = manifest_resp
        .error_for_status()
        .context("读取插件目录清单失败")?
        .json()
        .await
        .context("解析 plugins-manifest.json 失败")?;

    let sums_text = match client.get(&sums_url).send().await {
        Ok(resp) if resp.status().is_success() => resp.text().await.ok(),
        _ => None,
    };

    let merged = merge_remote_catalog(&builtin, &remote, sums_text.as_deref());
    Ok((merged, None))
}

#[derive(Deserialize)]
struct ApiReleaseAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

#[derive(Deserialize)]
struct ApiRelease {
    #[serde(default)]
    assets: Vec<ApiReleaseAsset>,
}

async fn fetch_catalog_via_api(
    client: &reqwest::Client,
    token: &str,
    builtin: &[PluginCatalogEntry],
) -> Result<Option<Vec<PluginCatalogEntry>>> {
    let api_url =
        format!("https://api.github.com/repos/{REPO_SLUG}/releases/tags/{PLUGINS_RELEASE_TAG}");
    let resp = client
        .get(api_url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await?;
    if !resp.status().is_success() {
        return Ok(None);
    }
    let rel: ApiRelease = resp.json().await?;
    let Some(manifest_asset) = rel
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(PLUGINS_MANIFEST_ASSET))
    else {
        return Ok(None);
    };
    if !is_trusted_github_url(&manifest_asset.browser_download_url) {
        return Ok(None);
    }
    let remote: PluginCatalogManifest = client
        .get(&manifest_asset.browser_download_url)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let sums_text = if let Some(sums_asset) = rel
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(PLUGINS_CHECKSUM_ASSET))
        && is_trusted_github_url(&sums_asset.browser_download_url)
    {
        client
            .get(&sums_asset.browser_download_url)
            .send()
            .await
            .ok()
            .filter(|r| r.status().is_success())
            .and_then(|r| Some(r))
    } else {
        None
    };
    let sums_str = match sums_text {
        Some(r) => r.text().await.ok(),
        None => None,
    };
    let mut merged = merge_remote_catalog(builtin, &remote, sums_str.as_deref());
    for item in &mut merged {
        if item.size_bytes == 0
            && let Some(a) = rel
                .assets
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case(&item.asset_name))
        {
            item.size_bytes = a.size;
        }
    }
    Ok(Some(merged))
}

/// Download a plugin `.zip` from the `plugins-v1` release, strictly verify SHA-256,
/// and install it atomically into `paths::plugins_dir().join(&entry.id)`.
pub async fn download_and_install_plugin<F>(
    entry: &PluginCatalogEntry,
    mut on_progress: F,
) -> Result<PluginManifest>
where
    F: FnMut(u64, u64) + Send,
{
    validate_plugin_id(&entry.id)?;
    if !entry.available {
        bail!("插件「{}」尚未发布，暂不可安装", entry.name);
    }

    let download_url = format!(
        "https://github.com/{REPO_SLUG}/releases/download/{PLUGINS_RELEASE_TAG}/{}",
        entry.asset_name
    );
    let sums_url = format!(
        "https://github.com/{REPO_SLUG}/releases/download/{PLUGINS_RELEASE_TAG}/{PLUGINS_CHECKSUM_ASSET}"
    );
    if !is_trusted_github_url(&download_url) || !is_trusted_github_url(&sums_url) {
        bail!("插件下载地址不受信任，已拒绝下载");
    }

    let client = build_http_client(300)?;

    // Always resolve a verified SHA-256 digest before accepting any downloaded plugin zip.
    let expected_sha256 = if entry.sha256.len() == 64
        && entry.sha256.bytes().all(|b| b.is_ascii_hexdigit())
    {
        entry.sha256.to_ascii_lowercase()
    } else {
        let sums_resp = client
            .get(&sums_url)
            .send()
            .await
            .context("下载插件 SHA256SUMS.txt 失败")?;
        if sums_resp.status() == reqwest::StatusCode::NOT_FOUND {
            bail!(
                "云端尚未发布 {} 校验文件，无法在线安装；请使用「导入本地插件包」进行离线安装",
                PLUGINS_CHECKSUM_ASSET
            );
        }
        let sums_text = sums_resp
            .error_for_status()
            .context("获取插件 SHA256SUMS.txt 失败")?
            .text()
            .await
            .context("解析插件 SHA256SUMS.txt 失败")?;
        parse_sha256_for_asset(&sums_text, &entry.asset_name).ok_or_else(|| {
            anyhow!(
                "{} 中未找到插件包 {} 的 SHA-256 校验值",
                PLUGINS_CHECKSUM_ASSET,
                entry.asset_name
            )
        })?
    };

    let base_dir = paths::plugins_dir();
    std::fs::create_dir_all(&base_dir).context("创建插件目录失败")?;
    let part_path = base_dir.join(format!(".download-{}-{}.zip.part", entry.id, uuid::Uuid::new_v4().simple()));

    let resp = client
        .get(&download_url)
        .send()
        .await
        .context("请求下载插件安装包失败")?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        bail!(
            "云端插件仓库尚未上传 {}，你可以点击「导入本地插件包」安装本地构建的插件压缩包",
            entry.asset_name
        );
    }
    let mut resp = resp.error_for_status().context("下载插件压缩包失败")?;
    let total = resp.content_length().unwrap_or(entry.size_bytes);
    if total > MAX_PLUGIN_ZIP_BYTES {
        bail!("插件安装包体积超过安全上限（{} MB）", MAX_PLUGIN_ZIP_BYTES / (1024 * 1024));
    }

    let mut file = File::create(&part_path).context("创建插件临时下载文件失败")?;
    let mut hasher = Sha256::new();
    let mut downloaded = 0u64;
    let mut last_tick = Instant::now();

    let download_res: Result<()> = async {
        while let Some(chunk) = resp.chunk().await.context("读取插件下载数据流失败")? {
            downloaded += chunk.len() as u64;
            if downloaded > MAX_PLUGIN_ZIP_BYTES {
                bail!("插件下载流超出安全大小限制");
            }
            file.write_all(&chunk).context("写入插件临时文件失败")?;
            hasher.update(&chunk);
            if last_tick.elapsed() >= Duration::from_millis(120) {
                on_progress(downloaded, total);
                last_tick = Instant::now();
            }
        }
        file.flush()?;
        Ok(())
    }
    .await;

    drop(file);
    if let Err(err) = download_res {
        let _ = std::fs::remove_file(&part_path);
        return Err(err);
    }
    on_progress(downloaded, total.max(downloaded));

    let actual_sha256 = hex::encode(hasher.finalize());
    if actual_sha256 != expected_sha256 {
        let _ = std::fs::remove_file(&part_path);
        bail!(
            "插件包 SHA-256 校验失败（期望 {}…，实际 {}…），已自动删除损坏文件",
            &expected_sha256[..12.min(expected_sha256.len())],
            &actual_sha256[..12.min(actual_sha256.len())],
        );
    }

    let entry_clone = entry.clone();
    let part_clone = part_path.clone();
    let res = tokio::task::spawn_blocking(move || {
        install_plugin_from_zip_into(&base_dir, &entry_clone, &part_clone, Some(&expected_sha256))
    })
    .await
    .context("插件解压线程异常退出")?;

    let _ = std::fs::remove_file(&part_path);
    res
}

/// Install a plugin from a user-selected local `.zip` package (verified optionally against `expected_sha256`).
pub fn install_plugin_from_local_zip(
    entry: &PluginCatalogEntry,
    zip_path: &Path,
) -> Result<PluginManifest> {
    let base_dir = paths::plugins_dir();
    install_plugin_from_zip_into(&base_dir, entry, zip_path, None)
}

pub fn install_plugin_from_zip_into(
    base_dir: &Path,
    entry: &PluginCatalogEntry,
    zip_path: &Path,
    expected_sha256: Option<&str>,
) -> Result<PluginManifest> {
    validate_plugin_id(&entry.id)?;
    let meta = std::fs::metadata(zip_path)
        .with_context(|| format!("找不到插件压缩包：{}", zip_path.display()))?;
    if !meta.is_file() {
        bail!("所选路径不是有效文件：{}", zip_path.display());
    }
    if meta.len() > MAX_PLUGIN_ZIP_BYTES {
        bail!("插件压缩包体积超出安全上限（{} MB）", MAX_PLUGIN_ZIP_BYTES / (1024 * 1024));
    }

    let actual_sha256 = sha256_file(zip_path)?;
    if let Some(expected) = expected_sha256 {
        let exp = expected.trim().to_ascii_lowercase();
        if actual_sha256 != exp {
            bail!(
                "插件包 SHA-256 校验不匹配（期望 {}…，实际 {}…）",
                &exp[..12.min(exp.len())],
                &actual_sha256[..12.min(actual_sha256.len())],
            );
        }
    }

    std::fs::create_dir_all(base_dir).context("创建插件根目录失败")?;
    let staging_dir = base_dir.join(format!(
        ".staging-{}-{}",
        entry.id,
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&staging_dir).context("创建插件解压暂存目录失败")?;

    let extract_res = (|| -> Result<PluginManifest> {
        extract_zip_safely(zip_path, &staging_dir)?;
        flatten_single_top_dir(&staging_dir)?;

        let mut manifest = if let Some(m) = read_installed_manifest(&staging_dir) {
            if m.id != entry.id {
                bail!("插件清单标识不匹配（期望 {}，包内为 {}）", entry.id, m.id);
            }
            m
        } else {
            PluginManifest {
                id: entry.id.clone(),
                name: entry.name.clone(),
                version: entry.version.clone(),
                description: entry.description.clone(),
                entry_exe: entry.entry_exe.clone(),
                min_host_version: entry.min_host_version.clone(),
                capabilities: entry.capabilities.clone(),
                asset_name: zip_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| entry.asset_name.clone()),
                size_bytes: meta.len(),
                sha256: actual_sha256.clone(),
                installed_at_secs: now_unix_secs(),
            }
        };

        let exe_path = find_installed_executable(&staging_dir, &manifest.entry_exe)
            .or_else(|| find_installed_executable(&staging_dir, &entry.entry_exe))
            .ok_or_else(|| {
                anyhow!(
                    "插件压缩包内未找到可执行文件（期望 {}）",
                    manifest.entry_exe
                )
            })?;

        if let Some(name) = exe_path.file_name() {
            manifest.entry_exe = name.to_string_lossy().into_owned();
        }
        manifest.sha256 = actual_sha256;
        manifest.size_bytes = meta.len();
        manifest.installed_at_secs = now_unix_secs();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&exe_path, std::fs::Permissions::from_mode(0o755));
        }

        let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
        std::fs::write(staging_dir.join("plugin.json"), manifest_bytes)
            .context("写入插件 plugin.json 清单失败")?;

        let target_dir = base_dir.join(&entry.id);
        let backup_dir = base_dir.join(format!(
            ".backup-{}-{}",
            entry.id,
            uuid::Uuid::new_v4().simple()
        ));

        let had_existing = target_dir.exists();
        if had_existing {
            std::fs::rename(&target_dir, &backup_dir).with_context(|| {
                format!(
                    "旧版本插件目录正被占用，请先关闭正在运行的插件窗口后重试：{}",
                    target_dir.display()
                )
            })?;
        }

        if let Err(err) = std::fs::rename(&staging_dir, &target_dir) {
            if had_existing {
                let _ = std::fs::rename(&backup_dir, &target_dir);
            }
            return Err(err).context("替换安装插件目录失败");
        }
        if had_existing {
            let _ = std::fs::remove_dir_all(&backup_dir);
        }

        Ok(manifest)
    })();

    if extract_res.is_err() {
        let _ = std::fs::remove_dir_all(&staging_dir);
    }
    extract_res
}

pub fn uninstall_plugin(plugin_id: &str) -> Result<()> {
    let base_dir = paths::plugins_dir();
    uninstall_plugin_in(&base_dir, plugin_id)
}

pub fn uninstall_plugin_in(base_dir: &Path, plugin_id: &str) -> Result<()> {
    validate_plugin_id(plugin_id)?;
    let target = base_dir.join(plugin_id);
    if !target.exists() {
        return Ok(());
    }
    std::fs::remove_dir_all(&target).with_context(|| {
        format!(
            "卸载插件失败（请先关闭正在运行的插件窗口后重试）：{}",
            target.display()
        )
    })?;
    Ok(())
}

/// Extract a ZIP archive safely with strict zip-slip, symlink, entry-count, and size limits.
pub fn extract_zip_safely(zip_path: &Path, dest_dir: &Path) -> Result<()> {
    let file = File::open(zip_path).context("打开插件压缩包失败")?;
    let mut archive = zip::ZipArchive::new(file).context("无效的 ZIP 插件压缩包")?;
    if archive.len() > MAX_ZIP_ENTRIES {
        bail!("插件压缩包内文件数量过多（上限 {}）", MAX_ZIP_ENTRIES);
    }

    let mut total_written = 0u64;
    let mut buf = [0u8; 64 * 1024];

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).context("读取 ZIP 条目失败")?;
        let raw_name = entry.name().to_string();

        // Reject any symbolic link entry inside ZIP archives.
        if let Some(mode) = entry.unix_mode()
            && (mode & 0o170000) == 0o120000
        {
            bail!("插件压缩包包含不受支持的符号链接：{raw_name}");
        }

        let Some(rel_path) = entry.enclosed_name() else {
            bail!("检测到非法压缩包路径穿越（zip-slip）：{raw_name}");
        };
        if rel_path.as_os_str().is_empty() {
            continue;
        }
        let out_path = dest_dir.join(&rel_path);

        if entry.is_dir() {
            std::fs::create_dir_all(&out_path)?;
            continue;
        }
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out_file = File::create(&out_path)?;
        loop {
            let n = entry.read(&mut buf)?;
            if n == 0 {
                break;
            }
            total_written += n as u64;
            if total_written > MAX_EXTRACTED_BYTES {
                bail!(
                    "插件压缩包解压后体积超出安全上限（{} MB）",
                    MAX_EXTRACTED_BYTES / (1024 * 1024)
                );
            }
            out_file.write_all(&buf[..n])?;
        }
    }
    Ok(())
}

/// If a ZIP archive wrapped all files inside a single top-level directory, promote its contents.
fn flatten_single_top_dir(dir: &Path) -> Result<()> {
    let entries: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|x| x.path()))
        .collect();
    if entries.len() != 1 || !entries[0].is_dir() {
        return Ok(());
    }
    let nested = &entries[0];
    for child in std::fs::read_dir(nested)? {
        let child = child?;
        let target = dir.join(child.file_name());
        std::fs::rename(child.path(), target)?;
    }
    let _ = std::fs::remove_dir(nested);
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::write::SimpleFileOptions;

    fn make_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hyperdrop-plugin-test-{label}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_test_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let file = File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        for (name, data) in entries {
            writer.start_file(*name, opts).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }

    #[test]
    fn extract_zip_rejects_path_traversal() {
        let dir = make_temp_dir("zipslip");
        let zip_path = dir.join("evil.zip");
        let out_dir = dir.join("out");
        std::fs::create_dir_all(&out_dir).unwrap();

        write_test_zip(&zip_path, &[("../escape.txt", b"pwned")]);
        let err = extract_zip_safely(&zip_path, &out_dir).unwrap_err();
        assert!(
            err.to_string().contains("zip-slip"),
            "unexpected error: {err:#}"
        );
        assert!(!dir.join("escape.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_zip_install_sha256_verify_and_uninstall_roundtrip() {
        let dir = make_temp_dir("roundtrip");
        let plugins_root = dir.join("plugins");
        let zip_path = dir.join("mirror-plugin.zip");

        let entry = builtin_catalog()
            .into_iter()
            .find(|e| e.id == MIRROR_PLUGIN_ID)
            .unwrap();
        let manifest = PluginManifest {
            id: MIRROR_PLUGIN_ID.into(),
            name: entry.name.clone(),
            version: "1.1.0".into(),
            description: "test".into(),
            entry_exe: entry.entry_exe.clone(),
            min_host_version: "1.1.0".into(),
            capabilities: vec!["mirror".into()],
            asset_name: "mirror-plugin.zip".into(),
            size_bytes: 0,
            sha256: String::new(),
            installed_at_secs: 0,
        };
        let manifest_json = serde_json::to_vec_pretty(&manifest).unwrap();
        let exe_entry = format!("bundle/{}", entry.entry_exe);
        write_test_zip(
            &zip_path,
            &[
                ("bundle/plugin.json", &manifest_json),
                (&exe_entry, b"fake-binary-bytes"),
            ],
        );

        let actual_sha = sha256_file(&zip_path).unwrap();
        // Wrong SHA-256 must fail strictly.
        assert!(
            install_plugin_from_zip_into(&plugins_root, &entry, &zip_path, Some(&"0".repeat(64)))
                .is_err()
        );

        // Matching SHA-256 installs cleanly and flattens the single top-level folder.
        let installed =
            install_plugin_from_zip_into(&plugins_root, &entry, &zip_path, Some(&actual_sha))
                .unwrap();
        assert_eq!(installed.id, MIRROR_PLUGIN_ID);
        assert_eq!(installed.version, "1.1.0");
        assert!(plugins_root.join(MIRROR_PLUGIN_ID).join(&entry.entry_exe).is_file());
        assert!(plugins_root.join(MIRROR_PLUGIN_ID).join("plugin.json").is_file());

        uninstall_plugin_in(&plugins_root, MIRROR_PLUGIN_ID).unwrap();
        assert!(!plugins_root.join(MIRROR_PLUGIN_ID).exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn catalog_merge_preserves_planned_and_applies_sha256_sums() {
        let builtin = builtin_catalog();
        let remote = PluginCatalogManifest {
            release_tag: PLUGINS_RELEASE_TAG.into(),
            plugins: vec![PluginCatalogEntry {
                id: MIRROR_PLUGIN_ID.into(),
                name: "妙享桌面 · 手机投屏".into(),
                version: "1.2.0".into(),
                summary: String::new(),
                description: String::new(),
                entry_exe: "hyperdrop-mirror.exe".into(),
                min_host_version: "1.1.0".into(),
                asset_name: "HyperDrop-v1.2.0-plugin-mirror-win64.zip".into(),
                size_bytes: 12_345_678,
                sha256: String::new(),
                capabilities: Vec::new(),
                available: true,
            }],
        };
        let sum = "a".repeat(64);
        let sums_txt = format!("{sum}  HyperDrop-v1.2.0-plugin-mirror-win64.zip\n");
        let merged = merge_remote_catalog(&builtin, &remote, Some(&sums_txt));
        assert_eq!(merged.len(), 2);
        let mirror = merged.iter().find(|e| e.id == MIRROR_PLUGIN_ID).unwrap();
        assert_eq!(mirror.version, "1.2.0");
        assert_eq!(mirror.sha256, sum);
        assert!(!mirror.summary.is_empty());
        let camera = merged.iter().find(|e| e.id == CAMERA_PLUGIN_ID).unwrap();
        assert!(!camera.available);
    }
}
