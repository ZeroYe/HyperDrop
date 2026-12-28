//! Native in-app updater backed by GitHub Releases (`ZeroYe/HyperDrop`).
//!
//! Design highlights:
//! - Daily silent check ("HyperDrop 打开期间每天一次") + manual "检查更新" button.
//! - Streams `hyperdrop.exe` into `%LOCALAPPDATA%\zeroye\hyperdrop\updates\` with strict
//!   SHA-256 verification against the matching Release `SHA256SUMS.txt`.
//! - Stages verified updates for automatic swap on next launch ("更新会在下次打开 HyperDrop 时生效"),
//!   or immediate swap & relaunch when the user clicks "重启并更新".
//! - Zero external updater binaries or `.bat`/PowerShell scripts (runs the verified staged
//!   binary itself with `--apply-update`), with cross-drive atomic copy+rename and rollback.

use anyhow::{Context, Result, anyhow, bail};
use hyperdrop_core::{common::write_private_file_sync, paths};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    cmp::Ordering,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const REPO_SLUG: &str = "ZeroYe/HyperDrop";
pub const LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/ZeroYe/HyperDrop/releases/latest";
pub const RELEASES_PAGE_URL: &str = "https://github.com/ZeroYe/HyperDrop/releases/latest";
pub const GITHUB_TOKENS_URL: &str = "https://github.com/settings/personal-access-tokens/new";
pub const GITHUB_TOKEN_ENV: &str = "HYPERDROP_GITHUB_TOKEN";
pub const TARGET_ASSET_NAME: &str = "hyperdrop.exe";
pub const CHECKSUM_ASSET_NAME: &str = "SHA256SUMS.txt";
pub const AUTO_CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;
const MAX_UPDATE_BYTES: u64 = 200 * 1024 * 1024;
const STAGED_EXE_NAME: &str = "pending-hyperdrop.exe";
const STAGED_PART_NAME: &str = "pending-hyperdrop.exe.part";
const STAGED_MANIFEST_NAME: &str = "pending-update.json";

pub fn normalize_github_token(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b.is_ascii_control()) {
        return None;
    }
    Some(trimmed.to_string())
}

pub fn has_env_github_token() -> bool {
    std::env::var(GITHUB_TOKEN_ENV)
        .ok()
        .as_deref()
        .and_then(|v| normalize_github_token(Some(v)))
        .is_some()
}

pub fn resolve_github_token(configured: Option<&str>) -> Option<String> {
    if let Some(tok) = normalize_github_token(configured) {
        return Some(tok);
    }
    std::env::var(GITHUB_TOKEN_ENV)
        .ok()
        .as_deref()
        .and_then(|v| normalize_github_token(Some(v)))
}

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdatePhase {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available,
    Downloading,
    ReadyToInstall,
    Applying,
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UpdateSnapshot {
    pub phase: UpdatePhase,
    pub current_version: String,
    pub latest_version: Option<String>,
    pub release_url: Option<String>,
    pub release_notes: Option<String>,
    pub download_url: Option<String>,
    pub expected_sha256: Option<String>,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub last_checked_secs: Option<u64>,
    pub error: Option<String>,
    pub staged_ready: bool,
}

impl Default for UpdateSnapshot {
    fn default() -> Self {
        Self {
            phase: UpdatePhase::Idle,
            current_version: current_version().to_string(),
            latest_version: None,
            release_url: None,
            release_notes: None,
            download_url: None,
            expected_sha256: None,
            downloaded_bytes: 0,
            total_bytes: 0,
            last_checked_secs: None,
            error: None,
            staged_ready: false,
        }
    }
}

impl UpdateSnapshot {
    pub fn initial(last_checked_secs: Option<u64>, staged: Option<&StagedUpdate>) -> Self {
        if let Some(st) = staged {
            Self {
                phase: UpdatePhase::ReadyToInstall,
                current_version: current_version().to_string(),
                latest_version: Some(st.version.clone()),
                release_url: Some(st.release_url.clone()),
                release_notes: (!st.release_notes.is_empty()).then(|| st.release_notes.clone()),
                download_url: None,
                expected_sha256: Some(st.sha256.clone()),
                downloaded_bytes: 0,
                total_bytes: 0,
                last_checked_secs,
                error: None,
                staged_ready: true,
            }
        } else {
            Self {
                last_checked_secs,
                ..Self::default()
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag: String,
    pub release_url: String,
    pub notes: String,
    pub download_url: String,
    pub asset_size: u64,
    pub expected_sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StagedUpdate {
    pub version: String,
    pub tag: String,
    pub sha256: String,
    pub staged_path: PathBuf,
    pub target_exe: PathBuf,
    pub release_url: String,
    pub release_notes: String,
    pub downloaded_at_secs: u64,
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

pub fn updates_dir() -> PathBuf {
    paths::data_dir().join("updates")
}

fn manifest_path() -> PathBuf {
    updates_dir().join(STAGED_MANIFEST_NAME)
}

fn staged_exe_path() -> PathBuf {
    updates_dir().join(STAGED_EXE_NAME)
}

pub fn is_daily_check_due(last_checked_secs: Option<u64>, now_secs: u64) -> bool {
    match last_checked_secs {
        None => true,
        Some(prev) => now_secs.saturating_sub(prev) >= AUTO_CHECK_INTERVAL_SECS,
    }
}

/// Parse a `v1.2.3` or `1.2.3-rc1` tag into `(major, minor, patch, is_prerelease)`.
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64, bool)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let (core, is_pre) = match trimmed.split_once('-') {
        Some((c, _)) => (c, true),
        None => (trimmed, false),
    };
    let core = core.split('+').next().unwrap_or(core);
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch, is_pre))
}

/// Returns true iff `candidate` is strictly newer than `current`.
pub fn is_newer_version(candidate: &str, current: &str) -> bool {
    let (Some((cmaj, cmin, cpat, cpre)), Some((lmaj, lmin, lpat, lpre))) =
        (parse_semver(candidate), parse_semver(current))
    else {
        return false;
    };
    match (cmaj, cmin, cpat).cmp(&(lmaj, lmin, lpat)) {
        Ordering::Greater => true,
        Ordering::Less => false,
        Ordering::Equal => !cpre && lpre,
    }
}

pub fn parse_sha256_for_asset(sums_text: &str, asset_name: &str) -> Option<String> {
    for line in sums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        if name.eq_ignore_ascii_case(asset_name)
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

pub fn is_trusted_github_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    host == "github.com"
        || host.ends_with(".github.com")
        || host == "githubusercontent.com"
        || host.ends_with(".githubusercontent.com")
}

/// Strip boilerplate headings and the SHA-256 footer so release notes fit neatly in Settings.
pub fn summarize_release_notes(body: &str) -> String {
    let mut lines = Vec::new();
    for raw in body.lines() {
        let trimmed = raw.trim();
        if trimmed == "---" || trimmed.starts_with("### SHA-256") {
            break;
        }
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("# changelog")
            || trimmed.starts_with("## v")
            || trimmed.starts_with("**完整变更对比**")
        {
            continue;
        }
        lines.push(trimmed);
        if lines.len() >= 8 {
            break;
        }
    }
    lines.join("\n")
}

/// Extract the release tag from a GitHub release redirect URL or path, e.g.
/// `https://github.com/ZeroYe/HyperDrop/releases/tag/v1.0.3` -> `Some("v1.0.3")`.
pub fn extract_tag_from_release_url(url_or_path: &str) -> Option<String> {
    let trimmed = url_or_path.trim();
    if (trimmed.starts_with("http://") || trimmed.starts_with("https://"))
        && !is_trusted_github_url(trimmed)
    {
        return None;
    }
    let marker = "/releases/tag/";
    let idx = trimmed.find(marker)?;
    let rest = &trimmed[idx + marker.len()..];
    let tag = rest.split(['/', '?', '#']).next()?.trim();
    if tag.is_empty()
        || tag == "latest"
        || tag.contains("..")
        || tag.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return None;
    }
    Some(tag.to_string())
}

/// Extract only the section matching `tag` (e.g. `## v1.0.3 ...`) from `CHANGELOG.md`.
pub fn extract_changelog_section(changelog: &str, tag: &str) -> String {
    let clean = tag.trim().trim_start_matches(['v', 'V']);
    let mut in_section = false;
    let mut out = Vec::new();
    for line in changelog.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("## ") {
            if in_section {
                break;
            }
            let heading_ver = rest
                .trim()
                .trim_start_matches(['v', 'V'])
                .split(|c: char| c.is_whitespace() || c == '(')
                .next()
                .unwrap_or("");
            if heading_ver.eq_ignore_ascii_case(clean) {
                in_section = true;
            }
            continue;
        }
        if in_section {
            out.push(line);
        }
    }
    out.join("\n")
}

#[derive(Deserialize)]
struct GithubWebRelease {
    tag_name: String,
}

fn build_http_client(timeout_secs: u64) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(format!("HyperDrop/{}", current_version()))
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(timeout_secs))
        .build()
        .context("create HTTP client for updater")
}

fn build_no_redirect_http_client(timeout_secs: u64) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(format!("HyperDrop/{}", current_version()))
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(timeout_secs))
        .build()
        .context("create no-redirect HTTP client for updater")
}

/// Resolve the latest stable release tag using `github.com/.../releases/latest`
/// without hitting `api.github.com`'s strict 60 req/hr unauthenticated IP rate limit.
async fn resolve_latest_tag_via_web(
    no_redirect_client: &reqwest::Client,
    client: &reqwest::Client,
) -> Result<String> {
    // 1. Lightweight 0-byte HEAD redirect: `Location: https://github.com/.../releases/tag/vX.Y.Z`
    if let Ok(resp) = no_redirect_client.head(RELEASES_PAGE_URL).send().await
        && resp.status().is_redirection()
        && let Some(loc) = resp.headers().get(reqwest::header::LOCATION)
        && let Ok(loc_str) = loc.to_str()
        && let Some(tag) = extract_tag_from_release_url(loc_str)
    {
        return Ok(tag);
    }

    // 2. Fallback: GET `/releases/latest` with `Accept: application/json` (still zero API quota).
    let resp = client
        .get(RELEASES_PAGE_URL)
        .header("Accept", "application/json")
        .send()
        .await
        .context("无法连接 GitHub 检查更新，请检查网络或代理设置")?;

    if let Some(tag) = extract_tag_from_release_url(resp.url().as_str()) {
        return Ok(tag);
    }

    if !resp.status().is_success() {
        bail!("GitHub 更新页面返回异常状态（HTTP {}）", resp.status().as_u16());
    }

    let web_rel: GithubWebRelease = resp
        .json()
        .await
        .context("解析 GitHub 最新版本标签失败")?;
    let tag = web_rel.tag_name.trim().to_string();
    if tag.is_empty() {
        bail!("GitHub 未返回有效版本标签");
    }
    Ok(tag)
}

async fn check_latest_release_via_web(
    no_redirect_client: &reqwest::Client,
    client: &reqwest::Client,
    current_ver: &str,
) -> Result<Option<ReleaseInfo>> {
    let tag = resolve_latest_tag_via_web(no_redirect_client, client).await?;
    let clean_ver = tag.trim().trim_start_matches(['v', 'V']).to_string();
    if !is_newer_version(&clean_ver, current_ver) {
        return Ok(None);
    }

    let release_url = format!("https://github.com/{REPO_SLUG}/releases/tag/{tag}");
    let download_url =
        format!("https://github.com/{REPO_SLUG}/releases/download/{tag}/{TARGET_ASSET_NAME}");
    let sums_url =
        format!("https://github.com/{REPO_SLUG}/releases/download/{tag}/{CHECKSUM_ASSET_NAME}");

    if !is_trusted_github_url(&download_url) || !is_trusted_github_url(&sums_url) {
        bail!("更新下载地址不受信任，已拒绝自动下载");
    }

    let sums_resp = client
        .get(&sums_url)
        .send()
        .await
        .context("下载 SHA-256 校验文件失败")?;
    if sums_resp.status() == reqwest::StatusCode::NOT_FOUND {
        bail!(
            "新版本 {} 正在构建或尚未上传 {} 校验文件，请稍后重试",
            tag,
            CHECKSUM_ASSET_NAME
        );
    }
    let sums_text = sums_resp
        .error_for_status()
        .context("读取 SHA-256 校验文件失败")?
        .text()
        .await
        .context("解码 SHA-256 校验文件失败")?;

    let expected_sha256 = parse_sha256_for_asset(&sums_text, TARGET_ASSET_NAME).ok_or_else(|| {
        anyhow!(
            "{} 中未找到 {} 的 SHA-256 校验值",
            CHECKSUM_ASSET_NAME,
            TARGET_ASSET_NAME
        )
    })?;

    // Best-effort HEAD probe to verify executable presence and obtain total byte size.
    let mut asset_size = 0u64;
    if let Ok(head_resp) = client.head(&download_url).send().await {
        if head_resp.status() == reqwest::StatusCode::NOT_FOUND {
            bail!(
                "新版本 {} 尚未上传 {} 安装包，请稍后重试",
                tag,
                TARGET_ASSET_NAME
            );
        }
        if head_resp.status().is_success() {
            asset_size = head_resp.content_length().unwrap_or(0);
        }
    }

    // Best-effort changelog fetch from raw.githubusercontent.com (also zero API quota).
    let changelog_url = format!("https://raw.githubusercontent.com/{REPO_SLUG}/{tag}/CHANGELOG.md");
    let notes = match client
        .get(&changelog_url)
        .timeout(Duration::from_secs(8))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r
            .text()
            .await
            .ok()
            .map(|text| summarize_release_notes(&extract_changelog_section(&text, &tag)))
            .unwrap_or_default(),
        _ => String::new(),
    };

    Ok(Some(ReleaseInfo {
        version: clean_ver,
        tag,
        release_url,
        notes,
        download_url,
        asset_size,
        expected_sha256,
    }))
}

async fn check_latest_release_via_api(
    client: &reqwest::Client,
    current_ver: &str,
    github_token: Option<&str>,
) -> Result<Option<ReleaseInfo>> {
    let mut req = client
        .get(LATEST_RELEASE_API)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28");
    if let Some(tok) = github_token {
        req = req.header("Authorization", format!("Bearer {tok}"));
    }
    let resp = req
        .send()
        .await
        .context("无法连接 GitHub 检查更新，请检查网络或代理设置")?;

    let status = resp.status();
    if status == reqwest::StatusCode::UNAUTHORIZED && github_token.is_some() {
        bail!("GitHub Token 无效或已过期（HTTP 401），请检查或清空 Token 后重试");
    }
    if status == reqwest::StatusCode::FORBIDDEN || status == reqwest::StatusCode::TOO_MANY_REQUESTS
    {
        bail!(
            "GitHub 接口限流（HTTP {}），请稍后重试、配置 GitHub Token 或点击手动下载",
            status.as_u16()
        );
    }
    if !status.is_success() {
        bail!("GitHub 更新接口返回异常状态（HTTP {}）", status.as_u16());
    }

    let release: GithubRelease = resp
        .json()
        .await
        .context("解析 GitHub Release 元数据失败")?;

    if release.draft || release.prerelease {
        return Ok(None);
    }

    let clean_ver = release
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();
    if !is_newer_version(&clean_ver, current_ver) {
        return Ok(None);
    }

    let exe_asset = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(TARGET_ASSET_NAME))
        .ok_or_else(|| {
            anyhow!(
                "新版本 {} 尚未上传 {} 安装包，请稍后重试",
                release.tag_name,
                TARGET_ASSET_NAME
            )
        })?;

    if !is_trusted_github_url(&exe_asset.browser_download_url) {
        bail!("更新下载地址不受信任，已拒绝自动下载");
    }

    let sums_asset = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(CHECKSUM_ASSET_NAME))
        .ok_or_else(|| {
            anyhow!(
                "新版本 {} 缺少 {} 校验文件，已取消自动更新",
                release.tag_name,
                CHECKSUM_ASSET_NAME
            )
        })?;

    if !is_trusted_github_url(&sums_asset.browser_download_url) {
        bail!("校验文件地址不受信任，已拒绝自动更新");
    }

    let sums_text = client
        .get(&sums_asset.browser_download_url)
        .send()
        .await
        .context("下载 SHA-256 校验文件失败")?
        .error_for_status()
        .context("读取 SHA-256 校验文件失败")?
        .text()
        .await
        .context("解码 SHA-256 校验文件失败")?;

    let expected_sha256 = parse_sha256_for_asset(&sums_text, TARGET_ASSET_NAME).ok_or_else(|| {
        anyhow!(
            "{} 中未找到 {} 的 SHA-256 校验值",
            CHECKSUM_ASSET_NAME,
            TARGET_ASSET_NAME
        )
    })?;

    Ok(Some(ReleaseInfo {
        version: clean_ver,
        tag: release.tag_name,
        release_url: if is_trusted_github_url(&release.html_url) {
            release.html_url
        } else {
            RELEASES_PAGE_URL.to_string()
        },
        notes: summarize_release_notes(&release.body),
        download_url: exe_asset.browser_download_url.clone(),
        asset_size: exe_asset.size,
        expected_sha256,
    }))
}

/// Check GitHub Releases for a newer verified Windows release.
/// - Without a GitHub token: prefers GitHub's rate-limit-free `/releases/latest` web redirect &
///   assets (immune to `api.github.com`'s 60 req/hr shared-IP HTTP 403 limit), falling back to API.
/// - With a configured or `HYPERDROP_GITHUB_TOKEN` PAT: uses authenticated GitHub API (5,000 req/hr)
///   directly and falls back to the rate-limit-free web path unless the token itself is invalid (401).
pub async fn check_latest_release(
    current_ver: &str,
    configured_token: Option<&str>,
) -> Result<Option<ReleaseInfo>> {
    let client = build_http_client(20)?;
    let no_redirect_client = build_no_redirect_http_client(20)?;
    if let Some(token) = resolve_github_token(configured_token) {
        match check_latest_release_via_api(&client, current_ver, Some(&token)).await {
            Ok(res) => return Ok(res),
            Err(api_err) => {
                let msg = format!("{api_err:#}");
                if msg.contains("HTTP 401") {
                    return Err(api_err);
                }
                tracing::warn!(
                    "[updater] authenticated GitHub API check failed ({msg}); falling back to rate-limit-free web check"
                );
                return check_latest_release_via_web(&no_redirect_client, &client, current_ver)
                    .await
                    .map_err(|web_err| {
                        tracing::warn!("[updater] web release fallback also failed: {web_err:#}");
                        api_err
                    });
            }
        }
    }

    match check_latest_release_via_web(&no_redirect_client, &client, current_ver).await {
        Ok(res) => Ok(res),
        Err(web_err) => {
            tracing::warn!(
                "[updater] rate-limit-free web release check failed ({web_err:#}); falling back to GitHub API"
            );
            check_latest_release_via_api(&client, current_ver, None)
                .await
                .map_err(|api_err| {
                    tracing::warn!("[updater] GitHub API fallback also failed: {api_err:#}");
                    web_err
                })
        }
    }
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path)
        .with_context(|| format!("open {} for sha256", path.display()))?;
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

/// Stream-download the new executable into `%LOCALAPPDATA%\zeroye\hyperdrop\updates\`,
/// verify its SHA-256 strictly, and write `pending-update.json`.
pub async fn download_and_stage_update<F>(
    info: &ReleaseInfo,
    target_exe: &Path,
    mut on_progress: F,
) -> Result<StagedUpdate>
where
    F: FnMut(u64, u64),
{
    if !is_trusted_github_url(&info.download_url) {
        bail!("更新下载地址不受信任");
    }

    let dir = updates_dir();
    std::fs::create_dir_all(&dir).context("创建更新缓存目录失败")?;
    let part_path = dir.join(STAGED_PART_NAME);
    let final_path = staged_exe_path();
    let _ = std::fs::remove_file(&part_path);

    let client = build_http_client(300)?;
    let mut resp = client
        .get(&info.download_url)
        .send()
        .await
        .context("下载更新安装包失败，请检查网络连接")?
        .error_for_status()
        .context("下载更新安装包返回错误状态")?;

    let total = resp.content_length().unwrap_or(info.asset_size);
    if total > MAX_UPDATE_BYTES {
        bail!("更新包体积异常（超过 200 MB 上限）");
    }

    let mut file = std::fs::File::create(&part_path).context("创建临时更新文件失败")?;
    let mut hasher = Sha256::new();
    let mut downloaded = 0u64;
    let mut last_report = std::time::Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap_or_else(std::time::Instant::now);

    while let Some(chunk) = resp.chunk().await.context("下载更新数据流中断")? {
        downloaded = downloaded.saturating_add(chunk.len() as u64);
        if downloaded > MAX_UPDATE_BYTES {
            drop(file);
            let _ = std::fs::remove_file(&part_path);
            bail!("更新包下载超过 200 MB 限制，已中止");
        }
        file.write_all(&chunk).context("写入临时更新文件失败")?;
        hasher.update(&chunk);
        if last_report.elapsed() >= Duration::from_millis(120) {
            on_progress(downloaded, total.max(downloaded));
            last_report = std::time::Instant::now();
        }
    }
    file.flush()?;
    drop(file);
    on_progress(downloaded, total.max(downloaded));

    if downloaded < 1024 * 64 {
        let _ = std::fs::remove_file(&part_path);
        bail!("下载的更新文件不完整（仅 {downloaded} 字节）");
    }

    let actual_sha = hex::encode(hasher.finalize());
    if !actual_sha.eq_ignore_ascii_case(&info.expected_sha256) {
        let _ = std::fs::remove_file(&part_path);
        bail!("更新包 SHA-256 校验不匹配，已自动丢弃以确保安全");
    }

    let _ = std::fs::remove_file(&final_path);
    std::fs::rename(&part_path, &final_path).context("写入已校验的待更新文件失败")?;

    let staged = StagedUpdate {
        version: info.version.clone(),
        tag: info.tag.clone(),
        sha256: actual_sha,
        staged_path: final_path,
        target_exe: target_exe.to_path_buf(),
        release_url: info.release_url.clone(),
        release_notes: info.notes.clone(),
        downloaded_at_secs: now_unix_secs(),
    };
    let json = serde_json::to_vec_pretty(&staged)?;
    write_private_file_sync(&manifest_path(), &json).context("保存更新清单失败")?;
    Ok(staged)
}

fn normalize_path_key(p: &Path) -> String {
    let raw = p.to_string_lossy();
    let trimmed = raw.trim().trim_start_matches(r"\\?\");
    if cfg!(windows) {
        trimmed.replace('/', "\\").to_ascii_lowercase()
    } else {
        trimmed.to_string()
    }
}

pub fn clear_staged_files() {
    let _ = std::fs::remove_file(manifest_path());
    let _ = std::fs::remove_file(staged_exe_path());
    let _ = std::fs::remove_file(updates_dir().join(STAGED_PART_NAME));
}

/// Remove `.old` backup left next to `current_exe()` and any leftover staged helper
/// after a previous update completed.
pub fn cleanup_after_update(current_ver: &str) {
    if let Ok(exe) = std::env::current_exe() {
        let old_bak = backup_exe_path(&exe);
        if old_bak.exists() {
            let _ = std::fs::remove_file(&old_bak);
        }
    }
    if let Ok(bytes) = std::fs::read(manifest_path()) {
        if let Ok(staged) = serde_json::from_slice::<StagedUpdate>(&bytes) {
            if !is_newer_version(&staged.version, current_ver) {
                clear_staged_files();
            }
        } else {
            clear_staged_files();
        }
    } else {
        // No pending manifest: remove any leftover staged exe from an already-applied update.
        let staged_exe = staged_exe_path();
        if staged_exe.exists() {
            let _ = std::fs::remove_file(&staged_exe);
        }
        let part = updates_dir().join(STAGED_PART_NAME);
        if part.exists() {
            let _ = std::fs::remove_file(&part);
        }
    }
}

/// Load a valid staged update ready to replace `current_exe` (with SHA-256 verification).
pub fn load_valid_staged_update(current_ver: &str, current_exe: &Path) -> Option<StagedUpdate> {
    let bytes = std::fs::read(manifest_path()).ok()?;
    let staged: StagedUpdate = serde_json::from_slice(&bytes).ok()?;
    if !is_newer_version(&staged.version, current_ver) {
        clear_staged_files();
        return None;
    }
    if normalize_path_key(&staged.target_exe) != normalize_path_key(current_exe) {
        return None;
    }
    if !staged.staged_path.is_file() {
        clear_staged_files();
        return None;
    }
    match sha256_file(&staged.staged_path) {
        Ok(actual) if actual.eq_ignore_ascii_case(&staged.sha256) => Some(staged),
        _ => {
            clear_staged_files();
            None
        }
    }
}

fn backup_exe_path(target_exe: &Path) -> PathBuf {
    let mut os = target_exe.as_os_str().to_os_string();
    os.push(".old");
    PathBuf::from(os)
}

fn dir_is_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".hyperdrop-update-probe-{}", std::process::id()));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Perform atomic cross-drive binary swap with rollback safety and cleanup.
/// Separated from relaunch so unit tests can exercise the exact swap logic on temp files.
pub fn replace_binary_with_backup(source: &Path, target: &Path, expected_sha256: &str) -> Result<()> {
    let actual_src = sha256_file(source).context("读取待更新文件失败")?;
    if !actual_src.eq_ignore_ascii_case(expected_sha256) {
        bail!("待更新文件 SHA-256 校验失败，已中止替换");
    }

    let parent = target
        .parent()
        .ok_or_else(|| anyhow!("目标路径缺少父目录：{}", target.display()))?;
    let temp_new = parent.join(format!(".hyperdrop-update-new-{}.tmp", std::process::id()));
    let backup_old = backup_exe_path(target);

    let _ = std::fs::remove_file(&temp_new);
    std::fs::copy(source, &temp_new).with_context(|| {
        format!(
            "复制更新文件到目标目录失败（{} -> {}）",
            source.display(),
            temp_new.display()
        )
    })?;
    let copied_sha = sha256_file(&temp_new)?;
    if !copied_sha.eq_ignore_ascii_case(expected_sha256) {
        let _ = std::fs::remove_file(&temp_new);
        bail!("复制到目标目录后的 SHA-256 校验失败");
    }

    // Retry briefly while exiting HyperDrop processes release their executable lock.
    let mut last_err: Option<std::io::Error> = None;
    for _ in 0..60 {
        let _ = std::fs::remove_file(&backup_old);
        let moved_old = if target.exists() {
            match std::fs::rename(target, &backup_old) {
                Ok(()) => true,
                Err(e) => {
                    last_err = Some(e);
                    std::thread::sleep(Duration::from_millis(200));
                    continue;
                }
            }
        } else {
            false
        };

        match std::fs::rename(&temp_new, target) {
            Ok(()) => {
                // Best-effort remove backup immediately; on Windows if still mapped it will be
                // cleaned up on next startup via `cleanup_after_update`.
                let _ = std::fs::remove_file(&backup_old);
                return Ok(());
            }
            Err(e) => {
                if moved_old {
                    let _ = std::fs::rename(&backup_old, target);
                }
                last_err = Some(e);
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }

    let _ = std::fs::remove_file(&temp_new);
    Err(anyhow!(
        "替换 {} 失败：{}",
        target.display(),
        last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "文件仍被占用".into())
    ))
}

/// Executed inside the detached `--apply-update` helper process (which is the staged binary itself).
pub fn run_apply_update_helper(
    source: &Path,
    target: &Path,
    expected_sha256: &str,
    wait_pid: Option<u32>,
    relaunch_args: &[String],
) -> Result<()> {
    // Give the exiting old process a brief moment to finish IPC/window teardown before touching the exe.
    if wait_pid.is_some() {
        std::thread::sleep(Duration::from_millis(250));
    }

    replace_binary_with_backup(source, target, expected_sha256)?;

    // Clear the pending manifest right away so the relaunched binary never re-triggers update.
    let _ = std::fs::remove_file(manifest_path());

    // Relaunch the newly installed binary with requested arguments.
    let mut cmd = Command::new(target);
    cmd.args(relaunch_args);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    let _ = cmd.spawn();
    Ok(())
}

/// Spawn the verified staged binary as a detached `--apply-update` helper to replace `target_exe`
/// and relaunch with `relaunch_args`. Automatically uses UAC elevation on Windows if the install
/// folder (e.g., `C:\Program Files`) is not user-writable.
pub fn spawn_apply_update_helper(
    staged: &StagedUpdate,
    relaunch_args: &[String],
) -> Result<()> {
    let mut args = vec![
        "--apply-update".to_string(),
        "--update-source".to_string(),
        staged.staged_path.to_string_lossy().into_owned(),
        "--update-target".to_string(),
        staged.target_exe.to_string_lossy().into_owned(),
        "--update-sha256".to_string(),
        staged.sha256.clone(),
        "--update-wait-pid".to_string(),
        std::process::id().to_string(),
    ];
    for a in relaunch_args {
        args.push("--update-relaunch-arg".to_string());
        args.push(a.clone());
    }

    let writable = staged
        .target_exe
        .parent()
        .is_some_and(dir_is_writable);

    if writable {
        let mut cmd = Command::new(&staged.staged_path);
        cmd.args(&args);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
        }
        cmd.spawn().context("启动更新安装程序失败")?;
        return Ok(());
    }

    #[cfg(target_os = "windows")]
    {
        spawn_elevated_windows(&staged.staged_path, &args)
    }
    #[cfg(not(target_os = "windows"))]
    {
        bail!(
            "当前安装目录无写入权限（{}），请手动下载新版本覆盖",
            staged.target_exe.display()
        )
    }
}

/// On fresh startup (when no existing daemon is running), apply a verified staged update
/// transparently so "更新会在下次打开 HyperDrop 时生效" works seamlessly.
/// Returns `true` if the helper was spawned and the caller should exit immediately.
pub fn try_apply_staged_update_on_startup(relaunch_args: &[String]) -> bool {
    let Ok(current_exe) = std::env::current_exe() else {
        return false;
    };
    // Never recursively re-trigger if we are running directly from the updates staging directory.
    if normalize_path_key(&current_exe) == normalize_path_key(&staged_exe_path()) {
        return false;
    }
    let Some(staged) = load_valid_staged_update(current_version(), &current_exe) else {
        return false;
    };
    // Only auto-apply on startup if the install directory is writable without surprising the user
    // with an unexpected UAC prompt during login/autostart; protected folders still update when the
    // user explicitly clicks "重启并更新".
    if !staged.target_exe.parent().is_some_and(dir_is_writable) {
        return false;
    }
    match spawn_apply_update_helper(&staged, relaunch_args) {
        Ok(()) => {
            tracing::info!(
                "[updater] staged v{} detected on startup; handing off to update helper",
                staged.version
            );
            true
        }
        Err(err) => {
            tracing::warn!("[updater] startup staged update handoff failed: {err:#}");
            false
        }
    }
}

#[cfg(any(target_os = "windows", test))]
fn format_windows_args(args: &[String]) -> String {
    let mut out = String::new();
    for (idx, arg) in args.iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        let needs_quote =
            arg.is_empty() || arg.bytes().any(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'"'));
        if !needs_quote {
            out.push_str(arg);
            continue;
        }
        out.push('"');
        let mut backslashes = 0usize;
        for ch in arg.chars() {
            match ch {
                '\\' => backslashes += 1,
                '"' => {
                    for _ in 0..(backslashes * 2 + 1) {
                        out.push('\\');
                    }
                    out.push('"');
                    backslashes = 0;
                }
                _ => {
                    for _ in 0..backslashes {
                        out.push('\\');
                    }
                    backslashes = 0;
                    out.push(ch);
                }
            }
        }
        for _ in 0..(backslashes * 2) {
            out.push('\\');
        }
        out.push('"');
    }
    out
}

#[cfg(target_os = "windows")]
fn spawn_elevated_windows(exe: &Path, args: &[String]) -> Result<()> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: isize,
            lp_operation: *const u16,
            lp_file: *const u16,
            lp_parameters: *const u16,
            lp_directory: *const u16,
            n_show_cmd: i32,
        ) -> isize;
    }

    fn to_wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    let param_str = format_windows_args(args);
    let verb = to_wide(OsStr::new("runas"));
    let file = to_wide(exe.as_os_str());
    let params = to_wide(OsStr::new(&param_str));
    let ret = unsafe {
        ShellExecuteW(
            0,
            verb.as_ptr(),
            file.as_ptr(),
            params.as_ptr(),
            core::ptr::null(),
            0, // SW_HIDE
        )
    };
    if ret <= 32 {
        bail!("管理员授权被取消或启动更新助手失败（错误码 {ret}）");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_arg_quoting_handles_spaces_and_backslashes() {
        let args = vec![
            "--apply-update".to_string(),
            "--update-target".to_string(),
            r"C:\Program Files\HyperDrop\hyperdrop.exe".to_string(),
        ];
        assert_eq!(
            format_windows_args(&args),
            r#"--apply-update --update-target "C:\Program Files\HyperDrop\hyperdrop.exe""#
        );
    }

    #[test]
    fn semver_comparison_handles_multi_digit_and_prerelease() {
        assert!(is_newer_version("v1.0.2", "1.0.1"));
        assert!(is_newer_version("1.0.10", "1.0.2"));
        assert!(is_newer_version("1.1.0", "1.0.99"));
        assert!(is_newer_version("2.0.0", "1.9.9"));
        assert!(!is_newer_version("1.0.1", "1.0.1"));
        assert!(!is_newer_version("v1.0.0", "1.0.1"));
        assert!(is_newer_version("1.0.2", "1.0.2-beta.1"));
        assert!(!is_newer_version("1.0.2-beta.1", "1.0.2"));
    }

    #[test]
    fn parses_sha256sums_for_hyperdrop_exe() {
        let sums = "\
7eee49fe98148057ff5bcad640f19c37ece0cedd1d544a18c34ef0e4d2351448  HyperDrop-v1.0.1-win64.zip\r\n\
5a67851715c04f02e8f4af65fcccb8ef44cb391db062186bc822fb14f6e84813  hyperdrop.exe\r\n";
        assert_eq!(
            parse_sha256_for_asset(sums, "hyperdrop.exe").as_deref(),
            Some("5a67851715c04f02e8f4af65fcccb8ef44cb391db062186bc822fb14f6e84813")
        );
        assert_eq!(parse_sha256_for_asset(sums, "missing.exe"), None);
    }

    #[test]
    fn trusts_only_https_github_domains() {
        assert!(is_trusted_github_url(
            "https://github.com/ZeroYe/HyperDrop/releases/download/v1.0.1/hyperdrop.exe"
        ));
        assert!(is_trusted_github_url(
            "https://objects.githubusercontent.com/github-production-release-asset/foo"
        ));
        assert!(!is_trusted_github_url("http://github.com/ZeroYe/HyperDrop"));
        assert!(!is_trusted_github_url("https://evil-github.com/hyperdrop.exe"));
    }

    #[test]
    fn daily_check_due_respects_24h_interval() {
        assert!(is_daily_check_due(None, 1_700_000_000));
        assert!(!is_daily_check_due(Some(1_700_000_000), 1_700_000_000 + 3600));
        assert!(is_daily_check_due(
            Some(1_700_000_000),
            1_700_000_000 + AUTO_CHECK_INTERVAL_SECS
        ));
    }

    #[test]
    fn summarize_release_notes_strips_sha_footer_and_changelog_header() {
        let body = "# Changelog\n\n## v1.0.1 (2026-12-27)\n\n### 修复\n- 修复底栏裁切\n- 优化雷达\n\n---\n\n### SHA-256 校验值\n```text\nabcd\n```";
        let summary = summarize_release_notes(body);
        assert!(summary.contains("修复底栏裁切"));
        assert!(!summary.contains("SHA-256"));
        assert!(!summary.contains("# Changelog"));
    }

    #[test]
    fn replace_binary_with_backup_swaps_and_verifies_sha256() {
        let tmp = std::env::temp_dir().join(format!(
            "hyperdrop-updater-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let target = tmp.join("hyperdrop.exe");
        let source = tmp.join("pending-hyperdrop.exe");
        std::fs::write(&target, b"old-binary-v1.0.1").unwrap();
        let new_bytes = b"new-binary-v1.0.2-verified";
        std::fs::write(&source, new_bytes).unwrap();
        let expected = hex::encode(Sha256::digest(new_bytes));

        // Wrong hash must fail and leave target untouched.
        assert!(replace_binary_with_backup(&source, &target, &"0".repeat(64)).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"old-binary-v1.0.1");

        // Matching hash swaps cleanly.
        replace_binary_with_backup(&source, &target, &expected).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), new_bytes);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn extracts_tag_from_github_release_urls_and_rejects_untrusted() {
        assert_eq!(
            extract_tag_from_release_url("https://github.com/ZeroYe/HyperDrop/releases/tag/v1.0.3")
                .as_deref(),
            Some("v1.0.3")
        );
        assert_eq!(
            extract_tag_from_release_url("/ZeroYe/HyperDrop/releases/tag/v1.0.3?foo=1").as_deref(),
            Some("v1.0.3")
        );
        assert_eq!(
            extract_tag_from_release_url("https://evil.example/ZeroYe/HyperDrop/releases/tag/v1.0.3"),
            None
        );
        assert_eq!(
            extract_tag_from_release_url("https://github.com/ZeroYe/HyperDrop/releases/tag/latest"),
            None
        );
        assert_eq!(
            extract_tag_from_release_url("https://github.com/ZeroYe/HyperDrop/releases/tag/.."),
            None
        );
    }

    #[test]
    fn extracts_only_matching_changelog_section() {
        let log = "# Changelog\n\n## v1.0.3 (2026-12-27)\n\n### 功能增强\n- 新增实时速率\n\n## v1.0.2 (2026-12-27)\n\n### 新增功能\n- 应用内更新\n";
        let sec = extract_changelog_section(log, "v1.0.3");
        let summary = summarize_release_notes(&sec);
        assert!(summary.contains("新增实时速率"));
        assert!(!summary.contains("应用内更新"));
    }

    #[test]
    fn normalizes_github_token_trims_and_rejects_control_chars() {
        assert_eq!(normalize_github_token(None), None);
        assert_eq!(normalize_github_token(Some("   ")), None);
        assert_eq!(
            normalize_github_token(Some("  ghp_abc123XYZ  ")).as_deref(),
            Some("ghp_abc123XYZ")
        );
        assert_eq!(
            normalize_github_token(Some("github_pat_11AA\r\nX-Inject: 1")),
            None
        );
    }
}
