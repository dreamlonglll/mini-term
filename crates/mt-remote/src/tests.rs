use std::collections::HashSet;
use std::path::PathBuf;

use mt_ai::sessions::AiSessionMessage;
use mt_project::encoding::{TextEncoding, encoding_rs};
use mt_ssh::sftp::SftpBoundedFileRead;

use super::*;

fn conn(id: &str) -> SshConnection {
    SshConnection {
        id: id.to_string(),
        name: format!("conn-{id}"),
        host: "h".into(),
        port: 22,
        user: "u".into(),
        password: None,
        identity_file: None,
        group: None,
        use_system_ssh: false,
        extra: Default::default(),
    }
}

/// 文档读写的缺省上限(1 MB)。
const DOC_LIMIT: usize = mt_project::fs::MAX_FILE_VIEW_SIZE as usize;

fn remote_baseline(conn: &SshConnection, bytes: &[u8]) -> RemoteFileBaseline {
    RemoteFileBaseline {
        connection_id: conn.id.clone(),
        connection_fingerprint: connection_fingerprint(conn),
        canonical_root: "/srv/project".into(),
        canonical_path: "/srv/project/src/main.rs".into(),
        bytes: Arc::from(bytes),
        encoding: TextEncoding::Utf8,
        max_bytes: DOC_LIMIT,
    }
}

// --- 断链查找 ---

#[test]
fn find_connection_hits_by_id() {
    let list = vec![conn("a"), conn("b")];
    assert_eq!(find_connection(&list, "b").unwrap().id, "b");
}

#[test]
fn find_connection_reports_broken_link_with_id() {
    let err = find_connection(&[conn("a")], "gone").unwrap_err();
    assert!(err.contains("gone"), "错误文案要带 id 便于排查: {err}");
    assert!(err.contains("SSH 连接不存在或已被删除"));
    // 空表同样是断链而不是 panic
    assert!(find_connection(&[], "x").is_err());
}

#[test]
fn remote_document_connection_fingerprint_tracks_endpoint_and_credentials() {
    let base = conn("a");
    let fingerprint = connection_fingerprint(&base);

    let mut changed = base.clone();
    changed.host = "other-host".into();
    assert_ne!(connection_fingerprint(&changed), fingerprint);
    changed = base.clone();
    changed.port = 2222;
    assert_ne!(connection_fingerprint(&changed), fingerprint);
    changed = base.clone();
    changed.user = "other-user".into();
    assert_ne!(connection_fingerprint(&changed), fingerprint);
    changed = base.clone();
    changed.password = Some("new-password".into());
    assert_ne!(connection_fingerprint(&changed), fingerprint);
    changed = base.clone();
    changed.identity_file = Some("/keys/new".into());
    assert_ne!(connection_fingerprint(&changed), fingerprint);

    // Display-only edits must not invalidate an otherwise identical remote
    // filesystem identity.
    changed = base.clone();
    changed.name = "renamed".into();
    changed.group = Some("other group".into());
    assert_eq!(connection_fingerprint(&changed), fingerprint);
}

#[test]
fn remote_document_read_classifies_text_binary_and_oversize() {
    let connection = conn("a");
    let text = build_remote_file_read_result(
        &connection,
        "/srv/project".into(),
        "/srv/project/notes.md".into(),
        SftpBoundedFileRead::Complete(b"# title\n".to_vec()),
        DOC_LIMIT,
    );
    assert_eq!(text.content.content, "# title\n");
    assert!(!text.content.is_binary);
    assert!(!text.content.too_large);
    assert_eq!(
        text.baseline.as_ref().map(|value| value.byte_len()),
        Some(8)
    );

    // 非 UTF-8 且开头有 NUL 才是二进制(单独的 `FF FE` 是空的 UTF-16 文件,见下一个用例)
    let binary = build_remote_file_read_result(
        &connection,
        "/srv/project".into(),
        "/srv/project/image.bin".into(),
        SftpBoundedFileRead::Complete(vec![0x89, b'P', b'N', b'G', 0x00, 0xff, 0xfe]),
        DOC_LIMIT,
    );
    assert!(binary.content.is_binary);
    assert!(!binary.content.too_large);
    assert!(binary.baseline.is_none());

    let oversize = build_remote_file_read_result(
        &connection,
        "/srv/project".into(),
        "/srv/project/large.txt".into(),
        SftpBoundedFileRead::TooLarge,
        DOC_LIMIT,
    );
    assert!(oversize.content.too_large);
    assert!(!oversize.content.is_binary);
    assert!(oversize.baseline.is_none());
}

/// 远程的 GBK / UTF-16 文件与本地同一把尺子解出来:可编辑,基线记原字节与编码;解码
/// 有损的只读(没有基线,保存一律拒绝)。
#[test]
fn remote_document_read_decodes_non_utf8_text() {
    let connection = conn("a");
    let gbk = TextEncoding::Legacy(encoding_rs::GBK);
    let bytes = gbk
        .encode("// 你好，世界。这是一段用来猜编码的中文注释。\nint main() {}\n")
        .unwrap();
    let read = build_remote_file_read_result(
        &connection,
        "/srv/project".into(),
        "/srv/project/main.c".into(),
        SftpBoundedFileRead::Complete(bytes.clone()),
        DOC_LIMIT,
    );
    assert!(!read.content.is_binary && !read.content.read_only());
    assert!(read.content.content.contains("你好"));
    let baseline = read.baseline.expect("可编辑的文本要有基线");
    assert_eq!(baseline.byte_len(), bytes.len());
    assert_eq!(baseline.encoding, read.content.encoding);
    assert_ne!(baseline.encoding, TextEncoding::Utf8);

    let utf16 = build_remote_file_read_result(
        &connection,
        "/srv/project".into(),
        "/srv/project/empty.txt".into(),
        SftpBoundedFileRead::Complete(vec![0xff, 0xfe]),
        DOC_LIMIT,
    );
    assert_eq!(utf16.content.content, "");
    assert_eq!(utf16.content.encoding, TextEncoding::Utf16Le);
    assert!(utf16.baseline.is_some());

    let mut broken = "大体是合法的 UTF-8 中文文本,末尾坏了一个字节"
        .as_bytes()
        .to_vec();
    broken.push(0xff);
    let lossy = build_remote_file_read_result(
        &connection,
        "/srv/project".into(),
        "/srv/project/broken.txt".into(),
        SftpBoundedFileRead::Complete(broken),
        DOC_LIMIT,
    );
    assert!(lossy.content.read_only());
    assert!(lossy.baseline.is_none());
}

/// 编码表示不了草稿里的字符:连远端之前就拒绝(这里没有可连的主机,能拿到这条错误本身
/// 就说明拒绝发生在任何网络操作之前)。
#[test]
fn remote_save_refuses_unmappable_characters_before_connecting() {
    let connection = conn("a");
    let mut baseline = remote_baseline(&connection, b"original");
    baseline.encoding = TextEncoding::Legacy(encoding_rs::SHIFT_JIS);
    let err = save_file_content(
        &connection,
        "/srv/project",
        "/srv/project/src/main.rs",
        "日本語 😀\n",
        &baseline,
        false,
    )
    .unwrap_err();
    assert!(err.contains('😀') && err.contains("Shift_JIS"), "{err}");
}

/// 读的时候用了多大的上限,基线就记多大(调大的 HTML / Markdown 上限也一样),保存按它卡:
/// 超过它的内容在连远端之前就拒绝,文案带上这个上限(不是缺省的 1 MB)。
#[test]
fn remote_save_is_bounded_by_the_limit_recorded_at_read_time() {
    let connection = conn("a");
    let raised = 2 * DOC_LIMIT;
    let read = build_remote_file_read_result(
        &connection,
        "/srv/project".into(),
        "/srv/project/notes.md".into(),
        SftpBoundedFileRead::Complete(vec![b'a'; DOC_LIMIT + 10]),
        raised,
    );
    assert!(!read.content.too_large);
    let baseline = read.baseline.expect("文本要有基线");
    assert_eq!(baseline.max_bytes, raised);

    let err = save_file_content(
        &connection,
        "/srv/project",
        "/srv/project/notes.md",
        &"a".repeat(raised + 1),
        &baseline,
        false,
    )
    .unwrap_err();
    assert!(err.contains("过大") && err.contains("2MB"), "{err}");
}

#[test]
fn remote_document_save_conflict_requires_explicit_force() {
    let connection = conn("a");
    let baseline = remote_baseline(&connection, b"original");
    assert!(!should_block_remote_save(
        &SftpBoundedFileRead::Complete(b"original".to_vec()),
        &baseline,
        false
    ));
    assert!(should_block_remote_save(
        &SftpBoundedFileRead::Complete(b"changed".to_vec()),
        &baseline,
        false
    ));
    assert!(should_block_remote_save(
        &SftpBoundedFileRead::TooLarge,
        &baseline,
        false
    ));
    assert!(!should_block_remote_save(
        &SftpBoundedFileRead::Complete(b"changed".to_vec()),
        &baseline,
        true
    ));
    assert!(should_block_remote_save(
        &SftpBoundedFileRead::TooLarge,
        &baseline,
        true
    ));
}

#[test]
fn remote_document_baseline_rejects_connection_and_path_changes() {
    let connection = conn("a");
    let baseline = remote_baseline(&connection, b"original");
    assert!(validate_remote_file_baseline_connection(&connection, &baseline).is_ok());
    assert!(
        validate_remote_file_baseline_path(&baseline, "/srv/project", "/srv/project/src/main.rs")
            .is_ok()
    );

    let mut changed_connection = connection.clone();
    changed_connection.host = "new-host".into();
    assert!(validate_remote_file_baseline_connection(&changed_connection, &baseline).is_err());
    assert!(
        validate_remote_file_baseline_path(&baseline, "/srv/other", "/srv/other/src/main.rs")
            .is_err()
    );
    assert!(
        validate_remote_file_baseline_path(&baseline, "/srv/project", "/srv/project/src/other.rs")
            .is_err()
    );
}

// --- POSIX 路径拼接 / 相对化 ---

#[test]
fn join_posix_handles_root_and_trailing_slash() {
    assert_eq!(join_posix("/", "home"), "/home");
    assert_eq!(join_posix("/home/u", "proj"), "/home/u/proj");
    assert_eq!(join_posix("/home/u/", "proj"), "/home/u/proj");
}

#[test]
fn posix_relative_computes_relative_paths() {
    assert_eq!(
        posix_relative("/home/u/proj", "/home/u/proj/src/main.rs").as_deref(),
        Some("src/main.rs")
    );
    assert_eq!(
        posix_relative("/home/u/proj", "/home/u/proj").as_deref(),
        Some("")
    );
    // 尾部斜杠不影响
    assert_eq!(
        posix_relative("/home/u/proj/", "/home/u/proj/a").as_deref(),
        Some("a")
    );
    // 根目录项目
    assert_eq!(
        posix_relative("/", "/etc/hosts").as_deref(),
        Some("etc/hosts")
    );
}

#[test]
fn posix_relative_rejects_sibling_prefix() {
    // `/home/u/proj2` 不在 `/home/u/proj` 之下,不能误判
    assert!(posix_relative("/home/u/proj", "/home/u/proj2/file").is_none());
    assert!(posix_relative("/home/u/proj", "/other/place").is_none());
}

#[test]
fn parent_posix_handles_root_and_trailing_slashes() {
    assert_eq!(parent_posix("/home/u/project"), Some("/home/u".into()));
    assert_eq!(parent_posix("/home/u/project/"), Some("/home/u".into()));
    assert_eq!(parent_posix("/home"), Some("/".into()));
    assert_eq!(parent_posix("/"), None);
    assert_eq!(parent_posix(""), None);
}

#[test]
fn keep_both_names_preserve_extensions_and_dotfiles() {
    assert_eq!(keep_both_name("notes.txt", 1), "notes copy.txt");
    assert_eq!(keep_both_name("notes.txt", 2), "notes copy 2.txt");
    assert_eq!(keep_both_name("archive.tar.gz", 1), "archive.tar copy.gz");
    assert_eq!(keep_both_name("folder", 1), "folder copy");
    assert_eq!(keep_both_name(".env", 1), ".env copy");
}

#[test]
fn remote_path_validation_rejects_escape_and_host_separator_names() {
    assert_eq!(
        normalize_absolute_posix("/work/src/./main").unwrap(),
        "/work/src/main"
    );
    assert!(normalize_absolute_posix("/work/../etc").is_err());
    assert!(!valid_remote_name("a/b"));
    assert!(!valid_remote_name("a\\b"));
    assert!(!valid_remote_name("C:evil.exe"));
    assert!(!valid_remote_name("file:stream"));
    assert!(!valid_remote_name(".."));
}

#[test]
fn local_download_targets_stay_inside_root() {
    let root = if cfg!(windows) {
        PathBuf::from(r"C:\downloads")
    } else {
        PathBuf::from("/downloads")
    };
    let outside = if cfg!(windows) {
        PathBuf::from(r"D:\outside")
    } else {
        PathBuf::from("/outside")
    };

    assert_eq!(
        checked_local_download_child(&root, &root, "safe.txt").unwrap(),
        root.join("safe.txt")
    );
    assert!(checked_local_download_child(&root, &root, "C:evil.exe").is_err());
    assert!(checked_local_download_child(&root, &root, "a\\b").is_err());
    assert!(checked_local_download_child(&root, &outside, "safe.txt").is_err());
    assert!(ensure_local_download_target(&root, &outside).is_err());
    assert!(download_conflicts(&root, &[PathBuf::from("/remote/C:evil.exe")]).is_err());
}

#[test]
fn delete_child_validation_allows_remote_backslashes_but_rejects_separators() {
    assert!(valid_sftp_child_name("a\\b"));
    assert!(!valid_sftp_child_name("a/b"));
    assert!(!valid_sftp_child_name("."));
    assert!(!valid_sftp_child_name(".."));
    assert!(!valid_sftp_child_name("a\0b"));
}

#[test]
fn delete_shell_command_quotes_parent_and_leaf() {
    assert_eq!(shell_quote_posix("a'b"), "'a'\\''b'");
    let command = remote_delete_command(
        "/srv/project/a'b",
        "/srv/project/.proof'file",
        "nonce'value",
    )
    .unwrap();
    assert!(command.contains("cd -P '/srv/project'"));
    assert!(command.contains("[ ! -L './a'\\''b' ]"));
    assert!(command.contains("[ \"$(cat -- './.proof'\\''file')\" = 'nonce'\\''value' ]"));
    assert!(command.contains("rm -f -- './.proof'\\''file'"));
    assert!(command.contains("rm -rf -- './a'\\''b'"));
    assert!(!command.contains("rm -rf -- '/srv/project"));
}

// --- ~ 展开 ---

#[test]
fn expand_tilde_expands_home_forms() {
    assert_eq!(expand_tilde("~", "/home/u"), "/home/u");
    assert_eq!(expand_tilde("", "/home/u"), "/home/u");
    assert_eq!(expand_tilde("  ~  ", "/home/u"), "/home/u");
    assert_eq!(expand_tilde("~/proj", "/home/u"), "/home/u/proj");
    assert_eq!(expand_tilde("~/a/b", "/home/u/"), "/home/u/a/b");
    assert_eq!(expand_tilde("~/", "/home/u"), "/home/u");
}

#[test]
fn expand_tilde_leaves_absolute_and_other_paths_alone() {
    assert_eq!(expand_tilde("/var/www", "/home/u"), "/var/www");
    // `~user` 形式不支持展开,原样交给 canonicalize 报错
    assert_eq!(expand_tilde("~other/x", "/home/u"), "~other/x");
    assert_eq!(expand_tilde("relative/dir", "/home/u"), "relative/dir");
}

// --- 粘贴落盘目录解析(issue #36) ---

#[test]
fn resolve_paste_dir_defaults_to_project_relative() {
    // 默认形态:相对项目根,图片落在项目内
    assert_eq!(
        resolve_paste_dir("/home/u/proj", "/home/u", ".mini-term/pasted").unwrap(),
        "/home/u/proj/.mini-term/pasted"
    );
    // 空配置回落到默认值,而不是把文件丢到项目根
    assert_eq!(
        resolve_paste_dir("/home/u/proj", "/home/u", "   ").unwrap(),
        "/home/u/proj/.mini-term/pasted"
    );
    // 项目根带尾斜杠不产生双斜杠
    assert_eq!(
        resolve_paste_dir("/home/u/proj/", "/home/u", "assets").unwrap(),
        "/home/u/proj/assets"
    );
}

#[test]
fn resolve_paste_dir_default_matches_config_default() {
    // 本模块的默认值常量与 mt-config 的那份必须同值,
    // 否则「设置里清空 → 落盘目录」两侧会漂。
    assert_eq!(
        DEFAULT_REMOTE_PASTE_DIR,
        mt_config::default_remote_paste_dir()
    );
}

#[test]
fn resolve_paste_dir_supports_absolute_and_tilde() {
    assert_eq!(
        resolve_paste_dir("/home/u/proj", "/home/u", "/tmp/mini-term").unwrap(),
        "/tmp/mini-term"
    );
    assert_eq!(
        resolve_paste_dir("/home/u/proj", "/home/u", "~/uploads").unwrap(),
        "/home/u/uploads"
    );
    assert_eq!(
        resolve_paste_dir("/home/u/proj", "/home/u", "~").unwrap(),
        "/home/u"
    );
    // 尾斜杠被归一,避免拼出 `//file`
    assert_eq!(
        resolve_paste_dir("/home/u/proj", "/home/u", "/tmp/x/").unwrap(),
        "/tmp/x"
    );
}

#[test]
fn resolve_paste_dir_rejects_parent_traversal() {
    // 这条路径会拼进 SFTP 写操作,`..` 逃逸必须挡在解析层
    assert!(resolve_paste_dir("/home/u/proj", "/home/u", "../outside").is_err());
    assert!(resolve_paste_dir("/home/u/proj", "/home/u", "a/../../b").is_err());
    assert!(resolve_paste_dir("/home/u/proj", "/home/u", "/tmp/../etc").is_err());
    assert!(resolve_paste_dir("/home/u/proj", "/home/u", "~/../root").is_err());
    // 反斜杠写法先归一再判,不能绕过
    assert!(resolve_paste_dir("/home/u/proj", "/home/u", r"..\outside").is_err());
}

#[test]
fn resolve_paste_dir_rejects_traversal_from_project_path_too() {
    // `..` 也可能来自 project_path(调用方传入,非用户在设置页填的那半)。
    // 判定放在归一之后就是为了一处覆盖两个来源 —— 返回值恒不含 `..`。
    assert!(resolve_paste_dir("/home/u/../etc", "/home/u", "assets").is_err());
    assert!(resolve_paste_dir("/home/u/proj/..", "/home/u", ".mini-term").is_err());
    // home 带 `..` 的 `~` 展开同样挡住
    assert!(resolve_paste_dir("/home/u/proj", "/home/../root", "~/x").is_err());
}

#[test]
fn resolve_paste_dir_normalizes_dot_segments_and_double_slash() {
    // `.` 段必须被吃掉:否则 `/proj/.` 会被下游当成「严格位于项目内」,
    // 而它其实就是项目根 —— 自忽略 .gitignore 会写到仓库根,忽略整个仓库。
    assert_eq!(
        resolve_paste_dir("/home/u/proj", "/home/u", ".").unwrap(),
        "/home/u/proj"
    );
    assert_eq!(
        resolve_paste_dir("/home/u/proj", "/home/u", "./assets").unwrap(),
        "/home/u/proj/assets"
    );
    assert_eq!(
        resolve_paste_dir("/home/u/proj", "/home/u", "a//b").unwrap(),
        "/home/u/proj/a/b"
    );
    // 点开头的目录名不是 `.` 段,不能被误删
    assert_eq!(
        resolve_paste_dir("/home/u/proj", "/home/u", ".mini-term").unwrap(),
        "/home/u/proj/.mini-term"
    );
}

#[test]
fn paste_dir_at_project_root_is_not_strictly_inside() {
    // 自忽略 .gitignore 的守卫条件:rel 非空才写。
    // 解析成项目根本身时 rel 为空 —— 绝不能在仓库根写下内容为 `*` 的 .gitignore。
    let dir = resolve_paste_dir("/home/u/proj", "/home/u", ".").unwrap();
    assert_eq!(posix_relative("/home/u/proj", &dir).as_deref(), Some(""));

    // 默认形态才是「严格位于项目内」,应当写
    let nested = resolve_paste_dir("/home/u/proj", "/home/u", ".mini-term/pasted").unwrap();
    assert_eq!(
        posix_relative("/home/u/proj", &nested).as_deref(),
        Some(".mini-term/pasted")
    );

    // 项目外的绝对路径不参与 .gitignore 逻辑
    let outside = resolve_paste_dir("/home/u/proj", "/home/u", "/tmp/mini-term").unwrap();
    assert!(posix_relative("/home/u/proj", &outside).is_none());
}

#[test]
fn resolve_paste_dir_normalizes_backslash_input() {
    // 用户顺手填了 Windows 风格分隔符,不该原样拼进远端路径
    assert_eq!(
        resolve_paste_dir("/home/u/proj", "/home/u", r".mini-term\pasted").unwrap(),
        "/home/u/proj/.mini-term/pasted"
    );
}

#[test]
fn resolve_paste_dir_rejects_relative_project_root() {
    // 相对目录 + 非绝对项目根 = 拼不出合法远端路径,明确报错而不是拼个怪路径
    assert!(resolve_paste_dir("proj", "/home/u", "assets").is_err());
    // 但绝对 dest_dir 不依赖项目根,仍应通过
    assert!(resolve_paste_dir("proj", "/home/u", "/tmp/x").is_ok());
}

// --- 粘贴文件名提取 ---

#[test]
fn paste_file_name_strips_both_separators() {
    assert_eq!(
        paste_file_name(r"C:\Users\u\AppData\Local\Temp\clip-123.png").unwrap(),
        "clip-123.png"
    );
    assert_eq!(paste_file_name("/tmp/paste-9.txt").unwrap(), "paste-9.txt");
    // 混合分隔符:不能让 `\` 残留进远端路径
    assert_eq!(
        paste_file_name(r"C:/Temp\clip-1.png").unwrap(),
        "clip-1.png"
    );
}

#[test]
fn paste_file_name_rejects_degenerate_input() {
    assert!(paste_file_name("").is_err());
    assert!(paste_file_name(r"C:\Temp\").is_err());
    assert!(paste_file_name("/tmp/.").is_err());
    assert!(paste_file_name("..").is_err());
}

// --- 时间戳兜底 ---

#[test]
fn unix_secs_to_iso_known_values() {
    assert_eq!(unix_secs_to_iso(0), "1970-01-01T00:00:00Z");
    assert_eq!(unix_secs_to_iso(86_399), "1970-01-01T23:59:59Z");
    assert_eq!(unix_secs_to_iso(86_400), "1970-01-02T00:00:00Z");
    // 2000-03-01(闰年 2 月 29 日之后)
    assert_eq!(unix_secs_to_iso(951_868_800), "2000-03-01T00:00:00Z");
    // 2026-07-05T12:34:56Z
    assert_eq!(unix_secs_to_iso(1_783_254_896), "2026-07-05T12:34:56Z");
}

// --- 增量读取的完整行切分 ---

#[test]
fn split_complete_lines_cuts_at_last_newline() {
    let bytes = b"{\"a\":1}\n{\"b\":2}\n{\"partial";
    let (consumed, complete) = split_complete_lines(bytes);
    assert_eq!(consumed, 16);
    assert_eq!(complete, b"{\"a\":1}\n{\"b\":2}\n");
}

#[test]
fn split_complete_lines_no_newline_consumes_nothing() {
    let (consumed, complete) = split_complete_lines(b"half a line");
    assert_eq!(consumed, 0);
    assert!(complete.is_empty());
}

#[test]
fn split_complete_lines_empty_input() {
    let (consumed, complete) = split_complete_lines(b"");
    assert_eq!(consumed, 0);
    assert!(complete.is_empty());
}

// --- codex 文件名匹配 ---

#[test]
fn codex_filename_matches_session_by_suffix() {
    let p = "/home/u/.codex/sessions/2026/07/05/rollout-2026-07-05T10-00-00-abc-123.jsonl";
    assert!(codex_filename_matches_session(p, "abc-123"));
    assert!(!codex_filename_matches_session(p, "def-456"));
    // 空 id 永不匹配(防 ends_with("") 恒真)
    assert!(!codex_filename_matches_session(p, ""));
    // 非 .jsonl 不匹配
    assert!(!codex_filename_matches_session(
        "/x/rollout-abc-123.txt",
        "abc-123"
    ));
}

// --- session_index 解析 ---

#[test]
fn parse_codex_thread_names_extracts_pairs() {
    let content = "\
{\"id\":\"s1\",\"thread_name\":\"重构池\"}\n\
not json\n\
{\"id\":\"s2\"}\n\
{\"id\":\"s3\",\"thread_name\":\"fix bug\"}\n";
    let map = parse_codex_thread_names(content);
    assert_eq!(map.len(), 2);
    assert_eq!(map.get("s1").map(String::as_str), Some("重构池"));
    assert_eq!(map.get("s3").map(String::as_str), Some("fix bug"));
}

// --- state 基本行为(不触网) ---

#[test]
fn remote_state_caches_are_isolated_per_key() {
    let st = RemoteSshState::new();
    remember_session_path(&st, "c1", "s1", "/p/a.jsonl");
    remember_session_path(&st, "c2", "s1", "/p/b.jsonl");
    assert_eq!(
        lock(&st.session_paths).get("c1|s1").map(String::as_str),
        Some("/p/a.jsonl")
    );
    assert_eq!(
        lock(&st.session_paths).get("c2|s1").map(String::as_str),
        Some("/p/b.jsonl")
    );
}

#[test]
fn invalidate_connection_clears_only_that_connections_caches() {
    let st = RemoteSshState::new();
    remember_session_path(&st, "c1", "s1", "/p/a.jsonl");
    remember_session_path(&st, "c2", "s1", "/p/b.jsonl");
    lock(&st.home_cache).insert("c1".into(), "/home/u1".into());
    lock(&st.home_cache).insert("c2".into(), "/home/u2".into());
    lock(&st.gitignore_cache).insert(
        "c1|/home/u1/proj".into(),
        Arc::new(TextGitignore::from_text("target/\n")),
    );
    lock(&st.gitignore_cache).insert(
        "c2|/home/u2/proj".into(),
        Arc::new(TextGitignore::from_text("target/\n")),
    );

    st.invalidate_connection("c1");

    // c1 的三张缓存全清。
    assert!(lock(&st.session_paths).get("c1|s1").is_none());
    assert!(lock(&st.home_cache).get("c1").is_none());
    assert!(lock(&st.gitignore_cache).get("c1|/home/u1/proj").is_none());
    // c2 一条都不许被误伤(前缀匹配必须带上分隔符)。
    assert_eq!(
        lock(&st.session_paths).get("c2|s1").map(String::as_str),
        Some("/p/b.jsonl")
    );
    assert_eq!(
        lock(&st.home_cache).get("c2").map(String::as_str),
        Some("/home/u2")
    );
    assert!(lock(&st.gitignore_cache).get("c2|/home/u2/proj").is_some());
    // 池没建过 → 不该为了 evict 现建一个运行时。
    assert!(lock(&st.runtime).is_none(), "不该为了 evict 现建运行时");
}

#[test]
fn shutdown_without_pool_is_noop() {
    // 从未用过远程能力时退出:池与运行时都没建,不该起运行时、更不该 panic。
    let st = RemoteSshState::new();
    st.shutdown_pool_blocking();
    assert!(lock(&st.runtime).is_none(), "不该为了关池现建运行时");
}

#[test]
fn upload_conflicts_include_existing_and_duplicate_batch_names_once() {
    let existing = HashSet::from(["existing.txt".to_string()]);
    let paths = vec![
        PathBuf::from("first/existing.txt"),
        PathBuf::from("first/new.txt"),
        PathBuf::from("second/new.txt"),
        PathBuf::from("third/new.txt"),
        PathBuf::from("second/existing.txt"),
    ];

    assert_eq!(
        collect_upload_conflicts(&existing, &paths),
        vec!["existing.txt".to_string(), "new.txt".to_string()]
    );
}

#[test]
fn session_id_guard_rejects_traversal_before_touching_network() {
    // 非法 id 必须在开 SFTP 之前就被挡下(否则 `../` 会拼进远端路径)。
    // 这条不触网:守卫在函数第一行。
    let c = conn("c1");
    let err = ai_session_content(&c, "claude", "../etc/passwd", "/p", 0).unwrap_err();
    assert_eq!(err, "非法会话 id");
    let err2 = ai_session_content(&c, "claude", "a/b", "/p", 0).unwrap_err();
    assert_eq!(err2, "非法会话 id");
    // 全量入口共用同一道守卫
    let err3 = ai_session_content_all(&c, "claude", "../etc/passwd", "/p").unwrap_err();
    assert_eq!(err3, "非法会话 id");
}

// --- 会话正文续读循环 ---

fn msg(text: &str) -> AiSessionMessage {
    AiSessionMessage {
        role: "user".into(),
        content: text.into(),
        timestamp: String::new(),
    }
}

#[test]
fn accumulate_session_content_concatenates_until_exhausted() {
    // 三段:每段推进偏移,最后一段偏移不再前进(EOF)→ 拼接全部消息
    let chunks = [
        (vec![msg("a"), msg("b")], 10u64),
        (vec![msg("c")], 20u64),
        (vec![], 20u64),
    ];
    let mut calls: Vec<u64> = Vec::new();
    let mut i = 0usize;
    let out = accumulate_session_content(|offset| {
        calls.push(offset);
        let (messages, next_offset) = chunks[i].clone();
        i += 1;
        Ok(RemoteSessionContent {
            messages,
            next_offset,
        })
    })
    .unwrap();

    assert_eq!(
        calls,
        vec![0, 10, 20],
        "每轮都应带上上次的 next_offset 续读"
    );
    let texts: Vec<&str> = out.iter().map(|m| m.content.as_str()).collect();
    assert_eq!(texts, vec!["a", "b", "c"]);
}

#[test]
fn accumulate_session_content_stops_when_offset_does_not_advance() {
    // consumed == 0(整段没有换行,单行 ≥ 8MB 的病态会话):next_offset 原地
    // 不动。必须**只调一次**就收尾,否则是死循环。
    let mut calls = 0usize;
    let out = accumulate_session_content(|offset| {
        calls += 1;
        assert!(calls < 5, "偏移不前进却仍在续读 —— 死循环");
        Ok(RemoteSessionContent {
            messages: vec![msg("partial")],
            next_offset: offset, // 一步没走
        })
    })
    .unwrap();

    assert_eq!(calls, 1, "偏移不前进应立即停");
    assert_eq!(out.len(), 1, "已解析到的内容要保留,不能连带丢掉");
}

// --- 远程 agy 会话扫描与正文解析(离线纯逻辑) ---

fn agy_conv(
    id: &str,
    workspaces: &[&str],
    updated_at: Option<&str>,
) -> mt_ai::sessions::AgyConversation {
    mt_ai::sessions::AgyConversation {
        id: id.into(),
        title: String::new(),
        preview: String::new(),
        workspaces: workspaces.iter().map(|s| s.to_string()).collect(),
        updated_at: updated_at.map(String::from),
        last_user_input_at: None,
        step_count: 2,
        parent_id: None,
        nesting_depth: 0,
    }
}

#[test]
fn remote_agy_transcript_path_uses_posix_and_guards_traversal() {
    assert_eq!(
        remote_agy_transcript_path("/home/u/.gemini/antigravity-cli", "conv-123").as_deref(),
        Some(
            "/home/u/.gemini/antigravity-cli/brain/conv-123/.system_generated/logs/transcript_full.jsonl"
        )
    );
    for bad in ["", "../etc/passwd", "a/b", r"a\b", "a b"] {
        assert!(
            remote_agy_transcript_path("/home/u/.gemini/antigravity-cli", bad).is_none(),
            "{bad:?} 应被拒绝"
        );
    }
}

#[test]
fn select_remote_agy_candidates_filters_orders_and_caps() {
    let old = agy_conv("old", &["/srv/app"], Some("2026-11-19T10:00:00.000Z"));
    let sub_dir = agy_conv(
        "sub-dir",
        &["/srv/app/backend"],
        Some("2026-11-19T12:00:00.000Z"),
    );
    let newest = agy_conv("newest", &["/srv/app/"], Some("2026-11-19T14:00:00.000Z"));
    let mut subagent = agy_conv("subagent", &["/srv/app"], Some("2026-11-19T15:00:00.000Z"));
    subagent.parent_id = Some("newest".into());
    let mut empty = agy_conv("empty", &["/srv/app"], Some("2026-11-19T16:00:00.000Z"));
    empty.step_count = 0;
    let other = agy_conv("other", &["/srv/app-2"], Some("2026-11-19T17:00:00.000Z"));

    let selected = select_remote_agy_candidates(
        vec![old, sub_dir, newest, subagent, empty, other],
        "/srv/app",
        2,
    );
    let ids: Vec<&str> = selected.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["newest", "sub-dir"]);
}

#[test]
fn parse_remote_session_lines_supports_agy_and_skips_non_dialogue() {
    let chunk = concat!(
        r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-19T13:54:00Z","content":"<USER_REQUEST>\nCheck logs\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nx\n</ADDITIONAL_METADATA>"}"#,
        "\n",
        r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-19T13:54:01Z","model":"gemini-3.8-flash-high","tool_calls":[{"name":"run_command","args":{"CommandLine":"ls"}}]}"#,
        "\n",
        r#"{"step_index":2,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"2026-11-19T13:54:02Z","content":"Created At: x\nCompleted At: x\nfile.txt"}"#,
        "\n",
        r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-19T13:54:03Z","content":"All green."}"#,
        "\n",
    );
    let msgs = parse_remote_session_lines("agy", chunk).unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0].role, "user");
    assert_eq!(msgs[0].content, "Check logs");
    assert_eq!(msgs[1].role, "assistant");
    assert_eq!(msgs[1].content, "All green.");

    // 分段续读集成:模拟半行切分后拼接两段
    let bytes = chunk.as_bytes();
    let split_at = bytes.len() / 2;
    let mut off = 0u64;
    let assembled = accumulate_session_content(|cursor| {
        assert_eq!(cursor, off);
        let start = cursor as usize;
        if start >= bytes.len() {
            return Ok(RemoteSessionContent {
                messages: vec![],
                next_offset: cursor,
            });
        }
        let end = if start == 0 { split_at } else { bytes.len() };
        let (consumed, complete) = split_complete_lines(&bytes[start..end]);
        off = cursor + consumed as u64;
        Ok(RemoteSessionContent {
            messages: parse_remote_session_lines("agy", &String::from_utf8_lossy(complete))?,
            next_offset: off,
        })
    })
    .unwrap();
    assert_eq!(assembled.len(), 2);
    assert_eq!(assembled[0].content, "Check logs");
    assert_eq!(assembled[1].content, "All green.");

    // 非法 id 在触网前拦截;远程删除对 agy 仍不支持
    let c = conn("c1");
    assert_eq!(
        ai_session_content(&c, "agy", "../evil", "/srv/app", 0).unwrap_err(),
        "非法会话 id"
    );
    assert_eq!(
        plan_remote_session_delete(&c, "agy", "conv-1", "/srv/app").unwrap_err(),
        mt_ai::sessions::SessionDeleteError::Unsupported
    );
}

#[test]
fn accumulate_session_content_caps_total_bytes() {
    // 每轮都「读满」一整块:撞到总量护栏就停,不会无限吃内存
    let mut calls = 0usize;
    let out = accumulate_session_content(|offset| {
        calls += 1;
        assert!(calls < 1000, "总量护栏没生效");
        Ok(RemoteSessionContent {
            messages: vec![msg("chunk")],
            next_offset: offset + CONTENT_CHUNK_MAX_BYTES as u64,
        })
    })
    .unwrap();

    let expected = (CONTENT_TOTAL_MAX_BYTES / CONTENT_CHUNK_MAX_BYTES as u64) as usize;
    assert_eq!(calls, expected, "读满 64 MB 即止");
    assert_eq!(out.len(), expected);
}

#[test]
fn accumulate_session_content_error_policy() {
    // 首段就失败 → 报错(用户看得到原因)
    let err = accumulate_session_content(|_| Err("boom".to_string())).unwrap_err();
    assert_eq!(err, "boom");

    // 后续段失败 → 按截断处理,保留已拿到的内容
    let mut calls = 0usize;
    let out = accumulate_session_content(|offset| {
        calls += 1;
        if calls == 1 {
            Ok(RemoteSessionContent {
                messages: vec![msg("first")],
                next_offset: offset + 8,
            })
        } else {
            Err("网络断了".to_string())
        }
    })
    .unwrap();
    assert_eq!(out.len(), 1);
}

#[test]
fn shared_runtime_handle_reuses_runtime_without_creating_pool() {
    let st = RemoteSshState::new();
    let h1 = st.runtime_handle().expect("共享 tokio 运行时应可用");
    let h2 = st
        .runtime_handle()
        .expect("重复取用共享 tokio 运行时应可用");
    assert_eq!(h1.id(), h2.id(), "多次取用应指向同一个进程级 tokio 运行时");
    assert!(
        lock(&st.pool).is_none(),
        "仅取共享运行时句柄不应顺带初始化 SshPool"
    );

    // 验证 time + net 两个驱动均就绪(满足 mt-relay::MobileRelayManager::with_runtime 前置)
    let bound_port = h1.block_on(async {
        tokio::time::sleep(Duration::from_millis(1)).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("net 驱动应已启用");
        listener.local_addr().expect("local_addr").port()
    });
    assert!(bound_port > 0);

    // 退出钩子只关池、不 drop 共享运行时,确保共享方在退出路径上不会撞已关闭运行时
    st.shutdown_pool_blocking();
    assert!(lock(&st.pool).is_none());
    let still_alive = h1.block_on(async { 42u32 });
    assert_eq!(still_alive, 42);
}

#[test]
fn run_on_shared_runtime_executes_and_aborts_on_drop() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Poll, Waker};

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    // 1. 正常完成:能在共享 tokio 运行时里执行 timer 与 IO
    let val = rt
        .block_on(run_on_shared_runtime(async {
            tokio::time::sleep(Duration::from_millis(1)).await;
            123u32
        }))
        .expect("共享运行时任务应正常完成");
    assert_eq!(val, 123);

    // 2. 外部 future 被 drop(例如关闭预览页/弹窗)时应立即 abort 底层任务
    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let dropped = Arc::new(AtomicBool::new(false));
    let dropped_task = dropped.clone();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    {
        let mut fut = Box::pin(run_on_shared_runtime(async move {
            let _guard = DropFlag(dropped_task);
            let _ = started_tx.send(());
            std::future::pending::<()>().await;
        }));
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        assert!(matches!(fut.as_mut().poll(&mut cx), Poll::Pending));
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("底层任务应在共享运行时上启动");
        // fut 离开作用域 -> AbortOnDrop::drop() -> abort 挂起中的任务
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !dropped.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        dropped.load(Ordering::SeqCst),
        "外层 future 被 drop 后底层共享运行时任务应被 abort 释放"
    );
}

/// 远程历史按扫描范围跳过停用的那几家;一家都不剩时 `scan_remote_sessions` 连 SFTP 都不开。
#[test]
fn remote_session_sources_follow_scan_scope() {
    use mt_ai::{AgentKind, ScanScope};
    assert_eq!(
        remote_sources_in(ScanScope::ALL).collect::<Vec<_>>(),
        [AgentKind::Claude, AgentKind::Codex, AgentKind::Agy]
    );
    let only_claude_agy = ScanScope::without([AgentKind::Codex, AgentKind::Grok]);
    assert_eq!(
        remote_sources_in(only_claude_agy).collect::<Vec<_>>(),
        [AgentKind::Claude, AgentKind::Agy]
    );
    let none = ScanScope::without([AgentKind::Claude, AgentKind::Codex, AgentKind::Agy]);
    assert_eq!(remote_sources_in(none).count(), 0);
}
