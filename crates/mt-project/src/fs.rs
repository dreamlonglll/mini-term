//! 文件树的列举与增删改,以及所有「覆盖既有配置」都要用的原子写。
//!
//! 从 `src-tauri/src/fs.rs` 移入。去掉了 `#[tauri::command]`,路径参数由
//! `String` 换成 `&Path`,错误从 `Result<T, String>` 换成 `anyhow::Result<T>` ——
//! 面向用户的错误文案一字未改(前端曾直接把它们弹出来,GPUI 侧同样要能直接显示)。
//!
//! 目录监听(`fs-change`)不在本模块,见 [`crate::watch`]。

use std::cmp::Ordering;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::hash::{DefaultHasher, Hasher as _};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use anyhow::{Context as _, Result, anyhow, bail};
use ignore::gitignore::Gitignore;
use mt_core::path_key::is_foreign_share;
use serde::Serialize;

use crate::encoding::{Decoded, TextEncoding};

/// 原子写文件:先写到同目录的临时文件,fsync 后再 rename 覆盖目标。
///
/// 收尾-1 批把工作区里的三份逐字副本(本模块、`mt_config::config`、`mt_ai::util`)
/// 合并进叶子 crate `mt-core`,这里改为再导出 —— 公开路径
/// `mt_project::fs::atomic_write` 与函数签名一字未改,本模块内的调用点
/// (`write_file_content`)和下面的回归测试也照旧。
/// 实现与「为什么必须原子写」的完整说明见 `mt_core::atomic_write`。
pub use mt_core::atomic_write;

/// 自然排序比较(数字段按数值比)。公开出去:远程文件树(`mt-remote` 的
/// `dirs.rs`)复用同一排序规则,保证本地/远程树观感一致。
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let a = a.to_lowercase();
    let b = b.to_lowercase();
    let mut ai = a.as_bytes().iter().peekable();
    let mut bi = b.as_bytes().iter().peekable();

    loop {
        match (ai.peek(), bi.peek()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(&&ac), Some(&&bc)) => {
                if ac.is_ascii_digit() && bc.is_ascii_digit() {
                    let mut an: u64 = 0;
                    while let Some(&&d) = ai.peek() {
                        if !d.is_ascii_digit() {
                            break;
                        }
                        an = an * 10 + (d - b'0') as u64;
                        ai.next();
                    }
                    let mut bn: u64 = 0;
                    while let Some(&&d) = bi.peek() {
                        if !d.is_ascii_digit() {
                            break;
                        }
                        bn = bn * 10 + (d - b'0') as u64;
                        bi.next();
                    }
                    match an.cmp(&bn) {
                        Ordering::Equal => continue,
                        ord => return ord,
                    }
                } else {
                    match ac.cmp(&bc) {
                        Ordering::Equal => {
                            ai.next();
                            bi.next();
                        }
                        ord => return ord,
                    }
                }
            }
        }
    }
}

/// 文件树的一行。`path` 由 `String` 改为 `PathBuf` —— 原来是为了序列化给
/// 前端才拍平成字符串,现在消费方就在同一进程里。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub ignored: bool,
}

/// 从 project_root 到 current 逐级收集 .gitignore，返回顺序为「根 → 当前」
///
/// 参考 git 的处理方式：每一层子目录都可以有自己的 .gitignore，
/// 子目录规则优先级高于父级（可通过 `!pattern` 取消父级的忽略）。
fn collect_gitignores(project_root: &Path, current: &Path) -> Vec<Gitignore> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut cur = current.to_path_buf();
    loop {
        dirs.push(cur.clone());
        if cur.as_path() == project_root {
            break;
        }
        match cur.parent() {
            Some(parent) if parent.starts_with(project_root) => {
                cur = parent.to_path_buf();
            }
            _ => break,
        }
    }
    dirs.reverse();

    dirs.iter()
        .filter_map(|dir| {
            let gi_path = dir.join(".gitignore");
            if !gi_path.exists() {
                return None;
            }
            let (gi, _err) = Gitignore::new(&gi_path);
            Some(gi)
        })
        .collect()
}

/// 按「根 → 当前」顺序合并 match 结果：后者覆盖前者，支持 `!pattern` 白名单
fn is_path_ignored(gitignores: &[Gitignore], full_path: &Path, is_dir: bool) -> bool {
    let mut ignored = false;
    for gi in gitignores {
        let m = gi.matched(full_path, is_dir);
        if m.is_whitelist() {
            ignored = false;
        } else if m.is_ignore() {
            ignored = true;
        }
    }
    ignored
}

/// 由**一段文本**构建的 `.gitignore` 匹配器(远程文件树用)。
///
/// 本地树走 [`collect_gitignores`],逐级 `Gitignore::new(path)` 读真实文件;
/// SSH 远程项目的 `.gitignore` 是经 SFTP 读来的字节,**不落本地盘**,只能逐行
/// `add_line` 喂进 builder —— 于是需要这一层。
///
/// 落在 mt-project 而不是调用方(`mt_remote`):`ignore` crate 是本
/// crate 的既有依赖,`Gitignore` 也是本模块的内部类型,包一层就不用把它连同
/// 依赖一起暴露给壳层。**匹配一律用相对项目根的 POSIX 路径** —— Windows 的
/// `Path` 语义对 POSIX 绝对路径有歧义(`/a/b` 在 Windows 上不是绝对路径),
/// 相对路径两平台行为一致。
pub struct TextGitignore(Gitignore);

impl TextGitignore {
    /// 逐行喂 `add_line` 构建。单行非法(坏 glob)忽略该行、不影响其余行,
    /// 与 git 自身的行为一致;整体构建失败退化为空规则。
    pub fn from_text(content: &str) -> Self {
        let mut builder = ignore::gitignore::GitignoreBuilder::new("");
        for line in content.lines() {
            let _ = builder.add_line(None, line);
        }
        Self(builder.build().unwrap_or_else(|_| Gitignore::empty()))
    }

    /// `rel_path` 为相对项目根的 POSIX 路径(空串 = 项目根本身,永不忽略)。
    /// 白名单(`!pattern`)由 `Gitignore` 内部按 gitignore 语义处理(后规则覆盖前规则)。
    pub fn is_ignored(&self, rel_path: &str, is_dir: bool) -> bool {
        if rel_path.is_empty() {
            return false;
        }
        self.0.matched(rel_path, is_dir).is_ignore()
    }
}

/// 永远不进文件树、也永远不进搜索的目录名。
pub const ALWAYS_IGNORE: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".next",
    "dist",
    "__pycache__",
    ".superpowers",
];

/// 这一项要不要从文件树 / 搜索里整个藏掉:[`ALWAYS_IGNORE`] 里的目录,外加名为
/// `.git` 的**文件** —— linked worktree 与子模块的根下 `.git` 不是目录,而是一行
/// `gitdir: …` 指针;普通仓库的 `.git` 目录一直是藏着的,它也按同一口径藏。
pub fn is_always_hidden(name: &str, is_dir: bool) -> bool {
    if is_dir {
        ALWAYS_IGNORE.contains(&name)
    } else {
        name == ".git"
    }
}

/// 纯字符串版剥 Windows verbatim 前缀,跨平台可测:
/// - `\\?\C:\foo` → `Some("C:\\foo")`
/// - `\\?\UNC\wsl$\Ubuntu\home` → `Some("\\\\wsl$\\Ubuntu\\home")`
/// - `\\?\UNC\wsl.localhost\Ubuntu\home` → `Some("\\\\wsl.localhost\\Ubuntu\\home")`
/// - Volume GUID `\\?\Volume{...}` 等其他 verbatim 形式 → `None` (保留原样)
/// - 非 verbatim 路径 → `None`
///
/// 剥法本身收在 [`mt_core::path_key::strip_verbatim_prefix`](会话记录定位、
/// 剪贴板路径转换共用);canonicalize 在 WSL UNC 上会产出 `\\?\UNC\` 形式,
/// 不剥前缀的话路径无法直接粘进 shell。这里只留给下面那组字符串用例。
#[cfg(test)]
fn try_strip_windows_verbatim(s: &str) -> Option<String> {
    let stripped = mt_core::path_key::strip_verbatim_prefix(s);
    // 没剥动 = 原串原样借回(长度不变);剥了一定变短(盘符形态少 4 字节、UNC 少 6)
    (stripped.len() != s.len()).then(|| stripped.into_owned())
}

/// Windows 上 `Path::canonicalize()` 会给路径加上 `\\?\` verbatim 前缀
/// (绕过 MAX_PATH 限制),这种形式拖进 shell 不友好。
/// 同时剥掉盘符 `\\?\C:\...` 与 UNC `\\?\UNC\<host>\...` 两种形式;
/// Volume GUID 等其他特殊前缀保留不动;非 Windows 原样返回。
///
/// 实现收在 [`mt_core::path::strip_verbatim`](与 [`mt_core::path::canonicalize`]
/// 同一把尺子),这里保住 `mt_project::fs::strip_verbatim_prefix` 这条公开路径。
/// 要 canonicalize 的地方直接用 `mt_core::path::canonicalize`,不用先调 std 再剥。
pub fn strip_verbatim_prefix(p: PathBuf) -> PathBuf {
    mt_core::path::strip_verbatim(p)
}

/// 校验 target 必须在 project_root 内,防止调用方(UI 里的重命名输入框、
/// 拖放来的路径等)构造 `../../etc/passwd` 之类的路径逃逸出项目根目录。
///
/// project_root 与 target 的父目录会 `canonicalize`,从而解析父级符号链接和
/// `..`;target 叶子本身**不 canonicalize**,避免删除/重命名时把符号链接替换成
/// 它指向的真实路径。`must_exist=true` 用 `symlink_metadata` 检查叶子存在,所以
/// 指向不存在目标的断链也属于一个可操作的既有条目。
///
/// 返回校验后的绝对路径(Windows 上已剥 `\\?\` 前缀),后续 IO 直接用它,
/// 避免重复访问磁盘。
///
/// target 是别的主机上的网络共享时**不碰盘直接拒绝**([`mt_core::path_key::is_foreign_share`]):
/// 终端里 Ctrl+悬停、预览里点链接都拿不可信的路径来问,stat 一下就等于去连那台主机。
/// 项目在映射盘上时 canonical root 是 UNC,两种写法的根都算自己人。
///
/// `pub(crate)`:目录监听([`crate::watch::FsWatcher::watch`])要用同一把尺子
/// 校验待监听目录,不再单独造一份口径不同的实现。
pub(crate) fn verify_under_project_root(
    project_root: &Path,
    target: &Path,
    must_exist: bool,
) -> Result<PathBuf> {
    let root = mt_core::path::canonicalize(project_root)
        .map_err(|e| anyhow!("项目根目录无效: {}: {}", project_root.display(), e))?;

    let raw = target.to_string_lossy();
    if is_foreign_share(&raw, &project_root.to_string_lossy())
        && is_foreign_share(&raw, &root.to_string_lossy())
    {
        bail!(
            "路径不在项目根目录内: {} (root={})",
            target.display(),
            root.display()
        );
    }

    // project_root 自己可能是 symlink。调用方把根本身(包括 `root/.`)作为
    // target 时必须返回 canonical root;普通叶子只 canonicalize 父目录。
    // 判断 root alias 时先看 lstat:项目内“指回根”的叶子 symlink
    // 仍应保留为链接。
    let target_is_root = target == project_root
        || fs::symlink_metadata(target)
            .ok()
            .filter(|meta| !meta.file_type().is_symlink())
            .and_then(|_| mt_core::path::canonicalize(target).ok())
            .is_some_and(|candidate| candidate == root);
    let canon = if target_is_root {
        root.clone()
    } else {
        let parent = target
            .parent()
            .ok_or_else(|| anyhow!("无法获取父目录: {}", target.display()))?;
        let parent_canon = mt_core::path::canonicalize(parent)
            .map_err(|e| anyhow!("父目录不可访问: {}: {}", parent.display(), e))?;
        let name = target
            .file_name()
            .ok_or_else(|| anyhow!("缺少文件名: {}", target.display()))?;
        parent_canon.join(name)
    };

    if !canon.starts_with(&root) {
        bail!(
            "路径不在项目根目录内: {} (root={})",
            canon.display(),
            root.display()
        );
    }
    if must_exist {
        fs::symlink_metadata(&canon)
            .map_err(|e| anyhow!("路径不可访问: {}: {}", target.display(), e))?;
    }
    Ok(canon)
}

/// 内容读取/目录遍历需要跟随叶子 symlink 时使用:先以“不跟随叶子”的
/// 口径确认链接条目本身在项目内,再 canonicalize 目标并二次确认最终路径
/// 仍在项目根内。
fn verify_followed_under_project_root(project_root: &Path, target: &Path) -> Result<PathBuf> {
    let leaf = verify_under_project_root(project_root, target, true)?;
    let root = mt_core::path::canonicalize(project_root)
        .map_err(|e| anyhow!("项目根目录无效: {}: {}", project_root.display(), e))?;
    let followed = mt_core::path::canonicalize(&leaf)
        .map_err(|e| anyhow!("路径不可访问: {}: {}", target.display(), e))?;
    if !followed.starts_with(&root) {
        bail!(
            "路径不在项目根目录内: {} (root={})",
            followed.display(),
            root.display()
        );
    }
    Ok(followed)
}

/// 这个路径能不能交给文件页打开:跟随链接后仍在项目根内,且是个文件。
///
/// 与 [`read_file_content`] 读前那道校验同一把尺子 —— 终端里 Ctrl+悬停判过的路径,
/// 点开时不会再被文件页以「不在项目根内」拒掉。
pub fn is_viewable_file(project_root: &Path, path: &Path) -> bool {
    verify_followed_under_project_root(project_root, path).is_ok_and(|p| p.is_file())
}

/// 项目根**之外**的本地文件:返回跟随链接后的真实路径,文件页以它所在目录为读盘围栏、
/// 只读打开(GUI 会话里 agent 读过的 `~/.claude/...`、`~/.agents/skills/...` 之类)。
///
/// 项目里能开的(见 [`is_viewable_file`])、相对路径、不存在的、不是文件的一律 `None`,
/// 照旧交给项目根那道校验(该报什么错还报什么错)。
///
/// Windows 上的网络共享只认与项目根同一个共享(`\\server\share`;WSL 项目即同一发行版)下的:
/// 别的主机一 stat 就是一次 SMB 连接、交出 NTLM 凭据,点一下文件不该发生这种事。
pub fn external_viewable_file(project_root: &Path, path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    if is_foreign_share(&path.to_string_lossy(), &project_root.to_string_lossy()) {
        return None;
    }
    if is_viewable_file(project_root, path) {
        return None;
    }
    let real = mt_core::path::canonicalize(path).ok()?;
    real.is_file().then_some(real)
}

/// 过滤出有效的目录路径（用于拖拽添加项目时验证）
pub fn filter_directories(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    paths.into_iter().filter(|p| p.is_dir()).collect()
}

/// 列举目录:隐藏 [`ALWAYS_IGNORE`],其余按 .gitignore 打 `ignored` 标记(不隐藏),
/// 排序为「目录优先 → 未忽略优先 → 名称自然序」。
pub fn list_directory(project_root: &Path, path: &Path) -> Result<Vec<FileEntry>> {
    let dir = verify_followed_under_project_root(project_root, path)?;
    if !dir.is_dir() {
        bail!("Not a directory: {}", path.display());
    }
    let gitignores = collect_gitignores(project_root, &dir);
    let mut entries: Vec<FileEntry> = fs::read_dir(&dir)
        .with_context(|| format!("读取目录失败: {}", dir.display()))?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name().to_string_lossy().to_string();
            let is_dir = entry.file_type().ok()?.is_dir();
            let full_path = entry.path();
            // ALWAYS_IGNORE 目录与 worktree 根下的 `.git` 文件仍然完全隐藏
            if is_always_hidden(&name, is_dir) {
                return None;
            }
            let ignored = is_path_ignored(&gitignores, &full_path, is_dir);
            Some(FileEntry {
                name,
                path: full_path,
                is_dir,
                ignored,
            })
        })
        .collect();
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.ignored.cmp(&b.ignored))
            .then_with(|| natural_cmp(&a.name, &b.name))
    });
    Ok(entries)
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileContentResult {
    pub content: String,
    pub is_binary: bool,
    pub too_large: bool,
    /// 文本的编码(见 [`crate::encoding`])。二进制 / 过大的记 [`TextEncoding::Utf8`]
    /// (没有内容,无所谓);[`TextEncoding::Lossy`] = 只读。
    pub encoding: TextEncoding,
    /// 读到的是磁盘上的哪一版,存回去时拿它核对([`save_file_content_within`])。只有本地
    /// 读盘([`read_file_content_within`])才有;远程文档另有自己的基线。
    #[serde(skip)]
    pub stamp: Option<DiskStamp>,
}

/// 文件内容某一版的指纹(长度 + 64 位哈希)。只在本进程内比对,不落盘。
///
/// 不用修改时间:文件系统的时间粒度、保留时间戳的写入工具都会让它漏报,只碰了一下时间戳
/// 又会误报。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskStamp {
    len: u64,
    hash: u64,
}

impl DiskStamp {
    pub fn of(bytes: &[u8]) -> Self {
        let mut hasher = DefaultHasher::new();
        hasher.write(bytes);
        Self {
            len: bytes.len() as u64,
            hash: hasher.finish(),
        }
    }
}

/// [`save_file_content_within`] 发现磁盘上已经不是读进来的那一版,没有写。界面用
/// `anyhow::Error::is` 认出来,换成自己的提示。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExternalChange;

impl std::fmt::Display for ExternalChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("文件已被外部修改,没有写入")
    }
}

impl std::error::Error for ExternalChange {}

impl FileContentResult {
    /// 一份文本内容。
    pub fn text(content: String, encoding: TextEncoding) -> Self {
        Self {
            content,
            is_binary: false,
            too_large: false,
            encoding,
            stamp: None,
        }
    }

    /// 二进制(不读成文本)。
    pub fn binary() -> Self {
        Self {
            content: String::new(),
            is_binary: true,
            too_large: false,
            encoding: TextEncoding::Utf8,
            stamp: None,
        }
    }

    /// 超过 [`MAX_FILE_VIEW_SIZE`](不读内容)。
    pub fn too_large() -> Self {
        Self {
            content: String::new(),
            is_binary: false,
            too_large: true,
            encoding: TextEncoding::Utf8,
            stamp: None,
        }
    }

    /// 整份字节 → 结果。识别顺序见 [`crate::encoding::decode_in`];合法 UTF-8 原样
    /// 返回、不复制。远程文档(`mt-remote`)与本地同一把尺子。
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        match crate::encoding::decode(bytes) {
            Decoded::Text { text, encoding } => Self::text(text, encoding),
            Decoded::Binary => Self::binary(),
        }
    }

    /// 只读:能显示,但解码有损,按原编码写回会把文件写坏。
    pub fn read_only(&self) -> bool {
        !self.is_binary && !self.too_large && !self.encoding.writable()
    }
}

/// 内置查看器/编辑器能打开的最大文件尺寸的**缺省值**,读写两侧共用。
///
/// HTML / Markdown 文件页的上限可在设置里调大(`AppConfig::preview_file_max_bytes`),
/// 由调用方经 `*_within` 系列的 `max_bytes` 传进来;其余入口一律按这个值。
pub const MAX_FILE_VIEW_SIZE: u64 = 1_048_576; // 1MB

/// 上限的显示写法:整 MB 写成 `"10MB"`,否则按 KB(向上取整)。错误文案与界面提示共用。
pub fn format_view_limit(max_bytes: u64) -> String {
    const MB: u64 = 1024 * 1024;
    if max_bytes >= MB && max_bytes.is_multiple_of(MB) {
        format!("{}MB", max_bytes / MB)
    } else {
        format!("{}KB", max_bytes.div_ceil(1024))
    }
}

/// 按缺省上限 [`MAX_FILE_VIEW_SIZE`] 读,即 `read_file_content_within(.., MAX_FILE_VIEW_SIZE)`。
pub fn read_file_content(project_root: &Path, path: &Path) -> Result<FileContentResult> {
    read_file_content_within(project_root, path, MAX_FILE_VIEW_SIZE)
}

/// 读一份文档,超过 `max_bytes` 的报 [`FileContentResult::too_large`](不读内容)。
pub fn read_file_content_within(
    project_root: &Path,
    path: &Path,
    max_bytes: u64,
) -> Result<FileContentResult> {
    let p = verify_followed_under_project_root(project_root, path)?;
    if !p.is_file() {
        bail!("不是文件: {}", path.display());
    }
    let metadata = fs::metadata(&p)?;
    if metadata.len() > max_bytes {
        return Ok(FileContentResult::too_large());
    }
    let bytes = fs::read(&p)?;
    let stamp = DiskStamp::of(&bytes);
    Ok(FileContentResult {
        stamp: Some(stamp),
        ..FileContentResult::from_bytes(bytes)
    })
}

/// 按 UTF-8 写回(`content` 的字节原样落盘),即
/// `write_file_content_as(.., TextEncoding::Utf8)`。
pub fn write_file_content(project_root: &Path, path: &Path, content: &str) -> Result<()> {
    write_file_content_as(project_root, path, content, TextEncoding::Utf8)
}

/// 按缺省上限 [`MAX_FILE_VIEW_SIZE`] 写回,即
/// `write_file_content_within(.., MAX_FILE_VIEW_SIZE)`。
pub fn write_file_content_as(
    project_root: &Path,
    path: &Path,
    content: &str,
    encoding: TextEncoding,
) -> Result<()> {
    write_file_content_within(project_root, path, content, encoding, MAX_FILE_VIEW_SIZE)?;
    Ok(())
}

/// 按编码编成落盘字节,并卡住与读侧同一个上限 `max_bytes`。
///
/// 两道闸都在碰盘之前:编辑器根本打不开超限的文件,超限内容只可能来自绕过编辑器直接调
/// 写入函数的路径,这一层不依赖调用方的约束;UTF-16 一个 ASCII 字符占两字节,编出来的
/// 字节同样不能越过读侧的上限,否则存完就再也打不开了。
fn encode_within(content: &str, encoding: TextEncoding, max_bytes: u64) -> Result<Vec<u8>> {
    if content.len() as u64 > max_bytes {
        bail!("内容过大(>{}),拒绝写入", format_view_limit(max_bytes));
    }
    let bytes = encoding.encode(content)?;
    if bytes.len() as u64 > max_bytes {
        bail!("内容过大(>{}),拒绝写入", format_view_limit(max_bytes));
    }
    Ok(bytes)
}

/// 按文件读进来时的编码写回(UTF-16 带回 BOM;UTF-8 的 BOM 本来就在 `content` 里)。
/// `max_bytes` 与读这份文件时的上限一致([`read_file_content_within`])。
///
/// 编码表示不了 `content` 里的字符、或文件是只读打开的([`TextEncoding::Lossy`]),
/// 在**碰盘之前**报 [`crate::encoding::EncodeError`](界面 `downcast_ref` 出来换成
/// 本地化文案),原文件一字不动 —— 绝不静默写出一个与编辑器里不一样的文件。
///
/// 不管磁盘上现在是什么,直接覆盖;要先核对的走 [`save_file_content_within`]。返回写进去的
/// 那一版的指纹。
pub fn write_file_content_within(
    project_root: &Path,
    path: &Path,
    content: &str,
    encoding: TextEncoding,
    max_bytes: u64,
) -> Result<DiskStamp> {
    save_file_content_within(project_root, path, content, encoding, max_bytes, None)
}

/// 编辑器的保存:磁盘上还是 `expected` 那一版才写,否则一个字节都不动,报 [`ExternalChange`]。
///
/// 目录监听不足以挡住「保存盖掉别人刚写的内容」:事件有延迟、保存后的回声窗口会吞、监听
/// 目录可能没挂上;而 agent 与人同时改一个文件正是这个应用的日常。磁盘上恰好已经是要写的
/// 内容时不算冲突。`expected` 为 `None` = 不核对(见 [`write_file_content_within`])。
///
/// 核对与写入之间仍有一小段空隙(没有可移植的「内容没变才替换」),只在毫秒级。
pub fn save_file_content_within(
    project_root: &Path,
    path: &Path,
    content: &str,
    encoding: TextEncoding,
    max_bytes: u64,
    expected: Option<DiskStamp>,
) -> Result<DiskStamp> {
    let bytes = encode_within(content, encoding, max_bytes)?;
    let p = verify_followed_under_project_root(project_root, path)?;
    if !p.is_file() {
        bail!("不是文件: {}", path.display());
    }
    if let Some(expected) = expected {
        // 长度两头都对不上就不必读全文(可能已经被换成很大的文件)
        let len = fs::metadata(&p)?.len();
        let unchanged = (len == expected.len || len == bytes.len() as u64) && {
            let disk = fs::read(&p)?;
            disk == bytes || DiskStamp::of(&disk) == expected
        };
        if !unchanged {
            return Err(ExternalChange.into());
        }
    }
    atomic_write(&p, &bytes)?;
    Ok(DiskStamp::of(&bytes))
}

pub fn create_file(project_root: &Path, path: &Path) -> Result<()> {
    let p = verify_under_project_root(project_root, path, false)?;
    if path_entry_exists(&p)? {
        bail!("已存在: {}", path.display());
    }
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&p)?;
    Ok(())
}

pub fn create_directory(project_root: &Path, path: &Path) -> Result<()> {
    let p = verify_under_project_root(project_root, path, false)?;
    if path_entry_exists(&p)? {
        bail!("已存在: {}", path.display());
    }
    fs::create_dir(&p)?;
    Ok(())
}

/// 重命名(同目录内改名),返回新的绝对路径。
pub fn rename_entry(project_root: &Path, old_path: &Path, new_name: &str) -> Result<PathBuf> {
    let old_canon = verify_under_project_root(project_root, old_path, true)?;
    let parent = old_canon
        .parent()
        .ok_or_else(|| anyhow!("无法获取父目录"))?;
    let new_path = parent.join(new_name);
    // new_name 可能含 `../` 等,必须再校验一遍新路径仍在 project_root 内
    let new_canon = verify_under_project_root(project_root, &new_path, false)?;
    if path_entry_exists(&new_canon)? {
        bail!("目标已存在: {}", new_canon.display());
    }
    fs::rename(&old_canon, &new_canon)?;
    Ok(new_canon)
}

/// 移动(换父目录、保留原名),返回新的绝对路径。
///
/// 文件树的拖拽移动与「移动到」菜单共用这一条。与 [`rename_entry`] 同一套
/// 校验:源与目标目录都必须在项目根内;另外多三道闸 ——
/// 不能移项目根、目录不能移进自身或其子孙(`fs::rename` 在这种情形下要么报
/// 错要么把整棵树绕成环,不同平台行为不一)、目标已存在时**不覆盖**(与
/// 重命名同一口径,用户改名再移)。
///
/// 源已经在目标目录里(`source.parent == target_dir`)按错误返回:UI 层应当在
/// 那之前就把这种落点判成无效,这里兜底。
pub fn move_entry(project_root: &Path, source: &Path, target_dir: &Path) -> Result<PathBuf> {
    let root = mt_core::path::canonicalize(project_root)
        .map_err(|e| anyhow!("项目根目录无效: {}: {}", project_root.display(), e))?;
    let source_canon = verify_under_project_root(project_root, source, true)?;
    if source_canon == root {
        bail!("不能移动项目根目录");
    }
    let target_dir_canon = verify_under_project_root(project_root, target_dir, true)?;
    if !target_dir_canon.is_dir() {
        bail!("目标不是目录: {}", target_dir.display());
    }
    let name = source_canon
        .file_name()
        .ok_or_else(|| anyhow!("缺少文件名: {}", source.display()))?;
    let destination = target_dir_canon.join(name);
    if destination == source_canon {
        bail!("已在该目录中: {}", source.display());
    }
    let source_is_dir = fs::symlink_metadata(&source_canon)
        .with_context(|| format!("读取源条目失败: {}", source_canon.display()))?
        .is_dir();
    if source_is_dir && target_dir_canon.starts_with(&source_canon) {
        bail!(
            "不能把目录移动到自身或其子目录: {} → {}",
            source.display(),
            target_dir.display()
        );
    }
    if path_entry_exists(&destination)? {
        bail!("目标已存在: {}", destination.display());
    }
    fs::rename(&source_canon, &destination)
        .with_context(|| format!("移动失败: {} → {}", source.display(), destination.display()))?;
    Ok(destination)
}

/// 本地复制遇到同名目标时的落盘策略。`Skip` 由批处理层在调用本函数前
/// 处理;这一层只负责两种真正会写盘的行为。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CopyConflictPolicy {
    KeepBoth,
    Overwrite,
}

/// 外部拖入等批量复制遇到同名目标时的冲突策略。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExternalCopyStrategy {
    Skip,
    KeepBoth,
    Overwrite,
}

/// 为文件或目录生成第一个尚未占用的 VS Code 风格副本路径。
///
/// 文件只把后缀插入最后一个扩展名前:`a.tar.gz` → `a.tar copy.gz`;
/// 目录名不解析扩展:`folder.v1` → `folder.v1 copy`。存在性检查使用
/// `symlink_metadata`,所以断链同样占用名称,不会被新文件意外跟随覆盖。
pub fn keep_both_path(path: &Path, is_dir: bool) -> Result<PathBuf> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("无法获取父目录: {}", path.display()))?;
    let name = path
        .file_name()
        .ok_or_else(|| anyhow!("缺少文件名: {}", path.display()))?;

    for copy_number in 1u64.. {
        let candidate = parent.join(keep_both_name(name, is_dir, copy_number));
        if !path_entry_exists(&candidate)? {
            return Ok(candidate);
        }
    }
    unreachable!("u64 副本序号耗尽")
}

/// 在同一个本地项目内递归复制一个文件或目录,返回实际目标路径。
///
/// - `KeepBoth`:同名时生成 ` copy` / ` copy 2` 路径;
/// - `Overwrite`:文件使用 temp + backup-swap,目录与目录递归合并且保留
///   目标独有项;
/// - 叶子或树内 symlink、socket、FIFO、device 一律报 unsupported,绝不跟随。
///
/// 目录合并按条目提交,不是整棵树事务:中途 IO 失败时,此前成功的条目会
/// 保留,调用方应把错误作为“部分完成”展示,不能宣称整批回滚。
pub fn copy_entry(
    project_root: &Path,
    source: &Path,
    destination: &Path,
    policy: CopyConflictPolicy,
) -> Result<PathBuf> {
    let root = mt_core::path::canonicalize(project_root)
        .map_err(|e| anyhow!("项目根目录无效: {}: {}", project_root.display(), e))?;
    let source = verify_under_project_root(project_root, source, true)?;
    let source_meta = fs::symlink_metadata(&source)
        .with_context(|| format!("读取源条目失败: {}", source.display()))?;
    if source == root {
        bail!("不能复制项目根目录");
    }
    if source_meta.file_type().is_symlink() {
        bail!("不支持复制符号链接: {}", source.display());
    }
    if !source_meta.is_dir() && !source_meta.is_file() {
        bail!("不支持复制特殊文件: {}", source.display());
    }

    let requested_target = verify_under_project_root(project_root, destination, false)?;
    ensure_copyable_tree(&source, &source_meta)?;
    copy_verified_entry(&root, &source, &source_meta, &requested_target, policy)
}

struct PreparedExternalSource {
    source: PathBuf,
    meta: fs::Metadata,
    name: OsString,
}

fn prepare_external_copy_batch(
    project_root: &Path,
    target_dir: &Path,
    sources: &[PathBuf],
) -> Result<(PathBuf, PathBuf, Vec<PreparedExternalSource>)> {
    let root = mt_core::path::canonicalize(project_root)
        .map_err(|e| anyhow!("项目根目录无效: {}: {}", project_root.display(), e))?;
    let target_dir_canon = verify_followed_under_project_root(project_root, target_dir)?;
    if !target_dir_canon.is_dir() {
        bail!("目标不是目录: {}", target_dir.display());
    }

    let mut prepared = Vec::with_capacity(sources.len());
    for raw_source in sources {
        let raw_name = raw_source
            .file_name()
            .ok_or_else(|| anyhow!("缺少文件名: {}", raw_source.display()))?;
        let parent = raw_source
            .parent()
            .ok_or_else(|| anyhow!("无法获取父目录: {}", raw_source.display()))?;
        let parent_canon = mt_core::path::canonicalize(parent)
            .map_err(|e| anyhow!("源父目录不可访问: {}: {}", parent.display(), e))?;
        let clean_leaf = parent_canon.join(raw_name);
        let raw_meta = fs::symlink_metadata(&clean_leaf)
            .with_context(|| format!("读取源条目失败: {}", raw_source.display()))?;
        if raw_meta.file_type().is_symlink() {
            bail!("不支持复制符号链接: {}", raw_source.display());
        }
        if !raw_meta.is_dir() && !raw_meta.is_file() {
            bail!("不支持复制特殊文件: {}", raw_source.display());
        }

        // 确认叶子不是符号链接后再做物理规范化,统一 Windows 盘上的真实大小写
        // 以防大小写不一致绕过 `starts_with` 自包含检查;随后复核父目录未跳转、
        // 元数据未在竞态窗口内变成符号链接。
        let source_canon = mt_core::path::canonicalize(&clean_leaf)
            .with_context(|| format!("源路径不可访问: {}", raw_source.display()))?;
        let meta = fs::symlink_metadata(&source_canon)
            .with_context(|| format!("读取源条目失败: {}", raw_source.display()))?;
        ensure_entry_unchanged(&clean_leaf, &raw_meta, &meta)?;
        if source_canon.parent() != Some(parent_canon.as_path()) {
            bail!(
                "文件操作期间条目发生变化或变为符号链接: {}",
                raw_source.display()
            );
        }
        if source_canon == root {
            bail!("不能复制项目根目录: {}", raw_source.display());
        }
        if meta.is_dir() && target_dir_canon.starts_with(&source_canon) {
            bail!(
                "不能把目录复制到自身或其子目录: {} → {}",
                raw_source.display(),
                target_dir.display()
            );
        }
        ensure_copyable_tree(&source_canon, &meta)?;
        let name = source_canon
            .file_name()
            .ok_or_else(|| anyhow!("缺少文件名: {}", raw_source.display()))?
            .to_os_string();
        prepared.push(PreparedExternalSource {
            source: source_canon,
            meta,
            name,
        });
    }

    Ok((root, target_dir_canon, prepared))
}

fn batch_conflict_key(target_dir: &Path, name: &OsStr) -> OsString {
    let case_insensitive = (cfg!(windows)
        && mt_core::parse_wsl_unc(&target_dir.to_string_lossy()).is_none())
        || cfg!(target_os = "macos");
    if case_insensitive && let Some(s) = name.to_str() {
        OsString::from(s.to_lowercase())
    } else {
        name.to_os_string()
    }
}

/// 扫描一批外部源路径复制到本地项目目录时的顶层同名冲突(含同批次重名),并在弹窗前
/// 先完成整批源与落点的合法性预检(拒绝符号链接、特殊文件、项目根或祖先目录拖入自身子树)。
pub fn external_copy_conflicts(
    project_root: &Path,
    target_dir: &Path,
    sources: &[PathBuf],
) -> Result<Vec<String>> {
    use std::collections::HashSet;

    let (_root, target_dir_canon, prepared) =
        prepare_external_copy_batch(project_root, target_dir, sources)?;
    let mut seen = HashSet::with_capacity(prepared.len());
    let mut reported = HashSet::new();
    let mut conflicts = Vec::new();
    for item in &prepared {
        let key = batch_conflict_key(&target_dir_canon, &item.name);
        let repeated_in_batch = !seen.insert(key.clone());
        let exists_on_disk = path_entry_exists(&target_dir_canon.join(&item.name))?;
        if (exists_on_disk || repeated_in_batch) && reported.insert(key) {
            conflicts.push(item.name.to_string_lossy().into_owned());
        }
    }
    Ok(conflicts)
}

/// 将一批外部文件或文件夹递归复制到项目内的 `target_dir`,返回实际落盘的顶层目标路径。
///
/// 写盘前先对整批条目完成合法性预检(符号链接、特殊文件、自包含、Overwrite 下的同源覆盖),
/// 任一条目预检不过即在零写入状态下直接报错。
pub fn copy_external_entries(
    project_root: &Path,
    target_dir: &Path,
    sources: &[PathBuf],
    strategy: ExternalCopyStrategy,
) -> Result<Vec<PathBuf>> {
    let (root, target_dir_canon, prepared) =
        prepare_external_copy_batch(project_root, target_dir, sources)?;

    if strategy == ExternalCopyStrategy::Overwrite {
        for item in &prepared {
            let requested_target = target_dir_canon.join(&item.name);
            validate_overwrite_target(&root, &item.source, item.meta.is_dir(), &requested_target)?;
        }
    }

    let mut copied = Vec::with_capacity(prepared.len());
    for item in &prepared {
        let requested_target = target_dir_canon.join(&item.name);
        match strategy {
            ExternalCopyStrategy::Skip => {
                if path_entry_exists(&requested_target)? {
                    continue;
                }
                validate_copy_target(&root, &item.source, item.meta.is_dir(), &requested_target)?;
                match copy_entry_to_new(&item.source, &item.meta, &requested_target) {
                    Ok(()) => copied.push(requested_target),
                    Err(e) if error_is_already_exists(&e) => continue,
                    Err(e) => return Err(e),
                }
            }
            ExternalCopyStrategy::KeepBoth => {
                let actual = copy_verified_entry(
                    &root,
                    &item.source,
                    &item.meta,
                    &requested_target,
                    CopyConflictPolicy::KeepBoth,
                )?;
                copied.push(actual);
            }
            ExternalCopyStrategy::Overwrite => {
                let actual = copy_verified_entry(
                    &root,
                    &item.source,
                    &item.meta,
                    &requested_target,
                    CopyConflictPolicy::Overwrite,
                )?;
                copied.push(actual);
            }
        }
    }
    Ok(copied)
}

fn copy_verified_entry(
    root: &Path,
    source: &Path,
    source_meta: &fs::Metadata,
    requested_target: &Path,
    policy: CopyConflictPolicy,
) -> Result<PathBuf> {
    let requested_exists = path_entry_exists(requested_target)?;

    if policy == CopyConflictPolicy::KeepBoth {
        let mut target = if requested_exists {
            keep_both_path(requested_target, source_meta.is_dir())?
        } else {
            requested_target.to_path_buf()
        };
        loop {
            validate_copy_target(root, source, source_meta.is_dir(), &target)?;
            match copy_entry_to_new(source, source_meta, &target) {
                Ok(()) => return Ok(target),
                Err(e) if error_is_already_exists(&e) => {
                    // 列目录/选名之后的竞态由排他创建裁决;被抢占就重新生成
                    // 下一后缀,不能把并发者的条目静默覆盖掉。
                    target = keep_both_path(requested_target, source_meta.is_dir())?;
                }
                Err(e) => return Err(e),
            }
        }
    }

    validate_overwrite_target(root, source, source_meta.is_dir(), requested_target)?;
    if path_entry_exists(requested_target)? {
        overwrite_entry(source, source_meta, requested_target)?;
    } else {
        match copy_entry_to_new(source, source_meta, requested_target) {
            Ok(()) => {}
            Err(e) if error_is_already_exists(&e) => {
                // 预检后出现的新冲突仍遵循 Overwrite,而不是随机报
                // AlreadyExists。
                validate_overwrite_target(root, source, source_meta.is_dir(), requested_target)?;
                overwrite_entry(source, source_meta, requested_target)?;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(requested_target.to_path_buf())
}

fn validate_overwrite_target(
    root: &Path,
    source: &Path,
    source_is_dir: bool,
    requested_target: &Path,
) -> Result<()> {
    validate_copy_target(root, source, source_is_dir, requested_target)?;
    // 大小写不敏感盘上若目标已存在但大小写与源叶子名不同(如磁盘上是 `SUB`,源是
    // `SUB/nested/sub`),字面量 `Path::starts_with` 认不出包含关系;对非链接既有目标
    // 取物理规范化路径再核一次。
    if let Ok(meta) = fs::symlink_metadata(requested_target)
        && !meta.file_type().is_symlink()
        && let Ok(existing_canon) = mt_core::path::canonicalize(requested_target)
    {
        validate_copy_target(root, source, source_is_dir, &existing_canon)?;
    }
    Ok(())
}

fn validate_copy_target(
    root: &Path,
    source: &Path,
    source_is_dir: bool,
    target: &Path,
) -> Result<()> {
    if target == root {
        bail!("不能覆盖项目根目录");
    }
    if source == target {
        bail!("源路径与目标路径相同: {}", source.display());
    }
    if source_is_dir && (target.starts_with(source) || source.starts_with(target)) {
        bail!(
            "源目录与目标目录不能互相包含: {} → {}",
            source.display(),
            target.display()
        );
    }
    Ok(())
}

fn error_is_already_exists(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io_error| io_error.kind() == std::io::ErrorKind::AlreadyExists)
    })
}

fn keep_both_name(name: &OsStr, is_dir: bool, copy_number: u64) -> OsString {
    let suffix = if copy_number == 1 {
        " copy".to_string()
    } else {
        format!(" copy {copy_number}")
    };

    if is_dir {
        let mut result = OsString::from(name);
        result.push(suffix);
        return result;
    }

    let name_path = Path::new(name);
    let stem = name_path.file_stem().unwrap_or(name);
    let mut result = OsString::from(stem);
    result.push(suffix);
    if let Some(extension) = name_path.extension() {
        result.push(".");
        result.push(extension);
    }
    result
}

fn path_entry_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("检查路径失败: {}", path.display())),
    }
}

fn ensure_copyable_tree(path: &Path, metadata: &fs::Metadata) -> Result<()> {
    let current = fs::symlink_metadata(path)
        .with_context(|| format!("读取源条目失败: {}", path.display()))?;
    ensure_entry_unchanged(path, metadata, &current)?;
    let file_type = current.file_type();
    if file_type.is_symlink() {
        bail!("不支持复制符号链接: {}", path.display());
    }
    if file_type.is_file() {
        return Ok(());
    }
    if !file_type.is_dir() {
        bail!("不支持复制特殊文件: {}", path.display());
    }

    let entries =
        fs::read_dir(path).with_context(|| format!("读取目录失败: {}", path.display()))?;
    let after_open = fs::symlink_metadata(path)
        .with_context(|| format!("重新读取源目录失败: {}", path.display()))?;
    ensure_entry_unchanged(path, &current, &after_open)?;
    for entry in entries {
        let entry = entry.with_context(|| format!("读取目录项失败: {}", path.display()))?;
        let current_parent = fs::symlink_metadata(path)
            .with_context(|| format!("重新读取源目录失败: {}", path.display()))?;
        ensure_entry_unchanged(path, &after_open, &current_parent)?;
        let child = entry.path();
        let child_meta = fs::symlink_metadata(&child)
            .with_context(|| format!("读取源条目失败: {}", child.display()))?;
        ensure_copyable_tree(&child, &child_meta)?;
    }
    Ok(())
}

fn copy_entry_to_new(source: &Path, source_meta: &fs::Metadata, target: &Path) -> Result<()> {
    if source_meta.file_type().is_symlink() {
        bail!("不支持复制符号链接: {}", source.display());
    }
    if !source_meta.is_dir() && !source_meta.is_file() {
        bail!("不支持复制特殊文件: {}", source.display());
    }
    // 新建/KeepBoth 必须以排他创建为最终仲裁。标准库没有跨平台的
    // rename-no-replace;先检查再 rename 在 Unix 会覆盖竞态创建的目标。
    // 因此直接以 create_new/create_dir 创建最终路径,失败时由下层清理半成品。
    if source_meta.is_dir() {
        copy_directory_to_new(source, source_meta, target)
    } else {
        copy_regular_file_to_new(source, source_meta, target)
    }
}

fn copy_regular_file_to_new(
    source: &Path,
    source_meta: &fs::Metadata,
    target: &Path,
) -> Result<()> {
    if !source_meta.is_file() || source_meta.file_type().is_symlink() {
        bail!("源条目不是普通文件: {}", source.display());
    }
    let before_open = fs::symlink_metadata(source)
        .with_context(|| format!("重新读取源文件失败: {}", source.display()))?;
    ensure_entry_unchanged(source, source_meta, &before_open)?;
    let mut input =
        fs::File::open(source).with_context(|| format!("打开源文件失败: {}", source.display()))?;
    let opened_meta = input
        .metadata()
        .with_context(|| format!("读取已打开源文件失败: {}", source.display()))?;
    ensure_entry_unchanged(source, &before_open, &opened_meta)?;
    let after_open = fs::symlink_metadata(source)
        .with_context(|| format!("重新读取源文件失败: {}", source.display()))?;
    ensure_entry_unchanged(source, &opened_meta, &after_open)?;
    // `create_new` 成功后才进入清理分支;若并发者抢先占用 target,绝不能把
    // 对方创建的文件当成自己的半成品删掉。
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)
        .with_context(|| format!("创建目标文件失败: {}", target.display()))?;
    let result = (|| -> Result<()> {
        std::io::copy(&mut input, &mut output)
            .with_context(|| format!("复制文件失败: {}", source.display()))?;
        output
            .flush()
            .with_context(|| format!("刷新目标文件失败: {}", target.display()))?;
        let _ = output.sync_all();
        fs::set_permissions(target, source_meta.permissions())
            .with_context(|| format!("复制文件权限失败: {}", target.display()))?;
        Ok(())
    })();
    drop(output);
    if result.is_err() {
        let _ = fs::remove_file(target);
    }
    result
}

fn copy_directory_to_new(source: &Path, source_meta: &fs::Metadata, target: &Path) -> Result<()> {
    if !source_meta.is_dir() || source_meta.file_type().is_symlink() {
        bail!("源条目不是普通目录: {}", source.display());
    }
    fs::create_dir(target).with_context(|| format!("创建目标目录失败: {}", target.display()))?;
    let result = (|| -> Result<()> {
        let before_open = fs::symlink_metadata(source)
            .with_context(|| format!("重新读取源目录失败: {}", source.display()))?;
        ensure_entry_unchanged(source, source_meta, &before_open)?;
        let entries =
            fs::read_dir(source).with_context(|| format!("读取目录失败: {}", source.display()))?;
        let after_open = fs::symlink_metadata(source)
            .with_context(|| format!("重新读取源目录失败: {}", source.display()))?;
        ensure_entry_unchanged(source, &before_open, &after_open)?;
        for entry in entries {
            let entry = entry.with_context(|| format!("读取目录项失败: {}", source.display()))?;
            let current_parent = fs::symlink_metadata(source)
                .with_context(|| format!("重新读取源目录失败: {}", source.display()))?;
            ensure_entry_unchanged(source, &after_open, &current_parent)?;
            let child_source = entry.path();
            let child_target = target.join(entry.file_name());
            let child_meta = fs::symlink_metadata(&child_source)
                .with_context(|| format!("读取源条目失败: {}", child_source.display()))?;
            if child_meta.is_dir() {
                copy_directory_to_new(&child_source, &child_meta, &child_target)?;
            } else if child_meta.is_file() {
                copy_regular_file_to_new(&child_source, &child_meta, &child_target)?;
            } else if child_meta.file_type().is_symlink() {
                bail!("不支持复制符号链接: {}", child_source.display());
            } else {
                bail!("不支持复制特殊文件: {}", child_source.display());
            }
        }
        fs::set_permissions(target, source_meta.permissions())
            .with_context(|| format!("复制目录权限失败: {}", target.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(target);
    }
    result
}

/// 防止预检与实际打开之间的普通路径被替换成 symlink/另一条目。Unix 额外
/// 比较 `(dev, ino)`;其他平台至少比较不跟随链接得到的条目类型。它不能
/// 替代 OS 级 openat/no-follow capability,但能关闭普通并发替换窗口并保证
/// 检测到的 symlink 永远不会进入复制读取。
fn ensure_entry_unchanged(
    path: &Path,
    expected: &fs::Metadata,
    actual: &fs::Metadata,
) -> Result<()> {
    let expected_type = expected.file_type();
    let actual_type = actual.file_type();
    if expected_type.is_symlink()
        || actual_type.is_symlink()
        || expected_type.is_dir() != actual_type.is_dir()
        || expected_type.is_file() != actual_type.is_file()
    {
        bail!("文件操作期间条目发生变化或变为符号链接: {}", path.display());
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if expected.dev() != actual.dev() || expected.ino() != actual.ino() {
            bail!("文件操作期间条目被替换: {}", path.display());
        }
    }
    Ok(())
}

fn overwrite_entry(source: &Path, source_meta: &fs::Metadata, target: &Path) -> Result<()> {
    let target_meta = fs::symlink_metadata(target)
        .with_context(|| format!("读取目标条目失败: {}", target.display()))?;
    if source_meta.is_dir() && target_meta.is_dir() && !target_meta.file_type().is_symlink() {
        return merge_directories(source, source_meta, target, &target_meta);
    }

    let (staging_container, staging) = stage_entry(source, source_meta, target)?;
    replace_with_backup(&staging, &staging_container, target)
}

fn stage_entry(
    source: &Path,
    source_meta: &fs::Metadata,
    target: &Path,
) -> Result<(PathBuf, PathBuf)> {
    let container = create_unique_operation_dir(target, "copy")?;
    let staging = container.join("entry");
    let result = if source_meta.is_dir() {
        copy_directory_to_new(source, source_meta, &staging)
    } else {
        copy_regular_file_to_new(source, source_meta, &staging)
    };
    if let Err(e) = result {
        let _ = remove_path_no_follow(&container);
        return Err(e);
    }
    Ok((container, staging))
}

fn merge_directories(
    source: &Path,
    expected_source: &fs::Metadata,
    target: &Path,
    expected_target: &fs::Metadata,
) -> Result<()> {
    let source_before = fs::symlink_metadata(source)
        .with_context(|| format!("重新读取源目录失败: {}", source.display()))?;
    ensure_entry_unchanged(source, expected_source, &source_before)?;
    let target_before = fs::symlink_metadata(target)
        .with_context(|| format!("重新读取目标目录失败: {}", target.display()))?;
    ensure_entry_unchanged(target, expected_target, &target_before)?;
    let entries =
        fs::read_dir(source).with_context(|| format!("读取目录失败: {}", source.display()))?;
    let source_after = fs::symlink_metadata(source)
        .with_context(|| format!("重新读取源目录失败: {}", source.display()))?;
    ensure_entry_unchanged(source, &source_before, &source_after)?;

    for entry in entries {
        let entry = entry.with_context(|| format!("读取目录项失败: {}", source.display()))?;
        let current_source = fs::symlink_metadata(source)
            .with_context(|| format!("重新读取源目录失败: {}", source.display()))?;
        ensure_entry_unchanged(source, &source_after, &current_source)?;
        let current_target = fs::symlink_metadata(target)
            .with_context(|| format!("重新读取目标目录失败: {}", target.display()))?;
        ensure_entry_unchanged(target, &target_before, &current_target)?;
        let child_source = entry.path();
        let child_target = target.join(entry.file_name());
        let source_meta = fs::symlink_metadata(&child_source)
            .with_context(|| format!("读取源条目失败: {}", child_source.display()))?;

        if !path_entry_exists(&child_target)? {
            copy_entry_to_new(&child_source, &source_meta, &child_target)?;
            continue;
        }

        let target_meta = fs::symlink_metadata(&child_target)
            .with_context(|| format!("读取目标条目失败: {}", child_target.display()))?;
        if source_meta.is_dir() && target_meta.is_dir() && !target_meta.file_type().is_symlink() {
            merge_directories(&child_source, &source_meta, &child_target, &target_meta)?;
        } else {
            overwrite_entry(&child_source, &source_meta, &child_target)?;
        }
    }
    Ok(())
}

fn unique_operation_path(target: &Path, kind: &str) -> Result<PathBuf> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let parent = target
        .parent()
        .ok_or_else(|| anyhow!("无法获取父目录: {}", target.display()))?;
    let name = target
        .file_name()
        .ok_or_else(|| anyhow!("缺少文件名: {}", target.display()))?;
    loop {
        let seq = COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
        let mut candidate_name = OsString::from(".");
        candidate_name.push(name);
        candidate_name.push(format!(".mt-{kind}-{}-{seq}", std::process::id()));
        let candidate = parent.join(candidate_name);
        if !path_entry_exists(&candidate)? {
            return Ok(candidate);
        }
    }
}

fn replace_with_backup(staging: &Path, staging_container: &Path, target: &Path) -> Result<()> {
    let backup_container = match create_unique_operation_dir(target, "backup") {
        Ok(path) => path,
        Err(e) => {
            let _ = remove_path_no_follow(staging_container);
            return Err(e);
        }
    };
    // container 由 create_dir 排他创建,其内部名称只归本次操作所有,避免
    // `rename(target, backup)` 覆盖并发者抢占的同级 backup 路径。
    let backup = backup_container.join("entry");
    if let Err(e) = fs::rename(target, &backup) {
        let _ = remove_path_no_follow(staging_container);
        let _ = fs::remove_dir(&backup_container);
        return Err(e).with_context(|| format!("备份既有目标失败: {}", target.display()));
    }

    if let Err(promote_error) = fs::rename(staging, target) {
        let rollback_result = fs::rename(&backup, target);
        let _ = remove_path_no_follow(staging_container);
        if let Err(rollback_error) = rollback_result {
            bail!(
                "提交覆盖结果失败且恢复备份失败: {}: {}; rollback: {}; backup: {}",
                target.display(),
                promote_error,
                rollback_error,
                backup.display()
            );
        }
        let _ = fs::remove_dir(&backup_container);
        return Err(promote_error)
            .with_context(|| format!("提交覆盖结果失败: {}", target.display()));
    }

    let staging_cleanup = fs::remove_dir(staging_container).err();
    remove_path_no_follow(&backup)
        .with_context(|| format!("覆盖成功但清理备份失败: {}", backup.display()))?;
    fs::remove_dir(&backup_container)
        .with_context(|| format!("清理备份目录失败: {}", backup_container.display()))?;
    if let Some(e) = staging_cleanup {
        return Err(e)
            .with_context(|| format!("清理暂存目录失败: {}", staging_container.display()));
    }
    Ok(())
}

fn create_unique_operation_dir(target: &Path, kind: &str) -> Result<PathBuf> {
    loop {
        let candidate = unique_operation_path(target, kind)?;
        match fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(e)
                    .with_context(|| format!("创建操作目录失败: {}", candidate.display()));
            }
        }
    }
}

fn remove_path_no_follow(path: &Path) -> Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(e).with_context(|| format!("读取待删除条目失败: {}", path.display()));
        }
    };

    if metadata.file_type().is_symlink() {
        // Unix 的目录 symlink 用 remove_file;Windows 目录 symlink 通常要求
        // remove_dir。先走不跟随的 remove_file,失败后仅对 symlink 回退 remove_dir。
        return match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(file_error) => fs::remove_dir(path).map_err(|dir_error| {
                anyhow!(
                    "删除符号链接失败: {}: {}; remove_dir: {}",
                    path.display(),
                    file_error,
                    dir_error
                )
            }),
        };
    }
    if metadata.is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

/// 删除前的校验,返回校验后的路径(Windows 上已剥 `\\?\`),删除直接对它下手。
///
/// 永久删除([`delete_entry`])与「移到回收站」(mt-app 的 `file_tree::recycle`)共用这一把
/// 尺子,两条路的安全口径不会各说各话:条目必须在项目根内 —— 父目录跟随链接后仍在根内,
/// **叶子本身不跟随**(删的是链接 / junction 自己,不是它指向的内容);也不能是项目根本身。
pub fn resolve_deletable_entry(project_root: &Path, path: &Path) -> Result<PathBuf> {
    let target = verify_under_project_root(project_root, path, true)?;
    // 多一道保险:绝不允许删除项目根目录本身
    // 必须与 verify_under_project_root 同样走 mt_core::path::canonicalize(剥掉 `\\?\`),
    // 否则与它返回的 target 形式不一致
    let root = mt_core::path::canonicalize(project_root)?;
    if target == root {
        bail!("不能删除项目根目录");
    }
    Ok(target)
}

pub fn delete_entry(project_root: &Path, path: &Path) -> Result<()> {
    let target = resolve_deletable_entry(project_root, path)?;
    remove_path_no_follow(&target)
}

/// 按缺省上限 [`MAX_FILE_VIEW_SIZE`] 重建,即
/// `recreate_file_content_within(.., MAX_FILE_VIEW_SIZE)`。
pub fn recreate_file_content_as(
    project_root: &Path,
    path: &Path,
    content: &str,
    encoding: TextEncoding,
) -> Result<()> {
    recreate_file_content_within(project_root, path, content, encoding, MAX_FILE_VIEW_SIZE)?;
    Ok(())
}

/// 文件页签「文件已被删除」之后的保存:按原路径把文件重新建出来,再按编码写入 —— 这是
/// 用户明确选了保存的结果。
///
/// 父目录也一起被删了的,在项目根内逐级补建:最近一级还在的祖先跟随链接后必须仍在根内、
/// 是目录,它下面缺的每一段都只能是普通名字(没有 `..`、根、盘符)。文件已经在了(别处
/// 先建了回来)就是普通的覆盖写。编码表示不了 / 超限的拒绝都在碰盘之前,与
/// [`write_file_content_within`] 同一口径;最后那一下写入也走它(跟随链接后再校验一次)。
pub fn recreate_file_content_within(
    project_root: &Path,
    path: &Path,
    content: &str,
    encoding: TextEncoding,
    max_bytes: u64,
) -> Result<DiskStamp> {
    encode_within(content, encoding, max_bytes)?;
    if !path_entry_exists(path)? {
        let parent = path
            .parent()
            .ok_or_else(|| anyhow!("无法获取父目录: {}", path.display()))?;
        // 从父目录往上找最近一级还在的祖先,沿途缺的名字倒着记下
        let mut existing = parent;
        let mut missing: Vec<&OsStr> = Vec::new();
        while !path_entry_exists(existing)? {
            match existing.components().next_back() {
                Some(std::path::Component::Normal(name)) => missing.push(name),
                _ => bail!("无法重建父目录: {}", parent.display()),
            }
            existing = existing
                .parent()
                .ok_or_else(|| anyhow!("无法重建父目录: {}", parent.display()))?;
        }
        let root = mt_core::path::canonicalize(project_root)
            .map_err(|e| anyhow!("项目根目录无效: {}: {}", project_root.display(), e))?;
        let mut dir = mt_core::path::canonicalize(existing)
            .map_err(|e| anyhow!("父目录不可访问: {}: {}", existing.display(), e))?;
        if !dir.starts_with(&root) || !dir.is_dir() {
            bail!(
                "路径不在项目根目录内: {} (root={})",
                dir.display(),
                root.display()
            );
        }
        for name in missing.iter().rev() {
            dir.push(name);
            match fs::create_dir(&dir) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && dir.is_dir() => {}
                Err(e) => {
                    return Err(e).with_context(|| format!("创建目录失败: {}", dir.display()));
                }
            }
        }
        let leaf = verify_under_project_root(project_root, path, false)?;
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&leaf)
        {
            Ok(_) => {}
            // 这一会儿被别处建了回来:交给下面的普通写入去校验(是不是文件、跟随后在不在根内)
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => {
                return Err(e).with_context(|| format!("创建文件失败: {}", leaf.display()));
            }
        }
    }
    write_file_content_within(project_root, path, content, encoding, max_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn always_ignore_contains_common_build_dirs() {
        assert!(ALWAYS_IGNORE.contains(&".git"));
        assert!(ALWAYS_IGNORE.contains(&"node_modules"));
        assert!(ALWAYS_IGNORE.contains(&"target"));
    }

    /// `.git` 不论是目录(普通仓库)还是文件(linked worktree / 子模块)都藏;
    /// 其余黑名单只认目录 —— 叫 `target` 的文件照常显示。
    #[test]
    fn always_hidden_covers_git_file_but_not_other_files() {
        assert!(is_always_hidden(".git", true));
        assert!(is_always_hidden(".git", false));
        assert!(is_always_hidden("node_modules", true));
        assert!(!is_always_hidden("node_modules", false));
        assert!(!is_always_hidden("target", false));
        assert!(!is_always_hidden(".gitignore", false));
        assert!(!is_always_hidden("src", true));
    }

    /// worktree 设为项目后,根下那个 `.git` 指针文件不进文件树(第四轮 E2E A14)。
    #[test]
    fn list_directory_hides_worktree_git_file() {
        let root = std::env::temp_dir().join(format!(
            "mini-term-fs-gitfile-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join(".git"), "gitdir: D:/repo/.git/worktrees/wt\n").unwrap();
        fs::write(root.join(".gitignore"), "").unwrap();
        let names: Vec<String> = list_directory(&root, &root)
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(names, vec!["src", ".gitignore"]);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn is_path_ignored_empty_returns_false() {
        assert!(!is_path_ignored(&[], Path::new("/any/path"), false));
    }

    // --- TextGitignore(远程文件树的根 .gitignore 匹配)---
    // 三条断言自 `src-tauri/src/remote_ssh.rs` 的同名测试原样搬来:
    // 那边的 `build_remote_gitignore` + `is_remote_entry_ignored` 就是这一层。

    #[test]
    fn text_gitignore_matches_relative_paths() {
        let gi = TextGitignore::from_text("node_modules/\n*.log\nbuild/\n");
        assert!(gi.is_ignored("node_modules", true));
        assert!(gi.is_ignored("app.log", false));
        assert!(gi.is_ignored("src/deep/trace.log", false));
        assert!(gi.is_ignored("src/build", true));
        assert!(!gi.is_ignored("src/main.rs", false));
        // 目录规则(尾 `/`)不忽略同名文件
        assert!(!gi.is_ignored("build", false));
    }

    #[test]
    fn text_gitignore_supports_whitelist_override() {
        let gi = TextGitignore::from_text("*.log\n!keep.log\n");
        assert!(gi.is_ignored("a.log", false));
        assert!(!gi.is_ignored("keep.log", false));
    }

    #[test]
    fn text_gitignore_empty_and_invalid_lines_are_safe() {
        let gi = TextGitignore::from_text("");
        assert!(!gi.is_ignored("anything", false));
        // 空相对路径(项目根本身)永不忽略
        let gi2 = TextGitignore::from_text("*\n");
        assert!(!gi2.is_ignored("", true));
        // 坏 glob 只废掉那一行,其余规则照常生效
        let gi3 = TextGitignore::from_text("[unclosed\n*.tmp\n");
        assert!(gi3.is_ignored("a.tmp", false));
    }

    #[test]
    fn atomic_write_creates_and_overwrites() {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("mini-term-atomic-{ts}"));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("conf.json");

        // 目标不存在 → 创建
        atomic_write(&target, b"first").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "first");

        // 目标已存在 → 原子覆盖(Windows 下也应成功,验证 rename 替换语义)
        atomic_write(&target, b"second-longer-content").unwrap();
        assert_eq!(
            fs::read_to_string(&target).unwrap(),
            "second-longer-content"
        );

        // 不应残留任何 .tmp 临时文件
        let leftover: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftover.is_empty(), "残留临时文件: {:?}", leftover);

        let _ = fs::remove_dir_all(&dir);
    }

    fn make_test_project() -> (PathBuf, PathBuf) {
        // Clock resolution is not an identity: parallel tests can observe the
        // same timestamp and otherwise overwrite or remove each other's files.
        static NEXT_PROJECT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let sequence = NEXT_PROJECT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "mini-term-fs-test-{}-{timestamp}-{sequence}",
            std::process::id()
        ));
        fs::create_dir(&root).unwrap();
        // 规范成长路径:被测函数返回 canonicalize 过的路径,而 GitHub Windows runner 的
        // 临时目录是 8.3 短路径(`C:\Users\RUNNER~1\...`),直接拿 `root.join(..)` 比会对不上
        let root = mt_core::path::canonicalize(&root).unwrap();
        let inner_file = root.join("inside.txt");
        fs::write(&inner_file, "hi").unwrap();
        (root, inner_file)
    }

    #[test]
    fn verify_accepts_path_inside_project() {
        let (root, file) = make_test_project();
        let canon = verify_under_project_root(&root, &file, true).unwrap();
        assert!(canon.starts_with(mt_core::path::canonicalize(&root).unwrap()));
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn verify_rejects_dotdot_escape() {
        let (root, _) = make_test_project();
        // 构造一个理论上指向 root 之外的相对路径(../something)
        let escape = root.join("..").join("definitely-not-here.txt");
        let err = verify_under_project_root(&root, &escape, false)
            .unwrap_err()
            .to_string();
        assert!(err.contains("不在项目根目录内") || err.contains("不可访问"));
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn verify_rejects_unrelated_absolute_path() {
        let (root, _) = make_test_project();
        // 创建另一个完全独立的目录,模拟"读项目外的文件"
        let other = std::env::temp_dir().join(format!(
            "mini-term-fs-other-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&other).unwrap();
        let other_file = other.join("evil.txt");
        fs::write(&other_file, "x").unwrap();

        let err = verify_under_project_root(&root, &other_file, true)
            .unwrap_err()
            .to_string();
        assert!(err.contains("不在项目根目录内"));

        fs::remove_dir_all(&root).ok();
        fs::remove_dir_all(&other).ok();
    }

    /// 项目外的文件给真实路径,以它所在目录为围栏读得出来;项目内的、相对的、不存在的、目录都不算。
    #[test]
    fn 项目外的文件给真实路径_以所在目录为围栏可读() {
        let (root, inner) = make_test_project();
        let other = make_external_dir("viewable");
        let outside = other.join("SKILL.md");
        fs::write(&outside, "# skill").unwrap();

        let real = external_viewable_file(&root, &outside).expect("项目外的文件");
        assert!(real.is_absolute() && real.ends_with("SKILL.md"), "{real:?}");
        let fence = real.parent().unwrap();
        assert_eq!(read_file_content(fence, &real).unwrap().content, "# skill");

        assert_eq!(external_viewable_file(&root, &inner), None, "项目内照旧");
        assert_eq!(
            external_viewable_file(&root, Path::new("inside.txt")),
            None,
            "相对路径不认"
        );
        assert_eq!(
            external_viewable_file(&root, &other.join("missing.md")),
            None,
            "不存在"
        );
        assert_eq!(external_viewable_file(&root, &other), None, "目录不算");

        fs::remove_dir_all(&root).ok();
        fs::remove_dir_all(&other).ok();
    }

    /// 项目里指到项目外的链接:按链接目标的真实路径算项目外(以前文件页直接报不在项目根内)。
    #[test]
    fn 项目内指到项目外的链接按真实目标算项目外() {
        let (root, _) = make_test_project();
        let other = make_external_dir("link-target");
        let target = other.join("t.txt");
        fs::write(&target, "t").unwrap();
        let link = root.join("link.txt");
        if !try_create_symlink(&target, &link, false) {
            // Windows 没开发者模式时建不了符号链接
            fs::remove_dir_all(&root).ok();
            fs::remove_dir_all(&other).ok();
            return;
        }
        let real = external_viewable_file(&root, &link).expect("链接目标在项目外");
        assert_eq!(real, mt_core::path::canonicalize(&target).unwrap());
        fs::remove_dir_all(&root).ok();
        fs::remove_dir_all(&other).ok();
    }

    /// 网络共享:只认与项目根同一个共享下的(WSL 项目即同一发行版),别的主机不 stat。
    /// 斜杠混写、设备命名空间写法都不能绕过去。
    #[cfg(windows)]
    #[test]
    fn 别的主机上的网络共享不碰盘直接拒绝() {
        let (root, _) = make_test_project();
        // 这台主机不存在,真去连会卡上好几秒
        let started = std::time::Instant::now();
        for raw in [
            r"\\mt-no-such-host\share\x.md",
            "//mt-no-such-host/share/x.md",
            r"/\mt-no-such-host\share\x.md",
            r"\\.\UNC\mt-no-such-host\share\x.md",
        ] {
            let path = Path::new(raw);
            assert_eq!(external_viewable_file(&root, path), None, "{raw}");
            assert!(!is_viewable_file(&root, path), "{raw}");
            let err = verify_under_project_root(&root, path, true).unwrap_err();
            assert!(err.to_string().contains("不在项目根目录内"), "{raw}: {err}");
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn write_file_content_writes_inside_project() {
        let (root, file) = make_test_project();
        write_file_content(&root, &file, "新内容\r\n第二行").unwrap();
        // CRLF 原样落盘:行尾保真由编辑器负责,这一层不做任何归一
        assert_eq!(fs::read_to_string(&file).unwrap(), "新内容\r\n第二行");
        fs::remove_dir_all(&root).ok();
    }

    /// 编辑器的保存:磁盘上还是读进来的那一版才写;被别人改过就一个字节都不动。
    #[test]
    fn 保存前核对磁盘_被外部改过就不写() {
        let (root, file) = make_test_project();
        let save = |content: &str, expected| {
            save_file_content_within(
                &root,
                &file,
                content,
                TextEncoding::Utf8,
                MAX_FILE_VIEW_SIZE,
                expected,
            )
        };
        let opened = read_file_content(&root, &file).unwrap().stamp;
        assert!(opened.is_some());

        // 没人动过:写得进去,交回新的一版;接着拿它再存一次也行
        let first = save("mine 1", opened).unwrap();
        assert_eq!(read_file_content(&root, &file).unwrap().stamp, Some(first));
        let second = save("mine 2", Some(first)).unwrap();

        // agent 在这之后改了(长度相同也认得出来):不写
        fs::write(&file, "agent2").unwrap();
        let err = save("mine 3", Some(second)).unwrap_err();
        assert!(err.is::<ExternalChange>(), "{err:#}");
        assert_eq!(fs::read_to_string(&file).unwrap(), "agent2");
        // 长度不同、内容更长的同理
        fs::write(&file, "agent wrote a longer version").unwrap();
        assert!(save("mine 3", Some(second)).is_err());

        // 磁盘上恰好已经是要写的内容:不算冲突
        fs::write(&file, "mine 3").unwrap();
        save("mine 3", Some(second)).unwrap();

        // 用户选了「保留我的」:不核对,直接覆盖
        fs::write(&file, "agent again").unwrap();
        save("mine 4", None).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "mine 4");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn write_file_content_rejects_escape() {
        let (root, _) = make_test_project();
        let escape = root.join("..").join("evil-write.txt");
        let err = write_file_content(&root, &escape, "x")
            .unwrap_err()
            .to_string();
        assert!(err.contains("不在项目根目录内") || err.contains("不可访问"));
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn write_file_content_rejects_directory() {
        let (root, _) = make_test_project();
        // 目标是目录时应报语义明确的错误,而不是走到 rename 覆盖目录
        let err = write_file_content(&root, &root, "x")
            .unwrap_err()
            .to_string();
        assert!(err.contains("不是文件"));
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn write_file_content_rejects_oversize() {
        let (root, file) = make_test_project();
        let before = fs::read(&file).unwrap();
        let err = write_file_content(&root, &file, &"a".repeat((MAX_FILE_VIEW_SIZE + 1) as usize))
            .unwrap_err()
            .to_string();
        assert!(err.contains("过大") && err.contains("1MB"), "{err}");
        // 拒绝发生在写入之前,原文件必须一字未动
        assert_eq!(fs::read(&file).unwrap(), before);
        fs::remove_dir_all(&root).ok();
    }

    /// 调大的上限(HTML / Markdown 文件页)读写两侧同一把尺子:缺省上限下 too_large 的
    /// 文件,按更大的上限能读进来、原样写回;超过这个上限的照样拒绝,报的是这个上限。
    #[test]
    fn within_variants_honor_a_raised_limit() {
        let (root, file) = make_test_project();
        let big = "a".repeat((MAX_FILE_VIEW_SIZE + 10) as usize);
        fs::write(&file, &big).unwrap();
        let raised = 2 * MAX_FILE_VIEW_SIZE;

        assert!(read_file_content(&root, &file).unwrap().too_large);
        let res = read_file_content_within(&root, &file, raised).unwrap();
        assert!(!res.too_large && !res.is_binary);
        assert_eq!(res.content.len(), big.len());

        // 缺省上限的写入拒绝它;按读进来时的上限写回成功
        assert!(write_file_content_as(&root, &file, &res.content, res.encoding).is_err());
        let edited = format!("{}b", res.content);
        write_file_content_within(&root, &file, &edited, res.encoding, raised).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), edited);

        // 越过调大的上限:碰盘之前拒绝,文案带上这个上限
        let before = fs::read(&file).unwrap();
        let err = write_file_content_within(
            &root,
            &file,
            &"a".repeat((raised + 1) as usize),
            TextEncoding::Utf8,
            raised,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("2MB"), "{err}");
        assert_eq!(fs::read(&file).unwrap(), before);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn format_view_limit_prefers_whole_megabytes() {
        assert_eq!(format_view_limit(MAX_FILE_VIEW_SIZE), "1MB");
        assert_eq!(format_view_limit(10 * MAX_FILE_VIEW_SIZE), "10MB");
        assert_eq!(format_view_limit(512 * 1024), "512KB");
        assert_eq!(format_view_limit(1500), "2KB");
    }

    /// 非 UTF-8 文件读 → 改 → 按原编码写回:GBK(记作 GB18030)、GB18030 四字节字符、
    /// 带 BOM 的 UTF-16 LE / BE、Shift_JIS。没改动的部分逐字节不变,BOM 保留。
    #[test]
    fn non_utf8_files_round_trip_through_read_and_write() {
        let (root, _) = make_test_project();
        let gbk = TextEncoding::Legacy(encoding_rs::GBK);
        let samples: [(&str, Vec<u8>, &str, &str); 5] = [
            (
                "gbk.c",
                gbk.encode("// 你好，世界。这是一段用来猜编码的中文注释。\nint main() {}\n")
                    .unwrap(),
                "int main() {}",
                "int main() { return 0; } // 改过",
            ),
            (
                "gb18030.txt",
                TextEncoding::Legacy(encoding_rs::GB18030)
                    .encode("生僻字 𠀀 与表情 😀,只有 GB18030 写得出来。这是一段中文。\n")
                    .unwrap(),
                "😀",
                "😀😀",
            ),
            (
                "utf16le.txt",
                TextEncoding::Utf16Le
                    .encode("中文 ok\r\nline2\r\n")
                    .unwrap(),
                "line2",
                "第二行",
            ),
            (
                "utf16be.txt",
                TextEncoding::Utf16Be.encode("abc\n").unwrap(),
                "abc",
                "日本語",
            ),
            (
                "sjis.txt",
                TextEncoding::Legacy(encoding_rs::SHIFT_JIS)
                    .encode("これは日本語の文章です。エンコーディングを推測します。\n")
                    .unwrap(),
                "推測",
                "判定",
            ),
        ];
        for (name, bytes, from, to) in samples {
            let file = root.join(name);
            fs::write(&file, &bytes).unwrap();
            let res = read_file_content(&root, &file).unwrap();
            assert!(!res.is_binary && !res.read_only(), "{name}: {res:?}");
            assert_ne!(res.encoding, TextEncoding::Utf8, "{name}");
            // 原样写回:逐字节相同(含 UTF-16 的 BOM)
            write_file_content_as(&root, &file, &res.content, res.encoding).unwrap();
            assert_eq!(fs::read(&file).unwrap(), bytes, "{name} 原样写回");
            // 改一处再写回:再读出来就是改过的文本,编码不变
            let edited = res.content.replacen(from, to, 1);
            assert_ne!(edited, res.content, "{name}");
            write_file_content_as(&root, &file, &edited, res.encoding).unwrap();
            let again = read_file_content(&root, &file).unwrap();
            assert_eq!(again.content, edited, "{name}");
            assert_eq!(again.encoding, res.encoding, "{name}");
            assert_eq!(
                fs::read(&file).unwrap(),
                res.encoding.encode(&edited).unwrap()
            );
        }
        fs::remove_dir_all(&root).ok();
    }

    /// UTF-8 文件的读写与接入编码识别之前逐字节一致:BOM 留在文本里,写回原样落盘。
    #[test]
    fn utf8_files_are_unchanged_by_encoding_detection() {
        let (root, _) = make_test_project();
        let file = root.join("bom.txt");
        let bytes = b"\xEF\xBB\xBFfirst\r\n\xE4\xB8\xAD\r\n".to_vec();
        fs::write(&file, &bytes).unwrap();
        let res = read_file_content(&root, &file).unwrap();
        assert_eq!(res.encoding, TextEncoding::Utf8);
        assert_eq!(res.content.as_bytes(), bytes.as_slice());
        write_file_content(&root, &file, &res.content).unwrap();
        assert_eq!(fs::read(&file).unwrap(), bytes);
        fs::remove_dir_all(&root).ok();
    }

    /// 含 NUL 的非 UTF-8 仍是二进制;解码有损的只读,不许保存。
    #[test]
    fn binary_and_lossy_files_are_not_writable() {
        let (root, _) = make_test_project();
        let bin = root.join("blob.bin");
        fs::write(&bin, [0x00, 0x9F, 0x92, 0x96, 0xC4, 0x00]).unwrap();
        let res = read_file_content(&root, &bin).unwrap();
        assert!(res.is_binary && res.content.is_empty());

        let broken = root.join("broken.txt");
        let mut bytes = "大体是合法的 UTF-8 中文文本,末尾坏了一个字节"
            .as_bytes()
            .to_vec();
        bytes.push(0xFF);
        fs::write(&broken, &bytes).unwrap();
        let res = read_file_content(&root, &broken).unwrap();
        assert!(res.read_only(), "{res:?}");
        let err = write_file_content_as(&root, &broken, &res.content, res.encoding).unwrap_err();
        assert_eq!(
            err.downcast_ref::<crate::encoding::EncodeError>(),
            Some(&crate::encoding::EncodeError::ReadOnly)
        );
        assert_eq!(fs::read(&broken).unwrap(), bytes, "拒绝发生在写入之前");
        fs::remove_dir_all(&root).ok();
    }

    /// 编码表示不了的字符:拒绝保存,原文件一字不动,错误能 downcast 出字符与行号。
    #[test]
    fn unmappable_characters_refuse_to_save() {
        let (root, _) = make_test_project();
        let file = root.join("sjis.txt");
        let sjis = TextEncoding::Legacy(encoding_rs::SHIFT_JIS);
        let bytes = sjis
            .encode("これは日本語の文章です。エンコーディングを推測します。\n")
            .unwrap();
        fs::write(&file, &bytes).unwrap();
        let res = read_file_content(&root, &file).unwrap();
        assert_eq!(res.encoding, sjis);
        let edited = format!("{}二行目に絵文字 😀\n", res.content);
        let err = write_file_content_as(&root, &file, &edited, res.encoding).unwrap_err();
        assert_eq!(
            err.downcast_ref::<crate::encoding::EncodeError>(),
            Some(&crate::encoding::EncodeError::Unmappable {
                ch: '😀',
                line: 2,
                encoding: "Shift_JIS",
            })
        );
        assert_eq!(fs::read(&file).unwrap(), bytes, "不可映射时绝不碰盘");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn rename_entry_inside_project_succeeds() {
        let (root, old_file) = make_test_project();
        let result = rename_entry(&root, &old_file, "renamed.txt");
        assert!(result.is_ok(), "rename 失败: {:?}", result);
        let new_path = root.join("renamed.txt");
        assert!(new_path.exists(), "新文件应存在: {}", new_path.display());
        assert!(!old_file.exists(), "旧文件应被移除");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn rename_entry_dotdot_in_new_name_rejected() {
        let (root, old_file) = make_test_project();
        let result = rename_entry(&root, &old_file, "../escape.txt");
        assert!(result.is_err(), "应拒绝 ../ 逃逸");
        // 旧文件应未被改动
        assert!(old_file.exists());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn move_entry_file_into_subdirectory() {
        let (root, file) = make_test_project();
        let target = root.join("sub");
        fs::create_dir(&target).unwrap();
        let moved = move_entry(&root, &file, &target).expect("move 失败");
        assert_eq!(
            moved,
            mt_core::path::canonicalize(&target)
                .unwrap()
                .join("inside.txt")
        );
        assert!(moved.exists());
        assert!(!file.exists(), "源文件应被移走");
        assert_eq!(fs::read(&moved).unwrap(), b"hi");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn move_entry_directory_keeps_children() {
        let (root, _) = make_test_project();
        let dir = root.join("pkg");
        fs::create_dir_all(dir.join("deep")).unwrap();
        fs::write(dir.join("deep").join("a.txt"), "a").unwrap();
        let target = root.join("lib");
        fs::create_dir(&target).unwrap();
        let moved = move_entry(&root, &dir, &target).expect("move 失败");
        assert!(moved.join("deep").join("a.txt").exists());
        assert!(!dir.exists());
        fs::remove_dir_all(&root).ok();
    }

    /// 目录不能移进自身或其子孙 —— `fs::rename` 在这种情形下各平台行为不一,
    /// 必须在调用前拒绝。
    #[test]
    fn move_entry_rejects_moving_directory_into_itself() {
        let (root, _) = make_test_project();
        let dir = root.join("pkg");
        fs::create_dir_all(dir.join("deep")).unwrap();
        assert!(move_entry(&root, &dir, &dir).is_err(), "移进自身");
        assert!(
            move_entry(&root, &dir, &dir.join("deep")).is_err(),
            "移进子孙"
        );
        assert!(dir.join("deep").exists(), "拒绝后原树一字未动");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn move_entry_rejects_same_parent_existing_target_and_root() {
        let (root, file) = make_test_project();
        // 已在目标目录里
        assert!(move_entry(&root, &file, &root).is_err());
        // 目标已存在同名条目:不覆盖
        let target = root.join("sub");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("inside.txt"), "taken").unwrap();
        assert!(move_entry(&root, &file, &target).is_err());
        assert_eq!(fs::read(target.join("inside.txt")).unwrap(), b"taken");
        assert!(file.exists());
        // 项目根本身不能动
        assert!(move_entry(&root, &root, &target).is_err());
        // 目标不是目录
        assert!(move_entry(&root, &file, &target.join("inside.txt")).is_err());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn move_entry_rejects_target_outside_project() {
        let (root, file) = make_test_project();
        let outside = std::env::temp_dir();
        assert!(
            move_entry(&root, &file, &outside).is_err(),
            "目标在项目根之外"
        );
        assert!(file.exists());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn delete_entry_file_inside_project_succeeds() {
        let (root, file) = make_test_project();
        let result = delete_entry(&root, &file);
        assert!(result.is_ok(), "delete 失败: {:?}", result);
        assert!(!file.exists(), "文件应被删除");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn delete_entry_directory_recursively() {
        let (root, _) = make_test_project();
        let sub = root.join("sub");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("nested.txt"), "x").unwrap();
        let result = delete_entry(&root, &sub);
        assert!(result.is_ok(), "目录删除失败: {:?}", result);
        assert!(!sub.exists(), "子目录应被递归删除");
        fs::remove_dir_all(&root).ok();
    }

    /// 大目录删除仍委托给平台递归原语；FileTree 会在提交后台任务前解除 watcher。
    /// 这里用 5,000 个文件守住递归完整性，实际 UI 非阻塞由调用链结构保证。
    #[test]
    fn delete_entry_handles_directory_with_many_files() {
        let (root, _) = make_test_project();
        let large = root.join("large");
        for directory_index in 0..50 {
            let directory = large.join(format!("d{directory_index}"));
            fs::create_dir_all(&directory).unwrap();
            for file_index in 0..100 {
                fs::write(directory.join(format!("f{file_index}.txt")), []).unwrap();
            }
        }

        delete_entry(&root, &large).unwrap();

        assert!(fs::symlink_metadata(&large).is_err());
        fs::remove_dir_all(&root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn delete_entry_removes_leaf_symlinks_without_touching_targets() {
        use std::os::unix::fs::symlink;

        let (root, inside_file) = make_test_project();
        let inside_dir = root.join("inside-dir");
        fs::create_dir(&inside_dir).unwrap();
        fs::write(inside_dir.join("keep.txt"), "inside").unwrap();

        let outside = std::env::temp_dir().join(format!(
            "mini-term-fs-symlink-targets-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(outside.join("dir")).unwrap();
        let outside_file = outside.join("file.txt");
        fs::write(&outside_file, "outside").unwrap();
        fs::write(outside.join("dir").join("keep.txt"), "outside-dir").unwrap();

        let links = [
            (root.join("inside-file-link"), inside_file.clone()),
            (root.join("inside-dir-link"), inside_dir.clone()),
            (root.join("outside-file-link"), outside_file.clone()),
            (root.join("outside-dir-link"), outside.join("dir")),
        ];
        for (link, target) in &links {
            symlink(target, link).unwrap();
            let verified = verify_under_project_root(&root, link, true).unwrap();
            assert_eq!(
                verified.as_path(),
                link.as_path(),
                "校验不得把叶子链接替换成目标"
            );
            delete_entry(&root, link).unwrap();
            assert!(
                fs::symlink_metadata(link).is_err(),
                "链接自身应被删除: {}",
                link.display()
            );
            assert!(target.exists(), "链接目标必须保留: {}", target.display());
        }
        assert_eq!(fs::read_to_string(&inside_file).unwrap(), "hi");
        assert_eq!(
            fs::read_to_string(inside_dir.join("keep.txt")).unwrap(),
            "inside"
        );
        assert_eq!(fs::read_to_string(&outside_file).unwrap(), "outside");
        assert_eq!(
            fs::read_to_string(outside.join("dir").join("keep.txt")).unwrap(),
            "outside-dir"
        );

        fs::remove_dir_all(&root).ok();
        fs::remove_dir_all(&outside).ok();
    }

    #[cfg(unix)]
    #[test]
    fn copy_entry_rejects_leaf_and_nested_symlinks_without_following() {
        use std::os::unix::fs::symlink;

        let (root, inside_file) = make_test_project();
        let leaf_link = root.join("leaf-link");
        symlink(&inside_file, &leaf_link).unwrap();
        let leaf_target = root.join("leaf-copy");
        let err = copy_entry(
            &root,
            &leaf_link,
            &leaf_target,
            CopyConflictPolicy::KeepBoth,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("符号链接"));
        assert!(!leaf_target.exists());
        assert_eq!(fs::read_to_string(&inside_file).unwrap(), "hi");

        let source_dir = root.join("source-with-link");
        fs::create_dir(&source_dir).unwrap();
        fs::write(source_dir.join("regular.txt"), "regular").unwrap();
        symlink(&inside_file, source_dir.join("nested-link")).unwrap();
        let directory_target = root.join("directory-copy");
        let err = copy_entry(
            &root,
            &source_dir,
            &directory_target,
            CopyConflictPolicy::KeepBoth,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("符号链接"));
        assert!(
            fs::symlink_metadata(&directory_target).is_err(),
            "预检失败时不应创建部分目标"
        );

        fs::remove_dir_all(&root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn content_read_rejects_leaf_symlink_that_escapes_project() {
        use std::os::unix::fs::symlink;

        let (root, _) = make_test_project();
        let outside = std::env::temp_dir().join(format!(
            "mini-term-fs-read-link-target-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::write(&outside, "secret").unwrap();
        let link = root.join("outside-link");
        symlink(&outside, &link).unwrap();

        let err = read_file_content(&root, &link).unwrap_err().to_string();
        assert!(err.contains("不在项目根目录内"));
        assert_eq!(fs::read_to_string(&outside).unwrap(), "secret");

        fs::remove_dir_all(&root).ok();
        fs::remove_file(&outside).ok();
    }

    #[cfg(unix)]
    #[test]
    fn broken_symlink_counts_as_existing_and_can_be_deleted() {
        use std::os::unix::fs::symlink;

        let (root, _) = make_test_project();
        let missing_target = root.join("missing-target");
        let link = root.join("broken-link");
        symlink(&missing_target, &link).unwrap();

        let err = create_file(&root, &link).unwrap_err().to_string();
        assert!(err.contains("已存在"));
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(!missing_target.exists());

        delete_entry(&root, &link).unwrap();
        assert!(fs::symlink_metadata(&link).is_err());
        assert!(!missing_target.exists());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn keep_both_path_uses_copy_suffix_and_last_extension() {
        let (root, _) = make_test_project();
        let report = root.join("report.txt");
        fs::write(&report, "one").unwrap();
        fs::write(root.join("report copy.txt"), "two").unwrap();
        assert_eq!(
            keep_both_path(&report, false).unwrap(),
            root.join("report copy 2.txt")
        );

        let archive = root.join("archive.tar.gz");
        fs::write(&archive, "archive").unwrap();
        assert_eq!(
            keep_both_path(&archive, false).unwrap(),
            root.join("archive.tar copy.gz")
        );

        let dot_file = root.join(".env");
        fs::write(&dot_file, "env").unwrap();
        assert_eq!(
            keep_both_path(&dot_file, false).unwrap(),
            root.join(".env copy")
        );

        let dotted_dir = root.join("folder.v1");
        fs::create_dir(&dotted_dir).unwrap();
        assert_eq!(
            keep_both_path(&dotted_dir, true).unwrap(),
            root.join("folder.v1 copy")
        );
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn copy_entry_keep_both_recursively_copies_directory() {
        let (root, _) = make_test_project();
        let source = root.join("source");
        fs::create_dir_all(source.join("nested")).unwrap();
        fs::write(source.join("top.txt"), "top").unwrap();
        fs::write(source.join("nested").join("deep.txt"), "deep").unwrap();

        let actual = copy_entry(&root, &source, &source, CopyConflictPolicy::KeepBoth).unwrap();
        assert_eq!(actual, root.join("source copy"));
        assert_eq!(fs::read_to_string(actual.join("top.txt")).unwrap(), "top");
        assert_eq!(
            fs::read_to_string(actual.join("nested").join("deep.txt")).unwrap(),
            "deep"
        );
        assert!(operation_artifacts(&root).is_empty());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn copy_entry_overwrites_file_via_backup_swap() {
        let (root, _) = make_test_project();
        let source = root.join("source.txt");
        let target = root.join("target.txt");
        fs::write(&source, "new-content").unwrap();
        fs::write(&target, "old-content").unwrap();

        let actual = copy_entry(&root, &source, &target, CopyConflictPolicy::Overwrite).unwrap();
        assert_eq!(actual, target);
        assert_eq!(fs::read_to_string(&source).unwrap(), "new-content");
        assert_eq!(fs::read_to_string(&target).unwrap(), "new-content");
        assert!(operation_artifacts(&root).is_empty());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn backup_swap_restores_original_when_promote_fails() {
        let (root, _) = make_test_project();
        let target = root.join("target.txt");
        let staging_container = create_unique_operation_dir(&target, "copy").unwrap();
        let missing_staging = staging_container.join("missing-entry");
        fs::write(&target, "original").unwrap();

        let err = replace_with_backup(&missing_staging, &staging_container, &target)
            .unwrap_err()
            .to_string();
        assert!(err.contains("提交覆盖结果失败"));
        assert_eq!(fs::read_to_string(&target).unwrap(), "original");
        assert!(operation_artifacts(&root).is_empty());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn copy_entry_overwrite_merges_directories_and_preserves_target_only_items() {
        let (root, _) = make_test_project();
        let source = root.join("source");
        let target = root.join("target");
        fs::create_dir_all(source.join("nested")).unwrap();
        fs::create_dir_all(target.join("nested")).unwrap();
        fs::write(source.join("common.txt"), "source-common").unwrap();
        fs::write(source.join("source-only.txt"), "source-only").unwrap();
        fs::write(source.join("nested").join("common.txt"), "source-nested").unwrap();
        fs::write(target.join("common.txt"), "target-common").unwrap();
        fs::write(target.join("target-only.txt"), "target-only").unwrap();
        fs::write(target.join("nested").join("common.txt"), "target-nested").unwrap();
        fs::write(target.join("nested").join("target-only.txt"), "keep").unwrap();

        copy_entry(&root, &source, &target, CopyConflictPolicy::Overwrite).unwrap();
        assert_eq!(
            fs::read_to_string(target.join("common.txt")).unwrap(),
            "source-common"
        );
        assert_eq!(
            fs::read_to_string(target.join("source-only.txt")).unwrap(),
            "source-only"
        );
        assert_eq!(
            fs::read_to_string(target.join("target-only.txt")).unwrap(),
            "target-only"
        );
        assert_eq!(
            fs::read_to_string(target.join("nested").join("common.txt")).unwrap(),
            "source-nested"
        );
        assert_eq!(
            fs::read_to_string(target.join("nested").join("target-only.txt")).unwrap(),
            "keep"
        );
        assert!(operation_artifacts(&root).is_empty());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn copy_entry_overwrite_replaces_conflicting_entry_type() {
        let (root, _) = make_test_project();
        let source = root.join("source.txt");
        let target = root.join("target");
        fs::write(&source, "replacement").unwrap();
        fs::create_dir(&target).unwrap();
        fs::write(target.join("old.txt"), "old").unwrap();

        copy_entry(&root, &source, &target, CopyConflictPolicy::Overwrite).unwrap();
        assert!(target.is_file());
        assert_eq!(fs::read_to_string(&target).unwrap(), "replacement");
        assert!(operation_artifacts(&root).is_empty());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn delete_entry_rejects_path_outside_project() {
        let (root, _) = make_test_project();
        let other = std::env::temp_dir().join(format!(
            "mini-term-fs-other-del-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&other).unwrap();
        let other_file = other.join("evil.txt");
        fs::write(&other_file, "x").unwrap();

        let err = delete_entry(&root, &other_file).unwrap_err().to_string();
        assert!(err.contains("不在项目根目录内"));
        assert!(other_file.exists(), "项目外的文件不应被删除");

        fs::remove_dir_all(&root).ok();
        fs::remove_dir_all(&other).ok();
    }

    #[test]
    fn delete_entry_rejects_project_root_itself() {
        let (root, _) = make_test_project();
        let err = delete_entry(&root, &root).unwrap_err().to_string();
        assert!(err.contains("不能删除项目根目录"));
        assert!(root.exists(), "项目根目录不应被删除");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn delete_entry_rejects_project_root_dot_alias() {
        let (root, _) = make_test_project();
        let err = delete_entry(&root, &root.join("."))
            .unwrap_err()
            .to_string();
        assert!(err.contains("不能删除项目根目录"));
        assert!(root.exists());
        fs::remove_dir_all(&root).ok();
    }

    fn operation_artifacts(dir: &Path) -> Vec<PathBuf> {
        fn collect(dir: &Path, result: &mut Vec<PathBuf>) {
            for entry in fs::read_dir(dir).unwrap().filter_map(|entry| entry.ok()) {
                let path = entry.path();
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.contains(".mt-copy-") || name.contains(".mt-backup-") {
                    result.push(path);
                    continue;
                }
                if fs::symlink_metadata(&path)
                    .ok()
                    .is_some_and(|metadata| metadata.is_dir())
                {
                    collect(&path, result);
                }
            }
        }

        let mut result = Vec::new();
        collect(dir, &mut result);
        result
    }

    #[test]
    fn verify_create_file_in_project() {
        let (root, _) = make_test_project();
        let new_file = root.join("brand-new.txt");
        let canon = verify_under_project_root(&root, &new_file, false).unwrap();
        assert!(canon.starts_with(mt_core::path::canonicalize(&root).unwrap()));
        assert!(!canon.exists()); // 文件还没创建
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn list_directory_hides_always_ignore_and_sorts() {
        let (root, _) = make_test_project();
        fs::create_dir(root.join("node_modules")).unwrap();
        fs::create_dir(root.join("src")).unwrap();
        fs::write(root.join("a2.txt"), "x").unwrap();
        fs::write(root.join("a10.txt"), "x").unwrap();

        let entries = list_directory(&root, &root).unwrap();
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        // 目录优先;a2 在 a10 之前(自然序);node_modules 完全不出现
        assert_eq!(names, vec!["src", "a2.txt", "a10.txt", "inside.txt"]);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn try_strip_drive_verbatim() {
        assert_eq!(
            try_strip_windows_verbatim(r"\\?\C:\foo\bar"),
            Some(r"C:\foo\bar".to_string())
        );
        assert_eq!(
            try_strip_windows_verbatim(r"\\?\D:\"),
            Some(r"D:\".to_string())
        );
    }

    #[test]
    fn try_strip_unc_verbatim_wsl_dollar() {
        assert_eq!(
            try_strip_windows_verbatim(r"\\?\UNC\wsl$\Ubuntu\home\user"),
            Some(r"\\wsl$\Ubuntu\home\user".to_string())
        );
    }

    #[test]
    fn try_strip_unc_verbatim_wsl_localhost() {
        assert_eq!(
            try_strip_windows_verbatim(r"\\?\UNC\wsl.localhost\Ubuntu\home\user"),
            Some(r"\\wsl.localhost\Ubuntu\home\user".to_string())
        );
    }

    #[test]
    fn try_strip_unc_verbatim_generic_server() {
        // 非 WSL 的 UNC 也应剥前缀(canonicalize 对任何 UNC 都会加前缀)
        assert_eq!(
            try_strip_windows_verbatim(r"\\?\UNC\server\share\folder"),
            Some(r"\\server\share\folder".to_string())
        );
    }

    #[test]
    fn try_strip_volume_guid_returns_none() {
        // Volume GUID 形式不剥(保留原行为,这种路径通常用户也不会拿到)
        assert!(
            try_strip_windows_verbatim(r"\\?\Volume{12345678-1234-1234-1234-123456789012}\foo")
                .is_none()
        );
    }

    #[test]
    fn try_strip_non_verbatim_returns_none() {
        assert!(try_strip_windows_verbatim(r"C:\foo").is_none());
        assert!(try_strip_windows_verbatim(r"\\wsl$\Ubuntu\home").is_none());
        assert!(try_strip_windows_verbatim("/home/user").is_none());
        assert!(try_strip_windows_verbatim("").is_none());
    }

    /// host 名大小写不该被 try_strip 改写(strip 是纯字符串提取,
    /// 不归一化大小写;归一化由 wsl_path::parse_unc 负责)
    #[test]
    fn try_strip_preserves_host_case() {
        assert_eq!(
            try_strip_windows_verbatim(r"\\?\UNC\WSL$\Ubuntu\home"),
            Some(r"\\WSL$\Ubuntu\home".to_string())
        );
        assert_eq!(
            try_strip_windows_verbatim(r"\\?\UNC\Wsl.LocalHost\Ubuntu\home"),
            Some(r"\\Wsl.LocalHost\Ubuntu\home".to_string())
        );
    }

    /// `\\?\UNC\` 后只跟一个 host 而无 share/rest 也应剥成 `\\<host>`
    #[test]
    fn try_strip_unc_host_only() {
        assert_eq!(
            try_strip_windows_verbatim(r"\\?\UNC\wsl$"),
            Some(r"\\wsl$".to_string())
        );
    }

    // ─── PathBuf 包装版(cfg(windows))与 verify_under_project_root 集成 ───

    #[cfg(windows)]
    #[test]
    fn strip_verbatim_prefix_pathbuf_strips_drive_form() {
        let stripped = strip_verbatim_prefix(PathBuf::from(r"\\?\C:\Users\u\proj"));
        assert_eq!(stripped, PathBuf::from(r"C:\Users\u\proj"));
    }

    #[cfg(windows)]
    #[test]
    fn strip_verbatim_prefix_pathbuf_strips_unc_form() {
        let stripped = strip_verbatim_prefix(PathBuf::from(r"\\?\UNC\wsl$\Ubuntu\home\user\proj"));
        assert_eq!(stripped, PathBuf::from(r"\\wsl$\Ubuntu\home\user\proj"));
    }

    #[cfg(windows)]
    #[test]
    fn strip_verbatim_prefix_pathbuf_is_noop_on_volume_guid() {
        // Volume GUID 形式保留原样(verbatim 但不在我们处理的两类前缀里)
        let original = PathBuf::from(r"\\?\Volume{12345678-1234-1234-1234-123456789012}\foo");
        let stripped = strip_verbatim_prefix(original.clone());
        assert_eq!(stripped, original);
    }

    #[cfg(windows)]
    #[test]
    fn strip_verbatim_prefix_pathbuf_is_noop_on_already_clean_path() {
        let original = PathBuf::from(r"C:\Users\u\proj");
        let stripped = strip_verbatim_prefix(original.clone());
        assert_eq!(stripped, original);
    }

    /// 在 Windows 上 `canonicalize` 临时目录会得到 `\\?\C:\...` 形式;
    /// 经过 verify_under_project_root 之后,返回值必须已剥掉 verbatim 前缀,
    /// 否则拿到的路径拖进 shell 不友好。
    #[cfg(windows)]
    #[test]
    fn verify_strips_verbatim_prefix_in_result() {
        let (root, file) = make_test_project();
        let canon = verify_under_project_root(&root, &file, true).unwrap();
        let s = canon.to_string_lossy();
        assert!(
            !s.starts_with(r"\\?\"),
            "verify 返回的路径不应包含 \\?\\ verbatim 前缀: {s}"
        );
        fs::remove_dir_all(&root).ok();
    }

    /// canonicalize 直接传 verbatim 路径仍能 work,verify 返回的剥前缀路径
    /// 与原路径(剥前缀后)应等价 —— 验证 root 与 target 都剥前缀后
    /// starts_with 比较的对称性。
    #[cfg(windows)]
    #[test]
    // 本用例要的就是 std 原样给的 verbatim 形态(验证这种输入也能用),不能走剥前缀的封装
    #[allow(clippy::disallowed_methods)]
    fn verify_equivalence_between_verbatim_and_plain_input() {
        let (root, file) = make_test_project();
        let plain = verify_under_project_root(&root, &file, true).unwrap();
        // 用 canonicalize 拿到的 verbatim 形式作为输入,verify 后应该剥成同样结果
        let verbatim_root = root.canonicalize().unwrap();
        let verbatim_file = file.canonicalize().unwrap();
        let from_verbatim =
            verify_under_project_root(&verbatim_root, &verbatim_file, true).unwrap();
        assert_eq!(plain, from_verbatim);
        fs::remove_dir_all(&root).ok();
    }

    /// 删除前的校验(回收站那条路也走它):根内的条目交回规范化路径,根本身与根外的一律拒。
    #[test]
    fn 删除前校验拒绝项目根与根外路径() {
        let (root, file) = make_test_project();
        assert_eq!(resolve_deletable_entry(&root, &file).unwrap(), file);
        assert!(
            resolve_deletable_entry(&root, &root).is_err(),
            "不能删项目根"
        );
        let outside = root.parent().unwrap().join("not-in-project.txt");
        assert!(resolve_deletable_entry(&root, &outside).is_err());
        assert!(resolve_deletable_entry(&root, &root.join("..").join("x")).is_err());
        assert!(
            resolve_deletable_entry(&root, &root.join("missing.txt")).is_err(),
            "已经不在的条目不交回路径"
        );
        fs::remove_dir_all(&root).ok();
    }

    /// 「文件已被删除」后的保存:连同被删的父目录一起按原路径建回来,内容按编码写入。
    #[test]
    fn 已删除的文件保存时连同父目录重建() {
        let (root, _) = make_test_project();
        let file = root.join("a").join("b").join("note.txt");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "old").unwrap();
        fs::remove_dir_all(root.join("a")).unwrap();

        recreate_file_content_as(&root, &file, "new", TextEncoding::Utf8).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "new");

        // 文件已经在了(别处先建了回来)就是普通的覆盖写
        recreate_file_content_as(&root, &file, "again", TextEncoding::Utf8).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "again");
        fs::remove_dir_all(&root).ok();
    }

    /// 重建只在项目根内:根外的路径、带 `..` 的缺失段一律拒绝,而且什么都不建。
    #[test]
    fn 重建已删除文件不越出项目根() {
        let (root, _) = make_test_project();
        let parent = root.parent().unwrap().to_path_buf();
        let stray = format!(
            "mini-term-recreate-outside-{}",
            root.file_name().unwrap().to_string_lossy()
        );
        let outside = parent.join(&stray).join("x.txt");
        assert!(recreate_file_content_as(&root, &outside, "x", TextEncoding::Utf8).is_err());
        assert!(!parent.join(&stray).exists(), "根外的目录不该被建出来");

        let dotted = root
            .join("gone")
            .join("..")
            .join("..")
            .join(&stray)
            .join("x.txt");
        assert!(recreate_file_content_as(&root, &dotted, "x", TextEncoding::Utf8).is_err());
        assert!(!parent.join(&stray).exists());
        assert!(!root.join("gone").exists(), "被拒的那次不留半截目录");
        fs::remove_dir_all(&root).ok();
    }

    fn make_external_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "mini-term-ext-copy-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, AtomicOrdering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn try_create_symlink(target: &Path, link: &Path, is_dir: bool) -> bool {
        #[cfg(unix)]
        {
            let _ = is_dir;
            std::os::unix::fs::symlink(target, link).unwrap();
            true
        }
        #[cfg(windows)]
        {
            let res = if is_dir {
                std::os::windows::fs::symlink_dir(target, link)
            } else {
                std::os::windows::fs::symlink_file(target, link)
            };
            res.is_ok()
        }
    }

    #[test]
    fn 外部混拖文件与文件夹递归复制到项目子目录() {
        let (root, _) = make_test_project();
        let ext = make_external_dir("mixed");
        let target_dir = root.join("assets");
        fs::create_dir_all(&target_dir).unwrap();

        let ext_file = ext.join("logo.svg");
        fs::write(&ext_file, "<svg/>").unwrap();
        let ext_folder = ext.join("icons");
        fs::create_dir_all(ext_folder.join("dark")).unwrap();
        fs::write(ext_folder.join("home.png"), "home").unwrap();
        fs::write(ext_folder.join("dark").join("moon.png"), "moon").unwrap();

        let sources = vec![ext_file.clone(), ext_folder.clone()];
        assert!(
            external_copy_conflicts(&root, &target_dir, &sources)
                .unwrap()
                .is_empty()
        );

        let copied =
            copy_external_entries(&root, &target_dir, &sources, ExternalCopyStrategy::KeepBoth)
                .unwrap();
        assert_eq!(copied.len(), 2);
        assert_eq!(
            fs::read_to_string(target_dir.join("logo.svg")).unwrap(),
            "<svg/>"
        );
        assert_eq!(
            fs::read_to_string(target_dir.join("icons").join("home.png")).unwrap(),
            "home"
        );
        assert_eq!(
            fs::read_to_string(target_dir.join("icons").join("dark").join("moon.png")).unwrap(),
            "moon"
        );
        // 外部源保持不动(按复制处理,不移动)
        assert!(ext_file.exists());
        assert!(ext_folder.join("dark").join("moon.png").exists());
        assert!(operation_artifacts(&root).is_empty());

        fs::remove_dir_all(&root).ok();
        fs::remove_dir_all(&ext).ok();
    }

    #[test]
    fn 外部复制冲突检测同时识别磁盘既有同名与同批次重名() {
        let (root, _) = make_test_project();
        let ext = make_external_dir("conflicts");
        fs::create_dir_all(ext.join("a")).unwrap();
        fs::create_dir_all(ext.join("b")).unwrap();

        let clash_existing = ext.join("inside.txt");
        fs::write(&clash_existing, "new-inside").unwrap();
        let dup_1 = ext.join("a").join("dup.json");
        let dup_2 = ext.join("b").join("dup.json");
        fs::write(&dup_1, "{}").unwrap();
        fs::write(&dup_2, "{\"v\":2}").unwrap();
        let fresh = ext.join("fresh.md");
        fs::write(&fresh, "# hi").unwrap();

        let sources = vec![clash_existing, dup_1, dup_2, fresh];
        let conflicts = external_copy_conflicts(&root, &root, &sources).unwrap();
        assert_eq!(conflicts, vec!["inside.txt", "dup.json"]);

        fs::remove_dir_all(&root).ok();
        fs::remove_dir_all(&ext).ok();
    }

    #[test]
    fn 外部复制三种冲突策略_skip_keep_both_overwrite() {
        let (root, _) = make_test_project();
        let ext = make_external_dir("strategies");
        fs::create_dir_all(ext.join("d1")).unwrap();
        fs::create_dir_all(ext.join("d2")).unwrap();

        // 目标预置:文件 `note.txt` 与目录 `pkg`(含 `shared.txt` + `local-only.txt`)
        fs::write(root.join("note.txt"), "old-note").unwrap();
        fs::create_dir_all(root.join("pkg")).unwrap();
        fs::write(root.join("pkg").join("shared.txt"), "old-shared").unwrap();
        fs::write(root.join("pkg").join("local-only.txt"), "keep-me").unwrap();

        // 外部源:`note.txt`、`pkg`(含 `shared.txt` + `ext-only.txt`)、同批次重名 `dup.txt` × 2
        let src_note = ext.join("note.txt");
        fs::write(&src_note, "new-note").unwrap();
        let src_pkg = ext.join("pkg");
        fs::create_dir_all(&src_pkg).unwrap();
        fs::write(src_pkg.join("shared.txt"), "new-shared").unwrap();
        fs::write(src_pkg.join("ext-only.txt"), "from-ext").unwrap();
        let dup_a = ext.join("d1").join("dup.txt");
        let dup_b = ext.join("d2").join("dup.txt");
        fs::write(&dup_a, "first-dup").unwrap();
        fs::write(&dup_b, "second-dup").unwrap();

        let sources = vec![
            src_note.clone(),
            src_pkg.clone(),
            dup_a.clone(),
            dup_b.clone(),
        ];

        // 1) Skip:既有 `note.txt` / `pkg` 不动;批次内第一个 `dup.txt` 落盘、第二个跳过(不造 copy)
        copy_external_entries(&root, &root, &sources, ExternalCopyStrategy::Skip).unwrap();
        assert_eq!(
            fs::read_to_string(root.join("note.txt")).unwrap(),
            "old-note"
        );
        assert!(!root.join("pkg").join("ext-only.txt").exists());
        assert_eq!(
            fs::read_to_string(root.join("dup.txt")).unwrap(),
            "first-dup"
        );
        assert!(!root.join("dup copy.txt").exists());

        // 2) KeepBoth:全部生成 ` copy` / ` copy 2` 副本,既有文件丝毫无损
        fs::remove_file(root.join("dup.txt")).unwrap();
        copy_external_entries(&root, &root, &sources, ExternalCopyStrategy::KeepBoth).unwrap();
        assert_eq!(
            fs::read_to_string(root.join("note.txt")).unwrap(),
            "old-note"
        );
        assert_eq!(
            fs::read_to_string(root.join("note copy.txt")).unwrap(),
            "new-note"
        );
        assert_eq!(
            fs::read_to_string(root.join("pkg copy").join("ext-only.txt")).unwrap(),
            "from-ext"
        );
        assert_eq!(
            fs::read_to_string(root.join("dup.txt")).unwrap(),
            "first-dup"
        );
        assert_eq!(
            fs::read_to_string(root.join("dup copy.txt")).unwrap(),
            "second-dup"
        );

        // 3) Overwrite:覆盖同名文件、递归合并同名目录并保留目标独有项
        copy_external_entries(&root, &root, &sources, ExternalCopyStrategy::Overwrite).unwrap();
        assert_eq!(
            fs::read_to_string(root.join("note.txt")).unwrap(),
            "new-note"
        );
        assert_eq!(
            fs::read_to_string(root.join("pkg").join("shared.txt")).unwrap(),
            "new-shared"
        );
        assert_eq!(
            fs::read_to_string(root.join("pkg").join("ext-only.txt")).unwrap(),
            "from-ext"
        );
        assert_eq!(
            fs::read_to_string(root.join("pkg").join("local-only.txt")).unwrap(),
            "keep-me"
        );
        assert_eq!(
            fs::read_to_string(root.join("dup.txt")).unwrap(),
            "second-dup"
        );
        assert!(operation_artifacts(&root).is_empty());

        fs::remove_dir_all(&root).ok();
        fs::remove_dir_all(&ext).ok();
    }

    #[test]
    fn 外部复制整批预检拦截自包含与非法条目且零写入() {
        let outer = make_external_dir("self-contain");
        let root = outer.join("project");
        let sub = root.join("sub");
        fs::create_dir_all(&sub).unwrap();
        let valid_ext = outer.join("ok.txt");
        fs::write(&valid_ext, "valid").unwrap();

        // 1) 把项目根目录连同合法外部文件一起拖进子目录:整批拒绝,ok.txt 也不得落盘
        let batch_root = vec![valid_ext.clone(), root.clone()];
        assert!(external_copy_conflicts(&root, &sub, &batch_root).is_err());
        assert!(
            copy_external_entries(&root, &sub, &batch_root, ExternalCopyStrategy::KeepBoth)
                .is_err()
        );
        assert!(!sub.join("ok.txt").exists(), "预检失败不得写入半个结果");

        // 2) 把项目根的父目录(祖先目录)拖进项目内:同样整批拒绝
        let batch_ancestor = vec![valid_ext.clone(), outer.clone()];
        assert!(external_copy_conflicts(&root, &sub, &batch_ancestor).is_err());
        assert!(
            copy_external_entries(&root, &sub, &batch_ancestor, ExternalCopyStrategy::KeepBoth)
                .is_err()
        );
        assert!(!sub.join("ok.txt").exists());

        // 3) 把项目内目录 `sub` 拖进它自己的子目录 `sub/deep`
        let deep = sub.join("deep");
        fs::create_dir_all(&deep).unwrap();
        let batch_sub = vec![valid_ext.clone(), sub.clone()];
        assert!(external_copy_conflicts(&root, &deep, &batch_sub).is_err());
        assert!(!deep.join("ok.txt").exists());

        // 4) 同目录文件拖回原目录:KeepBoth 生成副本、Skip 跳过、Overwrite 拒绝自覆盖且不丢原文件
        let same_file = sub.join("self.txt");
        fs::write(&same_file, "keep-intact").unwrap();
        assert_eq!(
            external_copy_conflicts(&root, &sub, std::slice::from_ref(&same_file)).unwrap(),
            vec!["self.txt"]
        );
        assert!(
            copy_external_entries(
                &root,
                &sub,
                &[valid_ext.clone(), same_file.clone()],
                ExternalCopyStrategy::Overwrite
            )
            .is_err()
        );
        assert!(
            !sub.join("ok.txt").exists(),
            "Overwrite 预检不过时整批零写入"
        );
        assert_eq!(fs::read_to_string(&same_file).unwrap(), "keep-intact");

        // 5) 符号链接(叶子与嵌套)整批拒绝且零写入
        let link_leaf = outer.join("leaf-link.txt");
        if try_create_symlink(&valid_ext, &link_leaf, false) {
            let batch_link = vec![valid_ext.clone(), link_leaf];
            let err = external_copy_conflicts(&root, &sub, &batch_link)
                .unwrap_err()
                .to_string();
            assert!(err.contains("符号链接"), "{err}");
            assert!(
                copy_external_entries(&root, &sub, &batch_link, ExternalCopyStrategy::KeepBoth)
                    .is_err()
            );
            assert!(!sub.join("ok.txt").exists());

            let dir_with_link = outer.join("dir-with-link");
            fs::create_dir_all(&dir_with_link).unwrap();
            fs::write(dir_with_link.join("a.txt"), "a").unwrap();
            if try_create_symlink(&valid_ext, &dir_with_link.join("inner-link"), false) {
                let batch_nested = vec![valid_ext.clone(), dir_with_link];
                assert!(external_copy_conflicts(&root, &sub, &batch_nested).is_err());
                assert!(!sub.join("ok.txt").exists());
                assert!(!sub.join("dir-with-link").exists());
            }
        }

        fs::remove_dir_all(&outer).ok();
    }
}
