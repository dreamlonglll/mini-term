//! 结构化 Agent CLI 的非 PTY 子进程传输层（JSONL over stdio）。
//!
//! 关键防坑措施（来自本机 Codex / Claude Spike 实测）：
//! 1. **强制移除 `MINITERM_PTY_ID`**：Codex `app-server` 与 Claude `stream-json` 都会照常
//!    触发用户全局注册的 hooks（含 `miniterm-hook`），移除该变量防止把 GUI 会话事件串入终端。
//! 2. **Windows `.exe` 优先解析**：PATH 上可能同时存在 npm shim（`codex.ps1` / `codex.cmd`）
//!    与原生安装版（`codex.exe`）；`CreateProcessW` 不能直接运行 `.ps1`，故按 `PATH`
//!    优先挑选真实 `.exe`，仅无 `.exe` 时回落 `.cmd`/`.bat`（经 `cmd.exe /d /s /c`）。
//! 3. **Windows 无黑窗 + Job Object 防孤儿**：设置 `CREATE_NO_WINDOW` 避免闪烁控制台窗，
//!    并把子进程加入 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` 作业对象，宿主崩溃也不留僵尸进程。
//! 4. **严格 `\n` 帧定界**：拒绝把 Unicode 行分隔符当消息边界，单行上限 32 MiB 防异常 OOM。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use parking_lot::Mutex;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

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

/// 解析目标 CLI 的实际可执行路径。
///
/// 优先级：`override_path`（显式配置/测试替身） → `PATH` 中真实可执行文件（Windows 优先 `.exe`）
/// → Windows 回退 `.cmd`/`.bat` → 原名兜底。
pub fn resolve_executable(program: &str, override_path: Option<&Path>) -> ResolvedProgram {
    if let Some(p) = override_path {
        if !p.as_os_str().is_empty() {
            return classify_path(p.to_path_buf());
        }
    }

    let direct = Path::new(program);
    if direct.components().count() > 1 && direct.is_file() {
        return classify_path(direct.to_path_buf());
    }

    #[cfg(windows)]
    {
        if let Some(found) = search_windows_path(program) {
            return found;
        }
        // 常见用户本地目录补充探测（部分环境启动 PATH 尚未刷新）
        if let Some(home) = dirs::home_dir() {
            let local_bin = home.join(".local").join("bin").join(format!("{program}.exe"));
            if local_bin.is_file() {
                return ResolvedProgram::Direct(local_bin);
            }
        }
        if program.eq_ignore_ascii_case("codex") {
            if let Some(local_app) = dirs::data_local_dir() {
                let candidate = local_app
                    .join("Programs")
                    .join("OpenAI")
                    .join("Codex")
                    .join("bin")
                    .join("codex.exe");
                if candidate.is_file() {
                    return ResolvedProgram::Direct(candidate);
                }
            }
        }
        if program.eq_ignore_ascii_case("agy")
            && let Some(local_app) = dirs::data_local_dir()
        {
            let candidate = local_app.join("agy").join("bin").join("agy.exe");
            if candidate.is_file() {
                return ResolvedProgram::Direct(candidate);
            }
        }
    }

    #[cfg(not(windows))]
    {
        if let Some(path_var) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let candidate = dir.join(program);
                if candidate.is_file() {
                    return ResolvedProgram::Direct(candidate);
                }
            }
        }
        if let Some(home) = dirs::home_dir() {
            let local_bin = home.join(".local").join("bin").join(program);
            if local_bin.is_file() {
                return ResolvedProgram::Direct(local_bin);
            }
        }
    }

    ResolvedProgram::Direct(PathBuf::from(program))
}

fn classify_path(path: PathBuf) -> ResolvedProgram {
    #[cfg(windows)]
    {
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            if ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat") {
                return ResolvedProgram::WindowsBatch(path);
            }
        }
    }
    ResolvedProgram::Direct(path)
}

#[cfg(windows)]
fn search_windows_path(program: &str) -> Option<ResolvedProgram> {
    let path_var = std::env::var_os("PATH")?;
    let has_ext = Path::new(program).extension().is_some();
    let mut batch_fallback: Option<PathBuf> = None;

    for dir in std::env::split_paths(&path_var) {
        if has_ext {
            let p = dir.join(program);
            if p.is_file() {
                return Some(classify_path(p));
            }
            continue;
        }
        let exe = dir.join(format!("{program}.exe"));
        if exe.is_file() {
            return Some(ResolvedProgram::Direct(exe));
        }
        if batch_fallback.is_none() {
            for ext in ["cmd", "bat"] {
                let b = dir.join(format!("{program}.{ext}"));
                if b.is_file() {
                    batch_fallback = Some(b);
                    break;
                }
            }
        }
    }
    batch_fallback.map(ResolvedProgram::WindowsBatch)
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
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
    };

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

/// 拉起结构化协议子进程（非 PTY）。
pub fn spawn_stdio_process(
    program: &str,
    args: &[String],
    cwd: &Path,
    override_path: Option<&Path>,
    extra_env: &[(&str, &str)],
) -> Result<SpawnedTransport> {
    let resolved = resolve_executable(program, override_path);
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

    cmd.current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        // 严禁把宿主终端的 MINITERM_PTY_ID 继承给 GUI Session 子进程
        .env_remove("MINITERM_PTY_ID");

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
}
