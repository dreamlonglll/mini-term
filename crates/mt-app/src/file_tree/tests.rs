use gpui::AppContext as _;

use super::menu::FileMenuAction::*;
use super::menu::file_menu_actions;
use super::*;

#[test]
fn 远程下载上下文要求项目根目录和连接身份完全一致() {
    let context = FileOperationContext {
        project_id: "project-a".into(),
        root: PathBuf::from("/workspace"),
        backend: FileBackendIdentity::Remote {
            connection_id: "ssh-a".into(),
            connection_fingerprint: 7,
        },
        generation: 3,
    };
    assert!(remote_download_context_matches(
        &context,
        "project-a",
        "/workspace",
        "ssh-a",
        7,
    ));
    assert!(!remote_download_context_matches(
        &context,
        "project-b",
        "/workspace",
        "ssh-a",
        7,
    ));
    assert!(!remote_download_context_matches(
        &context,
        "project-a",
        "/other",
        "ssh-a",
        7,
    ));
    assert!(!remote_download_context_matches(
        &context,
        "project-a",
        "/workspace",
        "ssh-b",
        7,
    ));
    assert!(!remote_download_context_matches(
        &context,
        "project-a",
        "/workspace",
        "ssh-a",
        8,
    ));

    for backend in [
        FileBackendIdentity::Local,
        FileBackendIdentity::BrokenRemote,
    ] {
        let context = FileOperationContext {
            backend,
            ..context.clone()
        };
        assert!(!remote_download_context_matches(
            &context,
            "project-a",
            "/workspace",
            "ssh-a",
            7,
        ));
    }
}

/// 文件菜单完整白名单：本机打开入口、分隔线与 Git 分组的顺序都是可见契约。
#[test]
fn 文件菜单项序与原版一致() {
    assert_eq!(
        file_menu_actions(false, true, true, false, true),
        vec![
            Some(OpenWithDefault),
            Some(OpenWithEditor),
            Some(CopyEntry),
            None,
            Some(CopyRelativePath),
            Some(CopyAbsolutePath),
            Some(RevealInFolder),
            Some(OpenInTerminal),
            None,
            Some(Rename),
            Some(MoveTo),
            Some(Delete),
            None,
            Some(ViewDiff),
            Some(GitHistory),
        ]
    );
    assert_eq!(
        file_menu_actions(false, false, true, false, true),
        vec![
            Some(OpenWithDefault),
            Some(OpenWithEditor),
            Some(CopyEntry),
            None,
            Some(CopyRelativePath),
            Some(CopyAbsolutePath),
            Some(RevealInFolder),
            Some(OpenInTerminal),
            None,
            Some(Rename),
            Some(MoveTo),
            Some(Delete),
            None,
            Some(GitHistory),
        ]
    );
    assert_eq!(
        file_menu_actions(false, false, false, false, true),
        vec![
            Some(OpenWithDefault),
            Some(OpenWithEditor),
            Some(CopyEntry),
            None,
            Some(CopyRelativePath),
            Some(CopyAbsolutePath),
            Some(RevealInFolder),
            Some(OpenInTerminal),
            None,
            Some(Rename),
            Some(MoveTo),
            Some(Delete),
        ]
    );
    // 状态缓存可能先于仓库归属缓存落地；此时只给 diff，不冒充已有历史归属。
    assert_eq!(
        file_menu_actions(false, true, false, false, true),
        vec![
            Some(OpenWithDefault),
            Some(OpenWithEditor),
            Some(CopyEntry),
            None,
            Some(CopyRelativePath),
            Some(CopyAbsolutePath),
            Some(RevealInFolder),
            Some(OpenInTerminal),
            None,
            Some(Rename),
            Some(MoveTo),
            Some(Delete),
            None,
            Some(ViewDiff),
        ]
    );
}

#[test]
fn 目录菜单项序与原版一致() {
    for has_git_status in [false, true] {
        for in_git_repo in [false, true] {
            assert_eq!(
                file_menu_actions(true, has_git_status, in_git_repo, false, true),
                vec![
                    Some(CopyEntry),
                    Some(Paste),
                    None,
                    Some(CopyRelativePath),
                    Some(CopyAbsolutePath),
                    Some(RevealInFolder),
                    Some(OpenInTerminal),
                    Some(SearchInDirectory),
                    None,
                    Some(Rename),
                    Some(MoveTo),
                    Some(Delete),
                    None,
                    Some(NewFile),
                    Some(NewFolder),
                ],
                "has_git_status={has_git_status} in_git_repo={in_git_repo}"
            );
        }
    }
}

#[test]
fn 远程菜单不暴露本机动作并提供传输入口() {
    let file_without_git = vec![
        Some(CopyEntry),
        Some(Download),
        None,
        Some(CopyRelativePath),
        Some(CopyAbsolutePath),
        Some(OpenInTerminal),
        None,
        Some(Rename),
        Some(MoveTo),
        Some(Delete),
    ];
    assert_eq!(
        file_menu_actions(false, true, true, true, true),
        vec![
            Some(CopyEntry),
            Some(Download),
            None,
            Some(CopyRelativePath),
            Some(CopyAbsolutePath),
            Some(OpenInTerminal),
            None,
            Some(Rename),
            Some(MoveTo),
            Some(Delete),
            None,
            Some(ViewDiff),
            Some(GitHistory),
        ]
    );
    assert_eq!(
        file_menu_actions(false, false, true, true, true),
        vec![
            Some(CopyEntry),
            Some(Download),
            None,
            Some(CopyRelativePath),
            Some(CopyAbsolutePath),
            Some(OpenInTerminal),
            None,
            Some(Rename),
            Some(MoveTo),
            Some(Delete),
            None,
            Some(GitHistory),
        ]
    );
    assert_eq!(
        file_menu_actions(false, true, false, true, true),
        vec![
            Some(CopyEntry),
            Some(Download),
            None,
            Some(CopyRelativePath),
            Some(CopyAbsolutePath),
            Some(OpenInTerminal),
            None,
            Some(Rename),
            Some(MoveTo),
            Some(Delete),
            None,
            Some(ViewDiff),
        ]
    );
    assert_eq!(
        file_menu_actions(false, false, false, true, true),
        file_without_git
    );
    for has_git_status in [false, true] {
        for in_git_repo in [false, true] {
            // 即使后台尚有脏文件和归属缓存，关闭授权也必须退回完整非 Git 白名单。
            assert_eq!(
                file_menu_actions(false, has_git_status, in_git_repo, true, false),
                file_without_git
            );
            for enabled in [false, true] {
                assert_eq!(
                    file_menu_actions(true, has_git_status, in_git_repo, true, enabled),
                    vec![
                        Some(CopyEntry),
                        Some(Paste),
                        Some(Download),
                        Some(UploadFiles),
                        Some(UploadFolder),
                        None,
                        Some(CopyRelativePath),
                        Some(CopyAbsolutePath),
                        Some(OpenInTerminal),
                        None,
                        Some(Rename),
                        Some(MoveTo),
                        Some(Delete),
                        None,
                        Some(NewFile),
                        Some(NewFolder),
                    ],
                    "has_git_status={has_git_status} in_git_repo={in_git_repo} enabled={enabled}"
                );
            }
        }
    }
}

#[test]
fn 项目授权独立控制文件树缓存和菜单能力() {
    let connection = mt_config::SshConnection {
        id: "shared-ssh".into(),
        name: "开发机".into(),
        host: "host".into(),
        port: 22,
        user: "user".into(),
        password: None,
        identity_file: None,
        group: None,
        use_system_ssh: false,
        extra: Default::default(),
    };
    let mut project_a = project_config("project-a", "/workspace/repo");
    project_a.ssh_connection_id = Some(connection.id.clone());
    let mut project_b = project_config("project-b", "/workspace/repo");
    project_b.ssh_connection_id = Some(connection.id.clone());
    project_a.set_remote_git_enabled(Some(&connection), true);

    let repos = vec![PathBuf::from("/workspace/repo")];
    let path = Path::new("/workspace/repo/dirty.rs");
    let cached_membership = cached_repo_contains_file(&repos, path, true);
    assert!(cached_membership);
    let allowed_a = git_io_allowed(true, project_a.remote_git_enabled(&connection), false);
    let allowed_b = git_io_allowed(true, project_b.remote_git_enabled(&connection), false);
    assert!(allowed_a);
    assert!(!allowed_b, "同连接、同路径也不能继承另一个项目的授权");
    assert_eq!(
        file_menu_actions(false, true, cached_membership && allowed_a, true, allowed_a),
        vec![
            Some(CopyEntry),
            Some(Download),
            None,
            Some(CopyRelativePath),
            Some(CopyAbsolutePath),
            Some(OpenInTerminal),
            None,
            Some(Rename),
            Some(MoveTo),
            Some(Delete),
            None,
            Some(ViewDiff),
            Some(GitHistory),
        ]
    );
    assert_eq!(
        file_menu_actions(false, true, cached_membership && allowed_b, true, allowed_b),
        vec![
            Some(CopyEntry),
            Some(Download),
            None,
            Some(CopyRelativePath),
            Some(CopyAbsolutePath),
            Some(OpenInTerminal),
            None,
            Some(Rename),
            Some(MoveTo),
            Some(Delete),
        ]
    );

    project_b.set_remote_git_enabled(Some(&connection), true);
    project_a.set_remote_git_enabled(Some(&connection), false);
    assert!(!git_io_allowed(
        true,
        project_a.remote_git_enabled(&connection),
        false
    ));
    assert!(git_io_allowed(
        true,
        project_b.remote_git_enabled(&connection),
        false
    ));
}

#[test]
fn 远程_git_关闭不安排任何_git_io() {
    for enabled in [false, true] {
        assert!(git_io_allowed(false, enabled, false));
        assert!(!git_io_allowed(false, enabled, true));
        assert_eq!(git_io_allowed(true, enabled, false), enabled);
        assert!(!git_io_allowed(true, enabled, true));
    }
}

#[test]
fn 仓库归属按后台缓存且不混同名前缀目录() {
    let repos = vec![
        PathBuf::from("/workspace/repo"),
        PathBuf::from("/workspace/nested/git"),
    ];
    for remote in [false, true] {
        // 合成路径不需要存在于磁盘；已缓存的仓库根本身不是单文件历史的目标。
        assert!(!cached_repo_contains_file(
            &repos,
            Path::new("/workspace/repo"),
            remote
        ));
        assert!(cached_repo_contains_file(
            &repos,
            Path::new("/workspace/repo/clean.rs"),
            remote
        ));
        assert!(cached_repo_contains_file(
            &repos,
            Path::new("/workspace/nested/git/file"),
            remote
        ));
        assert!(!cached_repo_contains_file(
            &repos,
            Path::new("/workspace/repository/file"),
            remote
        ));
        assert!(!cached_repo_contains_file(
            &repos,
            Path::new("/workspace/not-git/file"),
            remote
        ));
        assert!(!cached_repo_contains_file(
            &[],
            Path::new("/workspace/repo/clean.rs"),
            remote
        ));
    }
    assert!(!cached_repo_contains_file(
        &repos,
        Path::new("/workspace/Repo/file"),
        true
    ));
    assert!(!cached_repo_contains_file(
        &repos,
        Path::new(r"/workspace/repo\file"),
        true
    ));
    assert!(cached_repo_contains_file(
        &[PathBuf::from("/workspace/repo/")],
        Path::new("/workspace/repo/clean.rs"),
        true
    ));
    assert!(cached_repo_contains_file(
        &[PathBuf::from("/")],
        Path::new("/workspace/repo/clean.rs"),
        true
    ));
}

/// 「查看变更」只给**有 git 状态的文件**:目录哪怕汇总出了字母也不给
/// (原版判定是 `entryGitStatus && !entry.isDir`,单文件 diff 对目录没意义);
/// 而「默认工具打开」只对文件出现。
#[test]
fn 目录与文件的差别只在两处() {
    let file: Vec<_> = file_menu_actions(false, false, false, false, true)
        .into_iter()
        .flatten()
        .collect();
    let dir: Vec<_> = file_menu_actions(true, false, false, false, true)
        .into_iter()
        .flatten()
        .collect();
    assert!(file.contains(&OpenWithDefault));
    assert!(!dir.contains(&OpenWithDefault));
    // 「用 {编辑器} 打开」同样只对文件出现(远程文件也没有,见「远程菜单不暴露本机动作」)
    assert!(file.contains(&OpenWithEditor));
    assert!(!dir.contains(&OpenWithEditor));
    assert!(dir.contains(&NewFile) && dir.contains(&NewFolder));
    assert!(!file.contains(&NewFile) && !file.contains(&NewFolder));
    // 「在此目录搜索内容」只给目录
    assert!(dir.contains(&SearchInDirectory));
    assert!(!file.contains(&SearchInDirectory));
    // 有状态的目录同样不给 ViewDiff
    let dirty_dir: Vec<_> = file_menu_actions(true, true, true, false, true)
        .into_iter()
        .flatten()
        .collect();
    assert!(!dirty_dir.contains(&ViewDiff));
    assert!(!dirty_dir.contains(&GitHistory));
    assert_eq!(dirty_dir, dir);
}

// ─── git 状态着色 ─────────────────────────────────────────

/// 六个字母的配色逐条对照 `FileTree.tsx:362-369`,认不出的退 muted。
#[test]
fn git状态配色照抄原版() {
    assert_eq!(git_color("M"), ui::color_warning());
    assert_eq!(git_color("A"), ui::color_success());
    // 未跟踪与新增同色(原版 `'?': text-success`)
    assert_eq!(git_color("?"), ui::color_success());
    assert_eq!(git_color("D"), ui::color_error());
    assert_eq!(git_color("C"), ui::color_error());
    assert_eq!(git_color("R"), ui::color_info());
    // 后端将来加了新字母也不会画成错的颜色
    assert_eq!(git_color("X"), ui::text_muted());
    assert_eq!(git_color(""), ui::text_muted());
}

/// 重构前的汇总算法**原样**留作对照:render 时对每个目录行扫一遍整张状态表,
/// 取所有以 `rel/` 开头的条目里优先级最高的那个。
fn rollup_dir_label_by_scan<'a>(status: &'a HashMap<String, String>, rel: &str) -> Option<&'a str> {
    let prefix = if rel.ends_with('/') {
        rel.to_string()
    } else {
        format!("{rel}/")
    };
    let mut best: Option<(&str, u8)> = None;
    for (path, label) in status {
        if !path.starts_with(&prefix) {
            continue;
        }
        let p = git_priority(label);
        if p > best.map(|(_, bp)| bp).unwrap_or(0) {
            best = Some((label.as_str(), p));
        }
    }
    best.map(|(label, _)| label)
}

/// 重构前 `rows` 里那段 match 原样留作对照:自身有状态用自身的,目录才汇总。
fn label_by_scan(
    status: &HashMap<String, String>,
    rel: &str,
    is_dir: bool,
) -> Option<(String, bool)> {
    match status.get(rel) {
        Some(label) => Some((label.clone(), false)),
        None if is_dir => rollup_dir_label_by_scan(status, rel).map(|l| (l.to_string(), true)),
        None => None,
    }
}

fn status_map(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// 被查的相对路径:表里每条路径的每一级祖先(带不带结尾 `/`)、路径本身,外加一组
/// 表里没有的与边角的(空串、`/`、同名前缀的兄弟、`..` 开头的)。
fn probe_rels(status: &HashMap<String, String>) -> Vec<String> {
    let mut rels: Vec<String> = [
        "", "/", ".", "a", "a/", "a//", "src", "src/", "srcx", "src/deep", "docs", "nope", "..",
        "../a", "a/b", "a/b/c", "x/y/z/w",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    for path in status.keys() {
        rels.push(path.clone());
        rels.push(format!("{path}/"));
        for (slash, _) in path.match_indices('/') {
            rels.push(path[..slash].to_string());
            rels.push(path[..=slash].to_string());
        }
    }
    rels
}

/// 新旧两套在同一张表上逐个 rel、目录 / 文件两种行逐条比对。
fn assert_same_as_scan(status: &HashMap<String, String>) {
    let labels = GitLabels::new(status.clone());
    for rel in probe_rels(status) {
        for is_dir in [true, false] {
            assert_eq!(
                labels.label_for(&rel, is_dir),
                label_by_scan(status, &rel, is_dir),
                "rel={rel:?} is_dir={is_dir} 表={status:?}"
            );
        }
    }
}

/// 目录汇总取子树里优先级最高的那个字母,且**只认前缀是自己的**条目。
#[test]
fn 目录汇总取最高优先级() {
    let map = status_map(&[
        ("src/a.rs", "M"),
        ("src/b.rs", "C"),
        ("src/deep/c.rs", "A"),
        // 同名前缀的兄弟目录不许被算进来
        ("srcx/d.rs", "D"),
    ]);
    let labels = GitLabels::new(map.clone());

    for (rel, expect) in [
        ("src", Some("C")),
        ("src/deep", Some("A")),
        ("srcx", Some("D")),
        // 没有子项的目录不出徽章
        ("docs", None),
        // 文件自身那条不算「子树」(前缀要带 `/`)
        ("src/a.rs", None),
    ] {
        assert_eq!(rollup_dir_label_by_scan(&map, rel), expect, "旧算法 {rel}");
        assert_eq!(labels.dir_rollup(rel), expect, "预算表 {rel}");
    }
    // 行徽标:目录的汇总标「汇总来的」,文件自身的不标
    assert_eq!(labels.label_for("src", true), Some(("C".into(), true)));
    assert_eq!(
        labels.label_for("src/a.rs", false),
        Some(("M".into(), false))
    );
    // 文件没有自身状态就是没有,不汇总
    assert_eq!(labels.label_for("src", false), None);
}

/// 预算表与旧的逐行扫描逐条等价:手挑的边角表 + 一批伪随机表。
#[test]
fn 目录汇总预算与逐行扫描一致() {
    let cases: Vec<HashMap<String, String>> = vec![
        status_map(&[]),
        // 各状态组合:同一目录下六种字母 + 认不出的字母 / 空串(不参与汇总)
        status_map(&[
            ("a/m.rs", "M"),
            ("a/n.rs", "A"),
            ("a/d.rs", "D"),
            ("a/r.rs", "R"),
            ("a/u.rs", "?"),
            ("a/c.rs", "C"),
            ("b/x.rs", "X"),
            ("b/e.rs", ""),
        ]),
        // 只有认不出的字母:目录不出徽章
        status_map(&[("only/x.rs", "X")]),
        // 嵌套:深层高优先级要一路顶上去,中间层各取各的子树
        status_map(&[
            ("a/b/c/d/deep.rs", "C"),
            ("a/b/mid.rs", "M"),
            ("a/top.rs", "?"),
            ("a/b/c/other.rs", "A"),
        ]),
        // 先登记低的、后登记高的 / 先高后低(HashMap 次序不定,两种都放)
        status_map(&[("p/q/r/1.rs", "?"), ("p/q/r/2.rs", "D"), ("p/3.rs", "R")]),
        status_map(&[("p/q/r/1.rs", "D"), ("p/q/r/2.rs", "?"), ("p/q/4.rs", "C")]),
        // 目录自身有状态(未跟踪目录 / 子模块)+ 子树里还有更高的:自身优先
        status_map(&[("vendor", "?"), ("vendor/lib/x.rs", "C")]),
        // 结尾带 `/` 的条目、连续 `/`、`/` 开头、项目在仓库子目录里的 `../`
        status_map(&[
            ("newdir/", "?"),
            ("a//b.rs", "M"),
            ("/abs/c.rs", "D"),
            ("../outside/e.rs", "C"),
            ("../f.rs", "A"),
        ]),
        // 同名前缀的兄弟不许串
        status_map(&[("src/a.rs", "?"), ("srcx/b.rs", "C"), ("src.bak/c.rs", "D")]),
    ];
    for status in &cases {
        assert_same_as_scan(status);
    }

    // 伪随机:5 个段名 × 1..=4 层深度 × 8 种字母,200 张表。LCG 定种,失败可复现
    let segs = ["a", "b", "src", "deep", "x"];
    let labels = ["M", "A", "D", "R", "?", "C", "X", ""];
    let mut seed: u64 = 0x5eed;
    let mut next = |n: usize| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((seed >> 33) as usize) % n
    };
    for _ in 0..200 {
        let mut status = HashMap::new();
        for _ in 0..next(30) {
            let depth = 1 + next(4);
            let path: Vec<&str> = (0..depth).map(|_| segs[next(segs.len())]).collect();
            status.insert(path.join("/"), labels[next(labels.len())].to_string());
        }
        assert_same_as_scan(&status);
    }
}

fn git_file(path: &str, status: mt_project::git::GitStatus) -> mt_project::git::GitFileStatus {
    let label = match status {
        mt_project::git::GitStatus::Modified => "M",
        mt_project::git::GitStatus::Added => "A",
        mt_project::git::GitStatus::Deleted => "D",
        mt_project::git::GitStatus::Renamed => "R",
        mt_project::git::GitStatus::Untracked => "?",
        mt_project::git::GitStatus::Conflicted => "C",
    };
    mt_project::git::GitFileStatus {
        path: path.to_string(),
        old_path: None,
        status,
        status_label: label.to_string(),
    }
}

/// 两种分隔符的输入落到同一口径:状态表的键(后端给 `/`,万一带 `\` 也收)
/// 与行的 rel(Windows 项目是 `D:\proj\src` 这种反斜杠路径,POSIX / 远程是 `/`)
/// 都换成 `/` 分隔的相对路径,汇总照样查得到。
#[test]
fn 目录汇总认两种分隔符() {
    use mt_project::git::GitStatus;
    let table = git_status_table(vec![
        git_file("src\\deep\\a.rs", GitStatus::Modified),
        git_file("src/b.rs", GitStatus::Untracked),
        git_file("docs\\c.md", GitStatus::Conflicted),
    ]);
    assert!(table.contains_key("src/deep/a.rs"));
    assert!(table.contains_key("docs/c.md"));
    assert_same_as_scan(&table);
    let labels = GitLabels::new(table);

    // Windows 项目根 + 反斜杠行路径
    let win = "D:\\proj";
    assert_eq!(row_rel("D:\\proj\\src\\deep", win), "src/deep");
    assert_eq!(
        labels.label_for(&row_rel("D:\\proj\\src", win), true),
        Some(("M".into(), true))
    );
    assert_eq!(
        labels.label_for(&row_rel("D:\\proj\\src\\deep", win), true),
        Some(("M".into(), true))
    );
    assert_eq!(
        labels.label_for(&row_rel("D:\\proj\\src\\deep\\a.rs", win), false),
        Some(("M".into(), false))
    );
    assert_eq!(
        labels.label_for(&row_rel("D:\\proj\\docs", win), true),
        Some(("C".into(), true))
    );
    // POSIX 项目根 + 正斜杠行路径,查的是同一张表
    assert_eq!(
        labels.label_for(&row_rel("/p/src", "/p"), true),
        Some(("M".into(), true))
    );
    assert_eq!(
        labels.label_for(&row_rel("/p/src/b.rs", "/p"), false),
        Some(("?".into(), false))
    );
    assert_eq!(labels.label_for(&row_rel("/p/tests", "/p"), true), None);
}

// ─── store → 重画的闸 ─────────────────────────────────────

fn project_config(id: &str, path: &str) -> ProjectConfig {
    ProjectConfig::new(id, format!("{id}-name"), path)
}

/// 签名的全部输入。`sig()` 与 `FileTree::store_signature` 走同一个函数。
struct SigInput {
    active: Option<String>,
    project: Option<ProjectConfig>,
    fingerprint: Option<u64>,
    config: AppConfig,
    file_tree_collapsed: bool,
    entries: HashMap<PathBuf, Vec<FileEntry>>,
    expanded: HashSet<String>,
    kinds: HashMap<String, Option<ProjectKind>>,
}

impl SigInput {
    /// `/p` 下:src(展开,内有 core 目录)、docs(折叠,内有 guide 目录)、
    /// target(被忽略)、readme.md。
    fn base() -> Self {
        Self {
            active: Some("p1".into()),
            project: Some(project_config("p1", "/p")),
            fingerprint: None,
            config: AppConfig {
                editors: vec![mt_config::EditorConfig {
                    name: "VS Code".into(),
                    command: "code".into(),
                }],
                ..AppConfig::default()
            },
            file_tree_collapsed: false,
            entries: listed(vec![
                (
                    "/p",
                    vec![
                        entry("src", "/p/src", true, false),
                        entry("docs", "/p/docs", true, false),
                        entry("target", "/p/target", true, true),
                        entry("readme.md", "/p/readme.md", false, false),
                    ],
                ),
                (
                    "/p/src",
                    vec![
                        entry("core", "/p/src/core", true, false),
                        entry("main.rs", "/p/src/main.rs", false, false),
                    ],
                ),
                (
                    "/p/docs",
                    vec![entry("guide", "/p/docs/guide", true, false)],
                ),
            ]),
            expanded: ["/p/src".to_string()].into_iter().collect(),
            kinds: HashMap::new(),
        }
    }

    fn sig(&self) -> u64 {
        store_render_signature(
            StoreSignatureInput {
                active_project_id: self.active.as_deref(),
                project: self.project.as_ref(),
                connection_fingerprint: self.fingerprint,
                config: &self.config,
                file_tree_collapsed: self.file_tree_collapsed,
            },
            &self.entries,
            &|key| self.expanded.contains(key),
            &|key| self.kinds.get(key).copied(),
        )
    }
}

/// render 读的每一项变了,指纹都要变 —— 漏一项那一项就不会跟着刷。
#[test]
fn 签名覆盖渲染依赖的每一项() {
    let base = SigInput::base();
    let base_sig = base.sig();
    assert_eq!(base_sig, SigInput::base().sig(), "同样的输入指纹必须稳定");

    type Mutation = (&'static str, fn(&mut SigInput));
    let mutations: &[Mutation] = &[
        ("换活动项目 id", |s| s.active = Some("p2".into())),
        ("没有活动项目", |s| {
            s.active = None;
            s.project = None;
        }),
        ("项目改名(头部标题)", |s| {
            s.project.as_mut().unwrap().name = "renamed".into()
        }),
        ("项目根路径", |s| {
            s.project.as_mut().unwrap().path = "/q".into()
        }),
        ("变成远程项目", |s| {
            s.project.as_mut().unwrap().ssh_connection_id = Some("ssh-1".into())
        }),
        ("连接指纹(连接配置原地改了)", |s| {
            s.fingerprint = Some(42)
        }),
        ("文件块折叠态", |s| s.file_tree_collapsed = true),
        ("新增编辑器", |s| {
            s.config.editors.push(mt_config::EditorConfig {
                name: "Zed".into(),
                command: "zed".into(),
            })
        }),
        ("编辑器改名", |s| {
            s.config.editors[0].name = "Cursor".into()
        }),
        ("默认编辑器", |s| {
            s.config.default_editor = Some("VS Code".into())
        }),
        ("界面字号", |s| s.config.ui_font_size += 1.0),
        ("界面字族", |s| {
            s.config.ui_font_family = Some("Inter".into())
        }),
        ("主题", |s| s.config.theme = "light".into()),
        ("外置主题包", |s| {
            s.config.custom_theme_id = Some("nord".into())
        }),
        ("界面语言", |s| s.config.locale = Some("en".into())),
        ("展开一个可见的折叠目录", |s| {
            s.expanded.insert("/p/docs".into());
        }),
        ("折叠一个展开的目录", |s| {
            s.expanded.remove("/p/src");
        }),
        ("展开可见的二级目录", |s| {
            s.expanded.insert("/p/src/core".into());
        }),
        ("一级子目录探出技术栈", |s| {
            s.kinds.insert("/p/src".into(), Some(ProjectKind::Rust));
        }),
    ];
    for (what, mutate) in mutations {
        let mut input = SigInput::base();
        mutate(&mut input);
        assert_ne!(input.sig(), base_sig, "{what} 没改变指纹");
    }
}

/// render 不读的东西变了,指纹不许变 —— 这正是本闸要挡掉的那批 notify。
#[test]
fn 签名不受无关变化影响() {
    let base_sig = SigInput::base().sig();

    type Mutation = (&'static str, fn(&mut SigInput));
    let mutations: &[Mutation] = &[
        ("终端字号", |s| s.config.terminal_font_size += 2.0),
        ("三栏尺寸", |s| {
            s.config.layout_sizes = Some(vec![200.0, 800.0])
        }),
        ("提示音开关", |s| {
            s.config.ai_completion_sound = !s.config.ai_completion_sound
        }),
        ("终端跟随主题", |s| {
            s.config.terminal_follow_theme = !s.config.terminal_follow_theme
        }),
        ("项目描述", |s| {
            s.project.as_mut().unwrap().description = Some("desc".into())
        }),
        ("关联 SSH 范围", |s| {
            s.project.as_mut().unwrap().ssh_connection_ids = Some(vec!["a".into()])
        }),
        // 折叠着的 docs 底下的展开记录:画不出来,不算
        ("不可见目录的展开态", |s| {
            s.expanded.insert("/p/docs/guide".into());
        }),
        // 技术栈徽标只给一级、未被忽略的目录
        ("二级目录的技术栈", |s| {
            s.kinds.insert("/p/src/core".into(), Some(ProjectKind::Go));
        }),
        ("被忽略目录的技术栈", |s| {
            s.kinds.insert("/p/target".into(), Some(ProjectKind::Rust));
        }),
        // 「探过但识别不出」与「还没探」画出来一样
        ("探过但识别不出", |s| {
            s.kinds.insert("/p/src".into(), None);
        }),
    ];
    for (what, mutate) in mutations {
        let mut input = SigInput::base();
        mutate(&mut input);
        assert_eq!(input.sig(), base_sig, "{what} 不该改变指纹");
    }
}

// ─── 单链目录压缩 ─────────────────────────────────────────

fn entry(name: &str, path: &str, is_dir: bool, ignored: bool) -> FileEntry {
    FileEntry {
        name: name.to_string(),
        path: PathBuf::from(path),
        is_dir,
        ignored,
    }
}

/// 假目录表:`路径 → 子项`。
fn faker(table: Vec<(&'static str, Vec<FileEntry>)>) -> impl FnMut(&Path) -> Vec<FileEntry> {
    let table: HashMap<PathBuf, Vec<FileEntry>> = table
        .into_iter()
        .map(|(k, v)| (PathBuf::from(k), v))
        .collect();
    move |dir: &Path| table.get(dir).cloned().unwrap_or_default()
}

/// 一路单子目录 → 折成一行,名字用 `/` 拼,路径指向**链尾**。
#[test]
fn 单链目录折成一行() {
    let entries = vec![entry("src", "/p/src", true, false)];
    let list = faker(vec![
        ("/p/src", vec![entry("main", "/p/src/main", true, false)]),
        (
            "/p/src/main",
            vec![entry("java", "/p/src/main/java", true, false)],
        ),
        // 链尾有两个子项 → 停
        (
            "/p/src/main/java",
            vec![
                entry("A.java", "/p/src/main/java/A.java", false, false),
                entry("B.java", "/p/src/main/java/B.java", false, false),
            ],
        ),
    ]);
    let out = compact_dir_chains(entries, list);
    assert_eq!(out.len(), 1);
    let (entry, chain) = &out[0];
    assert_eq!(entry.name, "src/main/java");
    assert_eq!(entry.path, PathBuf::from("/p/src/main/java"));
    assert_eq!(
        chain,
        &vec![
            PathBuf::from("/p/src"),
            PathBuf::from("/p/src/main"),
            PathBuf::from("/p/src/main/java"),
        ]
    );
}

/// 不压缩的几种:文件 / 被忽略的目录 / 唯一子项是文件 / 唯一子项被忽略。
/// 这几种**都返回长度 1 的 chain**(调用方据此不登记链、不额外挂监听)。
#[test]
fn 不满足前提时原样返回() {
    let entries = vec![
        entry("readme.md", "/p/readme.md", false, false),
        entry("target", "/p/target", true, true),
        entry("only-file", "/p/only-file", true, false),
        entry("only-ignored", "/p/only-ignored", true, false),
    ];
    let list = faker(vec![
        (
            "/p/only-file",
            vec![entry("a.txt", "/p/only-file/a.txt", false, false)],
        ),
        (
            "/p/only-ignored",
            vec![entry(
                "node_modules",
                "/p/only-ignored/node_modules",
                true,
                true,
            )],
        ),
        // 被忽略的目录压根不该被列(命中就说明闸门漏了)
        ("/p/target", vec![entry("x", "/p/target/x", true, false)]),
    ]);
    let out = compact_dir_chains(entries, list);
    for (entry, chain) in &out {
        assert_eq!(chain.len(), 1, "{} 不该被压缩", entry.name);
        assert!(!entry.name.contains('/'), "{} 不该改名", entry.name);
    }
}

/// 链深上限 8:再深也不继续列(每层一次串行 IPC)。
#[test]
fn 链深封顶八层() {
    // /p/d0 → d1 → … 无限深
    let mut table: Vec<(&'static str, Vec<FileEntry>)> = Vec::new();
    const PATHS: [&str; 12] = [
        "/p/d0", "/p/d1", "/p/d2", "/p/d3", "/p/d4", "/p/d5", "/p/d6", "/p/d7", "/p/d8", "/p/d9",
        "/p/d10", "/p/d11",
    ];
    for (i, path) in PATHS.iter().enumerate().take(PATHS.len() - 1) {
        let next = PATHS[i + 1];
        let name = next.rsplit('/').next().unwrap();
        table.push((path, vec![entry(name, next, true, false)]));
    }
    let out = compact_dir_chains(vec![entry("d0", "/p/d0", true, false)], faker(table));
    let (entry, chain) = &out[0];
    assert_eq!(chain.len(), MAX_CHAIN);
    assert_eq!(entry.name, "d0/d1/d2/d3/d4/d5/d6/d7");
    assert_eq!(entry.path, PathBuf::from("/p/d7"));
}

// ─── 展开态与缓存的对账 ───────────────────────────────────

/// `entries` 缓存表:`目录 → 子项`。
fn listed(table: Vec<(&'static str, Vec<FileEntry>)>) -> HashMap<PathBuf, Vec<FileEntry>> {
    table
        .into_iter()
        .map(|(k, v)| (PathBuf::from(k), v))
        .collect()
}

fn expanded_set(paths: &'static [&'static str]) -> impl Fn(&Path) -> bool {
    let set: HashSet<PathBuf> = paths.iter().map(PathBuf::from).collect();
    move |p: &Path| set.contains(p)
}

/// 换项目回来的那一刻:只有根列过,展开着的一级目录全要补列。
#[test]
fn 展开却没列过的目录要补列() {
    let entries = listed(vec![(
        "/p",
        vec![
            entry("src", "/p/src", true, false),
            entry("docs", "/p/docs", true, false),
            entry("readme.md", "/p/readme.md", false, false),
        ],
    )]);
    let mut out = Vec::new();
    missing_expanded_dirs(
        &entries,
        Path::new("/p"),
        &expanded_set(&["/p/src"]),
        &mut out,
    );
    // 折叠的 docs 与文件 readme.md 都不掺和
    assert_eq!(out, vec![PathBuf::from("/p/src")]);
}

/// 已列过的目录不重复排队,但要**顺着它往下**继续对账。
#[test]
fn 已列过的目录只往下走() {
    let entries = listed(vec![
        ("/p", vec![entry("src", "/p/src", true, false)]),
        ("/p/src", vec![entry("core", "/p/src/core", true, false)]),
    ]);
    let mut out = Vec::new();
    missing_expanded_dirs(
        &entries,
        Path::new("/p"),
        &expanded_set(&["/p/src", "/p/src/core"]),
        &mut out,
    );
    assert_eq!(out, vec![PathBuf::from("/p/src/core")]);
}

/// 一轮只补**下一层**:祖先自己都还没列回来时,深层那条陈旧展开记录翻不到 ——
/// 远程一次列目录是一趟 SFTP 往返,不能按 `expandedDirs` 整份去列。
#[test]
fn 祖先没列出来时不越级补列() {
    let entries = listed(vec![("/p", vec![entry("src", "/p/src", true, false)])]);
    let mut out = Vec::new();
    missing_expanded_dirs(
        &entries,
        Path::new("/p"),
        // /p/src/core 也是展开的,但 /p/src 这一层还没内容,够不着
        &expanded_set(&["/p/src", "/p/src/core"]),
        &mut out,
    );
    assert_eq!(out, vec![PathBuf::from("/p/src")]);
}

/// 列失败时那条空记录(见 `load_dir_with` 的 Err 分支)让补列就此打住 ——
/// 否则 render → 补列 → 失败 → notify → render 会绕成死循环。
#[test]
fn 列过的空目录不再重排() {
    let entries = listed(vec![
        ("/p", vec![entry("src", "/p/src", true, false)]),
        ("/p/src", Vec::new()),
    ]);
    let mut out = Vec::new();
    missing_expanded_dirs(
        &entries,
        Path::new("/p"),
        &expanded_set(&["/p/src"]),
        &mut out,
    );
    assert!(out.is_empty());
}

/// 根目录自己都还没列出来(冷启动第一帧)时一条都不补:根那趟由
/// `sync_project` / `refresh_root` 显式排,补列不插手。
#[test]
fn 根没列出来时什么都不补() {
    let mut out = Vec::new();
    missing_expanded_dirs(
        &HashMap::new(),
        Path::new("/p"),
        &expanded_set(&["/p/src"]),
        &mut out,
    );
    assert!(out.is_empty());
}

// ─── 重列前后的子目录对账 ─────────────────────────────────

/// 不压缩的新一趟列目录结果(链只有自己一段)。
fn plain_rows(entries: Vec<FileEntry>) -> Vec<(FileEntry, Vec<PathBuf>)> {
    entries
        .into_iter()
        .map(|e| {
            let chain = vec![e.path.clone()];
            (e, chain)
        })
        .collect()
}

/// 上一趟在、这一趟没了的子目录要交出去作废;文件与仍在的目录不掺和。
#[test]
fn 消失的子目录要作废() {
    let old = vec![
        entry("docs", "/p/docs", true, false),
        entry("src", "/p/src", true, false),
        entry("gone.txt", "/p/gone.txt", false, false),
    ];
    let fresh = plain_rows(vec![entry("src", "/p/src", true, false)]);
    assert_eq!(
        vanished_child_dirs(Path::new("/p"), &old, &fresh),
        vec![PathBuf::from("/p/docs")]
    );
}

/// 目录被换成同名文件:路径还在,但已不是目录 —— 它名下的缓存同样作废。
#[test]
fn 目录换成同名文件也算消失() {
    let old = vec![entry("x", "/p/x", true, false)];
    let fresh = plain_rows(vec![entry("x", "/p/x", false, false)]);
    assert_eq!(
        vanished_child_dirs(Path::new("/p"), &old, &fresh),
        vec![PathBuf::from("/p/x")]
    );
}

/// 压缩链变长 / 变短时行路径变了,但链头(`dir` 的直接子项)还在 —— 不算消失,
/// 否则链上仍在用的监听会被误摘。整条链连头一起没了才算。
#[test]
fn 压缩链伸缩不算消失() {
    let dir = Path::new("/p");
    // 旧:src/main 一行(链尾 /p/src/main);新:链长到 /p/src/main/java
    let old = vec![entry("src/main", "/p/src/main", true, false)];
    let fresh = vec![(
        entry("src/main/java", "/p/src/main/java", true, false),
        vec![
            PathBuf::from("/p/src"),
            PathBuf::from("/p/src/main"),
            PathBuf::from("/p/src/main/java"),
        ],
    )];
    assert!(vanished_child_dirs(dir, &old, &fresh).is_empty());
    // 反过来链缩回只剩 src 一段
    let old = vec![entry("src/main/java", "/p/src/main/java", true, false)];
    let fresh = plain_rows(vec![entry("src", "/p/src", true, false)]);
    assert!(vanished_child_dirs(dir, &old, &fresh).is_empty());
    // 整条链没了:交出链头
    assert_eq!(
        vanished_child_dirs(dir, &old, &[]),
        vec![PathBuf::from("/p/src")]
    );
}

/// 第四轮 E2E C12 的整条路:展开着的 e2e-dir 被外部删掉 → 父目录重列时它消失,
/// 名下缓存作废 → 同名目录建回来、父目录再列出它 → 展开态补列把它重新列一遍
/// (而不是一直挂着已删除的 a.txt)。
#[test]
fn 删后重建的展开目录会被重新列出() {
    let src = Path::new("/p/src");
    let mut entries = listed(vec![
        ("/p", vec![entry("src", "/p/src", true, false)]),
        (
            "/p/src",
            vec![entry("e2e-dir", "/p/src/e2e-dir", true, false)],
        ),
        (
            "/p/src/e2e-dir",
            vec![entry("a.txt", "/p/src/e2e-dir/a.txt", false, false)],
        ),
    ]);
    let expanded = expanded_set(&["/p/src", "/p/src/e2e-dir"]);

    // 外部删掉:父目录重列不再有它 → 交出来作废(与 `detach_subtree` 同口径清缓存)
    let vanished = vanished_child_dirs(src, &entries[src], &[]);
    assert_eq!(vanished, vec![PathBuf::from("/p/src/e2e-dir")]);
    for gone in &vanished {
        entries.retain(|path, _| !path.starts_with(gone));
    }
    entries.insert(src.to_path_buf(), Vec::new());

    // 建回来:父目录重列又出现,仍是展开态 → 补列它(旧的 a.txt 不会再冒出来)
    entries.insert(
        src.to_path_buf(),
        vec![entry("e2e-dir", "/p/src/e2e-dir", true, false)],
    );
    let mut missing = Vec::new();
    missing_expanded_dirs(&entries, Path::new("/p"), &expanded, &mut missing);
    assert_eq!(missing, vec![PathBuf::from("/p/src/e2e-dir")]);
}

/// 优先级表逐条(`PRIORITY = {C:6, D:5, M:4, A:3, R:2, '?':1}`)。
#[test]
fn 汇总优先级与原版一致() {
    let order = ["C", "D", "M", "A", "R", "?"];
    for pair in order.windows(2) {
        assert!(
            git_priority(pair[0]) > git_priority(pair[1]),
            "{} 应当排在 {} 前面",
            pair[0],
            pair[1]
        );
    }
    // 认不出的字母不参与汇总(优先级 0)
    assert_eq!(git_priority("X"), 0);
}

/// 行上的 F2 / Delete 跟着右键菜单的项序走:菜单里有就能按,菜单里没有的键盘也不触发。
#[test]
fn 行上的重命名与删除跟着菜单项序走() {
    for remote in [false, true] {
        for is_dir in [false, true] {
            assert!(row_key_action_available(is_dir, remote, Rename));
            assert!(row_key_action_available(is_dir, remote, Delete));
        }
    }
    // 远程菜单没有「在文件夹中打开」,按菜单判的结果也就没有
    assert!(!row_key_action_available(false, true, RevealInFolder));
    assert!(row_key_action_available(false, false, RevealInFolder));
}

/// 当前文件的比较键:远程是 POSIX 原文(大小写、反斜杠都算数);Windows 本地不分大小写、
/// `\` 与 `/` 等价 —— 搜索拼出来的 `D:\proj\src/a.rs` 要认得出树上的 `D:\proj\src\a.rs`。
#[test]
fn 当前文件比较键按后端区分大小写与分隔符() {
    assert_ne!(
        tree_path_key(Path::new("/srv/A.rs"), true),
        tree_path_key(Path::new("/srv/a.rs"), true)
    );
    assert_ne!(
        tree_path_key(Path::new(r"/srv/a\b.rs"), true),
        tree_path_key(Path::new("/srv/a/b.rs"), true)
    );
    assert_eq!(tree_path_key(Path::new("/srv/dir/"), true), "/srv/dir");
    if cfg!(windows) {
        assert_eq!(
            tree_path_key(Path::new(r"D:\Proj\src/Main.rs"), false),
            tree_path_key(Path::new(r"d:\proj\src\main.rs"), false)
        );
    }
}

/// 后代判定按整段比:`/a/bc` 不在 `/a/b` 之下,自身也不算自己的后代。
#[test]
fn 后代判定按整段比() {
    assert!(key_is_under("/a/b", "/a/b/c"));
    assert!(key_is_under("/a/b", "/a/b/c/d.rs"));
    assert!(!key_is_under("/a/b", "/a/bc"));
    assert!(!key_is_under("/a/b", "/a/b"));
    assert!(!key_is_under("/a/b", "/a"));
    // 远程项目根就是 `/` 的极端情形
    assert!(key_is_under("/", "/etc"));
    assert!(!key_is_under("/", "/"));
    assert!(key_is_under("d:/proj", "d:/proj/x.rs"));
    assert!(!key_is_under("d:/proj", "d:/project/x.rs"));
}

/// 定位在一层里的走法:命中就停、在某个目录行之下就往里钻(压缩链钻的是链尾那个真实
/// 目录)、一行都对不上就是找不到。文件行不当目录钻,同名前缀的兄弟目录不算。
#[test]
fn 定位逐层找通向目标的行() {
    let entries = vec![
        entry("src/main/java", "/p/src/main/java", true, false),
        entry("lib", "/p/lib", true, false),
        entry("logs", "/p/logs", true, true),
        entry("a.rs", "/p/a.rs", false, false),
    ];
    assert_eq!(
        reveal_step(&entries, "/p/a.rs", true),
        RevealStep::Found(PathBuf::from("/p/a.rs"))
    );
    assert_eq!(
        reveal_step(&entries, "/p/src/main/java/App.java", true),
        RevealStep::Descend(PathBuf::from("/p/src/main/java"))
    );
    assert_eq!(
        reveal_step(&entries, "/p/lib/x/y.rs", true),
        RevealStep::Descend(PathBuf::from("/p/lib"))
    );
    // gitignore 掉的目录照样列在树上(灰显),定位照样钻得进去
    assert_eq!(
        reveal_step(&entries, "/p/logs/app.log", true),
        RevealStep::Descend(PathBuf::from("/p/logs"))
    );
    // `ALWAYS_IGNORE` 的目录(node_modules / target …)压根不列,定位找不到它
    assert_eq!(
        reveal_step(&entries, "/p/node_modules/pkg/index.js", true),
        RevealStep::Missing
    );
    assert_eq!(
        reveal_step(&entries, "/p/library/z.rs", true),
        RevealStep::Missing
    );
    assert_eq!(
        reveal_step(&entries, "/p/a.rs/x", true),
        RevealStep::Missing
    );
    assert_eq!(
        reveal_step(&entries, "/p/.git/config", true),
        RevealStep::Missing
    );
    if cfg!(windows) {
        let local = vec![entry("src", r"D:\Proj\src", true, false)];
        let target = tree_path_key(Path::new(r"d:\proj\src/Main.rs"), false);
        assert_eq!(
            reveal_step(&local, &target, false),
            RevealStep::Descend(PathBuf::from(r"D:\Proj\src"))
        );
    }
}

fn make_local_drop_fixture(tag: &str) -> (PathBuf, PathBuf) {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let base = std::env::temp_dir().join(format!(
        "mini-term-file-tree-drop-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let root = base.join("project");
    let ext = base.join("external");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&ext).unwrap();
    (root, ext)
}

#[gpui::test]
fn 本地外部拖入无冲突时直接后台复制并展开刷新目标目录(
    cx: &mut gpui::TestAppContext,
) {
    let (root, ext) = make_local_drop_fixture("clean");
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let ext_file = ext.join("note.txt");
    std::fs::write(&ext_file, "hello").unwrap();
    let ext_dir = ext.join("folder");
    std::fs::create_dir_all(&ext_dir).unwrap();
    std::fs::write(ext_dir.join("inner.txt"), "world").unwrap();

    let mut config = mt_config::AppConfig::default();
    let project = project_config("p1", &root.to_string_lossy());
    config.last_active_project_id = Some(project.id.clone());
    config.projects = vec![project];

    cx.background_executor.allow_parking();
    cx.skip_drawing();
    cx.update(gpui_component::init);
    let store = cx.new(|cx| AppStore::git_test_store(config, cx));
    let window = cx.add_window(|window, cx| {
        let empty = cx.new(|_| gpui::Empty);
        gpui_component::Root::new(empty, window, cx)
    });
    let tree = cx.new(|cx| FileTree::new(store.clone(), cx));
    cx.run_until_parked();

    let root_canon = mt_core::path::canonicalize(&root).unwrap();
    let sub_canon = mt_core::path::canonicalize(&sub).unwrap();
    cx.update_window(window.into(), |_, window, cx| {
        let context = tree.read(cx).operation_context(cx).unwrap();
        start_external_drop(
            tree.clone(),
            context,
            sub_canon.clone(),
            vec![ext_file.clone(), ext_dir.clone()],
            window,
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();

    assert!(!crate::prompt::is_open(crate::prompt::kind::FILE_CONFLICT));
    assert!(!crate::prompt::is_open(crate::prompt::kind::ALERT));
    assert_eq!(
        std::fs::read_to_string(sub_canon.join("note.txt")).unwrap(),
        "hello"
    );
    assert_eq!(
        std::fs::read_to_string(sub_canon.join("folder").join("inner.txt")).unwrap(),
        "world"
    );
    cx.read(|cx| {
        let tree_ref = tree.read(cx);
        assert!(!tree_ref.operation_busy);
        assert!(
            store
                .read(cx)
                .is_dir_expanded("p1", &sub_canon.to_string_lossy()),
            "目标子目录在复制完成后应自动展开"
        );
        let names: Vec<&str> = tree_ref
            .entries
            .get(&sub_canon)
            .expect("目标子目录应已重列")
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(names, vec!["folder", "note.txt"]);
    });

    tree.update(cx, |tree, _| tree.detach_subtree(&root_canon));
    if let Some(base) = root.parent() {
        std::fs::remove_dir_all(base).ok();
    }
}

#[gpui::test]
fn 本地外部拖入遇同名冲突弹出选择框且取消释放忙碌态(
    cx: &mut gpui::TestAppContext,
) {
    struct DialogHost;
    impl gpui::Render for DialogHost {
        fn render(
            &mut self,
            window: &mut Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            div()
                .size_full()
                .children(crate::dialog_host::render_layer(window, cx))
        }
    }

    let (root, ext) = make_local_drop_fixture("conflict");
    std::fs::write(root.join("clash.txt"), "original").unwrap();
    let ext_clash = ext.join("clash.txt");
    std::fs::write(&ext_clash, "incoming").unwrap();

    let mut config = mt_config::AppConfig::default();
    let project = project_config("p1", &root.to_string_lossy());
    config.last_active_project_id = Some(project.id.clone());
    config.projects = vec![project];

    cx.background_executor.allow_parking();
    cx.update(gpui_component::init);
    let store = cx.new(|cx| AppStore::git_test_store(config, cx));
    let (_root_view, cx) = cx.add_window_view(|window, cx| {
        let host = cx.new(|_| DialogHost);
        gpui_component::Root::new(host, window, cx)
    });
    let tree = cx.update(|_, cx| cx.new(|cx| FileTree::new(store, cx)));
    cx.run_until_parked();

    let root_canon = mt_core::path::canonicalize(&root).unwrap();
    cx.update(|window, cx| {
        let context = tree.read(cx).operation_context(cx).unwrap();
        start_external_drop(
            tree.clone(),
            context,
            root_canon.clone(),
            vec![ext_clash],
            window,
            cx,
        );
    });
    cx.run_until_parked();

    assert!(crate::prompt::is_open(crate::prompt::kind::FILE_CONFLICT));
    cx.update(|_, cx| assert!(tree.read(cx).operation_busy));

    cx.dispatch_action(gpui_component::dialog::Cancel);
    cx.run_until_parked();

    assert!(!crate::prompt::is_open(crate::prompt::kind::FILE_CONFLICT));
    cx.update(|_, cx| assert!(!tree.read(cx).operation_busy));
    assert_eq!(
        std::fs::read_to_string(root_canon.join("clash.txt")).unwrap(),
        "original"
    );

    cx.update(|_, cx| tree.update(cx, |tree, _| tree.detach_subtree(&root_canon)));
    if let Some(base) = root.parent() {
        std::fs::remove_dir_all(base).ok();
    }
}

#[gpui::test]
fn 本地外部拖入非法落点弹出错误且零写入并释放忙碌态(
    cx: &mut gpui::TestAppContext,
) {
    let (root, ext) = make_local_drop_fixture("invalid");
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let ext_ok = ext.join("ok.txt");
    std::fs::write(&ext_ok, "ok").unwrap();

    let mut config = mt_config::AppConfig::default();
    let project = project_config("p1", &root.to_string_lossy());
    config.last_active_project_id = Some(project.id.clone());
    config.projects = vec![project];

    cx.background_executor.allow_parking();
    cx.skip_drawing();
    cx.update(gpui_component::init);
    let store = cx.new(|cx| AppStore::git_test_store(config, cx));
    let window = cx.add_window(|window, cx| {
        let empty = cx.new(|_| gpui::Empty);
        gpui_component::Root::new(empty, window, cx)
    });
    let tree = cx.new(|cx| FileTree::new(store, cx));
    cx.run_until_parked();

    let root_canon = mt_core::path::canonicalize(&root).unwrap();
    let sub_canon = mt_core::path::canonicalize(&sub).unwrap();
    cx.update_window(window.into(), |_, window, cx| {
        let context = tree.read(cx).operation_context(cx).unwrap();
        // 把项目根目录连同合法外部文件一起拖进子目录
        start_external_drop(
            tree.clone(),
            context,
            sub_canon.clone(),
            vec![ext_ok, root_canon.clone()],
            window,
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();

    assert!(!crate::prompt::is_open(crate::prompt::kind::FILE_CONFLICT));
    assert!(crate::prompt::is_open(crate::prompt::kind::ALERT));
    cx.read(|cx| assert!(!tree.read(cx).operation_busy));
    assert!(!sub_canon.join("ok.txt").exists());

    cx.update_window(window.into(), |_, window, cx| {
        crate::prompt::close_guarded(crate::prompt::kind::ALERT, window, cx);
    })
    .unwrap();

    tree.update(cx, |tree, _| tree.detach_subtree(&root_canon));
    if let Some(base) = root.parent() {
        std::fs::remove_dir_all(base).ok();
    }
}

/// 按过键(键盘输入模态)之后,不挂 `dnd::restore_pointer_modality` 的外部拖入落空。
///
/// 这是 gpui-fast 0.1.17 的原始行为:`FileDrop` 不切输入模态,而 `on_drop` 要求命中区
/// 悬停,键盘模态下悬停一律为假。**哨兵**:哪天升级后 gpui 修了这一点,本测试会失败,
/// 那时可以连同 Workspace 根上那道兜底一起删掉。
#[gpui::test]
fn 键盘模态下外部拖入_不兜底时落空_gpui_行为哨兵(cx: &mut gpui::TestAppContext) {
    let (root, ext) = make_local_drop_fixture("modality-canary");
    let ext_file = ext.join("after-key.txt");
    std::fs::write(&ext_file, "after key").unwrap();

    let root_canon = mt_core::path::canonicalize(&root).unwrap();
    let (_, tree, cx) = open_file_tree_e2e_with(cx, &root_canon, Vec::new(), false);

    cx.simulate_keystrokes("escape");
    cx.update(|window, _| assert!(window.last_input_was_keyboard()));
    let bg_bounds = cx.debug_bounds("file-tree-background").unwrap();
    simulate_external_drop(cx, bg_bounds.center(), vec![ext_file]);

    assert!(
        !root_canon.join("after-key.txt").exists(),
        "gpui-fast 已经把 FileDrop 算作鼠标输入了:删掉 dnd::restore_pointer_modality 及本哨兵"
    );

    cx.update(|_, cx| tree.update(cx, |tree, _| tree.detach_subtree(&root_canon)));
    if let Some(base) = root.parent() {
        std::fs::remove_dir_all(base).ok();
    }
}

/// 按过键之后从资源管理器拖进来照样落盘(Workspace 根上的 `restore_pointer_modality`):
/// 真实场景是 Alt+Tab 切过来敲几个字、鼠标停在窗外直接拖,或 Esc 关掉冲突弹窗后接着拖。
#[gpui::test]
fn 端到端_按过键之后外部拖入仍能落盘(cx: &mut gpui::TestAppContext) {
    let (root, ext) = make_local_drop_fixture("modality-restored");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    let ext_file = ext.join("after-key.txt");
    std::fs::write(&ext_file, "after key").unwrap();

    let root_canon = mt_core::path::canonicalize(&root).unwrap();
    let (_, tree, cx) = open_file_tree_e2e(cx, &root_canon, Vec::new());

    cx.simulate_keystrokes("escape");
    cx.update(|window, _| assert!(window.last_input_was_keyboard()));
    let sub_bounds = cx.debug_bounds("file-tree-row:sub").unwrap();
    simulate_external_drop(cx, sub_bounds.center(), vec![ext_file]);

    assert_eq!(
        std::fs::read_to_string(root_canon.join("sub").join("after-key.txt")).unwrap(),
        "after key"
    );
    cx.update(|window, _| assert!(!window.last_input_was_keyboard(), "拖入期间模态已拨回鼠标"));
    assert!(
        cx.debug_bounds("file-tree-row:after-key.txt").is_some(),
        "目标目录展开并显示新文件"
    );

    cx.update(|_, cx| tree.update(cx, |tree, _| tree.detach_subtree(&root_canon)));
    if let Some(base) = root.parent() {
        std::fs::remove_dir_all(base).ok();
    }
}

struct FileTreeE2eHost {
    tree: Entity<FileTree>,
    /// 与 Workspace 根一样挂 `dnd::restore_pointer_modality`。只有「不挂时 gpui 的原始
    /// 行为」那条哨兵测试关掉它。
    restore_modality: bool,
}

impl gpui::Render for FileTreeE2eHost {
    fn render(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .when(self.restore_modality, |el| {
                el.on_drag_move(|event: &DragMoveEvent<ExternalPaths>, window, cx| {
                    crate::dnd::restore_pointer_modality(event, window, cx);
                })
            })
            .child(div().w(px(320.0)).h_full().child(self.tree.clone()))
            .children(crate::dialog_host::render_layer(window, cx))
    }
}

fn open_file_tree_e2e<'a>(
    cx: &'a mut gpui::TestAppContext,
    root: &Path,
    expanded_dirs: Vec<PathBuf>,
) -> (
    Entity<AppStore>,
    Entity<FileTree>,
    &'a mut gpui::VisualTestContext,
) {
    open_file_tree_e2e_with(cx, root, expanded_dirs, true)
}

fn open_file_tree_e2e_with<'a>(
    cx: &'a mut gpui::TestAppContext,
    root: &Path,
    expanded_dirs: Vec<PathBuf>,
    restore_modality: bool,
) -> (
    Entity<AppStore>,
    Entity<FileTree>,
    &'a mut gpui::VisualTestContext,
) {
    let mut config = mt_config::AppConfig::default();
    let mut project = project_config("p1", &root.to_string_lossy());
    project.expanded_dirs = expanded_dirs
        .into_iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    config.last_active_project_id = Some(project.id.clone());
    config.projects = vec![project];

    cx.background_executor.allow_parking();
    cx.update(gpui_component::init);
    let store = cx.new(|cx| AppStore::git_test_store(config, cx));
    let tree = cx.new(|cx| FileTree::new(store.clone(), cx));
    let tree_for_host = tree.clone();
    let (_root_view, vcx) = cx.add_window_view(move |window, cx| {
        let host = cx.new(|_| FileTreeE2eHost {
            tree: tree_for_host,
            restore_modality,
        });
        gpui_component::Root::new(host, window, cx)
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    (store, tree, vcx)
}

fn simulate_external_drop(
    cx: &mut gpui::VisualTestContext,
    position: gpui::Point<gpui::Pixels>,
    paths: Vec<PathBuf>,
) {
    cx.simulate_event(gpui::FileDropEvent::Entered {
        position,
        paths: ExternalPaths(paths.into_iter().collect()),
    });
    cx.simulate_event(gpui::FileDropEvent::Pending { position });
    cx.simulate_event(gpui::FileDropEvent::Submit { position });
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn click_debug_element(cx: &mut gpui::VisualTestContext, selector: &'static str) {
    std::thread::sleep(Duration::from_millis(220));
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("未找到元素 {selector}"));
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

#[gpui::test]
fn 端到端_真实拖放事件悬停高亮与离场清理(cx: &mut gpui::TestAppContext) {
    let (root, ext) = make_local_drop_fixture("e2e-hover");
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let inside = sub.join("inside.txt");
    std::fs::write(&inside, "in").unwrap();
    let ext_file = ext.join("drag.txt");
    std::fs::write(&ext_file, "drag").unwrap();

    let root_canon = mt_core::path::canonicalize(&root).unwrap();
    let sub_canon = mt_core::path::canonicalize(&sub).unwrap();
    let (_, tree, cx) = open_file_tree_e2e(cx, &root_canon, vec![sub_canon.clone()]);

    let sub_bounds = cx
        .debug_bounds("file-tree-row:sub")
        .expect("应渲染 sub 目录行");
    let inside_bounds = cx
        .debug_bounds("file-tree-row:inside.txt")
        .expect("应渲染 sub/inside.txt 文件行");
    let bg_bounds = cx
        .debug_bounds("file-tree-background")
        .expect("应渲染空白落点区");

    // 悬停在目录行 sub 上 → 目标是 sub 本身
    cx.simulate_event(gpui::FileDropEvent::Entered {
        position: sub_bounds.center(),
        paths: ExternalPaths(vec![ext_file].into_iter().collect()),
    });
    cx.update(|_, cx| {
        let target = tree.read(cx).drop_target.clone().expect("目录行应亮起");
        assert_eq!(target.target_dir, sub_canon);
        assert!(target.hit_id.starts_with("row:"));
    });

    // 移到文件行 inside.txt 上 → 目标落到其父目录 sub
    cx.simulate_event(gpui::FileDropEvent::Pending {
        position: inside_bounds.center(),
    });
    cx.update(|_, cx| {
        let target = tree.read(cx).drop_target.clone().expect("文件行应亮起");
        assert_eq!(target.target_dir, sub_canon);
        assert!(target.hit_id.contains("inside.txt"));
    });

    // 移到空白处 → 目标切回项目根目录
    cx.simulate_event(gpui::FileDropEvent::Pending {
        position: bg_bounds.center(),
    });
    cx.update(|_, cx| {
        let target = tree.read(cx).drop_target.clone().expect("空白处应亮起");
        assert_eq!(target.hit_id, "background");
        assert_eq!(target.target_dir, root_canon);
    });

    // 拖出窗口 Exited → active_drag 与高亮一起清掉
    cx.simulate_event(gpui::FileDropEvent::Exited);
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert!(!cx.has_active_drag());
        assert!(tree.read(cx).drop_target.is_none());
    });

    cx.update(|_, cx| tree.update(cx, |tree, _| tree.detach_subtree(&root_canon)));
    if let Some(base) = root.parent() {
        std::fs::remove_dir_all(base).ok();
    }
}

#[gpui::test]
fn 端到端_真实拖放命中目录行_文件行父目录_压缩链与空白区(
    cx: &mut gpui::TestAppContext,
) {
    let (root, ext) = make_local_drop_fixture("e2e-targets");
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("inside.txt"), "existing").unwrap();
    let chain_leaf = root.join("chain").join("mid").join("leaf");
    std::fs::create_dir_all(&chain_leaf).unwrap();

    let f_dir = ext.join("to-dir.txt");
    let d_dir = ext.join("bundle");
    std::fs::create_dir_all(d_dir.join("nested")).unwrap();
    std::fs::write(&f_dir, "into-dir").unwrap();
    std::fs::write(d_dir.join("nested").join("deep.txt"), "deep").unwrap();

    let f_parent = ext.join("to-parent.txt");
    std::fs::write(&f_parent, "into-parent").unwrap();

    let f_chain = ext.join("to-chain.txt");
    std::fs::write(&f_chain, "into-chain").unwrap();

    let f_root = ext.join("to-root.txt");
    std::fs::write(&f_root, "into-root").unwrap();

    let root_canon = mt_core::path::canonicalize(&root).unwrap();
    let sub_canon = mt_core::path::canonicalize(&sub).unwrap();
    let chain_canon = mt_core::path::canonicalize(&chain_leaf).unwrap();
    let (store, tree, cx) = open_file_tree_e2e(cx, &root_canon, Vec::new());

    // 1. 拖到折叠的目录行 `sub` → 复制文件+嵌套文件夹并自动展开刷新
    let sub_bounds = cx
        .debug_bounds("file-tree-row:sub")
        .expect("应渲染折叠的 sub 目录行");
    simulate_external_drop(cx, sub_bounds.center(), vec![f_dir, d_dir]);
    assert_eq!(
        std::fs::read_to_string(sub_canon.join("to-dir.txt")).unwrap(),
        "into-dir"
    );
    assert_eq!(
        std::fs::read_to_string(sub_canon.join("bundle").join("nested").join("deep.txt")).unwrap(),
        "deep"
    );
    cx.update(|_, cx| {
        assert!(
            store
                .read(cx)
                .is_dir_expanded("p1", &sub_canon.to_string_lossy()),
            "拖入折叠目录后应自动展开"
        );
    });

    // 2. 此时 sub 已展开，拖到文件行 `inside.txt` → 应落到其父目录 sub
    let inside_bounds = cx
        .debug_bounds("file-tree-row:inside.txt")
        .expect("展开后应渲染 inside.txt 行");
    simulate_external_drop(cx, inside_bounds.center(), vec![f_parent]);
    assert_eq!(
        std::fs::read_to_string(sub_canon.join("to-parent.txt")).unwrap(),
        "into-parent"
    );
    assert!(!root_canon.join("to-parent.txt").exists());

    // 3. 拖到单链压缩目录行 `chain/mid/leaf` → 应落到链尾真实目录
    let chain_bounds = cx
        .debug_bounds("file-tree-row:chain/mid/leaf")
        .expect("单链目录应压缩成一行 chain/mid/leaf");
    simulate_external_drop(cx, chain_bounds.center(), vec![f_chain]);
    assert_eq!(
        std::fs::read_to_string(chain_canon.join("to-chain.txt")).unwrap(),
        "into-chain"
    );

    // 4. 拖到列表下方空白处 `#file-tree-background` → 应落到项目根目录
    let bg_bounds = cx
        .debug_bounds("file-tree-background")
        .expect("应渲染空白落点区");
    simulate_external_drop(cx, bg_bounds.center(), vec![f_root]);
    assert_eq!(
        std::fs::read_to_string(root_canon.join("to-root.txt")).unwrap(),
        "into-root"
    );
    assert!(
        cx.debug_bounds("file-tree-row:to-root.txt").is_some(),
        "复制到根目录后文件树应渲染出新行"
    );

    cx.update(|_, cx| tree.update(cx, |tree, _| tree.detach_subtree(&root_canon)));
    if let Some(base) = root.parent() {
        std::fs::remove_dir_all(base).ok();
    }
}

#[gpui::test]
fn 端到端_空项目拖入空白区成功落盘并渲染(cx: &mut gpui::TestAppContext) {
    let (root, ext) = make_local_drop_fixture("e2e-empty-project");
    let ext_file = ext.join("first.md");
    std::fs::write(&ext_file, "# first").unwrap();

    let root_canon = mt_core::path::canonicalize(&root).unwrap();
    let (_, tree, cx) = open_file_tree_e2e(cx, &root_canon, Vec::new());

    let bg_bounds = cx
        .debug_bounds("file-tree-background")
        .expect("空项目也必须渲染空白落点区");
    simulate_external_drop(cx, bg_bounds.center(), vec![ext_file]);

    assert_eq!(
        std::fs::read_to_string(root_canon.join("first.md")).unwrap(),
        "# first"
    );
    assert!(
        cx.debug_bounds("file-tree-row:first.md").is_some(),
        "空项目拖入后应立即出现该文件行"
    );

    cx.update(|_, cx| tree.update(cx, |tree, _| tree.detach_subtree(&root_canon)));
    if let Some(base) = root.parent() {
        std::fs::remove_dir_all(base).ok();
    }
}

#[gpui::test]
fn 端到端_冲突弹窗点击跳过_保留两者_覆盖三种按钮全流程(
    cx: &mut gpui::TestAppContext,
) {
    let (root, ext) = make_local_drop_fixture("e2e-conflict-buttons");
    let dir_skip = root.join("case-skip");
    let dir_keep = root.join("case-keep");
    let dir_over = root.join("case-over");
    for d in [&dir_skip, &dir_keep, &dir_over] {
        std::fs::create_dir_all(d.join("shared")).unwrap();
        std::fs::write(d.join("clash.txt"), "old-file").unwrap();
        std::fs::write(d.join("shared").join("same.txt"), "old-same").unwrap();
        std::fs::write(d.join("shared").join("dest-only.txt"), "keep-me").unwrap();
    }

    let src_clash = ext.join("clash.txt");
    let src_fresh = ext.join("fresh.txt");
    let src_shared = ext.join("shared");
    std::fs::create_dir_all(&src_shared).unwrap();
    std::fs::write(&src_clash, "new-file").unwrap();
    std::fs::write(&src_fresh, "fresh-data").unwrap();
    std::fs::write(src_shared.join("same.txt"), "new-same").unwrap();
    std::fs::write(src_shared.join("added.txt"), "new-added").unwrap();
    let batch = vec![src_clash, src_shared, src_fresh];

    let root_canon = mt_core::path::canonicalize(&root).unwrap();
    let (_, tree, cx) = open_file_tree_e2e(cx, &root_canon, Vec::new());

    // 1. 点击「跳过」
    let skip_row = cx
        .debug_bounds("file-tree-row:case-skip")
        .expect("应渲染 case-skip");
    simulate_external_drop(cx, skip_row.center(), batch.clone());
    assert!(crate::prompt::is_open(crate::prompt::kind::FILE_CONFLICT));
    click_debug_element(cx, "file-conflict-skip");
    assert!(!crate::prompt::is_open(crate::prompt::kind::FILE_CONFLICT));
    assert_eq!(
        std::fs::read_to_string(dir_skip.join("clash.txt")).unwrap(),
        "old-file"
    );
    assert_eq!(
        std::fs::read_to_string(dir_skip.join("shared").join("same.txt")).unwrap(),
        "old-same"
    );
    assert!(!dir_skip.join("shared").join("added.txt").exists());
    assert_eq!(
        std::fs::read_to_string(dir_skip.join("fresh.txt")).unwrap(),
        "fresh-data",
        "跳过策略下非冲突文件仍应复制"
    );

    // 2. 点击「保留两者」
    let keep_row = cx
        .debug_bounds("file-tree-row:case-keep")
        .expect("应渲染 case-keep");
    simulate_external_drop(cx, keep_row.center(), batch.clone());
    assert!(crate::prompt::is_open(crate::prompt::kind::FILE_CONFLICT));
    click_debug_element(cx, "file-conflict-keep-both");
    assert!(!crate::prompt::is_open(crate::prompt::kind::FILE_CONFLICT));
    assert_eq!(
        std::fs::read_to_string(dir_keep.join("clash.txt")).unwrap(),
        "old-file"
    );
    assert_eq!(
        std::fs::read_to_string(dir_keep.join("clash copy.txt")).unwrap(),
        "new-file"
    );
    assert_eq!(
        std::fs::read_to_string(dir_keep.join("shared").join("same.txt")).unwrap(),
        "old-same"
    );
    assert_eq!(
        std::fs::read_to_string(dir_keep.join("shared copy").join("same.txt")).unwrap(),
        "new-same"
    );
    assert_eq!(
        std::fs::read_to_string(dir_keep.join("shared copy").join("added.txt")).unwrap(),
        "new-added"
    );
    assert_eq!(
        std::fs::read_to_string(dir_keep.join("fresh.txt")).unwrap(),
        "fresh-data"
    );

    // 3. 点击「覆盖」（目录递归合并并保留目标独有文件）
    let over_row = cx
        .debug_bounds("file-tree-row:case-over")
        .expect("应渲染 case-over");
    simulate_external_drop(cx, over_row.center(), batch);
    assert!(crate::prompt::is_open(crate::prompt::kind::FILE_CONFLICT));
    click_debug_element(cx, "file-conflict-overwrite");
    assert!(!crate::prompt::is_open(crate::prompt::kind::FILE_CONFLICT));
    assert_eq!(
        std::fs::read_to_string(dir_over.join("clash.txt")).unwrap(),
        "new-file"
    );
    assert_eq!(
        std::fs::read_to_string(dir_over.join("shared").join("same.txt")).unwrap(),
        "new-same"
    );
    assert_eq!(
        std::fs::read_to_string(dir_over.join("shared").join("added.txt")).unwrap(),
        "new-added"
    );
    assert_eq!(
        std::fs::read_to_string(dir_over.join("shared").join("dest-only.txt")).unwrap(),
        "keep-me",
        "目录覆盖合并时必须保留目标独有旧文件"
    );
    assert_eq!(
        std::fs::read_to_string(dir_over.join("fresh.txt")).unwrap(),
        "fresh-data"
    );
    cx.update(|_, cx| assert!(!tree.read(cx).operation_busy));

    cx.update(|_, cx| tree.update(cx, |tree, _| tree.detach_subtree(&root_canon)));
    if let Some(base) = root.parent() {
        std::fs::remove_dir_all(base).ok();
    }
}

#[gpui::test]
fn 端到端_同目录自覆盖被拒且原文件完好_忙碌态并发拖入被拦截(
    cx: &mut gpui::TestAppContext,
) {
    let (root, ext) = make_local_drop_fixture("e2e-self-and-busy");
    let self_file = root.join("self.txt");
    std::fs::write(&self_file, "precious").unwrap();
    let other = ext.join("other.txt");
    std::fs::write(&other, "other").unwrap();

    let root_canon = mt_core::path::canonicalize(&root).unwrap();
    let self_canon = mt_core::path::canonicalize(&self_file).unwrap();
    let (_, tree, cx) = open_file_tree_e2e(cx, &root_canon, Vec::new());

    // 1. 从资源管理器把项目里的 self.txt 拖回同一目录并选「覆盖」→ 报错且原内容不被破坏
    let bg_bounds = cx
        .debug_bounds("file-tree-background")
        .expect("应渲染空白落点区");
    simulate_external_drop(cx, bg_bounds.center(), vec![self_canon.clone()]);
    assert!(crate::prompt::is_open(crate::prompt::kind::FILE_CONFLICT));
    click_debug_element(cx, "file-conflict-overwrite");
    assert!(!crate::prompt::is_open(crate::prompt::kind::FILE_CONFLICT));
    assert!(crate::prompt::is_open(crate::prompt::kind::ALERT));
    assert_eq!(
        std::fs::read_to_string(&self_canon).unwrap(),
        "precious",
        "自覆盖被拒后原文件必须完好"
    );
    cx.update(|window, cx| {
        crate::prompt::close_guarded(crate::prompt::kind::ALERT, window, cx);
        assert!(!tree.read(cx).operation_busy);
    });
    cx.run_until_parked();

    // 2. 忙碌态下再发起一次外部拖入 → 弹忙碌提示且不写入磁盘
    cx.update(|window, cx| {
        let context = tree.read(cx).operation_context(cx).unwrap();
        tree.update(cx, |tree, _| {
            tree.operation_busy = true;
            tree.active_operation_context = Some(context.clone());
        });
        start_external_drop(
            tree.clone(),
            context,
            root_canon.clone(),
            vec![other],
            window,
            cx,
        );
    });
    cx.run_until_parked();
    assert!(crate::prompt::is_open(crate::prompt::kind::ALERT));
    assert!(!root_canon.join("other.txt").exists());
    cx.update(|window, cx| {
        crate::prompt::close_guarded(crate::prompt::kind::ALERT, window, cx);
        tree.update(cx, |tree, _| {
            tree.operation_busy = false;
            tree.active_operation_context = None;
            tree.detach_subtree(&root_canon);
        });
    });

    if let Some(base) = root.parent() {
        std::fs::remove_dir_all(base).ok();
    }
}

#[gpui::test]
fn 端到端_树内拖拽移动回归不受外部拖放影响(cx: &mut gpui::TestAppContext) {
    let (root, _ext) = make_local_drop_fixture("e2e-internal-move");
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let movable = root.join("move-me.txt");
    std::fs::write(&movable, "payload").unwrap();

    let root_canon = mt_core::path::canonicalize(&root).unwrap();
    let sub_canon = mt_core::path::canonicalize(&sub).unwrap();
    let (_, tree, cx) = open_file_tree_e2e(cx, &root_canon, Vec::new());

    let src_bounds = cx
        .debug_bounds("file-tree-row:move-me.txt")
        .expect("应渲染 move-me.txt");
    let dst_bounds = cx
        .debug_bounds("file-tree-row:sub")
        .expect("应渲染 sub 目录行");

    cx.simulate_mouse_down(
        src_bounds.center(),
        MouseButton::Left,
        gpui::Modifiers::none(),
    );
    // 第一发超过 2px 阈值起拖，第二发在目标行上派发 DragMoveEvent
    cx.simulate_mouse_move(
        gpui::point(src_bounds.center().x + px(4.0), src_bounds.center().y),
        MouseButton::Left,
        gpui::Modifiers::none(),
    );
    cx.simulate_mouse_move(
        dst_bounds.center(),
        MouseButton::Left,
        gpui::Modifiers::none(),
    );
    cx.update(|_, cx| {
        let target = tree
            .read(cx)
            .drop_target
            .clone()
            .expect("树内拖到 sub 时应亮起");
        assert_eq!(target.target_dir, sub_canon);
    });
    cx.simulate_mouse_up(
        dst_bounds.center(),
        MouseButton::Left,
        gpui::Modifiers::none(),
    );
    cx.run_until_parked();

    assert!(
        crate::prompt::is_open(crate::prompt::kind::CONFIRM),
        "树内拖拽松手仍应弹出移动确认框"
    );
    cx.dispatch_action(gpui_component::dialog::Confirm { secondary: false });
    cx.run_until_parked();

    assert!(!root_canon.join("move-me.txt").exists());
    assert_eq!(
        std::fs::read_to_string(sub_canon.join("move-me.txt")).unwrap(),
        "payload"
    );

    cx.update(|_, cx| tree.update(cx, |tree, _| tree.detach_subtree(&root_canon)));
    if let Some(base) = root.parent() {
        std::fs::remove_dir_all(base).ok();
    }
}

/// 点击文件块标题栏「文件 — ***」可折叠与再次展开文件块；点右侧工具按钮不会误触折叠。
#[gpui::test]
fn 端到端_点击标题栏折叠与展开文件块(cx: &mut gpui::TestAppContext) {
    let (root, _ext) = make_local_drop_fixture("e2e-header-collapse");
    std::fs::write(root.join("readme.txt"), "hello").unwrap();

    let root_canon = mt_core::path::canonicalize(&root).unwrap();
    let (store, tree, cx) = open_file_tree_e2e(cx, &root_canon, Vec::new());

    cx.read(|cx| assert!(!store.read(cx).file_tree_collapsed()));
    assert!(
        cx.debug_bounds("file-tree-row:readme.txt").is_some(),
        "默认展开态应显示文件行"
    );
    let header_bounds = cx
        .debug_bounds("file-tree-header")
        .expect("应渲染文件块标题栏");
    assert!(
        (f32::from(header_bounds.size.height) - HEADER_HEIGHT).abs() <= 0.5,
        "标题栏高度应与 HEADER_HEIGHT 一致"
    );

    // 点右侧刷新按钮不应误触折叠
    click_debug_element(cx, "file-tree-refresh");
    cx.read(|cx| assert!(!store.read(cx).file_tree_collapsed()));
    assert!(cx.debug_bounds("file-tree-row:readme.txt").is_some());

    // 点击「文件 — ***」标题区折叠文件块
    click_debug_element(cx, "file-tree-title-toggle");
    cx.read(|cx| assert!(store.read(cx).file_tree_collapsed()));
    assert!(
        cx.debug_bounds("file-tree-row:readme.txt").is_none(),
        "折叠后不应再渲染文件行"
    );
    assert!(
        cx.debug_bounds("file-tree-title-toggle").is_some(),
        "折叠后标题栏仍应可见以便再次展开"
    );

    // 再次点击标题区恢复展开
    click_debug_element(cx, "file-tree-title-toggle");
    cx.read(|cx| assert!(!store.read(cx).file_tree_collapsed()));
    assert!(
        cx.debug_bounds("file-tree-row:readme.txt").is_some(),
        "再次点击应展开并恢复显示文件行"
    );

    cx.update(|_, cx| tree.update(cx, |tree, _| tree.detach_subtree(&root_canon)));
    if let Some(base) = root.parent() {
        std::fs::remove_dir_all(base).ok();
    }
}

/// 文件块处于折叠态时，经定位入口（如页签右键「在文件树中定位」或标题栏定位钮）应自动展开并揭示目标行。
#[gpui::test]
fn 端到端_折叠态触发定位自动展开文件块(cx: &mut gpui::TestAppContext) {
    let (root, _ext) = make_local_drop_fixture("e2e-reveal-expands");
    let target = root.join("target.rs");
    std::fs::write(&target, "fn main() {}").unwrap();

    let root_canon = mt_core::path::canonicalize(&root).unwrap();
    let target_canon = mt_core::path::canonicalize(&target).unwrap();
    let (store, tree, cx) = open_file_tree_e2e(cx, &root_canon, Vec::new());

    // 先点标题折叠文件块
    click_debug_element(cx, "file-tree-title-toggle");
    cx.read(|cx| assert!(store.read(cx).file_tree_collapsed()));
    assert!(cx.debug_bounds("file-tree-row:target.rs").is_none());

    // 触发定位：自动展开文件块并显示目标文件
    cx.update(|_, cx| {
        tree.update(cx, |tree, cx| {
            tree.begin_reveal("p1", target_canon.clone(), cx)
        });
    });
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();

    cx.read(|cx| assert!(!store.read(cx).file_tree_collapsed()));
    assert!(
        cx.debug_bounds("file-tree-row:target.rs").is_some(),
        "定位应自动展开文件块并显示目标文件行"
    );

    cx.update(|_, cx| tree.update(cx, |tree, _| tree.detach_subtree(&root_canon)));
    if let Some(base) = root.parent() {
        std::fs::remove_dir_all(base).ok();
    }
}
