//! 结构化 Agent CLI 的非 PTY 子进程传输层（JSONL over stdio）。
//!
//! 关键防坑措施（来自本机 Codex / Claude Spike 实测）：
//! 1. **强制移除宿主终端的 `MINITERM_PTY_ID` 与 `MINITERM_SSH_FEED`**：mini-term 自己从
//!    mini-term 终端里启动时，进程环境里带着宿主那个 pane 的这两个变量。Codex `app-server` 与
//!    Claude `stream-json` 都会照常触发用户全局注册的 hooks（含 `miniterm-hook`），前者不移除会把
//!    GUI 会话事件串入那个终端；后者不移除，GUI 会话里 AI 调 `mt-ssh-cli` 的命令会被抄送到宿主
//!    实例那个终端的 SSH 交互浮层上。GUI 会话自己的抄送地址由驱动经 `extra_env` 另行注入
//!    （见 `crate::ssh_activity` 模块注释）。
//! 2. **Windows 按 `PATH` 顺序解析，与终端一致**：PATH 上可能同时存在 npm shim（`codex.ps1` /
//!    `codex.cmd`）与原生安装版（`codex.exe`）；`CreateProcessW` 不能直接运行 `.ps1`，故只认
//!    `.exe` / `.bat` / `.cmd`，第一个命中的目录胜出（目录内 `.exe` 优先），`.cmd`/`.bat` 经
//!    `cmd.exe /d /s /c` 拉起。不跨目录抢 `.exe`：那会让桌面版附带的旧 `codex.exe` 压住用户
//!    升级过的 npm 版。
//! 3. **Windows 无黑窗 + Job Object 防孤儿**：设置 `CREATE_NO_WINDOW` 避免闪烁控制台窗，
//!    并把子进程加入 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` 作业对象，宿主崩溃也不留僵尸进程。
//! 4. **严格 `\n` 帧定界**：拒绝把 Unicode 行分隔符当消息边界，单行上限 32 MiB 防异常 OOM。
//! 5. **与终端同一份基础环境**（[`mt_pty::terminal_base_env`]）：Windows 上终端 pane 由
//!    portable-pty 叠上注册表的最新系统 / 用户环境，子进程若只继承宿主进程环境就会两边不一致。
//!    实测：mini-term 从 Git Bash 启动时 PATH 里 `Git\mingw64\bin` 排在 `Git\cmd` 前，Claude Code
//!    由那份 `git.exe` 推不出 `bash.exe`，hook 改用 PowerShell 跑、`PreToolUse` 失败把工具调用全拦了，
//!    同机终端里的 claude 却正常。可执行文件也在这份 PATH 里找。

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use mt_app_core::agent_session::AgentDriverKind;
use parking_lot::Mutex;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use super::manager::DriverBinaryConfig;

/// 单条 JSONL 消息字节上限（32 MiB）。
pub const MAX_LINE_BYTES: usize = 32 * 1024 * 1024;
/// stderr 环形日志缓存保留的最近行数。
const STDERR_RING_CAP: usize = 200;

/// 已解析的目标可执行程序。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedProgram {
    /// 直接可执行的二进制文件（Windows `.exe` 或 Unix 可执行文件）。
    Direct(PathBuf),
    /// Windows `.cmd` / `.bat` 包装脚本（经 `cmd.exe /d /s /c` 拉起）。
    #[cfg_attr(not(windows), allow(dead_code))]
    WindowsBatch(PathBuf),
}

/// 解析目标 CLI 的实际可执行路径（按本进程的 `PATH` 查找）。
///
/// 优先级：`override_path`（显式配置/测试替身） → `PATH` 顺序里第一个可运行的（Windows 目录内
/// `.exe` → `.bat` → `.cmd`） → 固定安装位置 → 原名兜底。
pub fn resolve_executable(program: &str, override_path: Option<&Path>) -> ResolvedProgram {
    resolve_executable_in(program, override_path, std::env::var_os("PATH").as_deref())
}

/// 在给定 `PATH` 与固定安装位置里探测目标 CLI 是否存在；找不到返回 `None`。
///
/// 与 [`resolve_executable_in`] 共用同一套查找规则，区别只在两点：
/// - 显式 `override_path` 必须真实落盘（`is_file()`）才算可用；
/// - 找不到时返回 `None`，不回落裸程序名。
pub(crate) fn find_executable_in(
    program: &str,
    override_path: Option<&Path>,
    path_var: Option<&OsStr>,
) -> Option<ResolvedProgram> {
    if let Some(p) = override_path
        && !p.as_os_str().is_empty()
    {
        return p.is_file().then(|| classify_path(p.to_path_buf()));
    }

    let direct = Path::new(program);
    if direct.components().count() > 1 {
        return direct
            .is_file()
            .then(|| classify_path(direct.to_path_buf()));
    }

    #[cfg(windows)]
    {
        if let Some(found) = path_var.and_then(|p| search_windows_path(program, p)) {
            return Some(found);
        }
        // 常见用户本地目录补充探测（部分环境启动 PATH 尚未刷新）
        if let Some(home) = dirs::home_dir() {
            let local_bin = home
                .join(".local")
                .join("bin")
                .join(format!("{program}.exe"));
            if local_bin.is_file() {
                return Some(ResolvedProgram::Direct(local_bin));
            }
        }
        if program.eq_ignore_ascii_case("codex")
            && let Some(local_app) = dirs::data_local_dir()
        {
            let candidate = local_app
                .join("Programs")
                .join("OpenAI")
                .join("Codex")
                .join("bin")
                .join("codex.exe");
            if candidate.is_file() {
                return Some(ResolvedProgram::Direct(candidate));
            }
        }
        if program.eq_ignore_ascii_case("agy")
            && let Some(local_app) = dirs::data_local_dir()
        {
            let candidate = local_app.join("agy").join("bin").join("agy.exe");
            if candidate.is_file() {
                return Some(ResolvedProgram::Direct(candidate));
            }
        }
        // pi 的托管安装（`~/.pi/agent/bin/pi.cmd`，包一层 `node pi-launcher.js`）
        if program.eq_ignore_ascii_case("pi")
            && let Some(candidate) = pi_managed_bin("pi.cmd")
        {
            return Some(ResolvedProgram::WindowsBatch(candidate));
        }
    }

    #[cfg(not(windows))]
    {
        if let Some(path_var) = path_var {
            for dir in std::env::split_paths(path_var) {
                let candidate = dir.join(program);
                if candidate.is_file() {
                    return Some(ResolvedProgram::Direct(candidate));
                }
            }
        }
        if let Some(home) = dirs::home_dir() {
            let local_bin = home.join(".local").join("bin").join(program);
            if local_bin.is_file() {
                return Some(ResolvedProgram::Direct(local_bin));
            }
        }
        if program == "pi"
            && let Some(candidate) = pi_managed_bin("pi")
        {
            return Some(ResolvedProgram::Direct(candidate));
        }
    }

    None
}

/// pi 托管安装的启动脚本：设了 `PI_CODING_AGENT_DIR` 时先看它下面的 `bin/`，再看默认的
/// `~/.pi/agent/bin/`（把 agent 目录挪到别处的用户，启动器通常还装在默认位置）。
fn pi_managed_bin(file_name: &str) -> Option<PathBuf> {
    let custom = std::env::var_os("PI_CODING_AGENT_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let default = dirs::home_dir().map(|h| h.join(".pi").join("agent"));
    custom
        .into_iter()
        .chain(default)
        .map(|dir| dir.join("bin").join(file_name))
        .find(|candidate| candidate.is_file())
}

/// 同 [`resolve_executable`]，但在给定的 `PATH` 里查找（子进程实际拿到的那份）。
fn resolve_executable_in(
    program: &str,
    override_path: Option<&Path>,
    path_var: Option<&OsStr>,
) -> ResolvedProgram {
    if let Some(p) = override_path
        && !p.as_os_str().is_empty()
    {
        return classify_path(p.to_path_buf());
    }
    find_executable_in(program, None, path_var)
        .unwrap_or_else(|| ResolvedProgram::Direct(PathBuf::from(program)))
}

fn driver_override_path(driver: AgentDriverKind, binaries: &DriverBinaryConfig) -> Option<&Path> {
    match driver {
        AgentDriverKind::ClaudeStream => binaries.claude_path.as_deref(),
        AgentDriverKind::CodexAppServer => binaries.codex_path.as_deref(),
        AgentDriverKind::AgyAcp => binaries.agy_path.as_deref(),
        AgentDriverKind::PiRpc => binaries.pi_path.as_deref(),
    }
}

/// 在给定 `PATH` 下按展示顺序探测可用的 GUI 驱动列表。
pub fn probe_available_drivers_in(
    binaries: &DriverBinaryConfig,
    path_var: Option<&OsStr>,
) -> Vec<AgentDriverKind> {
    AgentDriverKind::ALL
        .into_iter()
        .filter(|&driver| {
            find_executable_in(
                driver.cli_program(),
                driver_override_path(driver, binaries),
                path_var,
            )
            .is_some()
        })
        .collect()
}

/// 按与真启动一致的终端基础环境（`mt_pty::terminal_base_env`）探测本机可用的 GUI 驱动列表。
///
/// 含注册表读取与目录 stat，应在后台线程调用，不要阻塞 UI 线程。
pub fn probe_available_drivers(binaries: &DriverBinaryConfig) -> Vec<AgentDriverKind> {
    let base_env = mt_pty::terminal_base_env();
    let base_path = env_lookup(&base_env, "PATH").map(OsString::from);
    probe_available_drivers_in(
        binaries,
        base_path.as_deref().or(std::env::var_os("PATH").as_deref()),
    )
}

fn classify_path(path: PathBuf) -> ResolvedProgram {
    #[cfg(windows)]
    {
        if let Some(ext) = path.extension().and_then(|e| e.to_str())
            && (ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
        {
            return ResolvedProgram::WindowsBatch(path);
        }
    }
    ResolvedProgram::Direct(path)
}

/// 按 `PATH` 顺序找，第一个有可运行文件的目录胜出，目录内按 `PATHEXT` 的默认次序
/// `.exe` → `.bat` → `.cmd`——与终端里敲命令时 cmd.exe 的解析一致。`.ps1` 与无扩展名的
/// npm shim 跳过（`CreateProcessW` 拉不起来）。
///
/// 不能「全 PATH 先找 `.exe`」：Codex 桌面版自带一份 `codex.exe`（用户 PATH），会压住
/// npm 全局装的 `codex.cmd`（系统 PATH，排在前面）。用户升级了 npm 版，终端里是新版，
/// GUI 会话却一直跑桌面版附带的旧版（本机实测 0.177.3 对 0.145.0）。
#[cfg(windows)]
fn search_windows_path(program: &str, path_var: &OsStr) -> Option<ResolvedProgram> {
    let has_ext = Path::new(program).extension().is_some();
    std::env::split_paths(path_var).find_map(|dir| {
        if has_ext {
            let p = dir.join(program);
            return p.is_file().then(|| classify_path(p));
        }
        ["exe", "bat", "cmd"]
            .iter()
            .map(|ext| dir.join(format!("{program}.{ext}")))
            .find(|p| p.is_file())
            .map(classify_path)
    })
}

/// Windows 作业对象 RAII 守卫：Drop 时关闭句柄，内核自动终止作业内全部子进程。
#[cfg(windows)]
struct WinJobGuard(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
unsafe impl Send for WinJobGuard {}
#[cfg(windows)]
unsafe impl Sync for WinJobGuard {}

#[cfg(windows)]
impl Drop for WinJobGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[cfg(windows)]
fn attach_kill_on_close_job(pid: u32) -> Option<WinJobGuard> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE};

    unsafe {
        let job = CreateJobObjectW(None, None).ok()?;
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
        .is_err()
        {
            let _ = CloseHandle(job);
            return None;
        }
        let proc_handle = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid).ok();
        let Some(proc_handle) = proc_handle else {
            let _ = CloseHandle(job);
            return None;
        };
        let assigned = AssignProcessToJobObject(job, proc_handle).is_ok();
        let _ = CloseHandle(proc_handle);
        if !assigned {
            let _ = CloseHandle(job);
            return None;
        }
        Some(WinJobGuard(job))
    }
}

/// 托管的非 PTY 子进程句柄，将 `stdin`、`stdout`、`stderr` 与进程生命周期拆开便于读写并发。
pub struct SpawnedTransport {
    pub stdin: ChildStdin,
    pub stdout: BufReader<ChildStdout>,
    pub child: ManagedChildHandle,
}

pub struct ManagedChildHandle {
    child: Child,
    stderr_ring: Arc<Mutex<VecDeque<String>>>,
    #[cfg(windows)]
    _job: Option<WinJobGuard>,
}

impl ManagedChildHandle {
    pub fn stderr_tail(&self, max_lines: usize) -> Option<String> {
        let ring = self.stderr_ring.lock();
        if ring.is_empty() {
            return None;
        }
        let skip = ring.len().saturating_sub(max_lines);
        let joined = ring
            .iter()
            .skip(skip)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        if joined.trim().is_empty() {
            None
        } else {
            Some(joined)
        }
    }

    /// 等待子进程退出；超时后强制终止。
    pub async fn wait_or_kill(&mut self, grace: Duration) -> Option<i32> {
        match tokio::time::timeout(grace, self.child.wait()).await {
            Ok(Ok(status)) => status.code(),
            Ok(Err(_)) => None,
            Err(_) => {
                let _ = self.child.kill().await;
                self.child.wait().await.ok().and_then(|s| s.code())
            }
        }
    }

    pub async fn wait(&mut self) -> Option<i32> {
        self.child.wait().await.ok().and_then(|s| s.code())
    }

    pub async fn kill(&mut self) {
        let _ = self.child.kill().await;
    }
}

/// 在环境变量表里按名字找值（Windows 环境变量名不分大小写，`Path` / `PATH` 都认）。
pub(crate) fn env_lookup<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
    env.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
}

/// 宿主终端注给本进程、绝不能再传给 GUI 会话子进程的变量（见模块注释第 1 条）。
const HOST_PANE_ENV: [&str; 2] = ["MINITERM_PTY_ID", mt_app_core::ssh_activity::wire::FEED_ENV];

fn is_host_pane_env(key: &str) -> bool {
    HOST_PANE_ENV
        .iter()
        .any(|name| key.eq_ignore_ascii_case(name))
}

/// 子进程要覆盖上的基础环境：剔除 [`HOST_PANE_ENV`]——基础环境取自本进程，mini-term 自己
/// 从 mini-term 终端里启动时会带着它们，原样覆盖回去就等于又继承了。
fn base_env_overrides(base: Vec<(String, String)>) -> impl Iterator<Item = (String, String)> {
    base.into_iter().filter(|(k, _)| !is_host_pane_env(k))
}

/// 拉起结构化协议子进程（非 PTY）。
pub fn spawn_stdio_process(
    program: &str,
    args: &[String],
    cwd: &Path,
    override_path: Option<&Path>,
    extra_env: &[(&str, &str)],
) -> Result<SpawnedTransport> {
    // 与终端 pane 同一份基础环境（Windows 上叠了注册表的最新系统 / 用户环境），
    // 可执行文件也在这份 PATH 里找
    let base_env = mt_pty::terminal_base_env();
    let base_path = env_lookup(&base_env, "PATH").map(OsString::from);
    let resolved = resolve_executable_in(
        program,
        override_path,
        base_path.as_deref().or(std::env::var_os("PATH").as_deref()),
    );
    let mut cmd = match &resolved {
        ResolvedProgram::Direct(path) => {
            let mut c = Command::new(path);
            c.args(args);
            c
        }
        ResolvedProgram::WindowsBatch(batch) => {
            let mut c = Command::new("cmd.exe");
            c.arg("/d").arg("/s").arg("/c").arg(batch).args(args);
            c
        }
    };

    cmd.envs(base_env_overrides(base_env));
    cmd.current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // 严禁把宿主终端的 MINITERM_PTY_ID / MINITERM_SSH_FEED 继承给 GUI Session 子进程
    for name in HOST_PANE_ENV {
        cmd.env_remove(name);
    }

    // 驱动自己要注入的（含 GUI 会话自己的抄送地址）在剔除之后叠上
    for (k, v) in extra_env {
        cmd.env(k, v);
    }

    #[cfg(windows)]
    {
        // CREATE_NO_WINDOW: 防止在 GUI 子系统下弹出黑色控制台窗口
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn().with_context(|| {
        format!(
            "无法启动 {program}（解析路径: {resolved:?}，工作目录: {}）",
            cwd.display()
        )
    })?;

    #[cfg(windows)]
    let _job = child.id().and_then(attach_kill_on_close_job);

    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow!("子进程 stdin 句柄缺失"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("子进程 stdout 句柄缺失"))?;
    let stderr = child.stderr.take();

    let stderr_ring = Arc::new(Mutex::new(VecDeque::with_capacity(STDERR_RING_CAP)));
    if let Some(err_stream) = stderr {
        let ring = Arc::clone(&stderr_ring);
        let prog_name = program.to_string();
        tokio::spawn(async move {
            let mut reader = BufReader::new(err_stream);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let line = String::from_utf8_lossy(&buf)
                            .trim_end_matches(['\r', '\n'])
                            .to_string();
                        if !line.is_empty() {
                            tracing::debug!(target: "mt_service::agent_stderr", program = %prog_name, "{line}");
                            let mut guard = ring.lock();
                            if guard.len() >= STDERR_RING_CAP {
                                guard.pop_front();
                            }
                            guard.push_back(line);
                        }
                    }
                }
            }
        });
    }

    Ok(SpawnedTransport {
        stdin,
        stdout: BufReader::with_capacity(64 * 1024, stdout),
        child: ManagedChildHandle {
            child,
            stderr_ring,
            #[cfg(windows)]
            _job,
        },
    })
}

/// 严格按 `\n` 读取一行 JSONL（剥离可选 `\r`），超过上限返回错误。
pub async fn read_jsonl_line(
    reader: &mut BufReader<ChildStdout>,
    buf: &mut Vec<u8>,
) -> Result<Option<String>> {
    buf.clear();
    let n = reader.read_until(b'\n', buf).await?;
    if n == 0 {
        return Ok(None);
    }
    if buf.len() > MAX_LINE_BYTES {
        bail!("JSONL 单行超过上限 ({} bytes)", buf.len());
    }
    while matches!(buf.last(), Some(b'\n' | b'\r')) {
        buf.pop();
    }
    Ok(Some(String::from_utf8_lossy(buf).into_owned()))
}

/// 写入一行 JSON 并立刻 flush。
pub async fn write_jsonl_line(stdin: &mut ChildStdin, payload: &serde_json::Value) -> Result<()> {
    let mut bytes = serde_json::to_vec(payload)?;
    bytes.push(b'\n');
    stdin.write_all(&bytes).await?;
    stdin.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn override_path_is_honored_directly() {
        let p = Path::new("/custom/bin/claude");
        let resolved = resolve_executable("claude", Some(p));
        assert_eq!(resolved, ResolvedProgram::Direct(p.to_path_buf()));
    }

    #[cfg(windows)]
    #[test]
    fn windows_batch_override_classified_as_batch() {
        let p = Path::new(r"C:\tools\codex.cmd");
        let resolved = resolve_executable("codex", Some(p));
        assert_eq!(resolved, ResolvedProgram::WindowsBatch(p.to_path_buf()));
    }

    #[test]
    fn base_env_overrides_drop_host_pane_env_in_any_case() {
        let base = vec![
            ("Path".to_string(), "C:\\bin".to_string()),
            ("MINITERM_PTY_ID".to_string(), "7".to_string()),
            ("miniterm_pty_id".to_string(), "8".to_string()),
            (
                "MINITERM_SSH_FEED".to_string(),
                "127.0.0.1:1/0123456789abcdef0123456789abcdef".to_string(),
            ),
            ("Miniterm_Ssh_Feed".to_string(), "x".to_string()),
            ("MINITERM_HOOK_PORT".to_string(), "9".to_string()),
            ("HOME".to_string(), "C:\\Users\\me".to_string()),
        ];
        let kept: Vec<String> = base_env_overrides(base).map(|(k, _)| k).collect();
        assert_eq!(kept, ["Path", "MINITERM_HOOK_PORT", "HOME"]);
    }

    #[test]
    fn env_lookup_ignores_key_case() {
        let env = vec![("Path".to_string(), "a;b".to_string())];
        assert_eq!(env_lookup(&env, "PATH"), Some("a;b"));
        assert_eq!(env_lookup(&env, "HOME"), None);
    }

    /// 可执行文件按调用方给的 PATH 找（子进程拿到的那份），不看本进程的 PATH。
    #[test]
    fn resolve_executable_searches_the_given_path() {
        let dir = std::env::temp_dir().join(format!("mt-transport-path-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file_name = if cfg!(windows) {
            "mt-fake-cli.exe"
        } else {
            "mt-fake-cli"
        };
        let bin = dir.join(file_name);
        std::fs::write(&bin, b"").unwrap();

        let path_var = std::env::join_paths([dir.clone()]).unwrap();
        let resolved = resolve_executable_in("mt-fake-cli", None, Some(&path_var));
        assert_eq!(resolved, ResolvedProgram::Direct(bin));
        // 本进程 PATH 里没有它：只按原名兜底
        assert_eq!(
            resolve_executable("mt-fake-cli", None),
            ResolvedProgram::Direct(PathBuf::from("mt-fake-cli"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 按 PATH 顺序取第一个可运行的，与终端里敲命令一致：排在前面的 npm `codex.cmd` 不能被
    /// 后面桌面版附带的旧 `codex.exe` 压住；同一目录里 `.exe` 优先；`.ps1` / 无扩展名 shim 跳过。
    #[cfg(windows)]
    #[test]
    fn windows_resolution_follows_path_order_like_the_terminal() {
        let root = std::env::temp_dir().join(format!("mt-transport-order-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let npm = root.join("nodejs");
        let desktop = root.join("Codex").join("bin");
        let shims_only = root.join("shims");
        for d in [&npm, &desktop, &shims_only] {
            std::fs::create_dir_all(d).unwrap();
        }
        for f in [
            npm.join("codex.cmd"),
            npm.join("codex.ps1"),
            npm.join("codex"),
            desktop.join("codex.exe"),
            shims_only.join("codex.ps1"),
            shims_only.join("codex"),
        ] {
            std::fs::write(f, b"").unwrap();
        }
        let path_of = |dirs: &[&PathBuf]| std::env::join_paths(dirs.iter().copied()).unwrap();

        // 本机实测布局：系统 PATH 的 nodejs 在前，用户 PATH 的桌面版 bin 在后
        assert_eq!(
            find_executable_in("codex", None, Some(&path_of(&[&npm, &desktop]))),
            Some(ResolvedProgram::WindowsBatch(npm.join("codex.cmd")))
        );
        assert_eq!(
            find_executable_in("codex", None, Some(&path_of(&[&desktop, &npm]))),
            Some(ResolvedProgram::Direct(desktop.join("codex.exe")))
        );
        // 只有 .ps1 / 无扩展名 shim 的目录不算命中，继续往后找
        assert_eq!(
            find_executable_in("codex", None, Some(&path_of(&[&shims_only, &desktop]))),
            Some(ResolvedProgram::Direct(desktop.join("codex.exe")))
        );
        // 同一目录 .exe 与 .cmd 并存：.exe 优先
        std::fs::write(npm.join("codex.exe"), b"").unwrap();
        assert_eq!(
            find_executable_in("codex", None, Some(&path_of(&[&npm, &desktop]))),
            Some(ResolvedProgram::Direct(npm.join("codex.exe")))
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn find_executable_returns_none_when_missing_and_checks_override_file() {
        let dir = std::env::temp_dir().join(format!("mt-transport-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let existing = dir.join(if cfg!(windows) {
            "fake-claude.exe"
        } else {
            "fake-claude"
        });
        std::fs::write(&existing, b"").unwrap();
        let missing = dir.join("no-such-binary");

        // 显式覆写路径只有真实落盘才判可用
        assert!(find_executable_in("claude", Some(&existing), None).is_some());
        assert!(find_executable_in("claude", Some(&missing), None).is_none());
        // 不存在的程序在空 PATH 下返回 None（不回落裸名）
        let empty_path = OsString::new();
        assert!(find_executable_in("mt-definitely-missing-cli", None, Some(&empty_path)).is_none());

        // 探测驱动列表严格按 override 存在性判定并保持展示序
        let binaries = DriverBinaryConfig {
            claude_path: Some(existing.clone()),
            codex_path: Some(missing.clone()),
            agy_path: Some(existing),
            pi_path: Some(missing.clone()),
        };
        assert_eq!(
            probe_available_drivers_in(&binaries, Some(&empty_path)),
            vec![AgentDriverKind::ClaudeStream, AgentDriverKind::AgyAcp]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 端到端：GUI 会话子进程拿到的 PATH 就是终端 pane 那份基础环境的 PATH
    /// （Windows 上取注册表的系统 + 用户 Path），而不是宿主进程启动时继承的那份。
    #[cfg(windows)]
    #[test]
    fn spawned_child_gets_terminal_base_path() {
        let expected = env_lookup(&mt_pty::terminal_base_env(), "PATH")
            .expect("终端基础环境里应有 PATH")
            .to_string();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let args = ["/d", "/c", "set", "PATH"].map(String::from);
            let mut t = spawn_stdio_process("cmd", &args, &std::env::temp_dir(), None, &[])
                .expect("spawn cmd");
            let mut buf = Vec::new();
            let mut child_path = None;
            while let Some(line) = read_jsonl_line(&mut t.stdout, &mut buf).await.unwrap() {
                let line = line.trim_end_matches('\r');
                if let Some((k, v)) = line.split_once('=')
                    && k.eq_ignore_ascii_case("PATH")
                {
                    child_path = Some(v.to_string());
                }
            }
            let got = child_path.expect("子进程应输出 PATH");
            // `cmd` 的 `set` 按控制台代码页输出，非 ASCII 条目（如中文目录）读回来对不上字节，
            // 只逐条比 ASCII 条目；条目数与顺序照样要一致
            let got: Vec<&str> = got.split(';').collect();
            let expected: Vec<&str> = expected.split(';').collect();
            assert_eq!(got.len(), expected.len(), "PATH 条目数不一致");
            for (i, (g, e)) in got.iter().zip(&expected).enumerate() {
                if e.is_ascii() {
                    assert_eq!(g, e, "PATH 第 {i} 条不一致");
                }
            }
        });
    }

    /// 端到端：驱动经 `extra_env` 注入的抄送地址在剔除宿主变量之后叠上，子进程拿得到。
    #[cfg(windows)]
    #[test]
    fn spawned_child_gets_injected_ssh_feed() {
        let feed = "127.0.0.1:1/0123456789abcdef0123456789abcdef";
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let args = ["/d", "/c", "set", "MINITERM_SSH_FEED"].map(String::from);
            let mut t = spawn_stdio_process(
                "cmd",
                &args,
                &std::env::temp_dir(),
                None,
                &[(mt_app_core::ssh_activity::wire::FEED_ENV, feed)],
            )
            .expect("spawn cmd");
            let mut buf = Vec::new();
            let mut lines = Vec::new();
            while let Some(line) = read_jsonl_line(&mut t.stdout, &mut buf).await.unwrap() {
                lines.push(line.trim_end_matches('\r').to_string());
            }
            assert_eq!(lines, [format!("MINITERM_SSH_FEED={feed}")]);
        });
    }
}
