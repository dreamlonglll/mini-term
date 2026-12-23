//! 同一个数据目录只许跑一个实例。
//!
//! `config.db` / `layout.db` 按「内存里那一份就是全部」写回:库里有、内存里没有的项目与
//! SSH 连接一律当成用户删掉了。两个实例共用一个目录时,后存的那个会把另一个刚加的项目、
//! 连接整条删掉,hook 端口文件也会互相覆盖。
//!
//! # 做法
//!
//! - **占位**:`main()` 最前面拿 `{active_data_dir}/instance.lock` 的独占文件锁,进程活多久
//!   握多久。退出、崩溃、被强杀都由系统释放,不会留下要用户手工清的残留;
//! - **第二次启动**:拿不到锁就把已开着的那个窗口叫到前面,自己退出;
//! - **等一等再下结论**([`TAKEOVER_BUDGET`]):关掉马上又开、在线更新装完自动重启时,上一个
//!   实例可能还在收尾(刷配置、断 SSH)—— 窗口已经没了、锁还没放,等它放开就照常启动;
//!   刚双击了两下时,第一个的窗口还没出来,同样等得到。
//!
//! 锁按数据目录算,用 `MT_APP_DATA_DIR` 隔离的 dev 实例与装机版各有各的,照常并跑。文件系统
//! 不支持文件锁(个别网络盘)时不拦启动,只记一行日志。
//!
//! # 怎么叫窗口
//!
//! - Windows:第一个实例把 `pid + 窗口句柄` 记进 `instance.window`,第二个实例**自己**去置前
//!   —— 刚被用户点开的进程才有抢前台的许可,让第一个实例来做只会闪任务栏;
//! - macOS / Linux:第一个实例监听 `instance.sock`,有人连上就激活窗口、回一个字节;收到回音
//!   才算叫到(正在退出的实例连得上但不会回)。macOS 从 Finder / Dock 再点一次本来就只会激活,
//!   这条管的是命令行直接起二进制。

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use gpui::{AnyWindowHandle, App};

const LOCK_FILE: &str = "instance.lock";

/// 锁被占着、窗口又叫不出来时,最多等上一个实例收尾这么久。
const TAKEOVER_BUDGET: Duration = Duration::from_secs(10);
const RETRY_EVERY: Duration = Duration::from_millis(100);

/// 占住了数据目录。留到进程结束再 drop。
pub struct Instance {
    _lock: Option<File>,
    /// 没锁上的原因(照常启动)。那一刻日志还没接管,留到 [`Self::report`] 再说。
    unlocked: Option<io::Error>,
}

impl Instance {
    pub fn report(&self) {
        if let Some(err) = &self.unlocked {
            tracing::warn!("[instance] 数据目录锁不上,不防多开: {err}");
        }
    }
}

enum Claim {
    Held(Instance),
    /// 已有实例在跑,窗口已经叫到前面
    Activated,
    /// 已有实例占着,但一直没叫出窗口来
    Unreachable,
}

/// 占住 `dir`。返回 `None` = 已有实例在跑,调用方应当直接退出。
pub fn claim(dir: &Path) -> Option<Instance> {
    match claim_within(dir, TAKEOVER_BUDGET, || platform::activate_existing(dir)) {
        Claim::Held(instance) => Some(instance),
        Claim::Activated => {
            eprintln!(
                "[instance] {} 已有实例在运行,已切换到它的窗口(要并跑请用 MT_APP_DATA_DIR 隔离数据目录)",
                dir.display()
            );
            None
        }
        Claim::Unreachable => {
            eprintln!("[instance] {} 被另一个实例占用,本次不启动", dir.display());
            crate::i18n::install(None);
            platform::alert(crate::i18n::t("app", "instanceUnreachable"));
            None
        }
    }
}

/// 窗口开出来之后调用:让后来的实例找得到它。
pub fn serve(window: AnyWindowHandle, dir: &Path, cx: &mut App) {
    platform::serve(window, dir, cx);
}

fn claim_within(dir: &Path, budget: Duration, mut activate: impl FnMut() -> bool) -> Claim {
    let started = Instant::now();
    loop {
        match try_lock(dir) {
            Ok(Some(lock)) => {
                return Claim::Held(Instance {
                    _lock: Some(lock),
                    unlocked: None,
                });
            }
            Ok(None) => {}
            Err(err) => {
                return Claim::Held(Instance {
                    _lock: None,
                    unlocked: Some(err),
                });
            }
        }
        if activate() {
            return Claim::Activated;
        }
        if started.elapsed() >= budget {
            return Claim::Unreachable;
        }
        std::thread::sleep(RETRY_EVERY);
    }
}

/// `Ok(None)` = 别的进程握着。
fn try_lock(dir: &Path) -> io::Result<Option<File>> {
    std::fs::create_dir_all(dir)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(LOCK_FILE))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(err)) => Err(err),
    }
}

#[cfg(windows)]
mod platform {
    use std::path::Path;

    use gpui::{AnyWindowHandle, App};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowThreadProcessId, IsIconic, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MessageBoxW,
        SW_RESTORE, SetForegroundWindow, ShowWindowAsync,
    };
    use windows::core::{HSTRING, w};

    /// 内容是 `pid 窗口句柄`。锁文件自己被独占锁着,别的进程读不了,所以另放一份。
    const WINDOW_FILE: &str = "instance.window";

    pub fn activate_existing(dir: &Path) -> bool {
        let Some((pid, hwnd)) = std::fs::read_to_string(dir.join(WINDOW_FILE))
            .ok()
            .and_then(|text| parse_record(&text))
        else {
            return false;
        };
        let hwnd = HWND(hwnd as *mut _);
        // SAFETY: 句柄可能早已失效(上次运行留下的),先核对它此刻确实属于记下的那个进程;
        // 失效句柄上这些调用只返回失败。用 Async 版是不想被一个没响应的窗口拖住
        unsafe {
            let mut owner = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut owner));
            if owner != pid {
                return false;
            }
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindowAsync(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
        true
    }

    pub fn serve(window: AnyWindowHandle, dir: &Path, cx: &mut App) {
        let hwnd = window
            .update(cx, |_, window, _| crate::tray::main_window_handle(window))
            .ok()
            .flatten();
        let Some(hwnd) = hwnd else {
            return;
        };
        let record = format!("{} {hwnd}", std::process::id());
        if let Err(err) = std::fs::write(dir.join(WINDOW_FILE), record) {
            tracing::warn!("[instance] 记不下窗口句柄,再次启动时叫不出本窗口: {err}");
        }
    }

    pub fn alert(message: &str) {
        // SAFETY: 两个字符串都活到调用返回;没有父窗口
        unsafe {
            MessageBoxW(
                None,
                &HSTRING::from(message),
                w!("Mini-Term"),
                MB_OK | MB_ICONWARNING | MB_SETFOREGROUND,
            );
        }
    }

    fn parse_record(text: &str) -> Option<(u32, isize)> {
        let (pid, hwnd) = text.trim().split_once(' ')?;
        Some((pid.parse().ok()?, hwnd.parse().ok()?))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn 上次运行留下的窗口记录不算数() {
            assert_eq!(parse_record("12 3456\n"), Some((12, 3456)));
            assert_eq!(parse_record(""), None);
            assert_eq!(parse_record("12"), None);

            let dir = std::env::temp_dir().join(format!("mt-instance-win-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            assert!(!activate_existing(&dir), "没有记录");
            // 句柄 1 不是任何窗口
            std::fs::write(dir.join(WINDOW_FILE), format!("{} 1", std::process::id())).unwrap();
            assert!(!activate_existing(&dir));
            std::fs::remove_dir_all(&dir).ok();
        }
    }
}

#[cfg(unix)]
mod platform {
    use std::io::{Read as _, Write as _};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::Path;
    use std::time::Duration;

    use futures::StreamExt as _;
    use gpui::{AnyWindowHandle, App};

    const SOCKET_FILE: &str = "instance.sock";

    pub fn activate_existing(dir: &Path) -> bool {
        let Ok(mut stream) = UnixStream::connect(dir.join(SOCKET_FILE)) else {
            return false;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        stream.read_exact(&mut [0]).is_ok()
    }

    pub fn serve(window: AnyWindowHandle, dir: &Path, cx: &mut App) {
        let path = dir.join(SOCKET_FILE);
        // 锁在我们手里,已有的只可能是上次运行留下的
        let _ = std::fs::remove_file(&path);
        let listener = match UnixListener::bind(&path) {
            Ok(listener) => listener,
            Err(err) => {
                tracing::warn!("[instance] 监听不了,再次启动时叫不出本窗口: {err}");
                return;
            }
        };
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<UnixStream>();
        let spawned = std::thread::Builder::new()
            .name("mt-instance".into())
            .spawn(move || {
                while let Ok((stream, _)) = listener.accept() {
                    if tx.unbounded_send(stream).is_err() {
                        break;
                    }
                }
            });
        if let Err(err) = spawned {
            tracing::warn!("[instance] 监听线程起不来: {err}");
            return;
        }
        cx.spawn(async move |cx| {
            while let Some(mut stream) = rx.next().await {
                let shown = cx.update(|cx| {
                    cx.activate(true);
                    window
                        .update(cx, |_, window, _| window.activate_window())
                        .is_ok()
                });
                if shown {
                    let _ = stream.write_all(&[1]);
                }
            }
        })
        .detach();
    }

    /// 没有不依赖界面库的弹窗可用;原因已经写到 stderr。
    pub fn alert(_message: &str) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("mt-instance-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn 同一目录只有一个占得住_放开后别人才能占() {
        let dir = temp_dir("lock");
        let Claim::Held(first) = claim_within(&dir, Duration::ZERO, || false) else {
            panic!("目录不存在也要建出来并占住");
        };
        assert!(first.unlocked.is_none());
        assert!(matches!(
            claim_within(&dir, Duration::ZERO, || true),
            Claim::Activated
        ));
        assert!(matches!(
            claim_within(&dir, Duration::ZERO, || false),
            Claim::Unreachable
        ));
        // 隔离的数据目录各占各的
        let other = temp_dir("other");
        assert!(matches!(
            claim_within(&other, Duration::ZERO, || false),
            Claim::Held(_)
        ));

        drop(first);
        assert!(matches!(
            claim_within(&dir, Duration::ZERO, || false),
            Claim::Held(_)
        ));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&other).ok();
    }

    /// 关掉马上又开:上一个实例还在收尾,窗口叫不出来,等它放开就照常启动。
    #[test]
    fn 上一个实例正在退出时等它放开() {
        let dir = temp_dir("handover");
        let Claim::Held(first) = claim_within(&dir, Duration::ZERO, || false) else {
            panic!("应占得住");
        };
        let mut first = Some(first);
        let mut attempts = 0;
        let claimed = claim_within(&dir, Duration::from_secs(5), || {
            attempts += 1;
            if attempts == 2 {
                drop(first.take());
            }
            false
        });
        assert!(matches!(claimed, Claim::Held(_)));
        assert_eq!(attempts, 2);
        drop(claimed);
        std::fs::remove_dir_all(&dir).ok();
    }
}
