//! 超时被杀的 git 会不会留下 `<gitdir>/index.lock`,以及留下的能不能替用户删。
//!
//! 锁文件里不写主人是谁。此前只要「本次启动之后才出现」就当成自己的删掉,可同一段时间里别的
//! git(用户在终端里跑的 `git commit`、IDE、AI)也会建它 —— 删掉别人正拿着的锁,两边同时写
//! 暂存区,对方随后提交出来的就是一棵空树。所以这里只删**证明得了没人要**的锁,其余只把路径
//! 告诉用户([`LeftoverLock::Kept`])。
//!
//! - 本来就不写暂存区的命令(fetch / push / blame / 分支与标签……)不可能留下它,一概不看;
//! - Unix:超时先发 SIGTERM([`super::cli::ProcessTree`]),git 收到会自己删掉自己建的锁。那之后
//!   还在的不是我们的,或者 git 卡得连信号都不理 —— 分不清,不删;
//! - Windows 没有对应的信号,被终止的 git 一定会把锁留下。改看还有谁可能是主人:锁写下之前就
//!   启动、此刻还活着的 `git.exe`。一个都没有,这把锁就没有主人了;
//! - 仓库在 UNC 路径上(WSL / 网络共享)时主人可能在另一台机器里,本机进程表看不见,不删。

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use git2::Repository;

/// 判断 index.lock 是不是「本次启动之后才出现」时对启动时刻的放宽量:文件时间戳取自
/// 粗粒度的系统时钟(Windows 上一拍约 15ms),可能比启动前读到的精确时刻还早一点。
const LOCK_MTIME_SLACK: Duration = Duration::from_millis(100);

/// 等锁自己消失 / 等可能的主人退出:每隔多久看一次、最多看几次(合计约 1s)。刚被终止的 git
/// 要过一会儿才从进程表里消失、放开文件句柄,别的 git 的一次普通写入也就几十毫秒。
const RECHECK_INTERVAL: Duration = Duration::from_millis(50);
const RECHECKS: u32 = 20;

/// 超时之后 `index.lock` 的下落。
#[derive(Debug, PartialEq, Eq)]
pub(super) enum LeftoverLock {
    /// 没有锁,或者与这次无关(启动之前就在、命令本来就不写暂存区)。
    Absent,
    /// 确认没有主人,已删除。
    Removed(PathBuf),
    /// 还在,但可能是别的 git 正拿着:没有动。
    Kept(PathBuf),
}

/// 处理一次超时留下的 `index.lock`。`args` 是被终止的那条命令,`started` 是它启动前的时刻;
/// `may_be_held(写入时刻)` 回答「此刻有没有别的 git 可能正拿着这把锁」(见 [`other_git_may_hold`])。
///
/// gitdir 走 git2 求 —— linked worktree 的 `.git` 是个文件,锁在
/// `<主仓库>/.git/worktrees/<名字>/` 下。
pub(super) fn settle_index_lock(
    repo_path: &Path,
    args: &[&str],
    started: SystemTime,
    may_be_held: impl Fn(SystemTime) -> bool,
) -> LeftoverLock {
    if !writes_index(args) {
        return LeftoverLock::Absent;
    }
    let Ok(repo) = Repository::open(repo_path) else {
        return LeftoverLock::Absent;
    };
    let lock = repo.path().join("index.lock");
    let written_at = || std::fs::metadata(&lock).ok()?.modified().ok();
    let since = started.checked_sub(LOCK_MTIME_SLACK).unwrap_or(started);
    let Some(written) = written_at().filter(|at| *at >= since) else {
        return LeftoverLock::Absent;
    };
    for attempt in 0..RECHECKS {
        if attempt > 0 {
            std::thread::sleep(RECHECK_INTERVAL);
        }
        match written_at() {
            // 自己没了:主人还在,用完放掉了
            None => return LeftoverLock::Absent,
            // 换了一把:别的 git 正在用
            Some(now) if now != written => return LeftoverLock::Kept(lock),
            Some(_) => {}
        }
        if may_be_held(written) {
            continue;
        }
        match std::fs::remove_file(&lock) {
            Ok(()) => return LeftoverLock::Removed(lock),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return LeftoverLock::Absent,
            // Windows 上被终止的进程还没放开句柄:稍等再试
            Err(_) => {}
        }
    }
    LeftoverLock::Kept(lock)
}

/// 这条命令会不会写暂存区(也就会不会建 `index.lock`)。不认识的一律当不会:后果只是锁留着。
fn writes_index(args: &[&str]) -> bool {
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match *arg {
            // 全局选项里带值的两个
            "-c" | "-C" => {
                rest.next();
            }
            option if option.starts_with('-') => {}
            subcommand => {
                return matches!(
                    subcommand,
                    "add"
                        | "am"
                        | "apply"
                        | "checkout"
                        | "cherry-pick"
                        | "commit"
                        | "merge"
                        | "mv"
                        | "pull"
                        | "read-tree"
                        | "rebase"
                        | "reset"
                        | "restore"
                        | "revert"
                        | "rm"
                        | "stash"
                        | "switch"
                        | "update-index"
                );
            }
        }
    }
    false
}

/// 有没有别的 git 可能正拿着 `repo_path` 在 `written` 时刻写下的锁。拿不准一律答「有」。
#[cfg(not(windows))]
pub(super) fn other_git_may_hold(_repo_path: &Path, _written: SystemTime) -> bool {
    // 我们自己的那条已经用 SIGTERM 请它收过尾了,见模块注释
    true
}

/// 有没有别的 git 可能正拿着 `repo_path` 在 `written` 时刻写下的锁。拿不准一律答「有」。
///
/// 只数锁写下之前就启动的 `git.exe`:之后才启动的不可能是它的主人(IDE 每隔几秒就跑一次
/// `git status`,不能因此永远不清)。
#[cfg(windows)]
pub(super) fn other_git_may_hold(repo_path: &Path, written: SystemTime) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    if mt_core::path_key::slash_form(&repo_path.to_string_lossy()).starts_with("//") {
        return true;
    }
    let deadline = filetime_ticks(written + LOCK_MTIME_SLACK);
    // SAFETY:只取进程表快照,返回的句柄在本函数末尾关闭
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return true;
    }
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY:snapshot 有效,entry 的 dwSize 已按约定填好
    let mut more = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
    // 连第一项都读不出来:什么也不知道
    let mut held = !more;
    while more && !held {
        let name = &entry.szExeFile;
        let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        if String::from_utf16_lossy(&name[..len]).eq_ignore_ascii_case("git.exe") {
            held = alive_since(entry.th32ProcessID).is_some_and(|start| start <= deadline);
        }
        // SAFETY:同上
        more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
    }
    // SAFETY:句柄只在这里关一次
    unsafe { CloseHandle(snapshot) };
    held
}

/// 进程的启动时刻(FILETIME 拍数)。已经退出的是 `None`;还在、但问不出来的当成「一直都在」(0)。
#[cfg(windows)]
fn alive_since(pid: u32) -> Option<u64> {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, FILETIME, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        WaitForSingleObject,
    };

    // SAFETY:按 pid 打开,返回的句柄在下面关闭
    let process = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if process.is_null() {
        // 拍完快照之后它就退出了;别的错误(没有权限等)说明它还在
        let gone =
            std::io::Error::last_os_error().raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32);
        return (!gone).then_some(0);
    }
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY:句柄有效;四个出参都是本地变量
    let (over, known) = unsafe {
        (
            WaitForSingleObject(process, 0) == WAIT_OBJECT_0,
            GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) != 0,
        )
    };
    // SAFETY:句柄只在这里关一次
    unsafe { CloseHandle(process) };
    if over {
        return None;
    }
    Some(if known {
        (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime)
    } else {
        0
    })
}

/// 换算成 FILETIME 的计数:1601 年起、100ns 一拍,与进程启动时刻同一个口径。
#[cfg(windows)]
fn filetime_ticks(at: SystemTime) -> u64 {
    /// 1601-01-01 到 1970-01-01 的拍数。
    const UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;
    at.duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .and_then(|since| u64::try_from(since.as_nanos() / 100).ok())
        .map_or(u64::MAX, |ticks| UNIX_EPOCH_TICKS.saturating_add(ticks))
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{cleanup, init_repo_with_file};
    use super::*;

    const HELD: fn(SystemTime) -> bool = |_| true;
    const FREE: fn(SystemTime) -> bool = |_| false;

    fn lock_file(root: &Path) -> PathBuf {
        root.join(".git").join("index.lock")
    }

    /// 别的 git 可能正拿着:只报路径,文件原样留着。此前只看「启动之后才出现」就删,
    /// 对方正在提交的话,提交出来的是一棵空树。
    #[test]
    fn a_lock_someone_may_hold_is_left_alone() {
        let root = init_repo_with_file("lock-held", "a.txt", "a\n");
        let lock = lock_file(&root);
        let started = SystemTime::now();
        std::fs::write(&lock, "theirs").unwrap();
        let settled = settle_index_lock(&root, &["commit", "-m", "x"], started, HELD);
        assert!(
            matches!(&settled, LeftoverLock::Kept(path) if path.ends_with("index.lock")),
            "{settled:?}"
        );
        assert_eq!(std::fs::read_to_string(&lock).unwrap(), "theirs");
        cleanup(&[&root]);
    }

    /// 等的那一会儿里锁换了一把(主人用完、又有人来拿):不是我们看到的那把,不删。
    #[test]
    fn a_lock_replaced_while_waiting_is_left_alone() {
        let root = init_repo_with_file("lock-swapped", "a.txt", "a\n");
        let lock = lock_file(&root);
        let started = SystemTime::now();
        std::fs::write(&lock, "first").unwrap();
        let polls = std::cell::Cell::new(0);
        let settled = settle_index_lock(&root, &["add", "."], started, |_| {
            polls.set(polls.get() + 1);
            if polls.get() > 1 {
                return false;
            }
            std::fs::write(&lock, "second").unwrap();
            let file = std::fs::File::options().write(true).open(&lock).unwrap();
            file.set_modified(started + Duration::from_secs(5)).unwrap();
            true
        });
        assert!(matches!(settled, LeftoverLock::Kept(_)), "{settled:?}");
        assert_eq!(std::fs::read_to_string(&lock).unwrap(), "second");
        cleanup(&[&root]);
    }

    /// 没有主人的才删;启动之前就在的、命令本来就不写暂存区的,一概不看。
    #[test]
    fn only_an_orphaned_lock_from_this_command_is_removed() {
        let root = init_repo_with_file("lock-orphan", "a.txt", "a\n");
        let lock = lock_file(&root);
        let started = SystemTime::now();
        std::fs::write(&lock, "").unwrap();
        for args in [
            &["fetch", "--all"][..],
            &["push"],
            &["-c", "core.quotepath=off", "blame", "a.txt"],
            &["branch", "commit"],
        ] {
            assert_eq!(
                settle_index_lock(&root, args, started, FREE),
                LeftoverLock::Absent,
                "{args:?}"
            );
            assert!(lock.exists(), "{args:?}");
        }
        let later = started + Duration::from_secs(60);
        assert_eq!(
            settle_index_lock(&root, &["add", "."], later, FREE),
            LeftoverLock::Absent,
            "启动之前就在的锁不归这里管"
        );
        assert!(lock.exists());

        let args = ["-c", "user.name=x", "--literal-pathspecs", "add", "."];
        let settled = settle_index_lock(&root, &args, started, FREE);
        assert!(matches!(settled, LeftoverLock::Removed(_)), "{settled:?}");
        assert!(!lock.exists());
        cleanup(&[&root]);
    }

    /// 真进程表:锁写下之前就启动、还活着的 git 算可能的主人;之后才启动的不算。
    #[cfg(windows)]
    #[test]
    fn a_running_git_counts_as_a_possible_holder() {
        use std::process::{Command, Stdio};

        let root = init_repo_with_file("lock-process", "a.txt", "a\n");
        let mut cmd = Command::new("git");
        cmd.args(["cat-file", "--batch"])
            .current_dir(&root)
            .stdin(Stdio::piped())
            .stdout(Stdio::null());
        super::super::hide_console_window(&mut cmd);
        let mut child = cmd.spawn().unwrap();
        assert!(other_git_may_hold(&root, SystemTime::now()));
        assert!(
            other_git_may_hold(
                Path::new(r"\\wsl.localhost\Ubuntu\repo"),
                SystemTime::UNIX_EPOCH
            ),
            "UNC 上的主人本机看不见"
        );
        assert_eq!(
            alive_since(child.id()).map(|start| start <= filetime_ticks(SystemTime::UNIX_EPOCH)),
            Some(false),
            "启动时刻问得出来,且晚于很久以前写下的锁"
        );
        drop(child.stdin.take());
        child.wait().unwrap();
        assert_eq!(alive_since(child.id()), None, "退出了就不再算");
        cleanup(&[&root]);
    }
}
