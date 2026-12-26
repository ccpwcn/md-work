//! GitHub Release 版本检查与安装版自更新。
//!
//! 检查只读取仓库最新正式 Release 的元数据；下载安装包时流式写入缓存目录并
//! 校验大小、SHA-256（Release 提供 `digest` 时）与 PE 文件头。安装阶段通过
//! 隐藏的 PowerShell 助手等待主程序退出后静默运行 NSIS 安装包（`/S`），完成
//! 后重新启动已安装的 `md-work.exe`。

use std::fmt;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;
use sha2::{Digest, Sha256};

pub const REPOSITORY: &str = "ccpwcn/md-work";
pub const RELEASES_PAGE_URL: &str = "https://github.com/ccpwcn/md-work/releases/latest";
pub const RELEASES_API_URL: &str =
    "https://api.github.com/repos/ccpwcn/md-work/releases/latest";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const CHECK_READ_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_READ_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_RELEASE_JSON_BYTES: u64 = 4 * 1024 * 1024;
const MAX_INSTALLER_BYTES: u64 = 256 * 1024 * 1024;
const DOWNLOAD_CHUNK: usize = 64 * 1024;
const UPDATE_LOG_NAME: &str = "update.log";
const INSTALLER_DIR_NAME: &str = "updates";

#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("检查更新失败：{0}")]
    Network(String),
    #[error("解析版本信息失败：{0}")]
    Parse(String),
    #[error("下载安装包失败：{0}")]
    Download(String),
    #[error("安装包校验失败：{0}")]
    Verify(String),
    #[error("无法启动安装程序：{0}")]
    Launch(String),
    #[error("操作已取消")]
    Cancelled,
    #[error("文件操作失败：{0}")]
    Io(#[from] std::io::Error),
}

/// `major.minor.patch` 形式的正式版本号，解析时允许 `v` / `V` 前缀。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl Version {
    /// 只接受三段纯数字版本，带 `-rc` 等后缀的预发布标签会被拒绝。
    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        let raw = raw
            .strip_prefix('v')
            .or_else(|| raw.strip_prefix('V'))
            .unwrap_or(raw);
        let mut parts = raw.split('.');
        let major = parse_component(parts.next()?)?;
        let minor = parse_component(parts.next()?)?;
        let patch = parse_component(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            major,
            minor,
            patch,
        })
    }

    pub fn is_newer_than(self, current: &str) -> bool {
        Self::parse(current).is_some_and(|current| self > current)
    }
}

fn parse_component(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub url: String,
    pub size: u64,
    /// Release API 提供的 `sha256:<hex>` 摘要；未提供时为 `None`。
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag: String,
    pub version: Version,
    pub name: String,
    pub notes: String,
    pub html_url: String,
    pub published_at: Option<String>,
    pub installer: Option<ReleaseAsset>,
    pub portable: Option<ReleaseAsset>,
}

impl ReleaseInfo {
    pub fn is_newer_than(&self, current: &str) -> bool {
        self.version.is_newer_than(current)
    }
}

/// 检查 GitHub 仓库的最新正式 Release。
///
/// 可用 `MDWORK_UPDATE_API_URL` 覆盖接口地址（仅用于本地测试与镜像调试，
/// 非本机地址仍要求 HTTPS）。
pub fn check_latest_release() -> Result<ReleaseInfo, UpdateError> {
    let url = std::env::var("MDWORK_UPDATE_API_URL")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| RELEASES_API_URL.to_string());
    check_latest_release_from(&url)
}

fn check_latest_release_from(api_url: &str) -> Result<ReleaseInfo, UpdateError> {
    if !url_allowed(api_url) {
        return Err(UpdateError::Network(format!(
            "不支持的更新接口地址：{api_url}"
        )));
    }
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(CONNECT_TIMEOUT)
        .timeout_read(CHECK_READ_TIMEOUT)
        .timeout_write(CHECK_READ_TIMEOUT)
        .build();
    let response = agent
        .get(api_url)
        .set("User-Agent", &user_agent())
        .set("Accept", "application/vnd.github+json")
        .set("X-GitHub-Api-Version", "2022-11-28")
        .call()
        .map_err(|err| match err {
            ureq::Error::Status(code, _) => UpdateError::Network(http_status_message(code)),
            ureq::Error::Transport(transport) => {
                UpdateError::Network(format!("无法连接 GitHub：{transport}"))
            }
        })?;
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(MAX_RELEASE_JSON_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_RELEASE_JSON_BYTES {
        return Err(UpdateError::Parse("Release 信息超过大小上限".to_string()));
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| UpdateError::Parse("Release 信息不是有效的 UTF-8".to_string()))?;
    parse_release(&text)
}

fn http_status_message(code: u16) -> String {
    match code {
        403 | 429 => {
            format!("GitHub API 访问受限（HTTP {code}），请稍后再试，或前往发布页手动下载")
        }
        404 => "未找到已发布的正式版本（HTTP 404）".to_string(),
        _ => format!("GitHub 返回 HTTP {code}"),
    }
}

/// 解析 Release API 返回的 JSON，并挑选安装包与便携包资源。
pub fn parse_release(json: &str) -> Result<ReleaseInfo, UpdateError> {
    let value: Value = serde_json::from_str(json)
        .map_err(|err| UpdateError::Parse(format!("JSON 无效：{err}")))?;
    let tag = string_field(&value, "tag_name")
        .ok_or_else(|| UpdateError::Parse("缺少 tag_name".to_string()))?
        .trim()
        .to_string();
    let version = Version::parse(&tag)
        .ok_or_else(|| UpdateError::Parse(format!("无法识别的版本标签：{tag}")))?;
    let html_url = string_field(&value, "html_url")
        .map(str::trim)
        .filter(|url| url_allowed(url))
        .unwrap_or(RELEASES_PAGE_URL)
        .to_string();
    let name = string_field(&value, "name").unwrap_or(&tag).trim().to_string();
    let notes = string_field(&value, "body")
        .unwrap_or("")
        .replace("\r\n", "\n")
        .trim()
        .to_string();
    let published_at = string_field(&value, "published_at")
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string);

    let assets: Vec<ReleaseAsset> = value
        .get("assets")
        .and_then(Value::as_array)
        .map(|assets| assets.iter().filter_map(parse_asset).collect())
        .unwrap_or_default();

    let installer_exact = format!("md-work-{version}-setup.exe");
    let portable_exact = format!("md-work-{version}-win64.zip");
    let installer = select_asset(&assets, &installer_exact, |name| {
        name.starts_with("md-work") && name.ends_with("-setup.exe")
    });
    let portable = select_asset(&assets, &portable_exact, |name| {
        name.starts_with("md-work") && name.ends_with(".zip")
    });

    Ok(ReleaseInfo {
        tag,
        version,
        name,
        notes,
        html_url,
        published_at,
        installer,
        portable,
    })
}

fn string_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn parse_asset(value: &Value) -> Option<ReleaseAsset> {
    let name = string_field(value, "name")?.trim().to_string();
    if !is_safe_component(&name) {
        return None;
    }
    let url = string_field(value, "browser_download_url")?
        .trim()
        .to_string();
    if !url_allowed(&url) {
        return None;
    }
    let size = value.get("size").and_then(Value::as_u64).unwrap_or(0);
    let sha256 = string_field(value, "digest").and_then(parse_sha256_digest);
    Some(ReleaseAsset {
        name,
        url,
        size,
        sha256,
    })
}

fn select_asset(
    assets: &[ReleaseAsset],
    exact: &str,
    fallback: impl Fn(&str) -> bool,
) -> Option<ReleaseAsset> {
    assets
        .iter()
        .find(|asset| asset.name.eq_ignore_ascii_case(exact))
        .or_else(|| {
            assets
                .iter()
                .find(|asset| fallback(&asset.name.to_ascii_lowercase()))
        })
        .cloned()
}

fn parse_sha256_digest(value: &str) -> Option<String> {
    let value = value.trim();
    let (algorithm, digest) = value.split_once(':')?;
    if !algorithm.eq_ignore_ascii_case("sha256") {
        return None;
    }
    let digest = digest.trim();
    if digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Some(digest.to_ascii_lowercase())
    } else {
        None
    }
}

/// 只允许 HTTPS；回环地址（本地测试服务器）额外允许 HTTP。
fn url_allowed(url: &str) -> bool {
    if url.starts_with("https://") {
        return true;
    }
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or(authority);
    let hostname = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host.split(':').next().unwrap_or("")
    };
    hostname.eq_ignore_ascii_case("localhost") || hostname == "127.0.0.1" || hostname == "::1"
}

fn is_safe_component(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && !name.contains("..")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn is_installer_name(name: &str) -> bool {
    is_safe_component(name) && name.to_ascii_lowercase().ends_with("-setup.exe")
}

fn user_agent() -> String {
    format!("md-work/{}", crate::version())
}

/// 已安装版本的存放目录：`%LOCALAPPDATA%\Programs\md-work`。
pub fn installed_exe_path() -> PathBuf {
    crate::paths::install_dir().join("md-work.exe")
}

/// 当前运行的可执行文件是否就是已安装到用户程序目录的版本。
pub fn is_installed_build(current_exe: &Path) -> bool {
    is_installed_path(current_exe, &installed_exe_path())
}

/// 比较两个可执行文件路径是否指向同一个安装位置（Windows 下忽略大小写）。
pub fn is_installed_path(current_exe: &Path, installed_exe: &Path) -> bool {
    normalize_exe_path(current_exe) == normalize_exe_path(installed_exe)
}

fn normalize_exe_path(path: &Path) -> String {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = resolved.to_string_lossy().replace('/', "\\");
    let text = text.strip_prefix("\\\\?\\").unwrap_or(&text);
    let text = text.strip_prefix("\\??\\").unwrap_or(text);
    text.to_lowercase()
}

/// 安装包缓存目录：`%LOCALAPPDATA%\md-work\cache\updates`。
pub fn updates_cache_dir() -> PathBuf {
    crate::paths::cache_dir().join(INSTALLER_DIR_NAME)
}

/// 下载安装包到缓存目录，校验通过后返回最终路径（`.part` 临时文件会先被清理）。
pub fn download_installer(
    asset: &ReleaseAsset,
    dest_dir: &Path,
    on_progress: &mut dyn FnMut(u64, u64),
    cancel: &AtomicBool,
) -> Result<PathBuf, UpdateError> {
    if !is_installer_name(&asset.name) {
        return Err(UpdateError::Download(format!(
            "不是有效的安装包文件名：{}",
            asset.name
        )));
    }
    if !url_allowed(&asset.url) {
        return Err(UpdateError::Download(format!(
            "不安全的下载地址：{}",
            asset.url
        )));
    }
    download_asset_from_url(asset, dest_dir, on_progress, cancel)
}

fn download_asset_from_url(
    asset: &ReleaseAsset,
    dest_dir: &Path,
    on_progress: &mut dyn FnMut(u64, u64),
    cancel: &AtomicBool,
) -> Result<PathBuf, UpdateError> {
    if cancel.load(Ordering::SeqCst) {
        return Err(UpdateError::Cancelled);
    }
    if !is_safe_component(&asset.name) {
        return Err(UpdateError::Download(format!(
            "非法的文件名：{}",
            asset.name
        )));
    }
    if asset.size > MAX_INSTALLER_BYTES {
        return Err(UpdateError::Download(format!(
            "安装包大小 {} 字节超过上限 {} 字节",
            asset.size, MAX_INSTALLER_BYTES
        )));
    }
    std::fs::create_dir_all(dest_dir)?;
    let final_path = dest_dir.join(&asset.name);
    // 每次下载使用独立的临时文件名，取消后的旧线程不会误删新下载的 `.part`。
    let part_path = dest_dir.join(format!(
        "{}.{}.part",
        asset.name,
        uuid::Uuid::new_v4()
    ));

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(DOWNLOAD_CONNECT_TIMEOUT)
        .timeout_read(DOWNLOAD_READ_TIMEOUT)
        .timeout_write(DOWNLOAD_READ_TIMEOUT)
        .build();
    let response = match agent.get(&asset.url).set("User-Agent", &user_agent()).call() {
        Ok(response) => response,
        Err(ureq::Error::Status(code, _)) => {
            return Err(UpdateError::Download(format!("服务器返回 HTTP {code}")));
        }
        Err(ureq::Error::Transport(transport)) => {
            return Err(UpdateError::Download(format!("无法下载安装包：{transport}")));
        }
    };
    let content_length = response
        .header("Content-Length")
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let total = if asset.size > 0 {
        asset.size
    } else {
        content_length
    };
    if total > MAX_INSTALLER_BYTES {
        return Err(UpdateError::Download(format!(
            "安装包大小超过上限 {MAX_INSTALLER_BYTES} 字节"
        )));
    }

    let result = stream_asset(
        response.into_reader(),
        &part_path,
        total,
        asset.sha256.as_deref(),
        on_progress,
        cancel,
    );
    match result {
        Ok(()) => {
            if final_path.exists() {
                let _ = std::fs::remove_file(&final_path);
            }
            std::fs::rename(&part_path, &final_path)?;
            Ok(final_path)
        }
        Err(err) => {
            let _ = std::fs::remove_file(&part_path);
            Err(err)
        }
    }
}

fn stream_asset(
    mut reader: impl Read,
    part_path: &Path,
    expected_total: u64,
    expected_sha256: Option<&str>,
    on_progress: &mut dyn FnMut(u64, u64),
    cancel: &AtomicBool,
) -> Result<(), UpdateError> {
    let mut file = std::fs::File::create(part_path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; DOWNLOAD_CHUNK];
    let mut downloaded: u64 = 0;
    let mut header = [0u8; 2];
    let mut header_len = 0usize;

    on_progress(0, expected_total);
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(UpdateError::Cancelled);
        }
        let read = reader
            .read(&mut buffer)
            .map_err(|err| UpdateError::Download(format!("读取安装包数据失败：{err}")))?;
        if read == 0 {
            break;
        }
        if cancel.load(Ordering::SeqCst) {
            return Err(UpdateError::Cancelled);
        }
        if header_len < header.len() {
            let take = (header.len() - header_len).min(read);
            header[header_len..header_len + take].copy_from_slice(&buffer[..take]);
            header_len += take;
        }
        downloaded = downloaded.saturating_add(read as u64);
        if downloaded > MAX_INSTALLER_BYTES {
            return Err(UpdateError::Download(format!(
                "安装包超过大小上限 {MAX_INSTALLER_BYTES} 字节"
            )));
        }
        if expected_total > 0 && downloaded > expected_total {
            return Err(UpdateError::Download(format!(
                "下载内容超出预期大小（预期 {expected_total} 字节）"
            )));
        }
        hasher.update(&buffer[..read]);
        file.write_all(&buffer[..read])?;
        on_progress(downloaded, expected_total);
    }
    file.flush()?;
    drop(file);

    if downloaded == 0 {
        return Err(UpdateError::Download("下载到的安装包为空".to_string()));
    }
    if expected_total > 0 && downloaded != expected_total {
        return Err(UpdateError::Download(format!(
            "下载不完整：预期 {expected_total} 字节，实际 {downloaded} 字节"
        )));
    }
    if let Some(expected) = expected_sha256 {
        let actual = hex_lower(&hasher.finalize());
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(UpdateError::Verify(format!(
                "SHA-256 不匹配（预期 {expected}，实际 {actual}）"
            )));
        }
    }
    if header_len < 2 || &header != b"MZ" {
        return Err(UpdateError::Verify(
            "下载的文件不是有效的 Windows 安装程序".to_string(),
        ));
    }
    Ok(())
}

fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn powershell_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn build_update_script(installer: &Path, installed_exe: &Path, log_path: &Path) -> String {
    let installer = powershell_literal(&installer.to_string_lossy());
    let installed_exe = powershell_literal(&installed_exe.to_string_lossy());
    let log_path = powershell_literal(&log_path.to_string_lossy());
    format!(
        "$ErrorActionPreference = 'SilentlyContinue'; \
         Start-Sleep -Milliseconds 1500; \
         $exe = {installed_exe}; \
         $p = Start-Process -FilePath {installer} -ArgumentList '/S' -PassThru -Wait; \
         \"exit=$($p.ExitCode) time=$(Get-Date -Format o)\" | Out-File -LiteralPath {log_path} -Encoding utf8; \
         Remove-Item -LiteralPath {installer} -Force; \
         if (Test-Path -LiteralPath $exe) {{ Start-Process -FilePath $exe }}"
    )
}

/// 启动隐藏的更新助手：等待主程序退出、静默运行安装包并重新打开应用。
pub fn launch_install_and_restart(installer: &Path) -> Result<(), UpdateError> {
    let Some(name) = installer.file_name().and_then(|name| name.to_str()) else {
        return Err(UpdateError::Launch("安装包路径无效".to_string()));
    };
    if !is_installer_name(name) {
        return Err(UpdateError::Launch(format!("安装包文件名无效：{name}")));
    }
    if !installer.is_file() {
        return Err(UpdateError::Launch("安装包文件不存在".to_string()));
    }
    let installed_exe = installed_exe_path();
    let dir = updates_cache_dir();
    std::fs::create_dir_all(&dir)?;
    let log_path = dir.join(UPDATE_LOG_NAME);
    let script = build_update_script(installer, &installed_exe, &log_path);
    spawn_powershell(&script)
}

#[cfg(windows)]
fn spawn_powershell(script: &str) -> Result<(), UpdateError> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            script,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
        .map_err(|err| UpdateError::Launch(format!("无法启动更新脚本：{err}")))
}

#[cfg(not(windows))]
fn spawn_powershell(_script: &str) -> Result<(), UpdateError> {
    Err(UpdateError::Launch("自动更新仅支持 Windows".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn serve_once(status: &str, body: Vec<u8>) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let status = status.to_string();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 4096];
            let _ = stream.read(&mut request);
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(&body).unwrap();
            let _ = stream.flush();
        });
        (format!("http://{addr}/releases/latest"), handle)
    }

    fn release_fixture(tag: &str, assets: &str) -> String {
        format!(
            r###"{{
                "tag_name": "{tag}",
                "name": "墨笺 {tag}",
                "body": "## 更新\r\n- 修复问题\r",
                "html_url": "https://github.com/ccpwcn/md-work/releases/tag/{tag}",
                "published_at": "2026-12-01T08:00:00Z",
                "assets": {assets}
            }}"###
        )
    }

    fn file_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn asset_fixture(name: &str, url: &str, size: u64, digest: Option<&str>) -> String {
        let digest = digest
            .map(|digest| format!(r#","digest":"{digest}""#))
            .unwrap_or_default();
        format!(
            r#"{{"name":"{name}","browser_download_url":"{url}","size":{size}{digest}}}"#
        )
    }

    #[test]
    fn version_parses_and_compares() {
        let latest = Version::parse("v1.3.9").unwrap();
        assert_eq!(latest.to_string(), "1.3.9");
        assert!(latest.is_newer_than("1.3.8"));
        assert!(!latest.is_newer_than("1.3.9"));
        assert!(!latest.is_newer_than("1.4.0"));
        assert!(Version::parse("V2.0.0").unwrap() > latest);
        assert_eq!(Version::parse("1.3.9"), Some(latest));
        for invalid in ["", "1.3", "1.3.9.1", "1.3.9-rc1", "v1.x.9", "1..9"] {
            assert!(Version::parse(invalid).is_none(), "should reject {invalid:?}");
        }
    }

    #[test]
    fn parse_release_picks_exact_installer_and_zip() {
        let digest = format!("sha256:{}", "AB".repeat(32));
        let setup_url = "https://github.com/ccpwcn/md-work/releases/download/v1.3.9/md-work-1.3.9-setup.exe";
        let zip_url = "https://github.com/ccpwcn/md-work/releases/download/v1.3.9/md-work-1.3.9-win64.zip";
        let assets = format!(
            "[{},{}]",
            asset_fixture("md-work-1.3.9-win64.zip", zip_url, 30_000_000, None),
            asset_fixture("md-work-1.3.9-setup.exe", setup_url, 40_000_000, Some(&digest)),
        );
        let info = parse_release(&release_fixture("v1.3.9", &assets)).unwrap();
        assert_eq!(info.version, Version::parse("1.3.9").unwrap());
        assert_eq!(info.tag, "v1.3.9");
        assert_eq!(info.name, "墨笺 v1.3.9");
        assert_eq!(info.notes, "## 更新\n- 修复问题");
        assert!(info.is_newer_than("1.3.8"));
        let installer = info.installer.unwrap();
        assert_eq!(installer.name, "md-work-1.3.9-setup.exe");
        assert_eq!(installer.sha256, Some("ab".repeat(32)));
        assert_eq!(installer.size, 40_000_000);
        let portable = info.portable.unwrap();
        assert_eq!(portable.name, "md-work-1.3.9-win64.zip");
        assert!(portable.sha256.is_none());
    }

    #[test]
    fn parse_release_falls_back_and_ignores_insecure_assets() {
        let assets = format!(
            "[{},{}]",
            asset_fixture(
                "md-work-1.3.9-extra-setup.exe",
                "https://example.com/md-work-1.3.9-extra-setup.exe",
                10,
                None
            ),
            asset_fixture(
                "md-work-1.3.9-setup.exe",
                "http://example.com/md-work-1.3.9-setup.exe",
                10,
                None
            ),
        );
        let info = parse_release(&release_fixture("v1.3.9", &assets)).unwrap();
        // 非本机 HTTP 资源被丢弃，回退到剩余的唯一安装包。
        let installer = info.installer.unwrap();
        assert_eq!(installer.name, "md-work-1.3.9-extra-setup.exe");
        assert!(info.portable.is_none());

        let empty = parse_release(&release_fixture("v1.3.9", "[]")).unwrap();
        assert!(empty.installer.is_none());
        assert!(empty.portable.is_none());
    }

    #[test]
    fn parse_release_rejects_bad_payloads() {
        assert!(matches!(parse_release("not json"), Err(UpdateError::Parse(_))));
        assert!(matches!(
            parse_release(&release_fixture("v1.3.9-rc1", "[]")),
            Err(UpdateError::Parse(_))
        ));
        assert!(matches!(
            parse_release(r#"{"name":"missing tag"}"#),
            Err(UpdateError::Parse(_))
        ));
    }

    #[test]
    fn digest_validation_requires_sha256_hex() {
        assert_eq!(
            parse_sha256_digest(&format!("sha256:{}", "0F".repeat(32))),
            Some("0f".repeat(32))
        );
        assert_eq!(parse_sha256_digest("sha512:abcd"), None);
        assert_eq!(parse_sha256_digest("sha256:1234"), None);
        assert_eq!(parse_sha256_digest(&format!("sha256:{}", "zz".repeat(32))), None);
    }

    #[test]
    fn url_policy_allows_https_and_loopback_http_only() {
        assert!(url_allowed("https://api.github.com/repos/ccpwcn/md-work/releases/latest"));
        assert!(url_allowed("http://127.0.0.1:8080/release.json"));
        assert!(url_allowed("http://localhost:8080/asset.exe"));
        assert!(url_allowed("http://[::1]:9000/test"));
        assert!(!url_allowed("http://example.com/file.exe"));
        assert!(!url_allowed("http://127.0.0.1.evil.com/file.exe"));
        assert!(!url_allowed("file:///C:/setup.exe"));
        assert!(!url_allowed("ftp://example.com/setup.exe"));
    }

    #[test]
    fn installer_names_are_sanitized() {
        assert!(is_installer_name("md-work-1.3.9-setup.exe"));
        assert!(is_safe_component("md-work-1.3.9-win64.zip"));
        assert!(!is_safe_component("../md-work-1.3.9-setup.exe"));
        assert!(!is_safe_component("sub\\md-work-1.3.9-setup.exe"));
        assert!(!is_safe_component(".hidden"));
        assert!(!is_safe_component("md work.exe"));
        assert!(!is_installer_name("md-work-1.3.9-win64.zip"));
        assert!(!is_installer_name("malware.exe"));
    }

    #[test]
    fn installed_path_comparison_ignores_case_and_slashes() {
        let installed = Path::new(r"C:\Users\Alice\AppData\Local\Programs\md-work\md-work.exe");
        assert!(is_installed_path(
            Path::new(r"C:\Users\Alice\AppData\Local\Programs\md-work\md-work.exe"),
            installed
        ));
        assert!(is_installed_path(
            Path::new(r"c:\users\alice\appdata\local\programs\md-work\md-work.exe"),
            installed
        ));
        assert!(is_installed_path(
            Path::new(r"C:/Users/Alice/AppData/Local/Programs/md-work/md-work.exe"),
            installed
        ));
        assert!(!is_installed_path(
            Path::new(r"E:\code\RustroverProjects\md-work\target\debug\md-work.exe"),
            installed
        ));
    }

    #[test]
    fn update_script_quotes_paths_and_uses_silent_switch() {
        let script = build_update_script(
            Path::new(r"C:\Users\O'Brien\AppData\Local\md-work\cache\updates\md-work-1.3.9-setup.exe"),
            Path::new(r"C:\Users\O'Brien\AppData\Local\Programs\md-work\md-work.exe"),
            Path::new(r"C:\Users\O'Brien\AppData\Local\md-work\cache\updates\update.log"),
        );
        assert!(script.contains("-ArgumentList '/S'"));
        assert!(script.contains(r"'C:\Users\O''Brien\AppData\Local\Programs\md-work\md-work.exe'"));
        assert!(script.contains("md-work-1.3.9-setup.exe'"));
        assert!(script.contains("Start-Process -FilePath $exe"));
        assert!(script.contains("Remove-Item -LiteralPath"));
        assert!(script.contains("Start-Sleep -Milliseconds 1500"));
    }

    #[test]
    fn check_latest_release_parses_local_feed() {
        let body = release_fixture(
            "v9.9.9",
            &format!(
                "[{}]",
                asset_fixture(
                    "md-work-9.9.9-setup.exe",
                    "https://github.com/ccpwcn/md-work/releases/download/v9.9.9/md-work-9.9.9-setup.exe",
                    123,
                    None
                )
            ),
        )
        .into_bytes();
        let (url, handle) = serve_once("200 OK", body);
        let info = check_latest_release_from(&url).unwrap();
        handle.join().unwrap();
        assert_eq!(info.version.to_string(), "9.9.9");
        assert!(info.installer.is_some());
    }

    #[test]
    fn check_latest_release_reports_http_errors() {
        let (url, handle) = serve_once("403 Forbidden", b"{\"message\":\"rate limit\"}".to_vec());
        let err = check_latest_release_from(&url).unwrap_err();
        handle.join().unwrap();
        match err {
            UpdateError::Network(message) => {
                assert!(message.contains("HTTP 403"));
                assert!(message.contains("发布页"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn check_latest_release_rejects_invalid_json() {
        let (url, handle) = serve_once("200 OK", b"{bad".to_vec());
        let err = check_latest_release_from(&url).unwrap_err();
        handle.join().unwrap();
        assert!(matches!(err, UpdateError::Parse(_)));
    }

    #[test]
    fn download_verifies_sha256_and_streams_progress() {
        let payload = b"MZfake-installer-payload-for-tests".to_vec();
        let digest = hex_lower(&Sha256::digest(&payload));
        let (url, handle) = serve_once("200 OK", payload.clone());
        let dir = std::env::temp_dir().join(format!("mdwork-update-test-{}", uuid::Uuid::new_v4()));
        let asset = ReleaseAsset {
            name: "md-work-9.9.9-setup.exe".to_string(),
            url,
            size: payload.len() as u64,
            sha256: Some(digest),
        };
        let cancel = AtomicBool::new(false);
        let mut progress = Vec::new();
        let mut on_progress = |done: u64, total: u64| progress.push((done, total));
        let path = download_asset_from_url(&asset, &dir, &mut on_progress, &cancel).unwrap();
        handle.join().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), payload);
        assert_eq!(file_names(&dir), vec!["md-work-9.9.9-setup.exe"]);
        assert_eq!(progress.first(), Some(&(0, payload.len() as u64)));
        assert_eq!(progress.last(), Some(&(payload.len() as u64, payload.len() as u64)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn download_rejects_bad_digest_and_removes_partial_file() {
        let payload = b"MZpayload".to_vec();
        let (url, handle) = serve_once("200 OK", payload.clone());
        let dir = std::env::temp_dir().join(format!("mdwork-update-test-{}", uuid::Uuid::new_v4()));
        let asset = ReleaseAsset {
            name: "md-work-9.9.9-setup.exe".to_string(),
            url,
            size: payload.len() as u64,
            sha256: Some("00".repeat(32)),
        };
        let cancel = AtomicBool::new(false);
        let err = download_asset_from_url(&asset, &dir, &mut |_, _| {}, &cancel).unwrap_err();
        handle.join().unwrap();
        assert!(matches!(err, UpdateError::Verify(_)));
        assert!(file_names(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn download_rejects_non_pe_and_truncated_payloads() {
        let payload = b"not-a-pe-file".to_vec();
        let (url, handle) = serve_once("200 OK", payload.clone());
        let dir = std::env::temp_dir().join(format!("mdwork-update-test-{}", uuid::Uuid::new_v4()));
        let asset = ReleaseAsset {
            name: "md-work-9.9.9-setup.exe".to_string(),
            url,
            size: payload.len() as u64,
            sha256: None,
        };
        let cancel = AtomicBool::new(false);
        let err = download_asset_from_url(&asset, &dir, &mut |_, _| {}, &cancel).unwrap_err();
        handle.join().unwrap();
        assert!(matches!(err, UpdateError::Verify(_)));
        assert!(file_names(&dir).is_empty());

        let payload = b"MZshort".to_vec();
        let (url, handle) = serve_once("200 OK", payload.clone());
        let asset = ReleaseAsset {
            name: "md-work-9.9.9-setup.exe".to_string(),
            url,
            size: (payload.len() + 10) as u64,
            sha256: None,
        };
        let err = download_asset_from_url(&asset, &dir, &mut |_, _| {}, &cancel).unwrap_err();
        handle.join().unwrap();
        assert!(matches!(err, UpdateError::Download(_)));
        assert!(file_names(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancelled_download_stops_without_network_or_files() {
        let dir = std::env::temp_dir().join(format!("mdwork-update-test-{}", uuid::Uuid::new_v4()));
        let asset = ReleaseAsset {
            name: "md-work-9.9.9-setup.exe".to_string(),
            url: "http://127.0.0.1:1/never-connected".to_string(),
            size: 0,
            sha256: None,
        };
        let cancel = AtomicBool::new(true);
        let err = download_asset_from_url(&asset, &dir, &mut |_, _| {}, &cancel).unwrap_err();
        assert!(matches!(err, UpdateError::Cancelled));
        assert!(!dir.exists());
    }

    #[test]
    fn download_installer_rejects_unsafe_name_and_url() {
        let dir = std::env::temp_dir();
        let cancel = AtomicBool::new(false);
        let mut bad_name = ReleaseAsset {
            name: "../evil-setup.exe".to_string(),
            url: "https://example.com/evil-setup.exe".to_string(),
            size: 0,
            sha256: None,
        };
        assert!(matches!(
            download_installer(&bad_name, &dir, &mut |_, _| {}, &cancel),
            Err(UpdateError::Download(_))
        ));
        bad_name.name = "md-work-9.9.9-setup.exe".to_string();
        bad_name.url = "http://example.com/md-work-9.9.9-setup.exe".to_string();
        assert!(matches!(
            download_installer(&bad_name, &dir, &mut |_, _| {}, &cancel),
            Err(UpdateError::Download(_))
        ));
    }
}
