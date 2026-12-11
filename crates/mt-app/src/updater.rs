//! 应用内在线更新服务:平台资产匹配、后台流式下载、SHA256 校验、缓存清理与平台安装启动。
//!
//! # 与 `update_check` / `extensions` 的分工
//!
//! - [`crate::update_check`] 负责查 GitHub release 列表、频道过滤与语义版本比较;
//! - **这里** 负责把一条 `ReleaseInfo` 落到本机安装包:匹配本平台资产 → 复用 `extensionsDownloadUrl`
//!   模板下载到 `{local_data_dir}/com.mini-term.app/updates/<version>/<asset>` → 按官方 SHA256
//!   校验完整性(fail-closed,绝不跳过校验)→ 启动安装并向 UI(`update_dialog` / 设置「关于」页 /
//!   活动栏按钮 / 后台 toast)广播状态。
//!
//! # 信任模型(fail-closed)
//!
//! - 安装包本身允许走用户配置的镜像模板(`extensionsDownloadUrl`),以加速国内下载;
//! - **期望 SHA256 绝不走用户镜像**:优先取直连官方 `https://api.github.com` 响应里该资产自带的
//!   `digest` 字段(`sha256:<64 hex>`),缺失时回退到官方 `SHA256SUMS.txt` 的 `browser_download_url`;
//!   两者都拿不到则明确报错、拒绝安装,不可信镜像无法投毒。
//!
//! # 平台安装策略
//!
//! - **Windows 正式装机实例**(`current_exe` 位于注册表 `HKCU\...\Uninstall\Mini-Term` 的
//!   `InstallLocation` 内且未设 `MT_APP_DATA_DIR`):先过 [`crate::title_bar::confirm_and_close_with`]
//!   统一关闭风险确认(活跃 AI 会话 / 未保存文件),确认后刷盘配置、拉起 `setup.exe /S /LAUNCH`
//!   并优雅退出;NSIS 静默完成旧版卸载与新版铺装后自动拉起新版 `mini-term.exe`。
//! - **Windows 非装机 / 便携 / dev 实例**:绝不静默覆盖正式安装目录,改为拉起交互式安装向导
//!   (用户自选路径)或打开所在文件夹。
//! - **macOS**:下载并校验 `.dmg` 后调用 `open` 挂载打开(且应用内下载不含浏览器 quarantine 属性)。
//! - **Linux**:按当前 exe 是否位于 `/usr/lib/mini-term` 区分 `.deb` / `.tar.gz`,下载校验后提供
//!   打开安装包与打开所在文件夹。

use std::fs::{self, File};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use futures::future::{Either, select};
use gpui::{App, AppContext as _, Entity, Global, Window};

use crate::extensions;
use crate::i18n::{t, tr};
use crate::prompt::{is_open, kind};
use crate::store::AppStore;
use crate::update_check::{ReleaseAsset, ReleaseInfo, compare_versions};

/// 连接到收到响应头的时限(含重定向),与 `extensions.rs` 对齐。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// 下载过程这么久没收到数据判卡死。
const STALL_TIMEOUT: Duration = Duration::from_secs(60);
/// `SHA256SUMS.txt` 的最大允许体积(正常仅几 KB,防异常大响应占内存)。
const MAX_SHA256SUMS_BYTES: usize = 1024 * 1024;
/// 后台下载完成/失败 toast 的去重键。
const UPDATE_TOAST_KEY: &str = "__app_update__";
/// 启动后延迟清理旧安装包的时间:刚静默升级完时新实例立刻拉起,旧 `setup.exe` 可能还差几毫秒释放句柄。
const STARTUP_CLEANUP_DELAY: Duration = Duration::from_secs(5);

static PART_SEQ: AtomicU64 = AtomicU64::new(0);

/// 当前平台要匹配的发布安装包类型(各变体分别由 Windows / macOS / Linux 的 cfg 分支构造)。
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateTarget {
    WindowsX64,
    MacosArm64,
    MacosX64,
    LinuxDebX64,
    LinuxTarX64,
}

/// 校验完成后的安装执行模式(四个变体分别由 Windows / macOS / Linux 的 cfg 分支构造)。
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallMode {
    /// Windows 正式装机版:确认风险后退出并走 `setup.exe /S /LAUNCH` 静默升级并重启。
    WindowsSilent,
    /// Windows 非装机/开发/便携实例:拉起可见安装向导,不静默覆盖正式安装目录。
    WindowsInteractive,
    /// macOS:挂载并打开 `.dmg`。
    OpenInstaller,
    /// Linux:打开安装包或打开所在文件夹。
    RevealPackage,
}

/// 下载 / 校验 / 启动安装的失败原因。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateError {
    /// 当前系统架构没有对应的自动安装包。
    UnsupportedPlatform,
    /// 该 release 下未找到当前平台的安装包资产。
    AssetMissing,
    /// 拿不到官方 SHA256(API 未附 digest 且无合法 SHA256SUMS.txt 条目),拒绝安装。
    ChecksumUnavailable,
    /// 自定义下载源模板非法。
    Template,
    /// 连接下载源超时或失败。
    Connect(String),
    /// 下载源返回非 2xx HTTP 状态码。
    Http(u16),
    /// 下载长时间无数据。
    Stalled,
    /// 下载内容超过声明的大小。
    TooLarge,
    /// 下载文件的 SHA256 或字节数与官方不符。
    Integrity,
    /// 本机文件读写失败。
    Io(String),
    /// 其它网络传输错误。
    Network(String),
    /// 启动安装程序 / 打开文件管理器失败。
    Launch(String),
}

/// 在线更新当前所处阶段。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateStage {
    Idle,
    FetchingChecksum,
    Downloading { received: u64, total: u64 },
    Verifying,
    Ready { path: PathBuf, mode: InstallMode },
    Failed(UpdateError),
}

impl UpdateStage {
    /// 下载进度整数百分比(0..=100)。
    pub fn percent(&self) -> u8 {
        match *self {
            Self::Downloading { received, total } if total > 0 => {
                ((received.min(total) * 100) / total) as u8
            }
            Self::Downloading { .. } | Self::FetchingChecksum => 0,
            Self::Verifying | Self::Ready { .. } => 100,
            Self::Idle | Self::Failed(_) => 0,
        }
    }

    /// 是否正处于进行中(下载/取校验和/校验)。
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::FetchingChecksum | Self::Downloading { .. } | Self::Verifying
        )
    }
}

/// 下载百分比门槛:与 `extensions::ProgressGate` 同口径,只有整数百分比变化时才通知 UI。
#[derive(Default)]
struct ProgressGate {
    reported: Option<u8>,
}

impl ProgressGate {
    fn check(&mut self, received: u64, total: u64) -> Option<u8> {
        let percent = UpdateStage::Downloading { received, total }.percent();
        if self.reported == Some(percent) {
            return None;
        }
        self.reported = Some(percent);
        Some(percent)
    }
}

enum ServiceEvent {
    Changed,
    Ready(ReleaseInfo),
    Failed(ReleaseInfo, UpdateError),
}

struct UpdaterState {
    job_id: u64,
    release: Option<ReleaseInfo>,
    stage: UpdateStage,
    cancel: Option<oneshot::Sender<()>>,
}

impl Default for UpdaterState {
    fn default() -> Self {
        Self {
            job_id: 0,
            release: None,
            stage: UpdateStage::Idle,
            cancel: None,
        }
    }
}

#[derive(Default)]
struct Service {
    state: Mutex<UpdaterState>,
    /// 复用设置里的 `extensionsDownloadUrl` 模板(`None` = 默认直连 GitHub)。
    template: Mutex<Option<String>>,
    events: Mutex<Option<mpsc::UnboundedSender<ServiceEvent>>>,
}

fn service() -> &'static Service {
    static SERVICE: OnceLock<Service> = OnceLock::new();
    SERVICE.get_or_init(Service::default)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

fn emit(event: ServiceEvent) {
    if let Some(sender) = lock(&service().events).as_ref() {
        let _ = sender.unbounded_send(event);
    }
}

// ─── 平台识别与资产匹配(纯函数) ───────────────────────────────

/// 根据 tag 与平台目标生成 `release.yml` 产出的精确安装包文件名。
pub fn expected_asset_name(tag: &str, target: UpdateTarget) -> String {
    let version = tag.trim().trim_start_matches(['v', 'V']);
    match target {
        UpdateTarget::WindowsX64 => format!("Mini-Term_{version}_x64-setup.exe"),
        UpdateTarget::MacosArm64 => format!("Mini-Term_{version}_aarch64.dmg"),
        UpdateTarget::MacosX64 => format!("Mini-Term_{version}_x64.dmg"),
        UpdateTarget::LinuxDebX64 => {
            // 与 `.github/workflows/release.yml` 的 `DEB_VERSION="${VERSION//-/\~}"` 一致
            let deb_version = version.replace('-', "~");
            format!("Mini-Term_{deb_version}_amd64.deb")
        }
        UpdateTarget::LinuxTarX64 => format!("Mini-Term_{version}_amd64.tar.gz"),
    }
}

/// 在 `release.assets` 中精确查找匹配目标平台的安装包。
pub fn select_asset(release: &ReleaseInfo, target: UpdateTarget) -> Option<ReleaseAsset> {
    let wanted = expected_asset_name(&release.version, target);
    release.find_asset(&wanted).cloned()
}

/// 探测当前运行环境的发布目标。
pub fn current_target() -> Option<UpdateTarget> {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        Some(UpdateTarget::WindowsX64)
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        Some(UpdateTarget::MacosArm64)
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        Some(UpdateTarget::MacosX64)
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        let exe = std::env::current_exe().ok();
        Some(classify_linux_target(exe.as_deref()))
    }
    #[cfg(not(any(
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64"),
    )))]
    {
        None
    }
}

/// Linux 上根据 `current_exe` 是否落在 deb 安装目录 `/usr/lib/mini-term` 区分 deb 与 tar.gz。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn classify_linux_target(exe: Option<&Path>) -> UpdateTarget {
    if exe.is_some_and(|path| path.starts_with("/usr/lib/mini-term")) {
        UpdateTarget::LinuxDebX64
    } else {
        UpdateTarget::LinuxTarX64
    }
}

/// 匹配当前运行平台在这条 release 里的安装包资产。
pub fn match_asset(release: &ReleaseInfo) -> Option<ReleaseAsset> {
    select_asset(release, current_target()?)
}

/// 解析安装包的下载地址:用户配了自定义镜像模板时套模板,否则用 GitHub API 给出的官方地址。
pub fn resolve_installer_url(
    template: Option<&str>,
    tag: &str,
    asset: &ReleaseAsset,
) -> Result<String, UpdateError> {
    let custom = template.map(str::trim).filter(|text| !text.is_empty());
    if let Some(custom) = custom {
        extensions::resolve_url(Some(custom), tag, &asset.name).map_err(|_| UpdateError::Template)
    } else {
        Ok(asset.download_url.clone())
    }
}

/// 解析 `SHA256SUMS.txt` 文本中某个资产对应的 64 位小写 SHA256。
///
/// 兼容标准 `sha256sum` 产出格式:`<64-hex>  <name>`、`<64-hex> *<name>`、`./<name>`。
pub fn parse_sha256sums(text: &str, asset_name: &str) -> Option<String> {
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let split_at = line.find(char::is_whitespace)?;
        let hash = &line[..split_at];
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let rest = line[split_at..].trim_start();
        let name = rest.strip_prefix('*').unwrap_or(rest);
        let name = name.strip_prefix("./").unwrap_or(name);
        if name == asset_name {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// 规范化 Windows 路径用于目录相等判定(去 `\\?\`、统一 `\`、去尾 `\`、ASCII 忽略大小写)。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn normalize_windows_dir(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = raw
        .strip_prefix(r"\\?\")
        .or_else(|| raw.strip_prefix("//?/"))
        .unwrap_or(&raw);
    let unified = stripped.replace('/', "\\");
    let trimmed = unified.trim_end_matches('\\');
    trimmed.to_ascii_lowercase()
}

/// 判断 Windows 当前进程应走静默原地升级还是可见安装向导。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn classify_windows_install_mode(
    has_data_dir_override: bool,
    current_exe_dir: Option<&Path>,
    installed_dir: Option<&Path>,
) -> InstallMode {
    if has_data_dir_override {
        return InstallMode::WindowsInteractive;
    }
    match (current_exe_dir, installed_dir) {
        (Some(cur), Some(inst)) => {
            let cur_norm = normalize_windows_dir(cur);
            let inst_norm = normalize_windows_dir(inst);
            if !cur_norm.is_empty() && cur_norm == inst_norm {
                InstallMode::WindowsSilent
            } else {
                InstallMode::WindowsInteractive
            }
        }
        _ => InstallMode::WindowsInteractive,
    }
}

/// 探测本机当前的安装模式。
pub fn detect_install_mode() -> InstallMode {
    #[cfg(target_os = "windows")]
    {
        let has_override =
            std::env::var_os(mt_extensions::DATA_DIR_ENV).is_some_and(|value| !value.is_empty());
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf));
        let reg_dir = read_windows_install_location();
        classify_windows_install_mode(has_override, exe_dir.as_deref(), reg_dir.as_deref())
    }
    #[cfg(target_os = "macos")]
    {
        InstallMode::OpenInstaller
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        InstallMode::RevealPackage
    }
}

/// 读取 NSIS 安装器写入的 `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\Mini-Term`
/// 的 `InstallLocation` 字符串。
#[cfg(target_os = "windows")]
fn read_windows_install_location() -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt as _;
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::PCWSTR;

    fn wide_nul(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    let subkey = wide_nul(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Mini-Term");
    let value = wide_nul("InstallLocation");
    let mut bytes: u32 = 0;
    // SAFETY: 传入静态合法 UTF-16 空结尾字符串,只查询所需缓冲区字节数。
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut bytes),
        )
    };
    if status != ERROR_SUCCESS || bytes < 2 {
        return None;
    }
    let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
    // SAFETY: `buf` 至少有 `bytes` 字节容量,供 `RegGetValueW` 写入 UTF-16 字符串。
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let path = OsString::from_wide(&buf[..len]);
    (!path.is_empty()).then(|| PathBuf::from(path))
}

// ─── 缓存目录与安全路径清洗 ──────────────────────────────────

/// 与 `mt-extensions` 同级的数据目录下 `updates/` 目录。
///
/// - 设了 `MT_APP_DATA_DIR` 时为 `{MT_APP_DATA_DIR}/updates`;
/// - 否则为 `{local_data_dir}/com.mini-term.app/updates`(Windows 在 Local 而非 Roaming)。
fn updates_dir_from_extensions_root(ext_root: &Path) -> Option<PathBuf> {
    ext_root.parent().map(|parent| parent.join("updates"))
}

fn updates_dir() -> Result<PathBuf, UpdateError> {
    let ext_root = extensions::extensions()
        .root()
        .ok_or_else(|| UpdateError::Io(t("settings", "extensions.errNoRoot").to_string()))?;
    updates_dir_from_extensions_root(ext_root)
        .ok_or_else(|| UpdateError::Io(t("settings", "extensions.errNoRoot").to_string()))
}

/// 校验单个路径段安全(非空、非 `.`/`..`、不含路径分隔符或控制字符),防异常资产名路径穿越。
fn is_safe_filename(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', '\0'])
        && !name.chars().any(char::is_control)
}

/// 把版本号转成安全的目录名(保留常规 SemVer 字符,避免任何路径穿越)。
fn sanitize_version_dir(version: &str) -> Option<String> {
    let cleaned: String = version
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
        .collect();
    if is_safe_filename(&cleaned) {
        Some(cleaned)
    } else {
        None
    }
}

/// 目标缓存路径:`{updates_dir}/{version}/{asset_name}`。
fn cached_installer_path(
    updates_root: &Path,
    version: &str,
    asset_name: &str,
) -> Result<PathBuf, UpdateError> {
    let ver_dir = sanitize_version_dir(version)
        .ok_or_else(|| UpdateError::Io(format!("invalid version directory: {version}")))?;
    if !is_safe_filename(asset_name) {
        return Err(UpdateError::Io(format!(
            "invalid asset filename: {asset_name}"
        )));
    }
    Ok(updates_root.join(ver_dir).join(asset_name))
}

/// 流式计算文件的 SHA256(小写 64 位 hex)与精确字节数。
fn sha256_file(path: &Path) -> Result<(String, u64), UpdateError> {
    let mut file = File::open(path)
        .map_err(|err| UpdateError::Io(format!("opening {}: {err}", path.display())))?;
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|err| UpdateError::Io(format!("reading {}: {err}", path.display())))?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
        total += n as u64;
    }
    let digest = ctx.finish();
    let mut hex = String::with_capacity(64);
    for byte in digest.as_ref() {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok((hex, total))
}

/// 清理 `updates/` 里不大于当前版本的旧安装包目录与残留 `.part-*` 临时文件。
///
/// 容忍单个文件/目录删除失败(例如刚完成升级时旧安装器尚未完全退出),留待下次启动清理。
pub fn cleanup_stale_updates_in(updates_root: &Path, current_version: &str) {
    let Ok(entries) = fs::read_dir(updates_root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with(".part-") {
            let _ = fs::remove_file(&path);
            continue;
        }
        if path.is_dir() && !compare_versions(name_str, current_version).is_gt() {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

// ─── 公共控制 API ────────────────────────────────────────────

/// 配置里的 `extensionsDownloadUrl` 变化时同步过来(与 `extensions.rs` 同源)。
pub fn set_download_template(template: Option<String>) {
    let next = template
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty());
    let mut current = lock(&service().template);
    if *current != next {
        *current = next;
        drop(current);
        let mut state = lock(&service().state);
        if matches!(state.stage, UpdateStage::Failed(_)) {
            state.stage = UpdateStage::Idle;
            drop(state);
            emit(ServiceEvent::Changed);
        }
    }
}

/// 查询某一个版本当前的下载/准备状态。如果服务当前追踪的是别的版本,返回 `Idle`。
pub fn stage_for(version: &str) -> UpdateStage {
    let state = lock(&service().state);
    match state.release.as_ref() {
        Some(release) if compare_versions(&release.version, version).is_eq() => state.stage.clone(),
        _ => UpdateStage::Idle,
    }
}

/// 获取当前正在活跃(非 Idle)或最近操作的那条更新及其状态。
pub fn active_release() -> Option<(ReleaseInfo, UpdateStage)> {
    let state = lock(&service().state);
    let release = state.release.clone()?;
    Some((release, state.stage.clone()))
}

/// 开始下载指定 release 对应当前平台的安装包。
///
/// - 同版本已经在下载 / 校验中:幂等忽略;
/// - 同版本已有就绪文件且仍存在磁盘上:直接保持就绪;
/// - 否则取消任何旧版本任务,在后台线程流式下载 + 校验。
pub fn start_download(release: ReleaseInfo) {
    let Some(target) = current_target() else {
        set_failed(release, UpdateError::UnsupportedPlatform);
        return;
    };
    let Some(asset) = select_asset(&release, target) else {
        set_failed(release, UpdateError::AssetMissing);
        return;
    };

    let (job_id, cancel_rx) = {
        let mut state = lock(&service().state);
        if let Some(current) = state.release.as_ref()
            && compare_versions(&current.version, &release.version).is_eq()
        {
            if state.stage.is_busy() {
                return;
            }
            if let UpdateStage::Ready { path, .. } = &state.stage
                && path.is_file()
            {
                return;
            }
        }
        if let Some(prev_cancel) = state.cancel.take() {
            let _ = prev_cancel.send(());
        }
        state.job_id = state.job_id.wrapping_add(1);
        let job_id = state.job_id;
        let (cancel_tx, cancel_rx) = oneshot::channel();
        state.release = Some(release.clone());
        state.stage = if asset.sha256.is_some() {
            UpdateStage::Downloading {
                received: 0,
                total: asset.size,
            }
        } else {
            UpdateStage::FetchingChecksum
        };
        state.cancel = Some(cancel_tx);
        (job_id, cancel_rx)
    };
    emit(ServiceEvent::Changed);

    let spawned = std::thread::Builder::new()
        .name("mt-app-updater".to_string())
        .spawn(move || run_download_job(job_id, release, asset, cancel_rx));
    if let Err(err) = spawned {
        finish_job(
            job_id,
            None,
            Err(UpdateError::Network(format!(
                "starting updater thread: {err}"
            ))),
        );
    }
}

/// 取消正在进行的更新下载,状态回到 `Idle`。
pub fn cancel_download() {
    let mut state = lock(&service().state);
    if !state.stage.is_busy() {
        return;
    }
    state.job_id = state.job_id.wrapping_add(1);
    if let Some(cancel) = state.cancel.take() {
        let _ = cancel.send(());
    }
    state.stage = UpdateStage::Idle;
    drop(state);
    emit(ServiceEvent::Changed);
}

fn set_failed(release: ReleaseInfo, error: UpdateError) {
    let mut state = lock(&service().state);
    state.job_id = state.job_id.wrapping_add(1);
    state.cancel = None;
    state.release = Some(release);
    state.stage = UpdateStage::Failed(error);
    drop(state);
    emit(ServiceEvent::Changed);
}

fn update_stage(job_id: u64, stage: UpdateStage) -> bool {
    let mut state = lock(&service().state);
    if state.job_id != job_id {
        return false;
    }
    state.stage = stage;
    drop(state);
    emit(ServiceEvent::Changed);
    true
}

fn finish_job(
    job_id: u64,
    release_for_event: Option<ReleaseInfo>,
    result: Result<(PathBuf, InstallMode), UpdateError>,
) {
    let mut state = lock(&service().state);
    if state.job_id != job_id {
        return;
    }
    state.cancel = None;
    let release = release_for_event.or_else(|| state.release.clone());
    match result {
        Ok((path, mode)) => {
            state.stage = UpdateStage::Ready { path, mode };
            drop(state);
            emit(ServiceEvent::Changed);
            if let Some(release) = release {
                emit(ServiceEvent::Ready(release));
            }
        }
        Err(error) => {
            tracing::warn!("[updater] 下载或校验失败: {error:?}");
            state.stage = UpdateStage::Failed(error.clone());
            drop(state);
            emit(ServiceEvent::Changed);
            if let Some(release) = release {
                emit(ServiceEvent::Failed(release, error));
            }
        }
    }
}

fn is_job_active(job_id: u64) -> bool {
    lock(&service().state).job_id == job_id
}

/// 后台下载线程入口:获取官方 SHA256 → 尝试复用本地已校验缓存 → 流式下载 → SHA256 校验 → 原子落位。
fn run_download_job(
    job_id: u64,
    release: ReleaseInfo,
    asset: ReleaseAsset,
    cancel_rx: oneshot::Receiver<()>,
) {
    enum Outcome {
        Cancelled,
        Done(Result<(PathBuf, InstallMode), UpdateError>),
    }

    let release_for_finish = release.clone();
    let outcome = futures::executor::block_on(async move {
        let updates_root = match updates_dir() {
            Ok(dir) => dir,
            Err(err) => return Outcome::Done(Err(err)),
        };
        let final_path = match cached_installer_path(&updates_root, &release.version, &asset.name) {
            Ok(path) => path,
            Err(err) => return Outcome::Done(Err(err)),
        };
        if let Some(parent) = final_path.parent()
            && let Err(err) = fs::create_dir_all(parent)
        {
            return Outcome::Done(Err(UpdateError::Io(format!(
                "creating {}: {err}",
                parent.display()
            ))));
        }

        // 1. 取官方期望 SHA256(绝不经自定义镜像模板)
        let mut cancel_rx = cancel_rx;
        let expected_sha256 = if let Some(hash) = asset.sha256.clone() {
            hash
        } else {
            let Some(sums_asset) = release.find_asset("SHA256SUMS.txt").cloned() else {
                return Outcome::Done(Err(UpdateError::ChecksumUnavailable));
            };
            if !update_stage(job_id, UpdateStage::FetchingChecksum) {
                return Outcome::Cancelled;
            }
            let sums_url = sums_asset.download_url;
            let asset_name = asset.name.clone();
            let fetched = {
                let net_fut = pin!(crate::http::run_async(fetch_sha256_from_sums(
                    sums_url, asset_name
                )));
                match select(net_fut, cancel_rx).await {
                    Either::Left((res, next_rx)) => {
                        cancel_rx = next_rx;
                        res.unwrap_or_else(|err| Err(UpdateError::Network(err)))
                    }
                    Either::Right(_) => return Outcome::Cancelled,
                }
            };
            match fetched {
                Ok(hash) => hash,
                Err(err) => return Outcome::Done(Err(err)),
            }
        };

        // 2. 检查本地是否已有完整缓存(同样要完整校验 size + sha256)
        if final_path.is_file() {
            if !update_stage(job_id, UpdateStage::Verifying) {
                return Outcome::Cancelled;
            }
            match sha256_file(&final_path) {
                Ok((actual, size)) if size == asset.size && actual == expected_sha256 => {
                    return Outcome::Done(Ok((final_path, detect_install_mode())));
                }
                _ => {
                    let _ = fs::remove_file(&final_path);
                }
            }
        }

        // 3. 解析安装包下载地址(允许走用户配置的镜像模板)
        let template = lock(&service().template).clone();
        let download_url =
            match resolve_installer_url(template.as_deref(), &release.version, &asset) {
                Ok(url) => url,
                Err(err) => return Outcome::Done(Err(err)),
            };

        if !update_stage(
            job_id,
            UpdateStage::Downloading {
                received: 0,
                total: asset.size,
            },
        ) {
            return Outcome::Cancelled;
        }

        let seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
        let part_path = updates_root.join(format!(".part-{}-{seq}", std::process::id()));
        let total = asset.size;
        let mut gate = ProgressGate::default();
        let progress = move |received: u64| {
            if gate.check(received, total).is_some() {
                let _ = update_stage(job_id, UpdateStage::Downloading { received, total });
            }
        };

        // 4. 流式下载到 .part 临时文件(可被 cancel_rx 立即中止)
        let download_res = {
            let net_fut = pin!(crate::http::run_async(fetch_to_file(
                download_url,
                part_path.clone(),
                total,
                progress,
            )));
            match select(net_fut, cancel_rx).await {
                Either::Left((res, _)) => res.unwrap_or_else(|err| Err(UpdateError::Network(err))),
                Either::Right(_) => {
                    // net_fut 离开作用域即 abort 底层 tokio 任务;等短暂句柄释放后清临时文件
                    remove_part_best_effort(&part_path);
                    return Outcome::Cancelled;
                }
            }
        };

        if let Err(err) = download_res {
            remove_part_best_effort(&part_path);
            return Outcome::Done(Err(err));
        }

        // 5. 重读磁盘文件做最终 SHA256 + 字节数校验
        if !update_stage(job_id, UpdateStage::Verifying) {
            remove_part_best_effort(&part_path);
            return Outcome::Cancelled;
        }
        let verified = sha256_file(&part_path);
        match verified {
            Ok((actual, size)) if size == asset.size && actual == expected_sha256 => {}
            Ok(_) => {
                remove_part_best_effort(&part_path);
                return Outcome::Done(Err(UpdateError::Integrity));
            }
            Err(err) => {
                remove_part_best_effort(&part_path);
                return Outcome::Done(Err(err));
            }
        }

        if !is_job_active(job_id) {
            remove_part_best_effort(&part_path);
            return Outcome::Cancelled;
        }

        // 6. 原子落位到最终缓存路径
        if final_path.exists() {
            let _ = fs::remove_file(&final_path);
        }
        if let Err(err) = fs::rename(&part_path, &final_path) {
            remove_part_best_effort(&part_path);
            return Outcome::Done(Err(UpdateError::Io(format!(
                "moving installer to {}: {err}",
                final_path.display()
            ))));
        }

        Outcome::Done(Ok((final_path, detect_install_mode())))
    });

    if let Outcome::Done(result) = outcome {
        finish_job(job_id, Some(release_for_finish), result);
    }
}

/// 删除 `.part` 临时文件:Windows 上刚 abort 的异步任务可能延迟几毫秒才释放文件句柄,做两次极短重试。
fn remove_part_best_effort(path: &Path) {
    for attempt in 0..3 {
        match fs::remove_file(path) {
            Ok(()) => return,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) if attempt < 2 => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => return,
        }
    }
}

/// 从官方 `SHA256SUMS.txt` 拉取并解析 `asset_name` 的 SHA256。必须跑在共享 tokio 运行时上。
async fn fetch_sha256_from_sums(url: String, asset_name: String) -> Result<String, UpdateError> {
    let client = crate::http::try_client()
        .map_err(|err| UpdateError::Network(err.without_url().to_string()))?;
    let mut response = mt_remote::timeout_on_shared_runtime(
        CONNECT_TIMEOUT,
        client.get(&url).header("User-Agent", "mini-term").send(),
    )
    .await
    .ok_or_else(|| UpdateError::Connect("timed out".into()))?
    .map_err(|err| UpdateError::Connect(err.without_url().to_string()))?;
    let status = response.status();
    if !status.is_success() {
        return Err(UpdateError::Http(status.as_u16()));
    }
    if response
        .content_length()
        .is_some_and(|len| len as usize > MAX_SHA256SUMS_BYTES)
    {
        return Err(UpdateError::TooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = mt_remote::timeout_on_shared_runtime(STALL_TIMEOUT, response.chunk())
        .await
        .ok_or(UpdateError::Stalled)?
        .map_err(|err| UpdateError::Network(err.without_url().to_string()))?
    {
        if bytes.len().saturating_add(chunk.len()) > MAX_SHA256SUMS_BYTES {
            return Err(UpdateError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    let text = String::from_utf8(bytes).map_err(|_| UpdateError::ChecksumUnavailable)?;
    parse_sha256sums(&text, &asset_name).ok_or(UpdateError::ChecksumUnavailable)
}

/// 流式下载安装包到 `path`。必须跑在共享 tokio 运行时上。
async fn fetch_to_file(
    url: String,
    path: PathBuf,
    expected: u64,
    mut progress: impl FnMut(u64) + Send,
) -> Result<(), UpdateError> {
    let client = crate::http::try_client()
        .map_err(|err| UpdateError::Network(err.without_url().to_string()))?;
    let mut response = mt_remote::timeout_on_shared_runtime(
        CONNECT_TIMEOUT,
        client.get(&url).header("User-Agent", "mini-term").send(),
    )
    .await
    .ok_or_else(|| UpdateError::Connect("timed out".into()))?
    // URL 可能含用户镜像的令牌:错误一律 without_url
    .map_err(|err| UpdateError::Connect(err.without_url().to_string()))?;
    let status = response.status();
    if !status.is_success() {
        return Err(UpdateError::Http(status.as_u16()));
    }
    if response.content_length().is_some_and(|len| len > expected) {
        return Err(UpdateError::TooLarge);
    }
    let mut file = File::create(&path)
        .map_err(|err| UpdateError::Io(format!("creating {}: {err}", path.display())))?;
    let mut received = 0u64;
    loop {
        let chunk = mt_remote::timeout_on_shared_runtime(STALL_TIMEOUT, response.chunk())
            .await
            .ok_or(UpdateError::Stalled)?
            .map_err(|err| UpdateError::Network(err.without_url().to_string()))?;
        let Some(chunk) = chunk else {
            break;
        };
        received += chunk.len() as u64;
        if received > expected {
            return Err(UpdateError::TooLarge);
        }
        file.write_all(&chunk)
            .map_err(|err| UpdateError::Io(format!("writing {}: {err}", path.display())))?;
        progress(received);
    }
    file.sync_all()
        .map_err(|err| UpdateError::Io(format!("flushing {}: {err}", path.display())))?;
    if received != expected {
        return Err(UpdateError::Network(format!(
            "incomplete download: {received} of {expected} bytes"
        )));
    }
    Ok(())
}

// ─── 启动安装 / 打开所在文件夹 ────────────────────────────────

/// 启动已下载校验好的安装包(按 `InstallMode` 分流)。
pub fn install_ready(version: &str, window: &mut Window, cx: &mut App) {
    let ready = {
        let state = lock(&service().state);
        match (state.release.as_ref(), &state.stage) {
            (Some(release), UpdateStage::Ready { path, mode })
                if compare_versions(&release.version, version).is_eq() =>
            {
                Some((release.clone(), path.clone(), *mode))
            }
            _ => None,
        }
    };
    let Some((release, path, mode)) = ready else {
        return;
    };
    if !path.is_file() {
        set_failed(
            release,
            UpdateError::Io(format!("installer missing: {}", path.display())),
        );
        return;
    }

    match mode {
        InstallMode::WindowsSilent => {
            // 先过统一关闭风险确认(活跃 AI 会话 / 未保存文档),确认后落盘并拉起静默安装器再退出。
            // 若安装器拉起失败返回 false,保持应用打开并就地展示错误。
            crate::title_bar::confirm_and_close_with(
                move |_window, _cx| match spawn_windows_silent_installer(&path) {
                    Ok(()) => true,
                    Err(err) => {
                        set_failed(release, UpdateError::Launch(err));
                        false
                    }
                },
                window,
                cx,
            );
        }
        InstallMode::WindowsInteractive
        | InstallMode::OpenInstaller
        | InstallMode::RevealPackage => {
            spawn_external_installer(release, path, false, cx);
        }
    }
}

/// 在文件管理器中定位已下载好的安装包(丢后台,失败就地报错)。
pub fn reveal_downloaded(version: &str, cx: &mut App) {
    let info = {
        let state = lock(&service().state);
        match (state.release.as_ref(), &state.stage) {
            (Some(release), UpdateStage::Ready { path, .. })
                if compare_versions(&release.version, version).is_eq() =>
            {
                Some((release.clone(), path.clone()))
            }
            _ => None,
        }
    };
    let Some((release, path)) = info else {
        return;
    };
    cx.background_executor()
        .spawn(async move {
            if let Err(err) = crate::fs_ops::reveal_in_file_manager(&path) {
                set_failed(release, UpdateError::Launch(err.to_string()));
            }
        })
        .detach();
}

fn spawn_windows_silent_installer(path: &Path) -> Result<(), String> {
    Command::new(path)
        .args(["/S", "/LAUNCH"])
        .spawn()
        .map(|_| ())
        .map_err(|err| err.to_string())
}

fn spawn_external_installer(release: ReleaseInfo, path: PathBuf, reveal_only: bool, cx: &mut App) {
    cx.background_executor()
        .spawn(async move {
            let result: Result<(), String> = if reveal_only {
                crate::fs_ops::reveal_in_file_manager(&path).map_err(|err| err.to_string())
            } else {
                open_installer_blocking(&path)
            };
            if let Err(err) = result {
                set_failed(release, UpdateError::Launch(err));
            }
        })
        .detach();
}

fn open_installer_blocking(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        Command::new(path)
            .spawn()
            .map(|_| ())
            .map_err(|err| err.to_string())
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|err| err.to_string())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        mt_project::editor::open_path_with_default_app(path).map_err(|err| format!("{err:#}"))
    }
}

// ─── 文案描述 ────────────────────────────────────────────────

/// 失败原因的本地化文案。
pub fn describe_error(error: &UpdateError) -> String {
    match error {
        UpdateError::UnsupportedPlatform => t("app", "update.errUnsupported").to_string(),
        UpdateError::AssetMissing => t("app", "update.errAssetMissing").to_string(),
        UpdateError::ChecksumUnavailable => t("app", "update.errChecksumUnavailable").to_string(),
        UpdateError::Template => t("settings", "extensions.errTemplate").to_string(),
        UpdateError::Connect(detail) => {
            format!("{}: {detail}", t("settings", "extensions.errConnect"))
        }
        UpdateError::Http(status) => tr!("settings", "extensions.errHttp", status = status),
        UpdateError::Stalled => tr!(
            "settings",
            "extensions.errStalled",
            secs = STALL_TIMEOUT.as_secs()
        ),
        UpdateError::TooLarge => t("app", "update.errTooLarge").to_string(),
        UpdateError::Integrity => t("app", "update.errIntegrity").to_string(),
        UpdateError::Io(detail) => format!("{}: {detail}", t("settings", "extensions.errIo")),
        UpdateError::Network(detail) => {
            format!("{}: {detail}", t("settings", "extensions.errNetwork"))
        }
        UpdateError::Launch(detail) => {
            tr!("app", "update.errLaunch", detail = detail)
        }
    }
}

/// 按安装模式返回「就绪」状态下的主按钮文案。
pub fn ready_action_label(mode: InstallMode) -> &'static str {
    match mode {
        InstallMode::WindowsSilent => t("app", "update.restartAndInstall"),
        InstallMode::WindowsInteractive => t("app", "update.runInstaller"),
        InstallMode::OpenInstaller | InstallMode::RevealPackage => t("app", "update.openInstaller"),
    }
}

/// 按安装模式返回「就绪」状态下的绿色提示说明。
pub fn ready_hint(mode: InstallMode) -> &'static str {
    match mode {
        InstallMode::WindowsSilent => t("app", "update.readySilentHint"),
        InstallMode::WindowsInteractive => t("app", "update.readyInteractiveHint"),
        InstallMode::OpenInstaller => t("app", "update.readyMacHint"),
        InstallMode::RevealPackage => t("app", "update.readyLinuxHint"),
    }
}

// ─── GPUI 接线(事件泵与启动清理) ─────────────────────────────

/// 视图观察的实体:下载进度 / 就绪 / 失败变化时 `notify` 它(Workspace 与 SettingsView 订阅)。
pub struct UpdaterHub;

struct GlobalHub(Entity<UpdaterHub>);
impl Global for GlobalHub {}

pub fn hub(cx: &App) -> Option<Entity<UpdaterHub>> {
    cx.try_global::<GlobalHub>().map(|global| global.0.clone())
}

/// 启动接线:同步下载源模板、起事件泵、延迟清理 `updates/` 里旧版本残留安装包。
pub fn init(cx: &mut App) {
    let template = AppStore::global(cx)
        .read(cx)
        .config()
        .extensions_download_url
        .clone();
    set_download_template(template);

    let hub = cx.new(|_| UpdaterHub);
    cx.set_global(GlobalHub(hub.clone()));
    let (sender, mut receiver) = mpsc::unbounded::<ServiceEvent>();
    *lock(&service().events) = Some(sender);

    cx.spawn(async move |cx| {
        while let Some(first) = receiver.next().await {
            let mut batch = vec![first];
            while let Ok(more) = receiver.try_recv() {
                batch.push(more);
            }
            cx.update(|cx| dispatch(batch, &hub, cx));
        }
    })
    .detach();

    // 延迟清理旧版本安装包,避免与刚完成静默升级尚未退净的 setup.exe 撞句柄
    cx.background_executor()
        .spawn(async {
            std::thread::sleep(STARTUP_CLEANUP_DELAY);
            if let Ok(root) = updates_dir() {
                cleanup_stale_updates_in(&root, env!("CARGO_PKG_VERSION"));
            }
        })
        .detach();
}

fn dispatch(batch: Vec<ServiceEvent>, hub: &Entity<UpdaterHub>, cx: &mut App) {
    let mut changed = false;
    let mut ready: Option<ReleaseInfo> = None;
    let mut failed: Option<(ReleaseInfo, UpdateError)> = None;
    for event in batch {
        match event {
            ServiceEvent::Changed => changed = true,
            ServiceEvent::Ready(release) => {
                failed = None;
                ready = Some(release);
            }
            ServiceEvent::Failed(release, error) => {
                ready = None;
                failed = Some((release, error));
            }
        }
    }
    if changed {
        hub.update(cx, |_, cx| cx.notify());
    }
    // 弹窗或设置页已经开着时结果就地可见,不再在遮罩底下推看不见的 toast
    let ui_visible = is_open(kind::UPDATE_NOTES) || is_open(kind::SETTINGS);
    if !ui_visible {
        if let Some(release) = ready {
            crate::toast::push_update_toast(
                UPDATE_TOAST_KEY,
                crate::notify::ToastKind::Info,
                t("app", "update.toastReadyTitle").to_string(),
                tr!(
                    "app",
                    "update.toastReady",
                    version = release.version.as_str()
                ),
                cx,
            );
        } else if let Some((release, error)) = failed {
            crate::toast::push_update_toast(
                UPDATE_TOAST_KEY,
                crate::notify::ToastKind::Error,
                t("app", "update.toastFailedTitle").to_string(),
                tr!(
                    "app",
                    "update.toastFailed",
                    version = release.version.as_str(),
                    reason = describe_error(&error)
                ),
                cx,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_release(tag: &str, assets: Vec<ReleaseAsset>) -> ReleaseInfo {
        ReleaseInfo {
            version: tag.to_string(),
            url: format!("https://github.com/dreamlonglll/mini-term/releases/tag/{tag}"),
            published_at: "2026-12-02T00:00:00Z".to_string(),
            prerelease: crate::update_check::is_prerelease(tag),
            body: String::new(),
            assets,
        }
    }

    fn sample_asset(name: &str, size: u64) -> ReleaseAsset {
        ReleaseAsset {
            name: name.to_string(),
            size,
            download_url: format!(
                "https://github.com/dreamlonglll/mini-term/releases/download/v1.15.0/{name}"
            ),
            sha256: None,
        }
    }

    #[test]
    fn 平台安装包文件名与_release_流水线一致() {
        assert_eq!(
            expected_asset_name("v1.14.13", UpdateTarget::WindowsX64),
            "Mini-Term_1.14.13_x64-setup.exe"
        );
        assert_eq!(
            expected_asset_name("v1.14.13", UpdateTarget::MacosArm64),
            "Mini-Term_1.14.13_aarch64.dmg"
        );
        assert_eq!(
            expected_asset_name("v1.14.13", UpdateTarget::MacosX64),
            "Mini-Term_1.14.13_x64.dmg"
        );
        assert_eq!(
            expected_asset_name("v1.14.13", UpdateTarget::LinuxDebX64),
            "Mini-Term_1.14.13_amd64.deb"
        );
        assert_eq!(
            expected_asset_name("v1.14.13", UpdateTarget::LinuxTarX64),
            "Mini-Term_1.14.13_amd64.tar.gz"
        );
        // 预发布版:deb 文件名把 `-` 换成 `~`,其余保持 `-`
        assert_eq!(
            expected_asset_name("v1.15.0-beta.2", UpdateTarget::LinuxDebX64),
            "Mini-Term_1.15.0~beta.2_amd64.deb"
        );
        assert_eq!(
            expected_asset_name("v1.15.0-beta.2", UpdateTarget::WindowsX64),
            "Mini-Term_1.15.0-beta.2_x64-setup.exe"
        );
    }

    #[test]
    fn 按平台精确挑选发布资产() {
        let release = sample_release(
            "v1.15.0",
            vec![
                sample_asset("Mini-Term_1.15.0_x64-setup.exe", 20_000_000),
                sample_asset("Mini-Term_1.15.0_aarch64.dmg", 30_000_000),
                sample_asset("Mini-Term_1.15.0_x64-pdb.zip", 70_000_000),
            ],
        );
        assert_eq!(
            select_asset(&release, UpdateTarget::WindowsX64)
                .unwrap()
                .name,
            "Mini-Term_1.15.0_x64-setup.exe"
        );
        assert_eq!(
            select_asset(&release, UpdateTarget::MacosArm64)
                .unwrap()
                .name,
            "Mini-Term_1.15.0_aarch64.dmg"
        );
        assert_eq!(select_asset(&release, UpdateTarget::MacosX64), None);
    }

    #[test]
    fn 解析_sha256sums_文本格式() {
        let h1 = "0123456789abcdef".repeat(4);
        let h2 = "FEDCBA9876543210".repeat(4);
        let text = format!(
            "# comment\n\n{h1}  Mini-Term_1.15.0_x64-setup.exe\n{h2} *./Mini-Term_1.15.0_aarch64.dmg\nbadhash  foo.exe\n"
        );
        assert_eq!(
            parse_sha256sums(&text, "Mini-Term_1.15.0_x64-setup.exe").as_deref(),
            Some(h1.as_str())
        );
        assert_eq!(
            parse_sha256sums(&text, "Mini-Term_1.15.0_aarch64.dmg").as_deref(),
            Some(h2.to_ascii_lowercase().as_str())
        );
        assert_eq!(parse_sha256sums(&text, "foo.exe"), None);
        assert_eq!(parse_sha256sums(&text, "missing.exe"), None);
    }

    #[test]
    fn 下载地址复用镜像模板或直连官方() {
        let asset = sample_asset("Mini-Term_1.15.0_x64-setup.exe", 100);
        assert_eq!(
            resolve_installer_url(None, "v1.15.0", &asset).unwrap(),
            asset.download_url
        );
        assert_eq!(
            resolve_installer_url(Some("   "), "v1.15.0", &asset).unwrap(),
            asset.download_url
        );
        assert_eq!(
            resolve_installer_url(
                Some("https://mirror.example/gh/{tag}/{asset}"),
                "v1.15.0",
                &asset
            )
            .unwrap(),
            "https://mirror.example/gh/v1.15.0/Mini-Term_1.15.0_x64-setup.exe"
        );
        assert_eq!(
            resolve_installer_url(Some("ftp://bad/{asset}"), "v1.15.0", &asset),
            Err(UpdateError::Template)
        );
    }

    #[test]
    fn windows_安装模式只在正式装机目录启用静默升级() {
        // 正式装机目录匹配(大小写、斜杠、`\\?\` 前缀、尾斜杠均不敏感)
        assert_eq!(
            classify_windows_install_mode(
                false,
                Some(Path::new(r"\\?\C:\Users\Alice\AppData\Local\Mini-Term")),
                Some(Path::new(r"c:\users\alice\appdata\local\mini-term\")),
            ),
            InstallMode::WindowsSilent
        );
        // 设了 MT_APP_DATA_DIR(dev 隔离实例):强制降级为交互向导
        assert_eq!(
            classify_windows_install_mode(
                true,
                Some(Path::new(r"C:\Users\Alice\AppData\Local\Mini-Term")),
                Some(Path::new(r"C:\Users\Alice\AppData\Local\Mini-Term")),
            ),
            InstallMode::WindowsInteractive
        );
        // 运行于 target\debug 或便携解压目录:强制交互向导
        assert_eq!(
            classify_windows_install_mode(
                false,
                Some(Path::new(r"D:\Git\mini-term\target\debug")),
                Some(Path::new(r"C:\Users\Alice\AppData\Local\Mini-Term")),
            ),
            InstallMode::WindowsInteractive
        );
        // 未在注册表找到安装记录:交互向导
        assert_eq!(
            classify_windows_install_mode(false, Some(Path::new(r"D:\Portable\Mini-Term")), None,),
            InstallMode::WindowsInteractive
        );
    }

    #[test]
    fn linux_按安装目录区分_deb_与_tar() {
        assert_eq!(
            classify_linux_target(Some(Path::new("/usr/lib/mini-term/mini-term"))),
            UpdateTarget::LinuxDebX64
        );
        assert_eq!(
            classify_linux_target(Some(Path::new("/home/user/mini-term/mini-term"))),
            UpdateTarget::LinuxTarX64
        );
        assert_eq!(classify_linux_target(None), UpdateTarget::LinuxTarX64);
    }

    #[test]
    fn 缓存路径防穿越与旧版清理() {
        let base = std::env::temp_dir().join(format!("mt-updater-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("v1.14.12")).unwrap();
        fs::create_dir_all(base.join("v1.14.13")).unwrap();
        fs::create_dir_all(base.join("v1.14.14")).unwrap();
        fs::write(base.join("v1.14.12").join("old.exe"), b"old").unwrap();
        fs::write(base.join("v1.14.13").join("cur.exe"), b"cur").unwrap();
        fs::write(base.join("v1.14.14").join("new.exe"), b"new").unwrap();
        fs::write(base.join(".part-1-0"), b"partial").unwrap();

        cleanup_stale_updates_in(&base, "1.14.13");
        assert!(!base.join("v1.14.12").exists(), "更旧版本目录应清理");
        assert!(!base.join("v1.14.13").exists(), "当前版本目录应清理");
        assert!(!base.join(".part-1-0").exists(), "残留临时文件应清理");
        assert!(base.join("v1.14.14").exists(), "尚未安装的更新版缓存应保留");

        assert!(cached_installer_path(&base, "../evil", "a.exe").is_ok());
        assert_eq!(
            cached_installer_path(&base, "../evil", "a.exe").unwrap(),
            base.join("..evil").join("a.exe"),
            "斜杠被清洗掉,绝不会逃出 updates 目录"
        );
        assert!(cached_installer_path(&base, "v1.15.0", "../a.exe").is_err());
        assert!(cached_installer_path(&base, "..", "a.exe").is_err());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn 流式下载与_sha256_校验端到端() {
        use std::io::{Read as _, Write as _};

        let body = b"mini-term-installer-payload-bytes";
        let expected_hash = {
            let digest = ring::digest::digest(&ring::digest::SHA256, body);
            digest
                .as_ref()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let url = format!("http://{}/setup.exe", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let mut resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .into_bytes();
                resp.extend_from_slice(body);
                let _ = stream.write_all(&resp);
            }
        });

        let part = std::env::temp_dir().join(format!("mt-updater-e2e-{}.part", std::process::id()));
        let _ = fs::remove_file(&part);
        futures::executor::block_on(crate::http::run_async(fetch_to_file(
            url,
            part.clone(),
            body.len() as u64,
            |_| {},
        )))
        .expect("共享运行时调用应成功")
        .expect("下载应成功");

        let (actual_hash, size) = sha256_file(&part).unwrap();
        assert_eq!(size, body.len() as u64);
        assert_eq!(actual_hash, expected_hash);

        let _ = fs::remove_file(&part);
        server.join().unwrap();
    }

    #[test]
    fn 官方_sha256sums_回退拉取与缺项拒绝() {
        use std::io::{Read as _, Write as _};

        let expected = "ab".repeat(32);
        let body = format!("{expected}  Mini-Term_1.15.0_x64-setup.exe\n");
        let serve = |status: &'static str, payload: String| {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
            let url = format!("http://{}/SHA256SUMS.txt", listener.local_addr().unwrap());
            let handle = std::thread::spawn(move || {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut buf = [0u8; 1024];
                    let _ = stream.read(&mut buf);
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
            });
            (url, handle)
        };

        let (url, h1) = serve("200 OK", body.clone());
        let got = futures::executor::block_on(crate::http::run_async(fetch_sha256_from_sums(
            url,
            "Mini-Term_1.15.0_x64-setup.exe".into(),
        )))
        .expect("共享运行时调用应成功")
        .expect("应解析出对应 SHA256");
        assert_eq!(got, expected);
        h1.join().unwrap();

        let (url, h2) = serve("200 OK", body);
        let err = futures::executor::block_on(crate::http::run_async(fetch_sha256_from_sums(
            url,
            "Mini-Term_1.15.0_aarch64.dmg".into(),
        )))
        .expect("共享运行时调用应成功")
        .unwrap_err();
        assert_eq!(err, UpdateError::ChecksumUnavailable);
        h2.join().unwrap();

        let (url, h3) = serve("404 Not Found", String::new());
        let err = futures::executor::block_on(crate::http::run_async(fetch_sha256_from_sums(
            url,
            "Mini-Term_1.15.0_x64-setup.exe".into(),
        )))
        .expect("共享运行时调用应成功")
        .unwrap_err();
        assert_eq!(err, UpdateError::Http(404));
        h3.join().unwrap();
    }

    #[test]
    fn 安装模式文案覆盖全部平台变体() {
        for mode in [
            InstallMode::WindowsSilent,
            InstallMode::WindowsInteractive,
            InstallMode::OpenInstaller,
            InstallMode::RevealPackage,
        ] {
            assert!(!ready_action_label(mode).is_empty());
            assert!(!ready_hint(mode).is_empty());
        }
    }
}
