//! 终端里的链接:按住 Ctrl(macOS 上 ⌘)悬停 AI 输出里的文件路径出下划线,
//! 单击在文件页新开页签(带行号就定位到那一行);网址(http / https 文本、OSC 8 超链接)
//! 同一套交互,单击交给系统默认浏览器([`open_url`])。
//!
//! mt-ui 只认形状(哪段字符像路径、带不带行号,见 `mt_terminal::links`),这里回答
//! 「它指向哪个文件、文件页能不能打开」:
//!
//! - **相对路径**依次对着 AI 会话的启动目录、pane 的工作目录、项目根解析,第一个
//!   在盘上的胜出 —— agent 报的路径相对它自己的 cwd,worktree pane 的 cwd 也不是项目根;
//! - **WSL**:WSL 项目把 `/home/u/proj/...` 换回项目根那条 UNC 路径;本地项目里
//!   `/mnt/d/...`(跑 wsl.exe 的 pane)与 Git Bash 的 `/d/...` 换回 `D:\...`;
//! - **文件页只认项目根内的文件**:文件页读盘就是这把尺子(`mt_project::fs::read_file_content`)。
//!   别的主机上的网络共享(`\\host\share\...`)在这把尺子里**不碰盘就拒绝** —— 终端里打印什么
//!   由跑着的程序说了算,悬停时 stat 一下就会去连那台主机、交出 NTLM 凭据;
//! - **SSH 远程项目**没法每次悬停都去 SFTP stat,只按形状判:项目根下的绝对路径,
//!   或带 `/` 的相对路径(对着项目根),末段还得像个文件。不存在由文件页自己报错。
//!
//! 文件页按**活动项目**开页签(`workbench_area::open_active_file`);看得见的终端都属于
//! 活动项目,不属于的不在文件页开。
//!
//! # 打开所在位置
//!
//! 文件页开不了的**绝对路径**(项目外的文件、任何文件夹),盘上存在就也画下划线,
//! Ctrl+单击在系统文件管理器里显示它(打开所在文件夹并选中,[`FileLinkKind::Reveal`])。
//! 只认绝对路径:相对路径若也认文件夹,`src`、`docs` 这种普通单词都会亮。
//!
//! 能认的写法见 [`location_candidate`]:本机盘符路径、`/mnt/d/...` 与 Git Bash 的 `/d/...`、
//! WSL 项目里本发行版的 Linux 路径与 UNC。**不认**网络共享、别的 WSL 发行版、网络映射盘
//! —— 这一下 stat 发生在 paint 里,等一台连不上的 SMB 服务器、拉起一个没在跑的发行版都是
//! 几秒起步的卡顿;项目根下的路径例外(项目本来就在那儿读写)。盘符根(`C:\`、
//! Windows 命令行开关 `/c` 被当成 Git Bash 写法换出来的那种)也不认。远程项目没有本机位置可开。

use std::path::{Component, Path, PathBuf};

use gpui::{App, Window};
use mt_terminal::links::PathCandidate;
use mt_ui::terminal::{FileLink, FileLinkKind, FileTarget};

use crate::clipboard::{self, PasteTarget};
use crate::file_viewer::LineTarget;
use crate::store::AppStore;

/// 解析路径要看的那一份项目形态。
enum Host {
    /// 本地项目。`wsl_shell` = 这个 pane 的 shell 是 wsl.exe(输出里是 `/mnt/d/...`)。
    Local { root: PathBuf, wsl_shell: bool },
    /// 项目根本身是 WSL UNC。`unix_root` 是同一目录在 WSL 里的写法;`distro_root` 是
    /// 这个发行版的根(`\\wsl.localhost\Ubuntu\`,保留项目路径里 `wsl$` / `wsl.localhost` 的写法)。
    Wsl {
        root: PathBuf,
        unix_root: String,
        distro: String,
        distro_root: PathBuf,
    },
    /// SSH 远程项目,`root` 是远程 POSIX 路径。
    Remote { root: String },
}

/// `pty_id` 那个终端里的一段文字指向哪、Ctrl+单击怎么开:能在文件页打开的文件
/// 优先,其次是盘上存在的绝对路径(打开所在位置,见模块注释)。
///
/// 在终端元素的 paint 期调用(结果由 mt-ui 按片段缓存),所以只读 store、只做 stat。
pub fn resolve(pty_id: u32, cand: &PathCandidate, cx: &App) -> Option<FileTarget> {
    let store = AppStore::global(cx);
    let s = store.read(cx);
    let (project_id, pane_id) = s.pane_of_pty(pty_id)?;
    let project = s.project(&project_id)?;
    let host = if s.is_remote_project(&project_id) {
        Host::Remote {
            root: project.path.clone(),
        }
    } else if let Some(wsl) = mt_core::parse_wsl_unc(&project.path)
        && let Some(distro_root) = wsl_distro_root(&project.path)
    {
        Host::Wsl {
            root: PathBuf::from(&project.path),
            unix_root: wsl.unix_path,
            distro: wsl.distro,
            distro_root,
        }
    } else {
        Host::Local {
            root: PathBuf::from(&project.path),
            wsl_shell: clipboard::resolve_paste_target(s, pty_id) == PasteTarget::Wsl,
        }
    };
    if s.active_project_id.as_deref() == Some(project_id.as_str()) {
        let pane = s
            .project_state(&project_id)
            .and_then(|st| st.pane(&pane_id));
        // 相对路径的基准:AI 会话启动目录在前(agent 报的路径相对它),再是 pane 工作目录
        let bases: Vec<&str> = pane
            .into_iter()
            .flat_map(|p| {
                [
                    p.ai_session.as_ref().and_then(|ai| ai.cwd.as_deref()),
                    p.cwd.as_deref(),
                ]
            })
            .flatten()
            .collect();
        let viewable = match &host {
            Host::Remote { root } => remote_target(cand, root),
            Host::Local { root, .. } | Host::Wsl { root, .. } => {
                local_targets(&cand.path, &host, &bases)
                    .into_iter()
                    .find(|path| mt_project::fs::is_viewable_file(root, path))
            }
        };
        if let Some(path) = viewable {
            return Some(FileTarget {
                path,
                kind: FileLinkKind::Open,
            });
        }
    }
    location_target(&cand.path, &host).map(|path| FileTarget {
        path,
        kind: FileLinkKind::Reveal,
    })
}

/// Ctrl+单击:文件页能开的在文件页打开(已开过就切过去),定位到行,范围写法连同选中
/// 那几行;其余的在系统文件管理器里显示所在位置。
pub fn open(link: &FileLink, window: &mut Window, cx: &mut App) {
    match link.kind {
        FileLinkKind::Open => crate::workbench_area::open_active_file(
            AppStore::global(cx),
            link.path.clone(),
            link.line.map(|line| LineTarget {
                end: link.end_line,
                ..LineTarget::line(line)
            }),
            window,
            cx,
        ),
        FileLinkKind::Reveal => reveal(link.path.clone(), cx),
    }
}

/// 在系统文件管理器里显示(打开所在文件夹并选中它)。后台跑,失败推 toast。
pub fn reveal(path: PathBuf, cx: &mut App) {
    crate::fs_ops::open_external(crate::fs_ops::ExternalOpen::Reveal, path, cx);
}

/// Ctrl+单击网址:交给系统默认浏览器。
///
/// 识别那层只放 http / https,这里是字符串真正交出去的地方,再挡一道 —— OSC 8 的目标是
/// 终端里跑的程序写什么就是什么,`javascript:`、`file:` 这些绝不能漏到 shell 手里。
pub fn open_url(url: &str, cx: &mut App) {
    if mt_terminal::links::is_web_url(url) {
        cx.open_url(url);
    }
}

/// 本地 / WSL 项目下,`raw` 依次可能是哪些文件(还没验盘)。
///
/// 绝对路径只有一种解释;认不出的绝对写法(Windows 上的 `/usr/...`、`~/...`)一个都不给,
/// 不拿它去拼基准目录。相对路径对每个基准目录各拼一次,项目根垫底,去重保序。
fn local_targets(raw: &str, host: &Host, bases: &[&str]) -> Vec<PathBuf> {
    if let Some(abs) = absolute_on_host(raw, host) {
        return vec![normalize(&abs)];
    }
    if looks_absolute(raw) {
        return Vec::new();
    }
    let root = match host {
        Host::Local { root, .. } | Host::Wsl { root, .. } => root,
        Host::Remote { .. } => return Vec::new(),
    };
    let mut dirs: Vec<PathBuf> = bases
        .iter()
        .filter_map(|base| {
            absolute_on_host(base, host).or_else(|| {
                let path = PathBuf::from(base);
                path.is_absolute().then_some(path)
            })
        })
        .collect();
    dirs.push(root.clone());
    let mut out: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        let candidate = normalize(&dir.join(raw));
        if !out.contains(&candidate) {
            out.push(candidate);
        }
    }
    out
}

/// 绝对路径换成本机能读的写法。不是绝对路径、或认不出来,返回 `None`。
fn absolute_on_host(raw: &str, host: &Host) -> Option<PathBuf> {
    if is_windows_absolute(raw) {
        return cfg!(windows).then(|| PathBuf::from(raw));
    }
    if !raw.starts_with('/') {
        return None;
    }
    match host {
        // 项目外的 Linux 路径文件页反正打不开,只换项目根下的
        Host::Wsl {
            root, unix_root, ..
        } => strip_dir_prefix(raw, unix_root).map(|rest| root.join(rest)),
        Host::Local { wsl_shell, .. } => {
            if cfg!(windows) {
                posix_drive_to_windows(raw, *wsl_shell)
            } else {
                Some(PathBuf::from(raw))
            }
        }
        Host::Remote { .. } => None,
    }
}

/// `/mnt/d/x` → `D:\x`(WSL 的 automount);`wsl_shell` 为假时再认 Git Bash 的 `/d/x`。
///
/// 后一种在 WSL 里不是盘符映射,所以跑 wsl.exe 的 pane 不认它。
fn posix_drive_to_windows(raw: &str, wsl_shell: bool) -> Option<PathBuf> {
    let after_mnt = raw.strip_prefix("/mnt/");
    let rest = match after_mnt {
        Some(rest) => rest,
        None if !wsl_shell => raw.strip_prefix('/')?,
        None => return None,
    };
    let mut chars = rest.chars();
    let drive = chars.next().filter(char::is_ascii_alphabetic)?;
    let tail = chars.as_str();
    if !(tail.is_empty() || tail.starts_with('/')) {
        return None;
    }
    let tail = tail.trim_start_matches('/').replace('/', "\\");
    Some(PathBuf::from(format!(
        "{}:\\{tail}",
        drive.to_ascii_uppercase()
    )))
}

/// `X:\` / `X:/` 起头,或 `\\` 起头的 UNC。
fn is_windows_absolute(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    raw.starts_with("\\\\")
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/'))
}

/// 看着像绝对路径(哪怕这台机器认不出来)。这类不该再拿去拼基准目录。
fn looks_absolute(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    raw.starts_with(['/', '\\', '~'])
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

/// `raw` 在 `dir` 底下时返回剩下的那截(不带前导 `/`;正好是 `dir` 本身时为空串)。
fn strip_dir_prefix<'a>(raw: &'a str, dir: &str) -> Option<&'a str> {
    let rest = raw.strip_prefix(dir.trim_end_matches('/'))?;
    if rest.is_empty() {
        Some(rest)
    } else {
        rest.strip_prefix('/')
    }
}

/// 字面上消掉 `.` / `..` 并统一分隔符(不碰盘)。
///
/// 文件页按规范化后的路径给页签去重(`DocumentKey`),`./src/a.ts` 与文件树点开的
/// `src\a.ts` 要落成同一个,不然同一个文件会开出两个页签。
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// SSH 远程项目:不验盘,只按形状判(见模块注释)。
fn remote_target(cand: &PathCandidate, root: &str) -> Option<PathBuf> {
    let raw = cand.path.as_str();
    if raw.contains('\\') || raw.starts_with('~') || is_windows_absolute(raw) {
        return None;
    }
    let last = raw.rsplit('/').next().unwrap_or(raw);
    if !last.contains('.') && cand.line.is_none() {
        return None;
    }
    let root = root.trim_end_matches('/');
    let full = if raw.starts_with('/') {
        raw.to_string()
    } else if raw.contains('/') {
        format!("{root}/{raw}")
    } else {
        return None;
    };
    let full = normalize_posix(&full);
    strip_dir_prefix(&full, root)
        .filter(|rest| !rest.is_empty())
        .map(|_| PathBuf::from(full.clone()))
}

fn normalize_posix(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    format!("/{}", parts.join("/"))
}

/// 「打开所在位置」:绝对路径(文件或文件夹,在不在项目里都行)在盘上存在就认。
/// 口径见模块注释「打开所在位置」。
fn location_target(raw: &str, host: &Host) -> Option<PathBuf> {
    let root = match host {
        Host::Local { root, .. } | Host::Wsl { root, .. } => root,
        Host::Remote { .. } => return None,
    };
    let path = normalize(&location_candidate(raw, host)?);
    // 盘符根 / `/`:没有「所在位置」可言;Windows 命令行开关 `/c` `/d` 按 Git Bash
    // 写法换出来就是盘符根,不拦会满屏亮
    path.parent()?;
    let stat_ok = path.starts_with(root) || stat_is_cheap(&path);
    (stat_ok && std::fs::metadata(&path).is_ok()).then_some(path)
}

/// 绝对路径换成本机能 stat 的写法(还没验盘)。不是绝对路径、或是不该碰的位置
/// (网络共享、别的 WSL 发行版),返回 `None`。
fn location_candidate(raw: &str, host: &Host) -> Option<PathBuf> {
    match host {
        Host::Remote { .. } => None,
        Host::Wsl {
            distro,
            distro_root,
            ..
        } => {
            if let Some(wsl) = mt_core::parse_wsl_unc(raw) {
                return wsl
                    .distro
                    .eq_ignore_ascii_case(distro)
                    .then(|| PathBuf::from(raw));
            }
            if is_unc_like(raw) {
                return None;
            }
            if is_windows_absolute(raw) {
                return cfg!(windows).then(|| PathBuf::from(raw));
            }
            if !raw.starts_with('/') {
                return None;
            }
            // `/mnt/d/...` 是 Windows 盘(automount),其余是这个发行版里的路径
            posix_drive_to_windows(raw, true).or_else(|| {
                let rest = raw.trim_start_matches('/').replace('/', "\\");
                Some(distro_root.join(rest))
            })
        }
        Host::Local { wsl_shell, .. } => {
            if is_unc_like(raw) {
                return None;
            }
            if is_windows_absolute(raw) {
                return cfg!(windows).then(|| PathBuf::from(raw));
            }
            if !raw.starts_with('/') {
                return None;
            }
            if cfg!(windows) {
                posix_drive_to_windows(raw, *wsl_shell)
            } else {
                Some(PathBuf::from(raw))
            }
        }
    }
}

/// 两个分隔符起头(`\\`、`//` 或混写):网络共享、WSL UNC、`\\?\` 这类。
fn is_unc_like(raw: &str) -> bool {
    let mut chars = raw.chars();
    let mut next_is_sep = || matches!(chars.next(), Some('\\' | '/'));
    next_is_sep() && next_is_sep()
}

/// WSL UNC 路径(`\\wsl.localhost\Ubuntu\home\u`)里发行版的根 `\\wsl.localhost\Ubuntu\`。
/// 保留原写法的主机名(`wsl$` / `wsl.localhost`);`\\?\UNC\` 前缀换成普通 `\\`,
/// 交给 explorer 的路径别带 verbatim 前缀。
fn wsl_distro_root(unc: &str) -> Option<PathBuf> {
    let after = unc
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| unc.strip_prefix(r"\\"))?;
    let mut parts = after.splitn(3, '\\');
    let host = parts.next().filter(|h| !h.is_empty())?;
    let distro = parts.next().filter(|d| !d.is_empty())?;
    Some(PathBuf::from(format!(r"\\{host}\{distro}\")))
}

/// 项目根以外的路径 stat 一下快不快。Windows 上只放本机固定盘、可移动盘与内存盘:
/// 网络映射盘断线时 stat 要等重连超时,光驱要等转起来,而这一下在 paint 里。
#[cfg(windows)]
fn stat_is_cheap(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt as _;
    use std::path::Prefix;

    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    let letter = match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter,
        // 走到这里的 UNC 只有本项目那个 WSL 发行版的(见 `location_candidate`),它正跑着
        Prefix::UNC(..) | Prefix::VerbatimUNC(..) => return true,
        _ => return false,
    };
    let root: Vec<u16> = std::ffi::OsStr::new(&format!("{}:\\", letter as char))
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `root` 是以 0 结尾的 UTF-16 串,调用期间一直活着
    let kind = unsafe {
        windows::Win32::Storage::FileSystem::GetDriveTypeW(windows::core::PCWSTR(root.as_ptr()))
    };
    // DRIVE_REMOVABLE = 2、DRIVE_FIXED = 3、DRIVE_RAMDISK = 6(数值是 Win32 定死的,
    // windows crate 里这几个常量挂在另一个 feature 下)
    matches!(kind, 2 | 3 | 6)
}

#[cfg(not(windows))]
fn stat_is_cheap(_path: &Path) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(path: &str, line: Option<u32>) -> PathCandidate {
        PathCandidate {
            path: path.to_string(),
            line,
            end_line: None,
            column: None,
            range: 0..path.chars().count(),
        }
    }

    #[test]
    fn 远程项目只认项目根下像文件的路径() {
        let root = "/srv/app/";
        assert_eq!(
            remote_target(&cand("/srv/app/src/main.rs", Some(3)), root),
            Some(PathBuf::from("/srv/app/src/main.rs"))
        );
        assert_eq!(
            remote_target(&cand("./src/../lib/a.py", None), root),
            Some(PathBuf::from("/srv/app/lib/a.py")),
            "相对路径对着项目根,`.`/`..` 字面消掉"
        );
        assert_eq!(
            remote_target(&cand("/etc/passwd", Some(1)), root),
            None,
            "根外"
        );
        assert_eq!(
            remote_target(&cand("../../etc/x.conf", None), root),
            None,
            "爬出根外"
        );
        assert_eq!(
            remote_target(&cand("README.md", None), root),
            None,
            "不带 / 的相对名不认"
        );
        assert_eq!(
            remote_target(&cand("src/components", None), root),
            None,
            "末段不像文件"
        );
        assert_eq!(
            remote_target(&cand("src/Makefile", Some(9)), root),
            Some(PathBuf::from("/srv/app/src/Makefile")),
            "带行号就算末段没扩展名"
        );
    }

    #[test]
    fn 目录前缀按整段匹配() {
        assert_eq!(
            strip_dir_prefix("/home/u/proj/a.rs", "/home/u/proj"),
            Some("a.rs")
        );
        assert_eq!(strip_dir_prefix("/home/u/proj", "/home/u/proj/"), Some(""));
        assert_eq!(
            strip_dir_prefix("/home/u/project2/a.rs", "/home/u/proj"),
            None
        );
        assert_eq!(
            strip_dir_prefix("/a.rs", "/"),
            Some("a.rs"),
            "distro 根当项目"
        );
    }

    #[cfg(windows)]
    #[test]
    fn 本地相对路径按基准目录依次拼且去重() {
        let host = Host::Local {
            root: PathBuf::from(r"D:\proj"),
            wsl_shell: false,
        };
        let out = local_targets(
            "./src/a.ts",
            &host,
            &[r"D:\proj\.worktrees\feat", r"D:\proj"],
        );
        assert_eq!(
            out,
            vec![
                PathBuf::from(r"D:\proj\.worktrees\feat\src\a.ts"),
                PathBuf::from(r"D:\proj\src\a.ts"),
            ]
        );
        // 绝对路径只有一种解释,正斜杠统一成反斜杠
        assert_eq!(
            local_targets("D:/proj/src/../b.ts", &host, &[]),
            vec![PathBuf::from(r"D:\proj\b.ts")]
        );
        // 认不出的绝对写法不拿去拼基准目录
        assert!(local_targets("~/x.ts", &host, &[]).is_empty());
        assert!(
            local_targets(
                "/usr/lib/x.so",
                &Host::Local {
                    root: PathBuf::from(r"D:\proj"),
                    wsl_shell: true,
                },
                &[]
            )
            .is_empty()
        );
    }

    #[cfg(windows)]
    #[test]
    fn posix_盘符写法换回_windows() {
        assert_eq!(
            posix_drive_to_windows("/mnt/d/Git/x/a.ts", true),
            Some(PathBuf::from(r"D:\Git\x\a.ts"))
        );
        assert_eq!(
            posix_drive_to_windows("/d/Git/x/a.ts", false),
            Some(PathBuf::from(r"D:\Git\x\a.ts")),
            "Git Bash"
        );
        assert_eq!(
            posix_drive_to_windows("/d/Git/x/a.ts", true),
            None,
            "WSL 里 /d 不是盘符"
        );
        assert_eq!(
            posix_drive_to_windows("/data/x", false),
            None,
            "首段不止一个字母"
        );
    }

    #[cfg(windows)]
    #[test]
    fn wsl_项目把_linux_路径换回项目根的_unc() {
        let host = wsl_host();
        assert_eq!(
            local_targets("/home/u/proj/src/main.rs", &host, &[]),
            vec![PathBuf::from(
                r"\\wsl.localhost\Ubuntu\home\u\proj\src\main.rs"
            )]
        );
        assert!(
            local_targets("/etc/hosts", &host, &[]).is_empty(),
            "项目外不换"
        );
        // AI 会话报上来的 cwd 是 Linux 写法,也要先换回 UNC 再拼
        assert_eq!(
            local_targets("a.rs", &host, &["/home/u/proj/crates/x"])[0],
            PathBuf::from(r"\\wsl.localhost\Ubuntu\home\u\proj\crates\x\a.rs")
        );
    }

    #[cfg(windows)]
    fn wsl_host() -> Host {
        Host::Wsl {
            root: PathBuf::from(r"\\wsl.localhost\Ubuntu\home\u\proj"),
            unix_root: "/home/u/proj".into(),
            distro: "Ubuntu".into(),
            distro_root: PathBuf::from(r"\\wsl.localhost\Ubuntu\"),
        }
    }

    #[test]
    fn 发行版根保留主机名写法() {
        assert_eq!(
            wsl_distro_root(r"\\wsl.localhost\Ubuntu\home\u\proj"),
            Some(PathBuf::from(r"\\wsl.localhost\Ubuntu\"))
        );
        assert_eq!(
            wsl_distro_root(r"\\?\UNC\wsl$\Ubuntu-22.04\home"),
            Some(PathBuf::from(r"\\wsl$\Ubuntu-22.04\")),
            "verbatim 前缀换成普通 UNC"
        );
        assert_eq!(wsl_distro_root(r"D:\proj"), None);
    }

    #[cfg(windows)]
    #[test]
    fn 打开所在位置只认本机能快速_stat_的绝对路径() {
        let local = Host::Local {
            root: PathBuf::from(r"D:\proj"),
            wsl_shell: false,
        };
        assert_eq!(
            location_candidate("C:/Users/u/.config", &local),
            Some(PathBuf::from("C:/Users/u/.config"))
        );
        assert_eq!(
            location_candidate("/c/Users/u", &local),
            Some(PathBuf::from(r"C:\Users\u")),
            "Git Bash"
        );
        assert_eq!(
            location_candidate(r"\\nas\share\a.txt", &local),
            None,
            "网络共享"
        );
        assert_eq!(location_candidate("//nas/share/a.txt", &local), None);
        assert_eq!(location_candidate(r"/\nas\share\a.txt", &local), None);
        assert_eq!(
            location_candidate(r"\\wsl.localhost\Ubuntu\etc", &local),
            None,
            "本地项目不碰 WSL(发行版可能没在跑)"
        );
        assert_eq!(location_candidate("src/a.ts", &local), None, "只认绝对路径");
        assert_eq!(location_candidate("~/a.ts", &local), None);
        assert_eq!(location_candidate("/usr/lib", &local), None);

        let wsl_pane = Host::Local {
            root: PathBuf::from(r"D:\proj"),
            wsl_shell: true,
        };
        assert_eq!(
            location_candidate("/mnt/c/Users", &wsl_pane),
            Some(PathBuf::from(r"C:\Users"))
        );
        assert_eq!(
            location_candidate("/home/u", &wsl_pane),
            None,
            "不知道是哪个发行版"
        );

        let wsl = wsl_host();
        assert_eq!(
            location_candidate("/etc/nginx/nginx.conf", &wsl),
            Some(PathBuf::from(
                r"\\wsl.localhost\Ubuntu\etc\nginx\nginx.conf"
            )),
            "项目外的 Linux 路径换成本发行版的 UNC"
        );
        assert_eq!(
            location_candidate("/mnt/d/Git/x", &wsl),
            Some(PathBuf::from(r"D:\Git\x")),
            "automount 回 Windows 盘"
        );
        assert_eq!(
            location_candidate(r"\\wsl$\ubuntu\etc", &wsl),
            Some(PathBuf::from(r"\\wsl$\ubuntu\etc")),
            "本发行版的 UNC(大小写不敏感)"
        );
        assert_eq!(
            location_candidate(r"\\wsl.localhost\Debian\etc", &wsl),
            None,
            "别的发行版"
        );
        assert_eq!(location_candidate(r"\\nas\share", &wsl), None);

        let remote = Host::Remote {
            root: "/srv/app".into(),
        };
        assert_eq!(location_candidate("/srv/app/logs", &remote), None);
        assert_eq!(location_target("/srv/app/logs", &remote), None);
    }

    /// 真实盘上:项目外的文件与文件夹都认,不存在的、相对的、盘符根不认。
    #[test]
    fn 打开所在位置验盘() {
        let base =
            std::env::temp_dir().join(format!("mini-term-terminal-links-{}", std::process::id()));
        let root = base.join("proj");
        let outside = base.join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(outside.join("sub")).unwrap();
        std::fs::write(outside.join("a.log"), "x").unwrap();
        let host = Host::Local {
            root: root.clone(),
            wsl_shell: false,
        };
        let text = |p: &Path| p.to_string_lossy().into_owned();

        assert_eq!(
            location_target(&text(&outside.join("a.log")), &host),
            Some(normalize(&outside.join("a.log"))),
            "项目外的文件"
        );
        let dir = format!(
            "{}{}",
            text(&outside.join("sub")),
            std::path::MAIN_SEPARATOR
        );
        assert_eq!(
            location_target(&dir, &host),
            Some(normalize(&outside.join("sub"))),
            "文件夹,带结尾分隔符"
        );
        assert_eq!(
            location_target(&text(&root), &host),
            Some(normalize(&root)),
            "项目根本身也是个文件夹"
        );
        assert_eq!(
            location_target(&text(&outside.join("missing.log")), &host),
            None,
            "不存在"
        );
        assert_eq!(location_target("outside/a.log", &host), None, "相对路径");
        if cfg!(windows) {
            assert_eq!(location_target(r"C:\", &host), None, "盘符根");
            assert_eq!(
                location_target("/c", &host),
                None,
                "命令行开关 /c 换出来的盘符根"
            );
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    /// 端到端:真实 GPUI 窗口渲染 `TerminalView` + Unicode 框线表格,模拟按住 Ctrl(⌘)
    /// 点击表格里折成 2~3 行的网址(首行 / 续行 / 末行),验证 `open_url` 收到完整链接、
    /// 右键 `link_at` 命中同一完整链接,普通单击与分隔线后行不误触发。
    #[gpui::test]
    fn 终端表格折行网址_ctrl_单击打开完整链接(cx: &mut gpui::TestAppContext) {
        use std::cell::RefCell;
        use std::rc::Rc;
        use std::sync::Arc;

        use gpui::{Modifiers, point};
        use mt_terminal::{TermSize, TerminalEmulator};
        use mt_ui::terminal::TerminalLink;
        use mt_ui::{TerminalStyle, TerminalTheme, TerminalView};

        let emulator = Arc::new(TerminalEmulator::new(TermSize::new(100, 24)));
        let opened: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let opened_cb = opened.clone();
        let emu_for_view = emulator.clone();

        let (view, cx) = cx.add_window_view(|_window, cx| {
            let focus = cx.focus_handle();
            TerminalView::new(
                "e2e-table-links",
                emu_for_view,
                focus,
                TerminalStyle::default(),
                TerminalTheme::default(),
                cx,
            )
            .file_links(
                |_cand, _cx| None,
                |_file, _window, _cx| {},
                move |url, _cx| opened_cb.borrow_mut().push(url.to_string()),
            )
            .link_hover_hint(|_| "Ctrl+单击打开".into())
        });

        // 先画一帧让 TerminalElement 按测试窗口尺寸完成首次排版与 resize
        cx.run_until_parked();
        let geom = view.read_with(cx, |v, _| v.frame_geometry());
        assert!(
            geom.columns >= 74 && geom.screen_lines >= 12,
            "测试窗口太小: {}x{}",
            geom.columns,
            geom.screen_lines
        );

        let pad_cell = |text: &str, width: usize| -> String {
            let used: usize = text.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum();
            format!(" {text}{} ", " ".repeat(width - used))
        };
        let row = |a: &str, b: &str| -> String {
            format!("│{}│{}│", pad_cell(a, 32), pad_cell(b, 33))
        };
        let sep = format!("├{}┼{}┤", "─".repeat(34), "─".repeat(35));
        let table = [
            row("Chatless", "约 21.0 MiB"),
            row(
                "(https://github.com/kamjin3086/c",
                "(https://github.com/kamjin3086/ch",
            ),
            row("hatless)", "atless/releases/tag/v0.8.2)"),
            sep.clone(),
            row("Chatshell", "约 28.9 MiB, MSI"),
            row(
                "(https://github.com/chatshellapp",
                "(https://github.com/chatshellapp/",
            ),
            row("/chatshell-desktop)", "chatshell-desktop/releases/tag/v0"),
            row("", ".12.0)"),
            sep,
            row("/after-sep", ""),
        ]
        .join("\r\n");
        emulator.advance(table.as_bytes());
        view.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();

        let geom = view.read_with(cx, |v, _| v.frame_geometry());
        let cell_center = |col: usize, row_ix: usize| {
            point(
                geom.origin.x + geom.cell_size.width * (col as f32 + 0.5),
                geom.origin.y + geom.cell_size.height * (row_ix as f32 + 0.5),
            )
        };
        let ctrl = cx.update(|_, cx| Modifiers::secondary_key(cx));
        // 右侧列左框线在 col 35,内容从 col 37 开始
        let right_col = 37usize;

        // 1. Chatshell 第 1 列:Ctrl+单击第一行与第二行都打开完整 URL
        let line1_pos = cell_center(8, 5);
        let line2_pos = cell_center(8, 6);
        assert_eq!(
            view.read_with(cx, |v, cx| v.link_at(line1_pos, cx)),
            Some(TerminalLink::Url(
                "https://github.com/chatshellapp/chatshell-desktop".into()
            ))
        );
        assert_eq!(
            view.read_with(cx, |v, cx| v.link_at(line2_pos, cx)),
            Some(TerminalLink::Url(
                "https://github.com/chatshellapp/chatshell-desktop".into()
            ))
        );
        // 普通单击(不按 Ctrl)不打开链接
        cx.simulate_click(line1_pos, Modifiers::default());
        assert!(opened.borrow().is_empty(), "不按 Ctrl 单击不应打开链接");

        cx.simulate_click(line1_pos, ctrl);
        cx.simulate_click(line2_pos, ctrl);
        // 2. Chatless 纯字母续行 `hatless)`
        cx.simulate_click(cell_center(4, 2), ctrl);
        // 3. 右侧列跨 3 行 release 链接(点第 1 行与第 3 行 `.12.0)`)
        cx.simulate_click(cell_center(right_col + 5, 5), ctrl);
        cx.simulate_click(cell_center(right_col + 2, 7), ctrl);
        // 4. 分隔线后的 `/after-sep` 与尾括号 `)` 不触发打开
        cx.simulate_click(cell_center(4, 9), ctrl);
        cx.simulate_click(cell_center(9, 2), ctrl);

        assert_eq!(
            *opened.borrow(),
            vec![
                "https://github.com/chatshellapp/chatshell-desktop".to_string(),
                "https://github.com/chatshellapp/chatshell-desktop".to_string(),
                "https://github.com/kamjin3086/chatless".to_string(),
                "https://github.com/chatshellapp/chatshell-desktop/releases/tag/v0.12.0"
                    .to_string(),
                "https://github.com/chatshellapp/chatshell-desktop/releases/tag/v0.12.0"
                    .to_string(),
            ]
        );
    }

    /// 端到端:真实 GPUI 窗口渲染 `TerminalView`,输出里有项目外的文件与文件夹绝对路径,
    /// Ctrl(⌘)+单击把「打开所在位置」与解析好的路径交给宿主;右键 `link_at` 同一裁决;
    /// 不存在的路径、相对路径不触发。
    #[gpui::test]
    fn 项目外绝对路径_ctrl_单击打开所在位置(cx: &mut gpui::TestAppContext) {
        use std::cell::RefCell;
        use std::rc::Rc;
        use std::sync::Arc;

        use gpui::{Modifiers, point};
        use mt_terminal::{TermSize, TerminalEmulator};
        use mt_ui::terminal::TerminalLink;
        use mt_ui::{TerminalStyle, TerminalTheme, TerminalView};

        let base =
            std::env::temp_dir().join(format!("mini-term-terminal-reveal-{}", std::process::id()));
        let root = base.join("proj");
        let outside = base.join("logs");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(outside.join("2026")).unwrap();
        std::fs::write(outside.join("run.log"), "x").unwrap();
        let host = Rc::new(Host::Local {
            root: root.clone(),
            wsl_shell: false,
        });

        let emulator = Arc::new(TerminalEmulator::new(TermSize::new(200, 24)));
        let opened: Rc<RefCell<Vec<FileLink>>> = Rc::new(RefCell::new(Vec::new()));
        let opened_cb = opened.clone();
        let emu_for_view = emulator.clone();
        let host_for_view = host.clone();

        let (view, cx) = cx.add_window_view(|_window, cx| {
            let focus = cx.focus_handle();
            TerminalView::new(
                "e2e-reveal-links",
                emu_for_view,
                focus,
                TerminalStyle::default(),
                TerminalTheme::default(),
                cx,
            )
            .file_links(
                move |cand, _cx| {
                    location_target(&cand.path, &host_for_view).map(|path| FileTarget {
                        path,
                        kind: FileLinkKind::Reveal,
                    })
                },
                move |file, _window, _cx| opened_cb.borrow_mut().push(file.clone()),
                |_url, _cx| {},
            )
        });
        cx.run_until_parked();

        let file = outside.join("run.log").to_string_lossy().into_owned();
        let dir = outside.join("2026").to_string_lossy().into_owned();
        let missing = outside.join("gone.log").to_string_lossy().into_owned();
        let lines = [
            format!("wrote {file}:12"),
            format!("cd {dir}"),
            format!("rm {missing}"),
            "see logs/run.log".to_string(),
        ];
        emulator.advance(lines.join("\r\n").as_bytes());
        view.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();

        let geom = view.read_with(cx, |v, _| v.frame_geometry());
        // 行不能被终端折开,下面按行号点
        let widest = lines.iter().map(|l| l.chars().count()).max().unwrap();
        assert!(
            geom.columns > widest,
            "测试窗口太窄: {} 列 < {widest}",
            geom.columns
        );
        let cell_center = |col: usize, row_ix: usize| {
            point(
                geom.origin.x + geom.cell_size.width * (col as f32 + 0.5),
                geom.origin.y + geom.cell_size.height * (row_ix as f32 + 0.5),
            )
        };
        let ctrl = cx.update(|_, cx| Modifiers::secondary_key(cx));
        // 每行命令词后面一个空格就是路径,点路径中间那一格
        let path_pos = |row_ix: usize, prefix: &str, path: &str| {
            cell_center(prefix.len() + path.chars().count() / 2, row_ix)
        };

        let expected_file = FileLink {
            path: normalize(&outside.join("run.log")),
            kind: FileLinkKind::Reveal,
            line: Some(12),
            end_line: None,
            column: None,
        };
        assert_eq!(
            view.read_with(cx, |v, cx| v.link_at(path_pos(0, "wrote ", &file), cx)),
            Some(TerminalLink::File(expected_file.clone())),
            "右键菜单拿到同一裁决"
        );

        cx.simulate_click(path_pos(0, "wrote ", &file), Modifiers::default());
        assert!(opened.borrow().is_empty(), "不按 Ctrl 单击不应打开");

        cx.simulate_click(path_pos(0, "wrote ", &file), ctrl);
        cx.simulate_click(path_pos(1, "cd ", &dir), ctrl);
        cx.simulate_click(path_pos(2, "rm ", &missing), ctrl);
        cx.simulate_click(cell_center(8, 3), ctrl);

        assert_eq!(
            *opened.borrow(),
            vec![
                expected_file,
                FileLink {
                    path: normalize(&outside.join("2026")),
                    kind: FileLinkKind::Reveal,
                    line: None,
                    end_line: None,
                    column: None,
                },
            ],
            "文件带着行号、文件夹照样认;不存在的与相对路径不触发"
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
