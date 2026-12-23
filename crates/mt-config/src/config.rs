//! `AppConfig` 的 schema、迁移与磁盘读写。
//!
//! 与 Tauri 版的差别只有两处出入口:路径不再来自 `AppHandle`(见 [`crate::paths`]),
//! 写盘令牌不再是 Tauri managed state 而是 [`ConfigStore`] 自己的字段。
//! **存量字段的序列化形状不动**；新增字段必须带 serde 缺省 —— 存量
//! `config.json` 必须原样读得进来。

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow};
use mt_secret::Vault;
use serde::{Deserialize, Serialize};

/// SSH 连接(`config.json` 的 `sshConnections` 数组元素)。
///
/// 收尾-1 批去重:迁移期这里是 `mt_core::SshConnection` 的逐字段复刻(那时
/// mt-core 还在 `src-tauri/` 下,新工作区反向依赖旧目录树会把整套 Tauri 依赖
/// 拖进来)。mt-core 物理移入 `crates/` 后复刻已删,改为**再导出 mt-core 的定义**。
///
/// **方向为什么是 mt-config → mt-core,而不是反过来**:两个方向都不成环
/// (mt-core 依赖表只有 serde/serde_json/dirs,mt-config 此前不依赖 mt-core),
/// 但 mt-core 是依赖图的**叶子**,被 miniterm-hook / mt-ssh-mcp / mt-ssh-cli
/// 三个独立小二进制与 mt-ssh 直接链接。若反过来让 mt-core `pub use`
/// mt-config 的定义,zip / sha2 / anyhow 整棵树会被拖进 hook 小二进制,而且
/// mt-core 的 `config_reader`(sidecar 自持的 config.json 读取器)会与
/// mt-config 的 `paths` / `ConfigStore` 在同一依赖树里重影。取代价小的那个。
///
/// 「config 是 sshConnections 的持久化归属方」这条决议本身不变:
/// - 名字仍是 `mt_config::SshConnection`,其他 crate 的引用一行不用改;
/// - `config.json` 仍由本 crate 读写;
/// - 钉住磁盘格式的 serde 形状回归测试
///   (`tests::ssh_connection_uses_camel_case_and_skips_none`)原样保留,
///   现在钉的直接是那份共享定义,护栏比原来更硬。
pub use mt_core::SshConnection;

// 注意：variant 顺序不可调换！untagged 按声明顺序尝试匹配
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ProjectTreeItem {
    ProjectId(String),
    Group(ProjectGroup),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectGroup {
    pub id: String,
    pub name: String,
    pub collapsed: bool,
    pub children: Vec<ProjectTreeItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OldProjectGroup {
    pub id: String,
    pub name: String,
    pub collapsed: bool,
    pub project_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    pub projects: Vec<ProjectConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_tree: Option<Vec<ProjectTreeItem>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_groups: Option<Vec<OldProjectGroup>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_ordering: Option<Vec<String>>,
    pub default_shell: String,
    pub available_shells: Vec<ShellConfig>,
    #[serde(default = "default_ui_font_size")]
    pub ui_font_size: f64,
    #[serde(default = "default_terminal_font_size")]
    pub terminal_font_size: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_font_family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_font_family: Option<String>,
    /// 终端中文字体(issue #91):排进回退表最前,主字体缺字时优先用它。
    /// 英文与列宽仍由 `terminal_font_family` 决定。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_cjk_font_family: Option<String>,
    #[serde(default)]
    pub terminal_ligatures: bool,
    /// 每个终端保留的回滚行数(scrollback)。
    ///
    /// 这个值原本是 WebView renderer 内存的大头:xterm 每行按 `Uint32Array(cols * 3)`
    /// 分配,即 cols × 12 字节,120 列约 1.5KB/行。原先硬编码 10 万行意味着
    /// 单个终端最高吃掉 150-250MB。默认降到 1 万行,需要更长历史的用户可自行调高。
    /// (GPUI 侧换 `alacritty_terminal` 的 grid 后单行开销另算,但语义与上限含义不变。)
    #[serde(default = "default_terminal_scrollback")]
    pub terminal_scrollback: u32,
    /// 全局终端环境变量(设置 → 环境变量):每个**本地**终端新建时都注入。
    /// 项目级 [`ProjectConfig::env_vars`] 里的同名变量优先;远程 pane 两者都不注入。
    /// 空 Vec 时序列化跳过,旧配置缺字段按空表读。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub terminal_env_vars: Vec<ProjectEnvVar>,
    // ─── 以下五个字段已搬进 `layout.db`(见 `mt-layout`)───────────────────
    //
    // **只读不写**:保留反序列化是为了给存量 `config.json` 做一次性迁移,
    // 顺带让「装了新版又降级回旧版」的用户仍能开起来(布局停在迁移那一刻,
    // 而不是整个丢失)。序列化一律 skip —— 磁盘归属已经换人,再写回去就成了
    // 两个来源互相打架。观察一个版本后连字段一起删。
    //
    // 运行期这些字段仍是 `AppStore` 手上的**内存缓存**:启动时由 layout.db 的值
    // 覆盖进来,各处 getter 照旧读它,只有落盘那一步改道。
    #[serde(default, skip_serializing)]
    pub layout_sizes: Option<Vec<f64>>,
    #[serde(default, skip_serializing)]
    pub middle_column_sizes: Option<Vec<f64>>,
    #[serde(default = "default_theme")]
    pub theme: String,
    // ⚠️ 曾经这里还有个 `skin`（内置皮肤 none/blueprint/fluent2）。GPUI 侧从来
    // 没有对应的色表，一律按 `none` 渲染，设置里那一栏也已整段移除，字段随之删掉。
    // 存量库/存量 `config.json` 里残留的 `skin` 键会被静默忽略（本结构不开
    // `deny_unknown_fields`），下一次落盘时由 `db.rs` 的 stale key 清理顺手删掉。
    /// 界面语言。取值 `"zh"` / `"en"`，与 TS 侧存进 localStorage 的那个字符串
    /// 一模一样（`mt_i18n::Locale` 的序列化约定就是这两个小写码），迁移期两套
    /// 可互读。`None` = 用户从未选过，由 mt-app 首启按系统语言探测。
    ///
    /// **存 String 而不是枚举**:与紧邻的 `theme` 同一取舍 —— 这个字段
    /// 手改坏了（比如填了 `"fr"`）不该让整份 `config.json` 反序列化失败，那会
    /// 连带把项目列表一起丢掉。合法性交给使用点的 `Locale::from_code` 判，
    /// 认不出就当没设过。Tauri 版的 `AppConfig` 没有这个字段，但它同样不开
    /// `deny_unknown_fields`，多出来的键会被静默忽略（见 `locale_是纯增量字段`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    #[serde(default = "default_terminal_follow_theme")]
    pub terminal_follow_theme: bool,
    #[serde(default = "default_ai_completion_popup")]
    pub ai_completion_popup: bool,
    #[serde(default = "default_ai_completion_taskbar_flash")]
    pub ai_completion_taskbar_flash: bool,
    #[serde(default = "default_true")]
    pub ai_completion_sound: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_completion_sound_path: Option<String>,
    #[serde(default)]
    pub editors: Vec<EditorConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_editor: Option<String>,
    /// 旧字段，仅用于反序列化迁移，序列化时跳过
    #[serde(default, skip_serializing)]
    pub vscode_path: Option<String>,
    #[serde(default = "default_git_changes_view_mode")]
    pub git_changes_view_mode: String,
    /// 提交详情与提交 diff 左栏的改动文件:`"tree"`(缺省,按目录分组)或 `"list"`。
    /// 两处共用这一个开关;与「更改」区的 `gitChangesViewMode` 各管各的。
    #[serde(default = "default_git_commit_files_view_mode")]
    pub git_commit_files_view_mode: String,
    #[serde(default = "default_true")]
    pub long_paste_to_file: bool,
    /// 长文本转存只在该 pane 处于 AI 会话(ai-idle / ai-working)时生效,普通 shell 里
    /// 粘原文。缺省开:转存本就是给 AI 工具用的(躲开超长粘贴与 bracketed paste 的坑),
    /// 往 bash / pwsh 里粘一段脚本却得到一条文件路径是误伤。关掉 = 所有终端都转存 ——
    /// WSL / 远程里 AI 状态可能认不出来,给这些用户留的退路。总开关
    /// [`Self::long_paste_to_file`] 关着时它不起作用。
    #[serde(default = "default_true")]
    pub long_paste_ai_only: bool,
    #[serde(default = "default_long_paste_line_threshold")]
    pub long_paste_line_threshold: u32,
    #[serde(default = "default_long_paste_char_threshold")]
    pub long_paste_char_threshold: u32,
    /// 远程项目粘贴落盘目录:剪贴板图片 / 长文本转存的临时文件经 SFTP 上传到这里，
    /// 粘进终端的是远端路径（本地路径远端 agent 读不到）。
    /// 相对路径 = 相对项目根（默认落项目内，agent 无需额外授权即可读）；
    /// 也可填远端绝对路径（`/tmp/mini-term`）或 `~/xxx`。含 `..` 的写法会被拒绝。
    #[serde(default = "default_remote_paste_dir")]
    pub remote_paste_dir: String,
    /// 文件管理器下载到本机时的目标目录。
    ///
    /// `None` = 跟随系统下载目录（系统 API 不可用时回落到 `$HOME/Downloads`）；
    /// `Some` = 用户在设置页显式选择的本地目录。增量字段必须允许旧配置缺省。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_dir: Option<String>,
    // NOTE: 曾有 projects_visible / sessions_visible / files_visible / git_visible
    // 四个面板显隐开关，界面上没有任何入口消费（已被 middle_column_visible 与右侧
    // 抽屉取代），随 UI 改版一并删除。旧 config.json 里残留的这些键会被 serde 忽略。
    /// 已搬进 `layout.db`,只读不写(理由见 [`AppConfig::layout_sizes`] 上方那段)。
    #[serde(default = "default_true", skip_serializing)]
    pub middle_column_visible: bool,
    /// 已搬进 `layout.db`,只读不写。
    #[serde(default, skip_serializing)]
    pub right_drawer_width: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_active_project_id: Option<String>,
    #[serde(default)]
    pub hook_enabled: bool,
    /// 「检测到 AI 会话,注册 Hook 状态更准」那条一次性提示已经给过(或用户本来就注册过
    /// 某一家的 hook,视为已知晓)。**只会从 false 变 true**:一辈子提示一次,库里没这个键的
    /// 老用户按没提示过算 —— 老用户多半也没注册过 hook,正是该提示的人。
    #[serde(default)]
    pub hook_hint_shown: bool,
    /// 「发现新版本」弹窗里点了「忽略此版本」的那个版本号(原样存 tag,如 `v1.13.33`)。
    /// 启动自检查到的最新版**恰好是它**时不亮边条的更新按钮,出现更新的版本照常亮;
    /// 设置 →「关于」的手动检查不受它影响,并在那里给「不再忽略」的出口。
    /// `None` = 没忽略过任何版本(不写进库)。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignored_update_version: Option<String>,
    /// 是否在检查更新与启动自检中包含预览版(如 `v1.14.22-pre`,设置 →「关于」)。
    ///
    /// - `None`(缺省,不写进库):跟随当前运行版本 —— 正式版只看正式版,预览版同时看
    ///   预览版与转正正式版(与引入本开关前的行为完全一致);
    /// - `Some(true)`:显式接收预览版更新(正式版可借此在应用内升级到预览版);
    /// - `Some(false)`:仅接收正式版更新(预览版用户关掉后不再提醒新预览版,等待转正正式版)。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_prerelease_updates: Option<bool>,
    /// 按需扩展的下载地址模板(设置 →「扩展」),含 `{tag}` 与 `{asset}` 两个占位符,如 GitHub
    /// 代理或内网镜像。`None` = 默认的 GitHub release 地址(`mt-app::extensions` 里那一份,
    /// 不写进库);下载回来的东西一律按随包清单校验,镜像不可信也无妨。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extensions_download_url: Option<String>,
    /// 「智能 Ctrl+C / Ctrl+V」。**默认开**(2026-09-11 起,此前默认关):库里没这个
    /// 键的新装用户直接开;存量用户库里存的是显式的 `false`,不动 —— 分不清是
    /// 用户关的还是旧默认值,宁可少开一个也别把人家关掉的又打开。
    #[serde(default = "default_true")]
    pub smart_copy_paste: bool,
    /// 允许终端内程序经 OSC 52（含 tmux / screen DCS 透传）写入本机剪贴板。默认开启。
    #[serde(default = "default_true")]
    pub osc52_write: bool,
    /// 允许终端内程序经 OSC 52 主动读取本机剪贴板。安全起见默认关闭，需用户显式开启。
    #[serde(default)]
    pub osc52_read: bool,
    /// 拖选按住不动自动复制的静止时长(秒)。`None` = UI 层默认 1s。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection_auto_copy_secs: Option<f64>,
    /// 状态栏(系统托盘 / 菜单栏)项目状态灯总开关。`None` = UI 层默认开启。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tray_status_enabled: Option<bool>,
    /// 托盘右键菜单最多显示的活跃项目数。`None` = UI 层默认 5。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tray_max_projects: Option<u32>,
    /// 左键点状态栏图标时是否顺带定位到「下一个该处理」的会话。
    /// `None` = UI 层默认开启;关掉则只唤起窗口，不改变当前视图。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tray_click_focus: Option<bool>,
    /// 终端区换场动画总开关（切 tab/切面板/最大化/拆分）。`None` = UI 层默认开启。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_animations: Option<bool>,
    /// 页签标题是否跟随 shell 通过 OSC 0/2 设置的窗口标题（Windows Terminal 的做法）。
    /// `None` = UI 层默认开启。开着时页签显示「主段 · 副段」，副段取终端自报的标题
    /// （oh-my-posh 之类会把当前目录写进去，两个同名 pwsh 页签因此能分辨）；
    /// 关掉只是不显示副段，标题本身照常收着，重新打开立刻就有。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_title_follows_shell: Option<bool>,
    /// 关闭终端 / 整个区域 / 面板前要不要弹确认框(AI 对话那一档也归它,issue #90)。
    /// **默认开**:`Default` 与「库里没这个键」两条路都是 true,老用户升级后行为不变。
    /// 关窗与移除项目的确认语义不同(一次毁掉的东西更多),不归这个开关管。
    #[serde(default = "default_true")]
    pub confirm_terminal_close: bool,
    /// 启动恢复布局后是否自动续接上次的 AI 会话（往 pane 写 resume 命令）。
    /// `None` = UI 层默认开启（保持旧行为）。关掉只是不写命令，会话身份仍随布局
    /// 持久化，重新打开开关后下次启动照样能续上。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_auto_resume: Option<bool>,
    /// 窗口在前台时终端的重绘帧率。`None` = UI 层默认 30;越界值由 UI 层钳回
    /// 合法区间(手改坏值不许拖垮整份 config)。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_fps_foreground: Option<u32>,
    /// 窗口失焦但仍看得见时终端的重绘帧率。`None` = UI 层默认 5。
    /// 最小化不归它管 —— 那时一帧都不画。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_fps_background: Option<u32>,
    /// Markdown 预览左侧的目录栏开着没有(文件页工具栏「目录」按钮切换,所有
    /// 页签共用一份)。`None` = UI 层默认开启;标题不足两条的文档本来就不出目录。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub md_outline_visible: Option<bool>,
    /// HTML / Markdown 文件页能打开的最大尺寸(MB,设置 →「外部编辑器」→「文件预览」)。
    /// 只管这两类(它们的预览要整份读进来);其它文件仍是 `mt_project::fs::MAX_FILE_VIEW_SIZE`
    /// 的固定 1 MB。`None` = [`DEFAULT_PREVIEW_FILE_MAX_MB`];手改坏的值由
    /// [`AppConfig::preview_file_max_bytes`] 钳回合法区间,不让整份 config 反序列化失败。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_file_max_mb: Option<u32>,
    #[serde(default)]
    pub ssh_connections: Vec<SshConnection>,
    /// 显式创建的 SSH 分组名（允许空分组存在）。连接上的 group 字段仍是归属的
    /// 单一来源，此列表只补充「还没有连接的分组」；空 Vec 时序列化跳过。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ssh_groups: Vec<String>,
    /// 终端右键「SSH 连接」快速连接面板里**折叠着**的分组(未分组那一桶记空串)。
    /// 与 SSH 管理面板的折叠态互不相干(那边每次打开都全展开);空 Vec 时序列化跳过。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ssh_menu_collapsed_groups: Vec<String>,
    /// 移动端中转配置(docs/adr/0001)。None = 未启用;序列化时省略保持文件干净。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mobile_relay: Option<MobileRelayConfig>,
    /// 激活的外置主题包 id（themes/ 下目录名）。None = 内置外观模式;
    /// 激活时 `theme` 保持不动，退出自定义主题可无损回落。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_theme_id: Option<String>,
    /// AI 历史面板的会话列表视图。None = 默认平铺（"flat" | "tree"）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_list_view: Option<String>,
    /// 会话分支自记账边（mini-term 自己发起的 fork 当场记下 child→parent）。
    /// 磁盘扫描（scan_session_lineage）是权威来源，这里只兜「会话文件尚未落盘
    /// 的窗口期」与无磁盘指针的场景；合并时按 child id 去重、磁盘优先。
    /// 缺字段会被保存路径的强类型反序列化静默丢弃，default 必须齐。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub session_lineage: Vec<SavedLineageEdge>,
    /// 停用了会话扫描的 AI CLI(agent key,如 `"codex"`;设置 →「会话记录」)。历史面板、
    /// 分支树、用量统计、手机端会话列表不再读它们的会话记录;状态灯、hook、续接不受影响
    /// (口径见 `mt_ai::scan_scope`)。记**停用**名单:以后新接的 agent 默认在扫描范围内,
    /// 认不出的条目原样留着(新版本写的名字)。空表不写进库。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub session_scan_disabled: Vec<String>,
    // === 用量面板偏好 ===
    //
    // 旧版存 localStorage 六个键（`UsageStatsModal.tsx:15-20`）；GPUI 壳里没有
    // localStorage，配置文件是唯一的持久层（与 `locale` 同一条理由）。
    //
    // **全部 Option/宽松类型**:手改坏值不许拖垮整份 config 连带丢掉项目列表。
    // 读取端一律过白名单/正则，认不出就回默认（**不写回、不报错**，与旧版
    // `loadPref` 同）。`skip_serializing_if` 保旧格式互读。
    /// `"all" | "claude" | "codex" | "grok" | "agy"`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_scope: Option<String>,
    /// `"today" | "days7" | "days30" | "month" | "months3" | "months6" | "custom"`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_range: Option<String>,
    /// 单项目 scope 的**原始路径**;None = 整机。项目被移除时渲染期回落整机，
    /// 不在读盘时一次性判定（面板开着时项目也可能被删）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_project: Option<String>,
    /// 自动刷新间隔(秒);0 = 关。合法档位 0/5/10/30/60。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_auto_refresh: Option<u32>,
    /// custom range 起点 `"YYYY-MM-DD HH:MM:SS"`(本地时间)。存量值只有
    /// `"YYYY-MM-DD"`,面板读盘照收;旧版本读到带时刻的值认不出,回落缺省窗口。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_custom_from: Option<String>,
    /// custom range 截止(含这一整秒)`"YYYY-MM-DD HH:MM:SS"`,形态同上。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_custom_to: Option<String>,
    /// 用量面板「请求日志」表格的可见列 key 列表。`None` = 使用默认列集；
    /// 读取端过白名单，认不出的值忽略、空集回落默认（不写回、不报错）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_log_columns: Option<Vec<String>>,
    /// 命令库(issue #81):全局一份常用命令,终端控制条的「命令」浮层按分组列出,
    /// 点一下写进当前焦点终端并回车。**不按项目 / 连接绑定** —— 一条部署命令在
    /// 哪台机器上都是同一句。空库序列化跳过,旧配置缺字段按空库读。
    #[serde(default, skip_serializing_if = "CommandLibrary::is_empty")]
    pub command_library: CommandLibrary,
    /// 远程通知(issue #87):AI 任务完成 / 停下来等你处理时,经 Bark / Telegram /
    /// 通用 Webhook 推到手机。与本地三个通道(弹框 / 闪烁 / 提示音)各管各的;
    /// 全缺省(总开关关、三个渠道都没配)时序列化跳过。
    #[serde(default, skip_serializing_if = "RemoteNotifyConfig::is_default")]
    pub remote_notify: RemoteNotifyConfig,
    /// 用户改过的快捷键(设置 →「快捷键」页):键 = mt-app 键位表(`hotkeys::HOTKEYS`)里的
    /// id,值 = gpui 键位串(如 `ctrl-alt-t`),**空串 = 解绑**。只存与默认不同的项,空表
    /// 序列化跳过 —— 库里没这个键的老用户读出来是空表,键位与没有这项功能时完全一样。
    ///
    /// 这里不校验:id 认不认得、键位串合不合法由 mt-app 在**使用时**判
    /// (`hotkeys::Overrides::parse`,认不出的丢弃并记日志)。认不出的条目**原样留在表里**、
    /// 不回写删掉 —— 与 `config.db` 的前向兼容同一口径:新版本加的快捷键 id,旧版本读到
    /// 不认识,不能顺手抹掉。跨平台不换算:存的就是这台机器上绑的键位串。
    /// 用户手动从项目列表移除过的 worktree 路径键（`local:<windows_eq_key>` /
    /// `ssh:<conn_id>:<posix_path>`）。自动发现新增 worktree 时跳过这些路径，避免
    /// 用户主动移除的项目反复复活；对应 worktree 从磁盘消失或手动重新添加时自动清理。
    /// 空 Vec 时序列化跳过，保持旧版配置兼容。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dismissed_worktrees: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub hotkey_overrides: BTreeMap<String, String>,
    /// 原生 GUI 聊天界面正文基准字号（px，合法区间 12–28；`None` = 默认 13px）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_font_size: Option<u32>,
    /// 原生 GUI 聊天界面内容列宽度档位：`"comfortable"`（736px，默认）| `"wide"`（960px）| `"full"`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_content_width: Option<String>,
    /// 运行中按 Enter 的默认发送语义：`None` / `Some(true)` = Enter 排队、Ctrl+Enter 插话；
    /// `Some(false)` = Enter 插话、Ctrl+Enter 排队。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_enter_to_queue: Option<bool>,
    /// 聊天界面代码字号（px，10–24；`None` = 默认 12px）。代码块、行内代码、命令与工具输出。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_code_font_size: Option<u32>,
    /// 聊天正文散文的行高系数（1.2–2.2；`None` = 默认 1.5）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_line_height: Option<f64>,
    /// 聊天文字对比度（50–150；`None` = 默认 100，正文 = 前景 88%）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_contrast: Option<u32>,
    /// 聊天界面字体（CSS font-family 串，取首项；`None` = 跟随界面字体）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_font_family: Option<String>,
    /// 往上翻着时发送消息是否跳到最新并跟随回复（`None` = 开）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_scroll_to_latest_on_send: Option<bool>,
    /// 回到聊天时是否在离开期间新到的内容上方画「新消息」分隔线（`None` = 开）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_mark_new_messages: Option<bool>,
    /// 原生 GUI 聊天回合尾是否显示「本回合改动的文件」汇总卡（orca `nativeChatTurnDiffSummary`）：
    /// `None` / `Some(true)` = 显示；`Some(false)` = 卡头「隐藏」点过，设置页可恢复。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_show_turn_diffs: Option<bool>,
    /// 原生 GUI 聊天回合结束后是否请 agent 猜下一句、显示成空输入框的占位（orca
    /// `nativeChatPromptSuggestions`，Tab 接受）：`None` / `Some(true)` = 开。每条建议是一次模型请求。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_prompt_suggestions: Option<bool>,
    /// 项目列表是否隐藏非工作项目（仅展示与顶部下拉列表同口径的工作中项目及已固定项目）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hide_non_working_projects: bool,
}

/// 远程通知配置(`remoteNotify`)。
///
/// **每个渠道各带启用位**:总开关打开后按渠道多选,未勾选的渠道配置照样留着,
/// 下次勾上不必重填。三处凭据(Bark 设备 key / Telegram bot token / Webhook URL)
/// 在库里**一律是 [`mt_secret`] 信封**,与 SSH 密码、中转桌面密钥同一套(见
/// [`ConfigStore`] 的「密码封存」段):泄露出去的 bot token 能冒充机器人,
/// Webhook URL 里常带着 token(Server酱的 sendkey、企业微信机器人的 key)。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteNotifyConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub bark: BarkChannel,
    #[serde(default)]
    pub telegram: TelegramChannel,
    #[serde(default)]
    pub webhook: WebhookChannel,
}

impl RemoteNotifyConfig {
    /// 与缺省值逐字段相等(`skip_serializing_if` 用)。
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// 真会往外推:总开关开着且至少勾了一个渠道。
    pub fn is_active(&self) -> bool {
        self.enabled && (self.bark.enabled || self.telegram.enabled || self.webhook.enabled)
    }
}

/// Bark(iOS 推送 App)。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BarkChannel {
    #[serde(default)]
    pub enabled: bool,
    /// 服务器地址;空串 = 官方 `https://api.day.app`(自建 bark-server 时填)。
    #[serde(default)]
    pub server: String,
    /// 设备 key(信封)。
    #[serde(default)]
    pub device_key: String,
}

/// Telegram 机器人。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TelegramChannel {
    #[serde(default)]
    pub enabled: bool,
    /// bot token(信封)。
    #[serde(default)]
    pub bot_token: String,
    /// 收消息的 chat id(私聊是数字,频道可以是 `@name`)。不是凭据,不封存。
    #[serde(default)]
    pub chat_id: String,
    /// Bot API 地址;空串 = 官方 `https://api.telegram.org`(走反代时填)。
    #[serde(default)]
    pub api_base: String,
}

/// 通用 Webhook:POST 一段 JSON 到任意地址(ntfy / Server酱 / 企业微信 / 飞书 /
/// 钉钉机器人 / Gotify / Discord 等都能接)。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WebhookChannel {
    #[serde(default)]
    pub enabled: bool,
    /// 目标地址(信封 —— 常带 token)。
    #[serde(default)]
    pub url: String,
    /// 请求体模板(JSON,`{{title}}` 这类占位符);空串 = 发默认 JSON。不封存。
    #[serde(default)]
    pub body: String,
}

/// 命令库里的一条(`commandLibrary.commands[]`)。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SavedCommand {
    pub id: String,
    /// 展示名(浮层里的标题行)。
    pub name: String,
    /// 原样写进终端的那一句;运行时由调用方补回车。
    pub command: String,
    /// 分组名;`None` / 空 = 未分组。与 SSH 连接的 `group` 同一口径:
    /// **组名即键**,不另设分组 id —— 改名 = 逐条改字段,由 store 层保证一致。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

/// 命令库整体。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CommandLibrary {
    #[serde(default)]
    pub commands: Vec<SavedCommand>,
    /// 显式创建的分组名(允许空分组存在)。命令上的 `group` 字段仍是归属的
    /// 单一来源,这里只补充「还没有命令的分组」—— 与 `sshGroups` 同一套语义。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<String>,
}

impl CommandLibrary {
    /// 一条命令、一个空分组都没有。`skip_serializing_if` 用它保持文件干净。
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty() && self.groups.is_empty()
    }
}

/// 自记账的会话分支边（与 `mt-ai` 侧 `LineageEdge` 同构，独立定义避免
/// config 序列化面依赖扫描模块的输出类型）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedLineageEdge {
    pub agent: String,
    pub session_id: String,
    pub parent_session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_point_uuid: Option<String>,
}

/// 移动端中转体系的持久化配置。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileRelayConfig {
    /// 中转服务器地址(如 wss://relay.example.com);空字符串 = 未配置、不建连。
    #[serde(default)]
    pub relay_url: String,
    /// 桌面端接入密钥:必须与中转的 `MT_RELAY_DESKTOP_KEY` 一致,握手时携带。
    /// 空字符串 = 未填,中转一律拒绝(fail-closed,见 ADR 0002)。
    ///
    /// 非空时在库、备份、存档里**一律是 [`mt_secret`] 信封**(与 SSH 密码同一套,
    /// 见 [`ConfigStore`] 的「密码封存」段):泄露出去的明文能向中转申请配对码、
    /// 顶掉用户的手机并往 PTY 写命令。明文只在 mt-app 边界解开后交给 mt-relay。
    #[serde(default)]
    pub desktop_key: String,
    /// 本机在中转服务器上的稳定唯一标识(32 位十六进制随机串)。
    /// 单台中转接入多台桌面端时靠此字段隔离各自的房间与手机配对凭证(issue #106);
    /// 空串表示尚未生成,会在首次配置或建连时自动补齐并落盘。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub desktop_id: String,
    /// 本机在移动端展示的设备名称(如「家里台式机」「公司 Mac」)。
    /// 空串 = 未自定义,建连时自动使用本机主机名。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub desktop_name: String,
    /// AI 启动器列表:移动端能发起哪些 agent 由此决定。
    /// 命令与 shell 只存在于桌面端配置里,移动端只见 id 与展示名。
    /// 旧配置缺该字段时填充预置两条(Claude / Codex),开箱即用。
    #[serde(default = "default_launchers")]
    pub launchers: Vec<AiLauncher>,
}

impl Default for MobileRelayConfig {
    fn default() -> Self {
        Self {
            relay_url: String::new(),
            desktop_key: String::new(),
            desktop_id: String::new(),
            desktop_name: String::new(),
            launchers: default_launchers(),
        }
    }
}

/// 一条具名的"怎么起一个 AI 会话"。
///
/// 启动流程是:按 `shell` 建 pane(缺省用 `default_shell`)→ 把 `command` 连同回车
/// 写入 PTY。AI 会话身份靠输入检测建立,所以命令必须走"敲进 shell"这条路。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AiLauncher {
    pub id: String,
    /// 展示名(移动端弹层里看到的就是它)
    pub name: String,
    /// 引用 `available_shells` 里的条目名;None / 空 = 用 `default_shell`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    pub command: String,
}

/// 预置启动器:零配置直接可用。
fn default_launchers() -> Vec<AiLauncher> {
    vec![
        AiLauncher {
            id: "claude".into(),
            name: "Claude".into(),
            shell: None,
            command: "claude".into(),
        },
        AiLauncher {
            id: "codex".into(),
            name: "Codex".into(),
            shell: None,
            command: "codex".into(),
        },
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedPane {
    pub shell_name: String,
    /// 工作目录覆盖(worktree 终端):有值则替代项目根作为 PTY cwd
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// 退出时该 pane 正在跑的 AI 会话(hook 上报的精确身份)。
    /// 重启恢复布局后据此写入 `claude --resume` / `codex resume` 续接会话。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_session: Option<SavedAiSession>,
    /// 非终端 GUI Agent Session 的稳定 ID（关联 `agent_sessions.db`）。
    /// 旧版不认识该字段会静默忽略；存在时恢复为冷态 GUI 会话 tab，不启动 PTY。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_session_id: Option<String>,
}

/// SavedPane 里持久化的 AI 会话身份。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedAiSession {
    /// 来源 agent(claude-code / codex),缺省按 Claude 处理
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// 会话的启动目录。`claude --resume` 只认「启动目录」对应的会话桶,起于子
    /// 目录的会话在项目根恢复会报 No conversation found。缺这个字段时 serde 会
    /// 静默丢弃写进 savedLayout 的 cwd,hook 第一手上报的启动目录与
    /// 反查结果都存不下来,每次重启只能重查一遍。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "type")]
pub enum SavedSplitNode {
    Leaf {
        /// 旧格式（单个 pane），仅用于反序列化兼容，序列化时跳过
        #[serde(default, skip_serializing)]
        pane: Option<SavedPane>,
        /// 新格式（pane 数组），当前始终使用此字段
        #[serde(default)]
        panes: Vec<SavedPane>,
        /// 叶子里退出前激活的那个 pane 的下标（重启后还原最后用的页签）。缺省 / 越界 = 第一个；
        /// 旧版不认识这个键，读时忽略。
        #[serde(
            default,
            rename = "activePaneIndex",
            skip_serializing_if = "Option::is_none"
        )]
        active_pane_index: Option<usize>,
    },
    Split {
        direction: String,
        children: Vec<SavedSplitNode>,
        sizes: Vec<f64>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedTab {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_title: Option<String>,
    pub split_layout: SavedSplitNode,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedProjectLayout {
    pub tabs: Vec<SavedTab>,
    pub active_tab_index: usize,
}

/// 项目级环境变量。注入到该项目新建终端 PTY 的子进程,与 portable-pty 默认继承的
/// 父进程 env 合并(同名 key 覆盖)。已开终端不受影响。
///
/// 全局那一份([`AppConfig::terminal_env_vars`])用的也是这个形状。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectEnvVar {
    pub key: String,
    pub value: String,
    /// 取消勾选时 value 保留但不注入;允许用户临时禁用某变量而无需删行重输。
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// Persisted helper consent, bound to a project rather than shared by SSH hosts.
/// Credentials are not copied here; changing them through AppStore revokes consent.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteGitPermission {
    project_id: String,
    connection_id: String,
    host: String,
    port: u16,
    user: String,
    identity_file: Option<String>,
    root: String,
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

/// 一个项目(`projects[]` 的元素)。
///
/// `Default` 是「刚添加的本地项目」:没有描述、没关联 SSH、不挂父项目、类型自动探测,
/// 与此前各处全字段字面量的取值一致。新建走 [`ProjectConfig::new`],远程项目 /
/// 子项目在返回值上改对应字段。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectConfig {
    pub id: String,
    pub name: String,
    pub path: String,
    /// 需求描述,显示在项目名后的灰色小字。`None` = 不显示。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// 分屏树。**已搬进 `layout.db`,只读不写** —— 保留反序列化供一次性迁移
    /// (理由见 [`AppConfig::layout_sizes`] 上方那段)。运行期仍作为内存缓存,
    /// 由 `AppStore` 在启动时用 layout.db 的值填进来。
    #[serde(default, skip_serializing)]
    pub saved_layout: Option<SavedProjectLayout>,
    #[serde(default)]
    pub expanded_dirs: Vec<String>,
    /// 是否已为该项目启用 SSH 工具（字段名保留 MCP 以兼容存量配置）。
    #[serde(default)]
    pub ssh_mcp_enabled: bool,
    /// CLI/daemon 项目能力令牌。随机生成并写入项目 SKILL.md，用于不可伪造地
    /// 解析该项目的 SSH 连接范围；旧配置缺失时在下次保存「关联 SSH」时迁移。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_cli_token: Option<String>,
    /// 该项目的 agent 可访问的 SSH 连接 id 列表（「关联 SSH」设定的范围）。
    /// `None` = 未设置 → 默认全部连接可见。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_connection_ids: Option<Vec<String>>,
    /// 「关联 SSH」里**整组**勾选的分组名(已 trim)。组内连接 —— 含之后才加进组的 ——
    /// 都在该项目的范围里,与 `ssh_connection_ids` 取并集;只在后者为 `Some` 时有意义
    /// (`None` 本来就是全部可见)。
    ///
    /// sidecar 不认这个字段:写 `config.json` 投影时经
    /// [`ProjectConfig::effective_ssh_connection_ids`] 展开成连接 id 并进
    /// `sshConnectionIds`,投影形状一字不变,三个 sidecar 不用跟着改。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ssh_connection_groups: Vec<String>,
    /// 项目级环境变量列表,新建终端时注入。空 Vec 时序列化跳过保持文件干净。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_vars: Vec<ProjectEnvVar>,
    /// WSL 会话来源发行版名(「WSL 关联项目」的声明)。`None` = 未启用。
    /// WSL 根项目(UNC 路径)不落此配置,distro 从路径自动推导。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wsl_sessions_distro: Option<String>,
    /// SSH 远程项目(task 07-05):有值即远程项目,指向 `sshConnections` 里
    /// 一条连接的 id;此时 `path` 存**远程 POSIX 绝对路径**(如 `/home/u/proj`)。
    /// 引用为单一来源、不内嵌连接快照——连接被删除时项目进入「断链」错误态。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_connection_id: Option<String>,
    /// Explicit consent for this project and its exact remote execution target.
    /// A missing or mismatched grant never authorizes helper deployment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_git_permission: Option<RemoteGitPermission>,
    /// 子项目(worktree「设为项目」):有值 = 挂在该项目 id 下渲染,不在 projectTree 里
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_project_id: Option<String>,
    /// 项目类型徽标覆盖:`None` = 自动探测,"none" = 不显示,其余为技术栈 key。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind_override: Option<String>,
    /// 是否在项目列表中固定（开启「隐藏非工作的项目」时仍始终展示）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    /// 本版本不认识的字段(多半是更新的版本写的),原样带着往返 —— 旧版本存一次
    /// 配置不该把新版本的项目字段抹掉(口径见 [`crate::db`] 的「前向兼容」段)。
    ///
    /// 只由反序列化填充:已知字段(含只读不写的 `savedLayout`)先被各自的字段吃掉,
    /// 落不进这里。**不许手工往里塞已知字段名** —— flatten 序列化时会与真字段
    /// 重复成两个同名键。SSH 投影只取四个已知字段(整组关联展开进
    /// `sshConnectionIds`),不带它。
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl ProjectConfig {
    /// 新建一个项目:只给 id / 名字 / 路径,其余取 [`Default`]。
    pub fn new(id: impl Into<String>, name: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            path: path.into(),
            ..Default::default()
        }
    }
    /// Whether saved consent still matches this project's current target.
    pub fn remote_git_enabled(&self, connection: &SshConnection) -> bool {
        self.remote_git_permission.as_ref().is_some_and(|grant| {
            grant.project_id == self.id
                && self.ssh_connection_id.as_deref() == Some(connection.id.as_str())
                && grant.connection_id == connection.id
                && grant.host == connection.host
                && grant.port == connection.port
                && grant.user == connection.user
                && grant.identity_file == connection.identity_file
                && grant.root == self.path
        })
    }

    /// Record or revoke consent. New worktree projects use `new`, never this grant.
    pub fn set_remote_git_enabled(&mut self, connection: Option<&SshConnection>, enabled: bool) {
        if enabled && connection.is_some_and(|connection| self.remote_git_enabled(connection)) {
            return;
        }
        self.remote_git_permission = connection
            .filter(|connection| {
                enabled && self.ssh_connection_id.as_deref() == Some(connection.id.as_str())
            })
            .map(|connection| RemoteGitPermission {
                project_id: self.id.clone(),
                connection_id: connection.id.clone(),
                host: connection.host.clone(),
                port: connection.port,
                user: connection.user.clone(),
                identity_file: connection.identity_file.clone(),
                root: self.path.clone(),
                extra: Default::default(),
            });
    }

    /// 该项目此刻实际可见的连接 id:显式列表 ∪ 整组关联分组里**此刻**的成员。
    ///
    /// - `None`(未设范围 = 全部可见)原样返回 `None`;
    /// - 显式列表原样排在前面(含已删连接的陈旧 id —— 没有整组关联时与此前的投影
    ///   逐字一致,sidecar 自己会滤掉),分组成员按连接表顺序追加、去重;
    /// - 组名两边都按 trim 后比(连接的 `group` 可能是手改配置留下的带空白存量)。
    pub fn effective_ssh_connection_ids(
        &self,
        connections: &[SshConnection],
    ) -> Option<Vec<String>> {
        let mut ids = self.ssh_connection_ids.clone()?;
        if self.ssh_connection_groups.is_empty() {
            return Some(ids);
        }
        for conn in connections {
            let Some(group) = conn
                .group
                .as_deref()
                .map(str::trim)
                .filter(|g| !g.is_empty())
            else {
                continue;
            };
            let linked = self
                .ssh_connection_groups
                .iter()
                .any(|name| name.trim() == group);
            if linked && !ids.iter().any(|id| id == &conn.id) {
                ids.push(conn.id.clone());
            }
        }
        Some(ids)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellConfig {
    pub name: String,
    pub command: String,
    pub args: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditorConfig {
    pub name: String,
    pub command: String,
}

fn default_ui_font_size() -> f64 {
    13.0
}
fn default_terminal_font_size() -> f64 {
    14.0
}
fn default_terminal_scrollback() -> u32 {
    10000
}
fn default_theme() -> String {
    "auto".into()
}
fn default_terminal_follow_theme() -> bool {
    true
}
fn default_ai_completion_popup() -> bool {
    true
}
fn default_ai_completion_taskbar_flash() -> bool {
    true
}
fn default_git_changes_view_mode() -> String {
    "list".into()
}
fn default_git_commit_files_view_mode() -> String {
    "tree".into()
}
fn default_long_paste_line_threshold() -> u32 {
    10
}
fn default_long_paste_char_threshold() -> u32 {
    2000
}
/// 默认落项目内的隐藏目录:agent 对项目目录天然有读权限，不像 `/tmp` 那样
/// 会触发 Claude Code 的项目外路径确认。
pub fn default_remote_paste_dir() -> String {
    ".mini-term/pasted".into()
}
fn default_true() -> bool {
    true
}

/// HTML / Markdown 文件页大小上限的缺省值(MB),见 [`AppConfig::preview_file_max_mb`]。
pub const DEFAULT_PREVIEW_FILE_MAX_MB: u32 = 10;
/// 上限的合法区间(MB)。下界 1 = 与其它文件同一把尺子;上界防手改出一个能把进程读爆的值
/// (整份内容要进编辑器、预览要整篇分块)。设置页的数字行按它钳。
pub const PREVIEW_FILE_MAX_MB_RANGE: std::ops::RangeInclusive<u32> = 1..=100;

static DOWNLOAD_DIR_PROBE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn resolve_download_dir_with(
    configured: Option<&str>,
    system_download_dir: Option<PathBuf>,
    home_dir: Option<PathBuf>,
) -> Result<PathBuf> {
    if let Some(path) = configured {
        let path = PathBuf::from(path);
        return if path.is_absolute() {
            Ok(path)
        } else {
            Err(anyhow!("下载目录必须是绝对路径：{}", path.display()))
        };
    }
    system_download_dir
        .or_else(|| home_dir.map(|home| home.join("Downloads")))
        .ok_or_else(|| anyhow!("无法确定本机下载目录：系统下载目录和用户主目录均不可用"))
}

impl AppConfig {
    /// Revoke only projects using the changed/removed SSH connection.
    pub fn revoke_remote_git_permissions_for_connection(&mut self, connection_id: &str) {
        for project in &mut self.projects {
            if project.ssh_connection_id.as_deref() == Some(connection_id) {
                project.remote_git_permission = None;
            }
        }
    }

    /// Discard stale consent before it can be restored into the runtime registry.
    /// This also covers target changes made by generic configuration edits.
    pub fn clear_invalid_remote_git_permissions(&mut self) {
        for project in &mut self.projects {
            if project.remote_git_permission.is_some()
                && !self
                    .ssh_connections
                    .iter()
                    .any(|connection| project.remote_git_enabled(connection))
            {
                project.remote_git_permission = None;
            }
        }
    }

    /// HTML / Markdown 文件页上限的生效值(MB):缺省 [`DEFAULT_PREVIEW_FILE_MAX_MB`],
    /// 越界钳回 [`PREVIEW_FILE_MAX_MB_RANGE`]。
    pub fn preview_file_max_mb(&self) -> u32 {
        self.preview_file_max_mb
            .unwrap_or(DEFAULT_PREVIEW_FILE_MAX_MB)
            .clamp(
                *PREVIEW_FILE_MAX_MB_RANGE.start(),
                *PREVIEW_FILE_MAX_MB_RANGE.end(),
            )
    }

    /// [`Self::preview_file_max_mb`] 换算成字节(1 MB = 1024 × 1024)。
    pub fn preview_file_max_bytes(&self) -> u64 {
        u64::from(self.preview_file_max_mb()) * 1024 * 1024
    }

    /// 原生 GUI 聊天界面正文生效字号（12..=28，缺省 13）。
    pub fn resolved_chat_font_size(&self) -> u32 {
        self.chat_font_size.unwrap_or(13).clamp(12, 28)
    }

    /// 原生 GUI 聊天界面内容列宽档位生效值（`"comfortable"` | `"wide"` | `"full"`）。
    pub fn resolved_chat_content_width(&self) -> &'static str {
        match self.chat_content_width.as_deref() {
            Some("wide") => "wide",
            Some("full") => "full",
            _ => "comfortable",
        }
    }

    /// 运行中按 Enter 默认排队（true）或插话（false）。
    pub fn resolved_chat_enter_to_queue(&self) -> bool {
        self.chat_enter_to_queue.unwrap_or(true)
    }

    /// 聊天代码字号生效值（10..=24，缺省 12）。
    pub fn resolved_chat_code_font_size(&self) -> u32 {
        self.chat_code_font_size.unwrap_or(12).clamp(10, 24)
    }

    /// 聊天正文行高系数生效值（1.2..=2.2，两位小数，缺省 1.5；非有限值按缺省）。
    pub fn resolved_chat_line_height(&self) -> f64 {
        match self.chat_line_height {
            Some(v) if v.is_finite() => ((v * 100.0).round() / 100.0).clamp(1.2, 2.2),
            _ => 1.5,
        }
    }

    /// 聊天文字对比度生效值（50..=150，缺省 100）。
    pub fn resolved_chat_contrast(&self) -> u32 {
        self.chat_contrast.unwrap_or(100).clamp(50, 150)
    }

    /// 发送时是否滚到最新（缺省开）。
    pub fn resolved_chat_scroll_to_latest_on_send(&self) -> bool {
        self.chat_scroll_to_latest_on_send.unwrap_or(true)
    }

    /// 回到聊天时是否标记新消息（缺省开）。
    pub fn resolved_chat_mark_new_messages(&self) -> bool {
        self.chat_mark_new_messages.unwrap_or(true)
    }

    /// 回合尾的改动文件汇总卡是否显示（缺省显示）。
    pub fn resolved_chat_prompt_suggestions(&self) -> bool {
        self.chat_prompt_suggestions.unwrap_or(true)
    }

    pub fn resolved_chat_show_turn_diffs(&self) -> bool {
        self.chat_show_turn_diffs.unwrap_or(true)
    }

    /// 解析系统默认下载目录，不读取用户覆盖值。
    pub fn system_download_dir() -> Result<PathBuf> {
        resolve_download_dir_with(None, dirs::download_dir(), dirs::home_dir())
    }

    /// 返回当前配置实际生效的下载目录。
    ///
    /// 显式配置优先；未配置时动态解析系统目录，避免把某台机器的默认路径写进配置。
    pub fn resolved_download_dir(&self) -> Result<PathBuf> {
        resolve_download_dir_with(
            self.download_dir.as_deref(),
            dirs::download_dir(),
            dirs::home_dir(),
        )
    }

    /// 校验设置页选中的下载目录真实存在、是绝对目录且当前进程可创建并删除文件。
    ///
    /// 该方法会短暂创建一个空探针文件；调用方应放到后台线程执行。下载动作开始前仍应
    /// 再调用一次，以覆盖设置后目录被删除或权限变化的情况。
    pub fn validate_download_dir(path: &Path) -> Result<()> {
        if !path.is_absolute() {
            return Err(anyhow!("下载目录必须是绝对路径：{}", path.display()));
        }

        let metadata = fs::metadata(path)
            .map_err(|err| anyhow!("无法访问下载目录 {}：{err}", path.display()))?;
        if !metadata.is_dir() {
            return Err(anyhow!("下载路径不是文件夹：{}", path.display()));
        }

        let sequence = DOWNLOAD_DIR_PROBE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        let probe = path.join(format!(
            ".mini-term-write-probe-{}-{timestamp}-{sequence}",
            std::process::id(),
        ));
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
            .map_err(|err| anyhow!("下载目录不可写 {}：{err}", path.display()))?;
        drop(file);
        fs::remove_file(&probe)
            .map_err(|err| anyhow!("下载目录无法清理写入探针 {}：{err}", probe.display()))?;
        Ok(())
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            projects: vec![],
            project_tree: None,
            project_groups: None,
            project_ordering: None,
            default_shell: default_shell_name(),
            available_shells: default_shells(),
            ui_font_size: default_ui_font_size(),
            terminal_font_size: default_terminal_font_size(),
            ui_font_family: None,
            terminal_font_family: None,
            terminal_cjk_font_family: None,
            terminal_ligatures: false,
            terminal_scrollback: default_terminal_scrollback(),
            terminal_env_vars: vec![],
            layout_sizes: None,
            middle_column_sizes: None,
            theme: default_theme(),
            locale: None,
            terminal_follow_theme: default_terminal_follow_theme(),
            ai_completion_popup: default_ai_completion_popup(),
            ai_completion_taskbar_flash: default_ai_completion_taskbar_flash(),
            ai_completion_sound: true,
            ai_completion_sound_path: None,
            editors: vec![],
            default_editor: None,
            vscode_path: None,
            git_changes_view_mode: default_git_changes_view_mode(),
            git_commit_files_view_mode: default_git_commit_files_view_mode(),
            long_paste_to_file: true,
            long_paste_ai_only: true,
            long_paste_line_threshold: default_long_paste_line_threshold(),
            long_paste_char_threshold: default_long_paste_char_threshold(),
            remote_paste_dir: default_remote_paste_dir(),
            download_dir: None,
            middle_column_visible: true,
            right_drawer_width: None,
            last_active_project_id: None,
            hook_enabled: false,
            hook_hint_shown: false,
            ignored_update_version: None,
            include_prerelease_updates: None,
            extensions_download_url: None,
            smart_copy_paste: true,
            osc52_write: true,
            osc52_read: false,
            selection_auto_copy_secs: None,
            tray_status_enabled: None,
            tray_max_projects: None,
            tray_click_focus: None,
            terminal_animations: None,
            tab_title_follows_shell: None,
            confirm_terminal_close: true,
            ai_auto_resume: None,
            terminal_fps_foreground: None,
            terminal_fps_background: None,
            md_outline_visible: None,
            preview_file_max_mb: None,
            ssh_connections: vec![],
            ssh_groups: vec![],
            ssh_menu_collapsed_groups: vec![],
            mobile_relay: None,
            custom_theme_id: None,
            session_list_view: None,
            session_lineage: vec![],
            session_scan_disabled: vec![],
            usage_scope: None,
            usage_range: None,
            usage_project: None,
            usage_auto_refresh: None,
            usage_custom_from: None,
            usage_custom_to: None,
            usage_log_columns: None,
            command_library: CommandLibrary::default(),
            remote_notify: RemoteNotifyConfig::default(),
            dismissed_worktrees: vec![],
            hotkey_overrides: BTreeMap::new(),
            chat_font_size: None,
            chat_content_width: None,
            chat_enter_to_queue: None,
            chat_code_font_size: None,
            chat_line_height: None,
            chat_contrast: None,
            chat_font_family: None,
            chat_scroll_to_latest_on_send: None,
            chat_mark_new_messages: None,
            chat_show_turn_diffs: None,
            chat_prompt_suggestions: None,
            hide_non_working_projects: false,
        }
    }
}

#[cfg(target_os = "windows")]
fn default_shell_name() -> String {
    "cmd".into()
}

#[cfg(target_os = "macos")]
fn default_shell_name() -> String {
    "zsh".into()
}

#[cfg(target_os = "linux")]
fn default_shell_name() -> String {
    "bash".into()
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
fn default_shell_name() -> String {
    "sh".into()
}

#[cfg(target_os = "windows")]
fn default_shells() -> Vec<ShellConfig> {
    vec![
        ShellConfig {
            name: "cmd".into(),
            command: "cmd".into(),
            args: None,
        },
        ShellConfig {
            name: "powershell".into(),
            command: "powershell".into(),
            args: None,
        },
        ShellConfig {
            name: "pwsh".into(),
            command: "pwsh".into(),
            args: None,
        },
    ]
}

#[cfg(target_os = "macos")]
fn default_shells() -> Vec<ShellConfig> {
    vec![
        ShellConfig {
            name: "zsh".into(),
            command: "/bin/zsh".into(),
            args: Some(vec!["--login".into()]),
        },
        ShellConfig {
            name: "bash".into(),
            command: "/bin/bash".into(),
            args: Some(vec!["--login".into()]),
        },
    ]
}

#[cfg(target_os = "linux")]
fn default_shells() -> Vec<ShellConfig> {
    vec![
        ShellConfig {
            name: "bash".into(),
            command: "/bin/bash".into(),
            args: None,
        },
        ShellConfig {
            name: "zsh".into(),
            command: "/usr/bin/zsh".into(),
            args: None,
        },
        ShellConfig {
            name: "sh".into(),
            command: "/bin/sh".into(),
            args: None,
        },
    ]
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
fn default_shells() -> Vec<ShellConfig> {
    vec![ShellConfig {
        name: "sh".into(),
        command: "/bin/sh".into(),
        args: None,
    }]
}

/// 把一份 [`SavedProjectLayout`] 就地归一化(旧格式 `pane` → `panes`)。
///
/// 布局搬进 `layout.db` 后,读出来的那一刻同样要过这一遍 —— 迁移是逐字节搬
/// JSON,旧形状会原样进库。归一化口径只有这一份,`mt-layout` 直接调它。
pub fn normalize_saved_layout(layout: &mut SavedProjectLayout) {
    for tab in layout.tabs.iter_mut() {
        normalize_split_node(&mut tab.split_layout);
    }
}

/// 将旧格式 `pane`（单个）迁移到新格式 `panes`（数组）
fn normalize_split_node(node: &mut SavedSplitNode) {
    match node {
        SavedSplitNode::Leaf { pane, panes, .. } => {
            // take() 无论如何都要执行:旧字段读完即清,序列化时才不会又写回去
            if let Some(p) = pane.take()
                && panes.is_empty()
            {
                panes.push(p);
            }
        }
        SavedSplitNode::Split { children, .. } => {
            for child in children.iter_mut() {
                normalize_split_node(child);
            }
        }
    }
}

/// 把树里重复出现的项目 id 只留**深度优先的第一处**。
///
/// 这是给存量数据擦屁股的:GPUI 版一度用「进程内计数器」生成项目 id,跨启动会撞号,
/// 「分组右键 → 添加项目」在撞号那次会把新 id 先追加到根层、再把树里**第一处**同 id
/// 挪进目标组 —— 根层那条就此成了残留。渲染按 id 去重看不见它,但父组一折叠它就
/// 在根层冒出来,分组行尾的计数也把它算在内。id 生成已改成带时间戳,这里只清旧账。
/// 分组 id 不动:撞了分组号的树另有一套坏法,没有实证前不猜着修。
pub fn dedupe_project_ids_in_tree(tree: &mut Vec<ProjectTreeItem>) {
    fn walk(items: &mut Vec<ProjectTreeItem>, seen: &mut std::collections::HashSet<String>) {
        items.retain_mut(|item| match item {
            ProjectTreeItem::ProjectId(id) => seen.insert(id.clone()),
            ProjectTreeItem::Group(group) => {
                walk(&mut group.children, seen);
                true
            }
        });
    }
    walk(tree, &mut std::collections::HashSet::new());
}

/// 逐代累积的 config 迁移。每次从磁盘读出来都要过一遍(含 `AppConfig::default()`,
/// 首启用户也得拿到预置的移动端启动器)。
pub fn migrate_config(mut config: AppConfig) -> AppConfig {
    config.clear_invalid_remote_git_permissions();

    // 迁移 vscodePath → editors
    if config.editors.is_empty()
        && let Some(path) = config.vscode_path.as_ref()
    {
        let trimmed = path.trim();
        if !trimmed.is_empty() {
            config.editors.push(EditorConfig {
                name: "VS Code".into(),
                command: trimmed.into(),
            });
            config.default_editor = Some("VS Code".into());
        }
    }
    config.vscode_path = None;

    // 移动端配置整块缺失(从未用过移动端)→ 补一份缺省,让「移动端」面板一打开
    // 就有预置启动器可用。只补整块缺失的情况:`launchers: []` 是用户删光的有意
    // 结果,不能被"好心"重新填上。
    if config.mobile_relay.is_none() {
        config.mobile_relay = Some(MobileRelayConfig::default());
    }

    // 迁移 SavedSplitNode: pane → panes
    for project in config.projects.iter_mut() {
        if let Some(layout) = project.saved_layout.as_mut() {
            normalize_saved_layout(layout);
        }
    }

    if let Some(tree) = config.project_tree.as_mut() {
        dedupe_project_ids_in_tree(tree);
        config.project_groups = None;
        config.project_ordering = None;
        return config;
    }
    let groups = match config.project_groups.take() {
        Some(g) if !g.is_empty() => g,
        _ => return config,
    };
    let ordering = config.project_ordering.take().unwrap_or_default();
    let group_map: std::collections::HashMap<String, &OldProjectGroup> =
        groups.iter().map(|g| (g.id.clone(), g)).collect();

    let mut tree: Vec<ProjectTreeItem> = Vec::new();
    for item_id in &ordering {
        if let Some(old_group) = group_map.get(item_id) {
            tree.push(ProjectTreeItem::Group(ProjectGroup {
                id: old_group.id.clone(),
                name: old_group.name.clone(),
                collapsed: old_group.collapsed,
                children: old_group
                    .project_ids
                    .iter()
                    .map(|pid| ProjectTreeItem::ProjectId(pid.clone()))
                    .collect(),
            }));
        } else {
            tree.push(ProjectTreeItem::ProjectId(item_id.clone()));
        }
    }
    config.project_tree = Some(tree);
    config
}

/// 读取并解析配置文件；主文件损坏时尝试上一代备份 .bak 自愈。
/// `Ok(Some)` = 成功（可能来自备份）；`Ok(None)` = 主文件不存在（首次启动）；
/// `Err` = 主文件损坏且备份不可用。[`ConfigStore::load`] 与 [`ConfigStore::read`]
/// 共用，保证「备份自愈」对 UI 与后台启动路径(hook/relay)同时生效。
pub fn read_config_from(path: &Path) -> Result<Option<AppConfig>> {
    match fs::read_to_string(path) {
        Ok(content) => match serde_json::from_str(&content) {
            Ok(parsed) => Ok(Some(migrate_config(parsed))),
            Err(parse_err) => {
                let bak = path.with_extension("json.bak");
                match fs::read_to_string(&bak)
                    .ok()
                    .and_then(|c| serde_json::from_str(&c).ok())
                {
                    Some(parsed) => {
                        tracing::warn!(
                            "[config] config.json 解析失败({}), 已用备份 {} 恢复",
                            parse_err,
                            bak.display()
                        );
                        Ok(Some(migrate_config(parsed)))
                    }
                    None => Err(anyhow!(
                        "配置文件损坏且备份不可用: {} ({})",
                        path.display(),
                        parse_err
                    )),
                }
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow!("配置文件读取失败: {} ({})", path.display(), e)),
    }
}

// NOTE: 这里曾有 `should_backup` ——「覆写 config.json 前是否留一代 .bak」的判据。
// 配置本体搬进 `config.db` 后,写 config.json 的只剩派生的 SSH 投影(丢了从库里
// 随时再生),备份改由 `ConfigDb::backup_to` 在每次 load 后做一代。存量用户那份
// 完整的旧配置另存为 `config.json.pre-sqlite`,不参与轮换。

/// 一次成功加载的产物:配置 + 本次写盘令牌。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadedConfig {
    pub config: AppConfig,
    pub token: u64,
}

/// [`ConfigStore::save`] 的失败原因。
///
/// `StaleToken` 单列一支而不是塞进一条错误字符串:调用方要据此决定"重新 load
/// 再合并重试",而不是把失败当写盘故障弹给用户。
#[derive(Debug)]
pub enum SaveError {
    /// 令牌过期或从未发放 —— 期间有别处写过配置,当前这份是基于陈旧快照改的。
    StaleToken { provided: u64, current: u64 },
    /// 配置序列化失败(理论上不该发生)。
    Serialize(serde_json::Error),
    /// 写盘失败(盘满 / 权限 / 杀软锁文件)。
    Io(std::io::Error),
    /// 配置库写入失败(库损坏 / 盘满 / 被占用)。
    Db(anyhow::Error),
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StaleToken { provided, current } => write!(
                f,
                "config token stale; reload config before saving (provided={provided}, current={current})"
            ),
            Self::Serialize(e) => write!(f, "配置序列化失败: {e}"),
            Self::Io(e) => write!(f, "配置写盘失败: {e}"),
            Self::Db(e) => write!(f, "配置库写入失败: {e:#}"),
        }
    }
}

impl std::error::Error for SaveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::StaleToken { .. } => None,
            Self::Serialize(e) => Some(e),
            Self::Io(e) => Some(e),
            Self::Db(e) => Some(e.as_ref()),
        }
    }
}

/// 给 sidecar 读的 `config.json` 投影:只有 `sshConnections` 与 `projects[]` 的
/// 四个 SSH 字段。
///
/// **形状必须与 `mt_core::config_reader::ConfigSshView` 对得上** —— 那边是三个
/// sidecar 二进制自持的解析器(它们不依赖本 crate,每次请求重读这个文件做能力
/// 令牌鉴权)。字段名走 camelCase,`None` 直接省略(那边的字段都有 `default`)。
///
/// 项目**一个都不筛**:`scope_connections` 把「项目未找到」与「项目没设
/// sshConnectionIds」都判成"全部连接可见",漏写一个设过范围的项目就等于
/// 悄悄放宽了它的可见范围。
///
/// 整组关联(`sshConnectionGroups`)在这里**展开**成连接 id 写进 `sshConnectionIds`,
/// 不另起字段:sidecar 版本自成语义、不随主程序发版,让它们认新字段就得先换掉装机
/// 目录里的旧 sidecar。每次保存都重写投影,往组里加 / 从组里挪走连接因此即时生效。
fn ssh_projection(config: &AppConfig) -> serde_json::Value {
    use serde_json::{Map, Value};
    let projects: Vec<Value> = config
        .projects
        .iter()
        .map(|p| {
            let mut m = Map::new();
            m.insert("id".into(), Value::String(p.id.clone()));
            m.insert("sshMcpEnabled".into(), Value::Bool(p.ssh_mcp_enabled));
            if let Some(token) = &p.ssh_cli_token {
                m.insert("sshCliToken".into(), Value::String(token.clone()));
            }
            if let Some(ids) = p.effective_ssh_connection_ids(&config.ssh_connections) {
                m.insert(
                    "sshConnectionIds".into(),
                    Value::Array(ids.into_iter().map(Value::String).collect()),
                );
            }
            Value::Object(m)
        })
        .collect();

    // 连接上的未知字段(`extra`,新版本写的)不进投影:投影形状只认本版本
    // 已知的字段,sidecar 与本程序同版本,读不懂也用不上;新版本自己会写它的投影。
    // `useSystemSsh` 只管主程序的终端启动,sidecar 用不上:置 false 让它不序列化,
    // 投影形状与加这个字段之前逐字一致(装机目录里的旧 sidecar 不必认它)。
    let connections: Vec<SshConnection> = config
        .ssh_connections
        .iter()
        .map(|c| SshConnection {
            use_system_ssh: false,
            extra: Map::new(),
            ..c.clone()
        })
        .collect();
    let mut root = Map::new();
    root.insert(
        "sshConnections".into(),
        serde_json::to_value(&connections).unwrap_or(Value::Array(vec![])),
    );
    root.insert("projects".into(), Value::Array(projects));
    Value::Object(root)
}

/// 配置的读写口,同时持有**写盘令牌**。
///
/// # 磁盘上有两样东西
///
/// | 文件 | 归属 | 谁读 |
/// |---|---|---|
/// | `config.db` | **配置本体**(见 [`crate::db`]) | 只有主程序 |
/// | `config.json` | [`ssh_projection`] 的投影,派生物 | 三个 sidecar 二进制 |
/// | `credential.key` | SSH 密码信封的主密钥(见 [`mt_secret`]) | 主程序生成;sidecar 只读 |
///
/// `config.json` 曾经是配置的家,现在瘦身成投影 —— 那条 sidecar 链路必须原地
/// 不动的理由见 [`crate::db`] 的模块注释。投影**内容没变就不写**,所以改个字号
/// 不会碰它。
///
/// 存量用户的完整 `config.json` 在首次迁移时被另存为 `config.json.pre-sqlite`,
/// 除 `sshConnections[].password` 与 `mobileRelay.desktopKey` 会随主库一起封存外
/// 不删不改 —— 那是回退到旧版本的唯一凭据。
///
/// # 密码封存
///
/// `sshConnections[].password` 在库、投影、备份、存档四处**一律是 [`mt_secret`] 信封**
/// (`enc:v1:…`),明文只活在「表单 → `AppStore::upsert_ssh_connection`」那一小段与
/// 认证那一刻。本结构负责两件事:[`load`](Self::load) 时把存量明文一次性封存
/// (并清扫库文件里的碎片),[`save`](Self::save) 时兜底封存漏网的明文。密钥文件
/// 与库同目录,dev 实例的隔离目录自然各有各的钥匙。
///
/// 中转桌面密钥 `mobileRelay.desktopKey` 走**同一套**(同一把钥匙、同一个迁移
/// 时机、同一次清扫):它不进投影,所以只涉及库、备份、存档三处;空串 = 未填,
/// 不封存。解封在 mt-app 边界(`secrets::reveal_relay_key`),交给 mt-relay 的
/// 仍是明文。
///
/// 远程通知的三处凭据(`remoteNotify` 的 Bark 设备 key / Telegram bot token /
/// Webhook URL)同样搭这一套,口径与中转密钥一致(只在库与备份里,空串不封存)。
/// 字段晚于配置入库,存档里不可能有,存档那一步不管它们。
///
/// 令牌是一个乐观并发计数:[`load`](Self::load) 每成功一次就轮换,
/// [`save`](Self::save) 必须携带当前令牌才允许写盘。不变量:**写盘的每一份配置,
/// 必然派生自当次成功的 load** ——
/// - 界面尚未初始化完(冷启动时组件的防抖保存、还没填过内容的空状态):
///   没有令牌或握着上一轮的过期令牌,保存被拒;
/// - 磁盘配置损坏导致加载失败:不发令牌,空默认配置永远拿不到写盘资格。
///
/// 0 = 从未发放,恒拒绝。原实现里这个计数是 Tauri 的 managed state
/// (`ConfigToken(AtomicU64)`),GPUI 下改由本结构持有,语义逐字不变;
/// 应用侧把它放进全局状态、各处共享同一个实例即可。
pub struct ConfigStore {
    /// `config.json`(投影)的路径。库路径由它的父目录推出来 ——
    /// 保持这个字段是为了 [`Self::at`] 的签名不变(dev 隔离与测试都传文件路径)。
    path: PathBuf,
    token: AtomicU64,
    /// 首次用到时才开库。开失败**不缓存**,下次调用重试 —— 盘暂时忙/被杀软
    /// 锁住这类瞬时故障不该让整个进程此后永远存不下配置。
    db: Mutex<Option<Arc<crate::db::ConfigDb>>>,
    /// 凭据库(`credential.key`),同样首次用到才开、失败不缓存。
    vault: Mutex<Option<Vault>>,
}

impl ConfigStore {
    /// 指向 `{app_data_dir}`,并顺手跑一次 identifier 迁移
    /// ——迁移必须早于任何一次读取,放在这里就无法忘记。
    pub fn open() -> Result<Self> {
        crate::paths::migrate_legacy_app_data();
        Ok(Self::at(crate::paths::config_path()?))
    }

    /// 指向任意 `config.json` 路径(测试与 dev 隔离目录用);
    /// `config.db` 落在它的同级目录。
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            token: AtomicU64::new(0),
            db: Mutex::new(None),
            vault: Mutex::new(None),
        }
    }

    /// `config.json`(给 sidecar 读的投影)的路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 数据目录 —— `config.db` 与投影同级。
    fn dir(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new("."))
    }

    /// 完整旧配置的存档路径。迁移时另存一次,此后不删不改。
    fn legacy_archive_path(&self) -> PathBuf {
        self.path.with_extension("json.pre-sqlite")
    }

    fn db_backup_path(&self) -> PathBuf {
        self.dir().join("config.db.bak")
    }

    /// 取(必要时打开)配置库。
    fn db(&self) -> Result<Arc<crate::db::ConfigDb>> {
        let mut slot = self.db.lock().map_err(|_| anyhow!("配置库句柄锁中毒"))?;
        if let Some(db) = slot.as_ref() {
            return Ok(db.clone());
        }
        let db = Arc::new(crate::db::ConfigDb::open_at(self.dir())?);
        *slot = Some(db.clone());
        Ok(db)
    }

    /// 凭据库:`{数据目录}/credential.key`(见 [`mt_secret`])。首次用到时打开或创建,
    /// 失败**不缓存**、下次再试(与 [`Self::db`] 同一条)。只有主程序会走到「创建」:
    /// sidecar 不链接本 crate,它们经 `mt_secret::global` 只读同目录那把。
    pub fn vault(&self) -> Result<Vault> {
        let mut slot = self.vault.lock().map_err(|_| anyhow!("凭据库句柄锁中毒"))?;
        if let Some(vault) = slot.as_ref() {
            return Ok(vault.clone());
        }
        let vault = Vault::open_or_create(self.dir()).map_err(|err| anyhow!("{err}"))?;
        *slot = Some(vault.clone());
        Ok(vault)
    }

    /// 当前有效令牌。0 = 还没有过一次成功的 [`load`](Self::load)。
    pub fn current_token(&self) -> u64 {
        self.token.load(Ordering::Acquire)
    }

    /// 严格加载:库为空 = 首次启动或存量用户首次升级,前者拿默认配置、后者从
    /// `config.json` 一次性迁入;库损坏且备份不可用才返回错误——绝不把默认空配置
    /// 伪装成加载成功(那会让调用方拿着空配置开始运行,下一次保存就把库覆盖了)。
    ///
    /// 加载成功才轮换发放令牌;上一轮的令牌随之作废。
    ///
    /// 成功后当场留一代库备份(见 [`backup_db`](Self::backup_db))。启动路径改走
    /// [`load_without_backup`](Self::load_without_backup),把备份挪去写线程。
    pub fn load(&self) -> Result<LoadedConfig> {
        let loaded = self.load_without_backup()?;
        self.backup_db();
        Ok(loaded)
    }

    /// 与 [`load`](Self::load) 相同,只是**不做**这一代库备份。
    ///
    /// ⚠️ 调用方必须保证在这之后、**任何一次 [`save`](Self::save) 之前**调
    /// [`backup_db`](Self::backup_db) —— 备份存在的意义是留住「本次运行改动之前」
    /// 的那一代,晚于第一次写入就不是那一代了。应用侧的保证方式见 mt-app 的
    /// `store::config_writer`(备份是单写者线程的第一件活)。
    pub fn load_without_backup(&self) -> Result<LoadedConfig> {
        let db = self.db()?;
        let mut config = match db.load()? {
            Some(config) => migrate_config(config),
            None => self.import_from_json(&db)?,
        };
        // 密码封存:存量明文一次性换成信封并回写库(存档同理)。放在备份**之前**,
        // 这一代 .bak 里才不会再躺着明文。
        self.seal_passwords_on_load(&db, &mut config);
        // 投影与库对齐 —— sidecar 读的是它。内容没变时是 no-op。
        self.write_ssh_projection(&config);

        let token = self.token.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        tracing::info!("[config] load ok, token={token}");
        Ok(LoadedConfig { config, token })
    }

    /// 每启动留一代库备份(配置不可再生,这是它与 layout.db 的关键差别)。
    /// 失败只记日志:备份不该拦住启动。
    pub fn backup_db(&self) {
        let result = self
            .db()
            .and_then(|db| db.backup_to(&self.db_backup_path()));
        if let Err(err) = result {
            tracing::warn!("[config] 配置库备份失败(不影响本次运行): {err:#}");
        }
    }

    /// 库是空的 → 从 `config.json` 灌一次(存量用户),或落一份默认配置(全新安装)。
    ///
    /// 灌之前先把**完整的**旧 config.json 另存为 `config.json.pre-sqlite`:
    /// 紧接着投影就会把 config.json 覆盖成只剩 SSH 的小文件,那份存档是回退到
    /// 旧版本的唯一凭据。
    fn import_from_json(&self, db: &crate::db::ConfigDb) -> Result<AppConfig> {
        let legacy = read_config_from(&self.path)?;
        let config = migrate_config(legacy.clone().unwrap_or_default());
        if legacy.is_some() {
            let archive = self.legacy_archive_path();
            if !archive.exists()
                && let Err(err) = fs::copy(&self.path, &archive)
            {
                tracing::warn!("[config] 旧 config.json 存档失败: {err}");
            }
            tracing::info!(
                "[config] 已把 config.json 迁入 {}(项目 {} / SSH 连接 {},原文件存档于 {})",
                db.path().display(),
                config.projects.len(),
                config.ssh_connections.len(),
                self.legacy_archive_path().display()
            );
        }
        db.save(&config)?;
        Ok(config)
    }

    /// 容错加载:任何读取/解析失败都回退默认,且**不轮换令牌**。
    ///
    /// 供后台路径(hook / relay / 新建 PTY 取项目 env)只读取个别字段用——
    /// 它们不写盘,吞错无害;后台必须能启动,只在库与 config.json 均不可用时
    /// 才按默认运行。
    pub fn read(&self) -> AppConfig {
        match self.db().and_then(|db| db.load()) {
            Ok(Some(config)) => migrate_config(config),
            // 库还没迁移过(主窗口尚未 load 过一次)→ 退回读 config.json
            Ok(None) => match read_config_from(&self.path) {
                Ok(Some(config)) => config,
                _ => migrate_config(AppConfig::default()),
            },
            Err(e) => {
                tracing::warn!("[config] {e:#}; 后台本次按默认配置启动");
                migrate_config(AppConfig::default())
            }
        }
    }

    /// 带令牌写盘。令牌不匹配一律拒绝,调用方必须先 [`load`](Self::load) 再重试。
    pub fn save(&self, token: u64, config: &AppConfig) -> Result<(), SaveError> {
        let current = self.current_token();
        if token == 0 || token != current {
            tracing::warn!(
                "[config] REJECT save: token {} != current {} (projects={})",
                token,
                current,
                config.projects.len()
            );
            return Err(SaveError::StaleToken {
                provided: token,
                current,
            });
        }
        let db = self.db().map_err(SaveError::Db)?;
        // 兜底封存:正常路径上 AppStore 交来的已经是信封,这里挡的是「谁忘了封」。
        let config = self.sealed_for_disk(config);
        db.save(&config).map_err(SaveError::Db)?;
        self.write_ssh_projection(&config);
        Ok(())
    }

    /// 加载时的密码封存(见 [`mt_secret`] 的模块注释)。SSH 密码与中转桌面密钥
    /// 在同一处、同一次回写里封存。
    ///
    /// 凭据库开不起来只记日志、密码保持原样 —— 那是「本机生成不了密钥」这种环境
    /// 故障,不该让配置加载失败;[`Self::save`] 每次写盘还会再试。封存过东西就
    /// 回写库并清扫([`crate::db::ConfigDb::scrub_after_secret_rewrite`]),否则页内
    /// 碎片与 WAL 旧帧里仍有明文。最后把这把钥匙登记为进程级凭据库
    /// (`mt_secret::install`):`mt-ssh` 会话池与 UI 解封都从那里取,dev 实例的隔离
    /// 目录也因此走对。
    fn seal_passwords_on_load(&self, db: &crate::db::ConfigDb, config: &mut AppConfig) {
        let vault = match self.vault() {
            Ok(vault) => vault,
            Err(err) => {
                tracing::warn!("[config] {err:#};已存 SSH 密码与中转密钥本次保持原样(未封存)");
                return;
            }
        };
        let sealed = seal_plaintext_passwords(&mut config.ssh_connections, &vault)
            + usize::from(seal_plaintext_relay_key(config, &vault))
            + seal_plaintext_push_secrets(&mut config.remote_notify, &vault);
        if sealed > 0 {
            match db
                .save(config)
                .and_then(|()| db.scrub_after_secret_rewrite())
            {
                Ok(()) => {
                    tracing::info!(
                        "[config] 已把 {sealed} 条凭据(SSH 密码 / 中转密钥 / 推送凭据)封存进 config.db"
                    )
                }
                Err(err) => {
                    tracing::warn!(
                        "[config] 密码封存后回写库失败(内存中已是密文,下次保存再写): {err:#}"
                    )
                }
            }
        }
        // 旧版本留下的整份 JSON 配置:迁移时另存的存档,以及更早的「覆写前留一代」备份
        // (`read_config_from` 在主文件损坏时还会读它)。两份都没人再写,明文会一直躺着
        for path in [
            self.legacy_archive_path(),
            self.path.with_extension("json.bak"),
        ] {
            Self::seal_legacy_json(&path, &vault);
        }
        mt_secret::install(vault);
    }

    /// 旧版本留下的整份 JSON 配置(`config.json.pre-sqlite` / `config.json.bak`)里的
    /// `sshConnections[].password` 与 `mobileRelay.desktopKey` 同样封存。其余内容不动
    /// (存档是回退旧版本的凭据),只改这两个字段;没有明文就不写。
    fn seal_legacy_json(path: &Path, vault: &Vault) {
        let raw = match fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
            Err(err) => {
                tracing::warn!("[config] 读 {} 失败,跳过密码封存: {err}", path.display());
                return;
            }
        };
        let mut root: serde_json::Value = match serde_json::from_str(&raw) {
            Ok(root) => root,
            Err(err) => {
                tracing::warn!(
                    "[config] {} 不是合法 JSON,跳过密码封存: {err}",
                    path.display()
                );
                return;
            }
        };
        let sealed = seal_passwords_in_json(&mut root, vault)
            + usize::from(seal_relay_key_in_json(&mut root, vault));
        if sealed == 0 {
            return;
        }
        let json = match serde_json::to_string_pretty(&root) {
            Ok(json) => json,
            Err(err) => {
                tracing::warn!("[config] 存档序列化失败,跳过密码封存: {err}");
                return;
            }
        };
        match atomic_write(path, json.as_bytes()) {
            Ok(()) => tracing::warn!(
                "[config] 已把 {} 里的 {sealed} 条凭据(SSH 密码 / 中转密钥)封存",
                path.display()
            ),
            Err(err) => tracing::warn!("[config] 存档密码封存写盘失败: {err}"),
        }
    }

    /// 落盘前的兜底:还有明文密码(或中转密钥)就克隆一份封存后再写,没有就原样借用。
    /// 凭据库开不起来只记日志、原样写(与加载时同一条降级)。
    fn sealed_for_disk<'a>(&self, config: &'a AppConfig) -> Cow<'a, AppConfig> {
        if !has_plaintext_password(&config.ssh_connections)
            && !has_plaintext_relay_key(config)
            && !has_plaintext_push_secret(&config.remote_notify)
        {
            return Cow::Borrowed(config);
        }
        let vault = match self.vault() {
            Ok(vault) => vault,
            Err(err) => {
                tracing::warn!("[config] {err:#};本次按原样写盘");
                return Cow::Borrowed(config);
            }
        };
        let mut owned = config.clone();
        let sealed = seal_plaintext_passwords(&mut owned.ssh_connections, &vault)
            + usize::from(seal_plaintext_relay_key(&mut owned, &vault))
            + seal_plaintext_push_secrets(&mut owned.remote_notify, &vault);
        tracing::info!("[config] 写盘前兜底封存了 {sealed} 条凭据(SSH 密码 / 中转密钥 / 推送凭据)");
        Cow::Owned(owned)
    }

    /// 把 SSH 投影写进 `config.json`。**内容没变就不写** ——
    /// 改个字号、切个主题都会走到这里,不该每次都碰这个文件
    /// (sidecar 每次请求都在读它)。
    ///
    /// 不留 `.bak`:投影是派生物,从库里随时能再生。存量用户那份完整备份叫
    /// `config.json.pre-sqlite`,由 [`import_from_json`](Self::import_from_json) 存下。
    fn write_ssh_projection(&self, config: &AppConfig) {
        let json = match serde_json::to_string_pretty(&ssh_projection(config)) {
            Ok(json) => json,
            Err(err) => {
                tracing::warn!("[config] SSH 投影序列化失败: {err}");
                return;
            }
        };
        if fs::read_to_string(&self.path).ok().as_deref() == Some(json.as_str()) {
            return;
        }
        if let Err(err) = atomic_write(&self.path, json.as_bytes()) {
            tracing::warn!("[config] SSH 投影写盘失败(sidecar 会读到上一版): {err}");
        }
    }
}

/// 这个值是「还没封存的明文凭据」吗(非空且不带信封前缀)。SSH 密码与中转桌面
/// 密钥共用这条判据:空串 = 没填,不封存。
fn is_plaintext_secret(value: &str) -> bool {
    !value.is_empty() && !mt_secret::is_sealed(value)
}

/// 有没有连接还带着明文密码。
fn has_plaintext_password(connections: &[SshConnection]) -> bool {
    connections
        .iter()
        .any(|c| c.password.as_deref().is_some_and(is_plaintext_secret))
}

/// 中转桌面密钥还是明文吗。
fn has_plaintext_relay_key(config: &AppConfig) -> bool {
    config
        .mobile_relay
        .as_ref()
        .is_some_and(|relay| is_plaintext_secret(&relay.desktop_key))
}

/// 把 `mobileRelay.desktopKey` 的明文换成信封。返回改了没有;封存失败只记日志、
/// 原样保留(下次再试)。日志不含密钥。
fn seal_plaintext_relay_key(config: &mut AppConfig, vault: &Vault) -> bool {
    let Some(relay) = config
        .mobile_relay
        .as_mut()
        .filter(|relay| is_plaintext_secret(&relay.desktop_key))
    else {
        return false;
    };
    match vault.seal(&relay.desktop_key) {
        Ok(envelope) => {
            relay.desktop_key = envelope;
            true
        }
        Err(err) => {
            tracing::warn!("[config] 中转桌面密钥封存失败,保持原样: {err}");
            false
        }
    }
}

/// 远程通知的三处凭据,按固定顺序给出可改引用(判据与封存共用这一张表)。
fn push_secrets_mut(notify: &mut RemoteNotifyConfig) -> [(&'static str, &mut String); 3] {
    [
        ("Bark 设备 key", &mut notify.bark.device_key),
        ("Telegram bot token", &mut notify.telegram.bot_token),
        ("Webhook URL", &mut notify.webhook.url),
    ]
}

/// 远程通知的凭据里还有明文吗。
fn has_plaintext_push_secret(notify: &RemoteNotifyConfig) -> bool {
    [
        &notify.bark.device_key,
        &notify.telegram.bot_token,
        &notify.webhook.url,
    ]
    .into_iter()
    .any(|value| is_plaintext_secret(value))
}

/// 把远程通知凭据里的明文换成信封。返回改了几条;单条封存失败只记日志、原样保留
/// (下次再试)。日志不含凭据。
fn seal_plaintext_push_secrets(notify: &mut RemoteNotifyConfig, vault: &Vault) -> usize {
    let mut sealed = 0;
    for (label, value) in push_secrets_mut(notify) {
        if !is_plaintext_secret(value) {
            continue;
        }
        match vault.seal(value) {
            Ok(envelope) => {
                *value = envelope;
                sealed += 1;
            }
            Err(err) => tracing::warn!("[config] 远程通知 {label} 封存失败,保持原样: {err}"),
        }
    }
    sealed
}

/// 把 `sshConnections[].password` 里的明文换成信封。返回改了几条;单条封存失败
/// 只记日志、原样保留(下次再试)。日志不含密码。
fn seal_plaintext_passwords(connections: &mut [SshConnection], vault: &Vault) -> usize {
    let mut sealed = 0;
    for conn in connections {
        let Some(plain) = conn
            .password
            .as_deref()
            .filter(|p| is_plaintext_secret(p))
            .map(str::to_string)
        else {
            continue;
        };
        match vault.seal(&plain) {
            Ok(envelope) => {
                conn.password = Some(envelope);
                sealed += 1;
            }
            Err(err) => tracing::warn!("[config] 连接 {} 的密码封存失败,保持原样: {err}", conn.id),
        }
    }
    sealed
}

/// 同上,但作用在一份 JSON 树上(存档用)。字段缺失 / 形状不对就当没有。
fn seal_passwords_in_json(root: &mut serde_json::Value, vault: &Vault) -> usize {
    let Some(conns) = root
        .get_mut("sshConnections")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return 0;
    };
    let mut sealed = 0;
    for conn in conns {
        let Some(plain) = conn
            .get("password")
            .and_then(serde_json::Value::as_str)
            .filter(|p| is_plaintext_secret(p))
            .map(str::to_string)
        else {
            continue;
        };
        if let Ok(envelope) = vault.seal(&plain) {
            conn["password"] = serde_json::Value::String(envelope);
            sealed += 1;
        }
    }
    sealed
}

/// 存档里的 `mobileRelay.desktopKey` 同样封存。返回改了没有;字段缺失 / 形状
/// 不对就当没有。
fn seal_relay_key_in_json(root: &mut serde_json::Value, vault: &Vault) -> bool {
    let Some(key) = root
        .get_mut("mobileRelay")
        .and_then(|relay| relay.get_mut("desktopKey"))
    else {
        return false;
    };
    let Some(plain) = key
        .as_str()
        .filter(|k| is_plaintext_secret(k))
        .map(str::to_string)
    else {
        return false;
    };
    match vault.seal(&plain) {
        Ok(envelope) => {
            *key = serde_json::Value::String(envelope);
            true
        }
        Err(_) => false,
    }
}

/// 同目录临时文件 + rename 的原子写。
///
/// 收尾-1 批把工作区里的三份逐字副本(本模块、`mt_project::fs`、`mt_ai::util`)
/// 合并进叶子 crate `mt-core`。原先「不能为一个 20 行工具函数把 mt-config 挂到
/// mt-project 上(依赖方向会倒过来)」的顾虑消失了:mt-core 依赖表只有
/// serde/serde_json/dirs,谁依赖它都不会把方向弄反。
/// 实现见 `mt_core::atomic_write`,行为与本文件原副本一字不差。
use mt_core::atomic_write;

#[cfg(test)]
mod tests {
    use super::*;

    fn git_permission_connection() -> SshConnection {
        SshConnection {
            id: "ssh".into(),
            name: "Server".into(),
            host: "example.test".into(),
            port: 22,
            user: "user".into(),
            password: None,
            identity_file: None,
            group: None,
            use_system_ssh: false,
            extra: Default::default(),
        }
    }

    #[test]
    fn project_git_permission_cannot_cross_project_connection_endpoint_or_root() {
        let connection = git_permission_connection();
        let mut project = ProjectConfig::new("a", "A", "/srv/repo");
        project.ssh_connection_id = Some(connection.id.clone());
        project.set_remote_git_enabled(Some(&connection), true);
        assert!(project.remote_git_enabled(&connection));
        let mutations: [fn(&mut ProjectConfig, &mut SshConnection); 8] = [
            |project, _| project.id = "b".into(),
            |project, _| project.path = "/srv/other".into(),
            |project, _| project.ssh_connection_id = Some("other".into()),
            |_, connection| connection.id = "other".into(),
            |_, connection| connection.host = "other.test".into(),
            |_, connection| connection.port = 2222,
            |_, connection| connection.user = "other".into(),
            |_, connection| connection.identity_file = Some("/other/key".into()),
        ];
        for mutate in mutations {
            let mut changed_project = project.clone();
            let mut changed_connection = connection.clone();
            mutate(&mut changed_project, &mut changed_connection);
            assert!(!changed_project.remote_git_enabled(&changed_connection));
        }
        let mut renamed_connection = connection.clone();
        renamed_connection.name = "Renamed".into();
        renamed_connection.group = Some("Other group".into());
        project.name = "Renamed project".into();
        assert!(project.remote_git_enabled(&renamed_connection));
        let mut worktree = ProjectConfig::new("worktree", "Worktree", "/srv/repo-worktree");
        worktree.ssh_connection_id = Some(connection.id.clone());
        worktree.parent_project_id = Some(project.id.clone());
        assert!(!worktree.remote_git_enabled(&connection));
    }

    #[test]
    fn connection_credential_revocation_only_removes_matching_project_grants() {
        let connection = git_permission_connection();
        let mut other = connection.clone();
        other.id = "other".into();
        let mut config = AppConfig {
            ssh_connections: vec![connection.clone(), other.clone()],
            ..Default::default()
        };
        for (id, connection) in [("a", &connection), ("b", &connection), ("c", &other)] {
            let mut project = ProjectConfig::new(id, id, "/srv/repo");
            project.ssh_connection_id = Some(connection.id.clone());
            project.set_remote_git_enabled(Some(connection), true);
            config.projects.push(project);
        }
        config.revoke_remote_git_permissions_for_connection("ssh");
        assert!(!config.projects[0].remote_git_enabled(&connection));
        assert!(!config.projects[1].remote_git_enabled(&connection));
        assert!(config.projects[2].remote_git_enabled(&other));
        config.ssh_connections[0].password = Some("replacement".into());
        config.clear_invalid_remote_git_permissions();
        assert!(config.projects[0].remote_git_permission.is_none());
        assert!(config.projects[1].remote_git_permission.is_none());
        assert!(config.projects[2].remote_git_enabled(&other));
    }

    #[test]
    fn target_change_clears_consent_permanently_and_preserves_other_projects() {
        let connection = git_permission_connection();
        let mut config = AppConfig::default();
        config.ssh_connections.push(connection.clone());
        for id in ["a", "b"] {
            let mut project = ProjectConfig::new(id, id, "/srv/repo");
            project.ssh_connection_id = Some(connection.id.clone());
            project.set_remote_git_enabled(Some(&connection), true);
            config.projects.push(project);
        }
        config.projects[0].path = "/srv/changed".into();
        config.clear_invalid_remote_git_permissions();
        config.projects[0].path = "/srv/repo".into();
        assert!(!config.projects[0].remote_git_enabled(&connection));
        assert!(config.projects[1].remote_git_enabled(&connection));
        config.ssh_connections[0].host = "changed.test".into();
        config.clear_invalid_remote_git_permissions();
        config.ssh_connections[0] = connection.clone();
        assert!(
            config
                .projects
                .iter()
                .all(|project| !project.remote_git_enabled(&connection))
        );
        config.projects[0].set_remote_git_enabled(Some(&connection), true);
        config.ssh_connections.clear();
        config.clear_invalid_remote_git_permissions();
        assert!(config.projects[0].remote_git_permission.is_none());
    }

    #[test]
    fn project_git_grant_unknown_fields_survive_schema_roundtrip() {
        let connection = git_permission_connection();
        let mut project = ProjectConfig::new("a", "A", "/srv/repo");
        project.ssh_connection_id = Some(connection.id.clone());
        project.set_remote_git_enabled(Some(&connection), true);
        let mut json = serde_json::to_value(&project).unwrap();
        json["remoteGitPermission"]["futureGrantField"] = serde_json::json!({"values": [1, 2]});
        json["futureProjectField"] = serde_json::json!({"enabled": true});
        let mut parsed: ProjectConfig = serde_json::from_value(json.clone()).unwrap();
        assert!(parsed.remote_git_enabled(&connection));
        parsed.set_remote_git_enabled(Some(&connection), true);
        assert_eq!(serde_json::to_value(parsed).unwrap(), json);
        let legacy: AppConfig = serde_json::from_value(serde_json::json!({
            "projects": [{"id": "a", "name": "A", "path": "/srv/repo", "sshConnectionId": "ssh"}],
            "defaultShell": "sh", "availableShells": [], "remoteGitHelperEnabled": true,
        }))
        .unwrap();
        assert!(!legacy.projects[0].remote_git_enabled(&connection));
        assert!(
            serde_json::to_value(legacy)
                .unwrap()
                .get("remoteGitHelperEnabled")
                .is_none()
        );
    }

    #[test]
    fn default_config_has_shells() {
        let config = AppConfig::default();
        assert!(!config.available_shells.is_empty());
        assert!(!config.default_shell.is_empty());
    }

    #[test]
    fn config_round_trip() {
        let config = AppConfig::default();
        let json = serde_json::to_string(&config).unwrap();
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.available_shells.len(), config.available_shells.len());
    }

    /// 智能 Ctrl+C/V 默认开:`Default` 与「库里没这个键」两条路都得是 true,
    /// 存量用户显式存的 `false` 要原样保留。
    #[test]
    fn smart_copy_paste_defaults_on_but_keeps_explicit_off() {
        assert!(AppConfig::default().smart_copy_paste);
        let missing: AppConfig = serde_json::from_str(
            r#"{"projects": [], "defaultShell": "cmd", "availableShells": []}"#,
        )
        .unwrap();
        assert!(missing.smart_copy_paste, "没这个键 = 新装用户,按新默认开");
        let off: AppConfig = serde_json::from_str(
            r#"{"projects": [], "defaultShell": "cmd", "availableShells": [], "smartCopyPaste": false}"#,
        )
        .unwrap();
        assert!(!off.smart_copy_paste, "显式 false 不许被新默认盖掉");
    }

    /// Hook 一次性提示:老库没这个键按「没提示过」读;置位后键名是 `hookHintShown`,能往返。
    #[test]
    fn hook_hint_shown_缺省为未提示且能往返() {
        assert!(!AppConfig::default().hook_hint_shown);
        let legacy: AppConfig = serde_json::from_str(
            r#"{"projects": [], "defaultShell": "cmd", "availableShells": []}"#,
        )
        .unwrap();
        assert!(!legacy.hook_hint_shown);

        let shown = AppConfig {
            hook_hint_shown: true,
            ..AppConfig::default()
        };
        let json = serde_json::to_value(&shown).unwrap();
        assert_eq!(json["hookHintShown"], serde_json::json!(true));
        let back: AppConfig = serde_json::from_value(json).unwrap();
        assert!(back.hook_hint_shown);
    }

    /// 忽略的更新版本:老库没这个键按「没忽略」读,`None` 不写进 JSON;
    /// 置位后键名是 `ignoredUpdateVersion`,能往返。
    #[test]
    fn ignored_update_version_缺省为空且能往返() {
        assert_eq!(AppConfig::default().ignored_update_version, None);
        let legacy: AppConfig = serde_json::from_str(
            r#"{"projects": [], "defaultShell": "cmd", "availableShells": []}"#,
        )
        .unwrap();
        assert_eq!(legacy.ignored_update_version, None);
        let json = serde_json::to_value(&legacy).unwrap();
        assert!(json.get("ignoredUpdateVersion").is_none(), "None 不写进库");

        let ignored = AppConfig {
            ignored_update_version: Some("v1.13.33".into()),
            ..AppConfig::default()
        };
        let json = serde_json::to_value(&ignored).unwrap();
        assert_eq!(json["ignoredUpdateVersion"], serde_json::json!("v1.13.33"));
        let back: AppConfig = serde_json::from_value(json).unwrap();
        assert_eq!(back.ignored_update_version.as_deref(), Some("v1.13.33"));
    }

    /// 预览版更新偏好:老库没这个键按 `None`(跟随当前运行版本)读,`None` 不写进 JSON;
    /// 显式开启/关闭后键名是 `includePrereleaseUpdates`,能往返。
    #[test]
    fn include_prerelease_updates_缺省为空且能往返() {
        assert_eq!(AppConfig::default().include_prerelease_updates, None);
        let legacy: AppConfig = serde_json::from_str(
            r#"{"projects": [], "defaultShell": "cmd", "availableShells": []}"#,
        )
        .unwrap();
        assert_eq!(legacy.include_prerelease_updates, None);
        let json = serde_json::to_value(&legacy).unwrap();
        assert!(
            json.get("includePrereleaseUpdates").is_none(),
            "None 不写进库"
        );

        for flag in [true, false] {
            let cfg = AppConfig {
                include_prerelease_updates: Some(flag),
                ..AppConfig::default()
            };
            let json = serde_json::to_value(&cfg).unwrap();
            assert_eq!(json["includePrereleaseUpdates"], serde_json::json!(flag));
            let back: AppConfig = serde_json::from_value(json).unwrap();
            assert_eq!(back.include_prerelease_updates, Some(flag));
        }
    }

    /// 扩展下载地址模板:老库没这个键按默认地址读,`None` 不写进 JSON;
    /// 置位后键名是 `extensionsDownloadUrl`,能往返。
    #[test]
    fn extensions_download_url_缺省为空且能往返() {
        assert_eq!(AppConfig::default().extensions_download_url, None);
        let legacy: AppConfig = serde_json::from_str(
            r#"{"projects": [], "defaultShell": "cmd", "availableShells": []}"#,
        )
        .unwrap();
        assert_eq!(legacy.extensions_download_url, None);
        let json = serde_json::to_value(&legacy).unwrap();
        assert!(json.get("extensionsDownloadUrl").is_none(), "None 不写进库");

        let mirror = AppConfig {
            extensions_download_url: Some("https://mirror.example/{tag}/{asset}".into()),
            ..AppConfig::default()
        };
        let json = serde_json::to_value(&mirror).unwrap();
        assert_eq!(
            json["extensionsDownloadUrl"],
            serde_json::json!("https://mirror.example/{tag}/{asset}")
        );
        let back: AppConfig = serde_json::from_value(json).unwrap();
        assert_eq!(
            back.extensions_download_url.as_deref(),
            Some("https://mirror.example/{tag}/{asset}")
        );
    }

    /// 快捷键覆盖表:老库没这个键读出空表(键位与改动前一样),空表不写进 JSON;
    /// 键名是 `hotkeyOverrides`,解绑用的空串与认不出的 id 都原样往返(前向兼容)。
    #[test]
    fn hotkey_overrides_缺省为空且原样往返() {
        assert!(AppConfig::default().hotkey_overrides.is_empty());
        let legacy: AppConfig = serde_json::from_str(
            r#"{"projects": [], "defaultShell": "cmd", "availableShells": []}"#,
        )
        .unwrap();
        assert!(legacy.hotkey_overrides.is_empty());
        let json = serde_json::to_value(&legacy).unwrap();
        assert!(json.get("hotkeyOverrides").is_none(), "空表不写进库");

        let mut overrides = BTreeMap::new();
        overrides.insert("newTerminal".to_string(), "ctrl-alt-t".to_string());
        overrides.insert("terminalSearch".to_string(), String::new());
        overrides.insert("someFutureAction".to_string(), "ctrl-alt-q".to_string());
        let config = AppConfig {
            hotkey_overrides: overrides.clone(),
            ..AppConfig::default()
        };
        let json = serde_json::to_value(&config).unwrap();
        assert_eq!(
            json["hotkeyOverrides"]["terminalSearch"],
            serde_json::json!("")
        );
        let back: AppConfig = serde_json::from_value(json).unwrap();
        assert_eq!(back.hotkey_overrides, overrides);
    }

    /// 页签标题跟随 shell:纯增量字段 —— `None` 时不写进 JSON（不污染存量配置），
    /// 显式 `false` 要能往返，键名是 camelCase 的 `tabTitleFollowsShell`。
    #[test]
    fn tab_title_follows_shell_是纯增量字段() {
        let legacy = r#"{
            "projects": [],
            "defaultShell": "cmd",
            "availableShells": []
        }"#;
        let mut config: AppConfig = serde_json::from_str(legacy).unwrap();
        assert!(
            config.tab_title_follows_shell.is_none(),
            "没这个键 = 没设过,由 UI 层按默认开启处理"
        );
        assert!(
            !serde_json::to_string(&config)
                .unwrap()
                .contains("tabTitleFollowsShell"),
            "没设过时不该污染持久化配置"
        );
        assert!(AppConfig::default().tab_title_follows_shell.is_none());

        config.tab_title_follows_shell = Some(false);
        let json = serde_json::to_string(&config).unwrap();
        assert!(json.contains(r#""tabTitleFollowsShell":false"#));
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.tab_title_follows_shell, Some(false));
    }

    /// 关闭终端前确认默认开:`Default` 与「库里没这个键」两条路都得是 true(老用户升级后
    /// 行为不变),用户关掉后存的显式 `false` 要能往返,键名是 camelCase 的 `confirmTerminalClose`。
    #[test]
    fn confirm_terminal_close_缺键时默认开且显式关能往返() {
        assert!(AppConfig::default().confirm_terminal_close);
        let missing: AppConfig = serde_json::from_str(
            r#"{"projects": [], "defaultShell": "cmd", "availableShells": []}"#,
        )
        .unwrap();
        assert!(
            missing.confirm_terminal_close,
            "没这个键 = 从没选过,照旧确认"
        );

        let config = AppConfig {
            confirm_terminal_close: false,
            ..Default::default()
        };
        let json = serde_json::to_string(&config).unwrap();
        assert!(json.contains(r#""confirmTerminalClose":false"#));
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert!(
            !parsed.confirm_terminal_close,
            "显式 false 不许被默认值盖掉"
        );
    }

    /// 长文本转存「只在 AI 会话里」默认开:`Default` 与库里没这个键(升级上来的老库)都是
    /// true;用户关掉后的显式 `false` 要能往返,键名是 camelCase 的 `longPasteAiOnly`。
    #[test]
    fn long_paste_ai_only_缺键时默认开且显式关能往返() {
        assert!(AppConfig::default().long_paste_ai_only);
        let missing: AppConfig = serde_json::from_str(
            r#"{"projects": [], "defaultShell": "cmd", "availableShells": []}"#,
        )
        .unwrap();
        assert!(
            missing.long_paste_ai_only,
            "老库没这个键 = 按新口径只在 AI 会话里转存"
        );

        let config = AppConfig {
            long_paste_ai_only: false,
            ..Default::default()
        };
        let json = serde_json::to_string(&config).unwrap();
        assert!(json.contains(r#""longPasteAiOnly":false"#));
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert!(!parsed.long_paste_ai_only, "显式 false 不许被默认值盖掉");
    }

    /// OSC 52 剪贴板权限:写入默认开、读取默认关;老库缺键按新默认,显式切换能完整往返。
    #[test]
    fn osc52_权限默认允许写禁止读且显式值能往返() {
        let def = AppConfig::default();
        assert!(def.osc52_write);
        assert!(!def.osc52_read);

        let missing: AppConfig = serde_json::from_str(
            r#"{"projects": [], "defaultShell": "cmd", "availableShells": []}"#,
        )
        .unwrap();
        assert!(missing.osc52_write, "老库缺键时默认允许 OSC 52 写入");
        assert!(!missing.osc52_read, "老库缺键时默认禁止 OSC 52 读取");

        let custom = AppConfig {
            osc52_write: false,
            osc52_read: true,
            ..Default::default()
        };
        let json = serde_json::to_string(&custom).unwrap();
        assert!(json.contains(r#""osc52Write":false"#), "{json}");
        assert!(json.contains(r#""osc52Read":true"#), "{json}");
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert!(!parsed.osc52_write);
        assert!(parsed.osc52_read);
    }

    /// Markdown 目录栏开合:纯增量字段,没设过不写进 JSON,设过能往返,键名 camelCase。
    #[test]
    fn md_outline_visible_是纯增量字段() {
        let mut config = AppConfig::default();
        assert!(config.md_outline_visible.is_none());
        assert!(
            !serde_json::to_string(&config)
                .unwrap()
                .contains("mdOutlineVisible")
        );
        config.md_outline_visible = Some(false);
        let json = serde_json::to_string(&config).unwrap();
        assert!(json.contains(r#""mdOutlineVisible":false"#));
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.md_outline_visible, Some(false));
    }

    /// HTML / Markdown 文件页上限:纯增量字段(没设过不写进 JSON,键名 camelCase),
    /// 缺省 10 MB,手改出的越界值钳回 1..=100,换算按 1024 × 1024。
    #[test]
    fn preview_file_max_mb_是纯增量字段且钳在区间内() {
        let mut config = AppConfig::default();
        assert!(config.preview_file_max_mb.is_none());
        assert!(
            !serde_json::to_string(&config)
                .unwrap()
                .contains("previewFileMaxMb")
        );
        assert_eq!(config.preview_file_max_mb(), DEFAULT_PREVIEW_FILE_MAX_MB);
        assert_eq!(config.preview_file_max_bytes(), 10 * 1024 * 1024);

        config.preview_file_max_mb = Some(25);
        let json = serde_json::to_string(&config).unwrap();
        assert!(json.contains(r#""previewFileMaxMb":25"#), "{json}");
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.preview_file_max_mb, Some(25));
        assert_eq!(parsed.preview_file_max_bytes(), 25 * 1024 * 1024);

        config.preview_file_max_mb = Some(0);
        assert_eq!(config.preview_file_max_mb(), 1);
        config.preview_file_max_mb = Some(100_000);
        assert_eq!(config.preview_file_max_mb(), 100);
    }

    /// 聊天外观 / 行为（B1）：六个纯增量字段，没设过不写进 JSON、键名 camelCase，
    /// 缺省值与 orca 一致，越界值钳回区间。
    #[test]
    fn 聊天外观字段是纯增量字段且钳在区间内() {
        let mut config = AppConfig::default();
        let json = serde_json::to_string(&config).unwrap();
        for key in [
            "chatCodeFontSize",
            "chatLineHeight",
            "chatContrast",
            "chatFontFamily",
            "chatScrollToLatestOnSend",
            "chatMarkNewMessages",
        ] {
            assert!(!json.contains(key), "{key} 缺省不该落盘");
        }
        assert_eq!(config.resolved_chat_code_font_size(), 12);
        assert_eq!(config.resolved_chat_line_height(), 1.5);
        assert_eq!(config.resolved_chat_contrast(), 100);
        assert!(config.resolved_chat_scroll_to_latest_on_send());
        assert!(config.resolved_chat_mark_new_messages());

        config.chat_code_font_size = Some(14);
        config.chat_line_height = Some(1.8);
        config.chat_contrast = Some(120);
        config.chat_font_family = Some("'Inter', sans-serif".into());
        config.chat_scroll_to_latest_on_send = Some(false);
        config.chat_mark_new_messages = Some(false);
        let json = serde_json::to_string(&config).unwrap();
        assert!(json.contains(r#""chatCodeFontSize":14"#), "{json}");
        assert!(json.contains(r#""chatLineHeight":1.8"#), "{json}");
        assert!(json.contains(r#""chatContrast":120"#), "{json}");
        assert!(
            json.contains(r#""chatScrollToLatestOnSend":false"#),
            "{json}"
        );
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.resolved_chat_code_font_size(), 14);
        assert_eq!(parsed.resolved_chat_line_height(), 1.8);
        assert_eq!(parsed.resolved_chat_contrast(), 120);
        assert_eq!(
            parsed.chat_font_family.as_deref(),
            Some("'Inter', sans-serif")
        );
        assert!(!parsed.resolved_chat_scroll_to_latest_on_send());
        assert!(!parsed.resolved_chat_mark_new_messages());

        config.chat_code_font_size = Some(99);
        config.chat_line_height = Some(9.0);
        config.chat_contrast = Some(1);
        assert_eq!(config.resolved_chat_code_font_size(), 24);
        assert_eq!(config.resolved_chat_line_height(), 2.2);
        assert_eq!(config.resolved_chat_contrast(), 50);
        config.chat_line_height = Some(f64::NAN);
        assert_eq!(config.resolved_chat_line_height(), 1.5);
    }

    /// SSH 快速连接面板的折叠分组:纯增量字段,空表不写进 JSON,设过能往返
    /// (未分组桶记空串,空串也得原样往返),键名 camelCase。
    #[test]
    fn ssh_menu_collapsed_groups_是纯增量字段() {
        let mut config = AppConfig::default();
        assert!(config.ssh_menu_collapsed_groups.is_empty());
        assert!(
            !serde_json::to_string(&config)
                .unwrap()
                .contains("sshMenuCollapsedGroups")
        );
        config.ssh_menu_collapsed_groups = vec!["内网".into(), String::new()];
        let json = serde_json::to_string(&config).unwrap();
        assert!(json.contains(r#""sshMenuCollapsedGroups":["内网",""]"#));
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(
            parsed.ssh_menu_collapsed_groups,
            vec!["内网".to_string(), String::new()]
        );
    }

    /// 终端帧率两项:纯增量字段,没设过不写进 JSON,设过能往返,键名 camelCase。
    #[test]
    fn terminal_fps_是纯增量字段() {
        let legacy = r#"{
            "projects": [],
            "defaultShell": "cmd",
            "availableShells": []
        }"#;
        let mut config: AppConfig = serde_json::from_str(legacy).unwrap();
        assert!(config.terminal_fps_foreground.is_none());
        assert!(config.terminal_fps_background.is_none());
        let json = serde_json::to_string(&config).unwrap();
        assert!(!json.contains("terminalFps"), "没设过时不该污染持久化配置");

        config.terminal_fps_foreground = Some(60);
        config.terminal_fps_background = Some(10);
        let json = serde_json::to_string(&config).unwrap();
        assert!(json.contains(r#""terminalFpsForeground":60"#));
        assert!(json.contains(r#""terminalFpsBackground":10"#));
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.terminal_fps_foreground, Some(60));
        assert_eq!(parsed.terminal_fps_background, Some(10));
    }

    #[test]
    fn download_dir_is_backward_compatible_and_round_trips() {
        let legacy = r#"{
            "projects": [],
            "defaultShell": "cmd",
            "availableShells": []
        }"#;
        let mut config: AppConfig = serde_json::from_str(legacy).unwrap();
        assert!(config.download_dir.is_none());
        assert!(
            !serde_json::to_string(&config)
                .unwrap()
                .contains("downloadDir"),
            "跟随系统默认时不应污染持久化配置"
        );

        config.download_dir = Some("/chosen/downloads".into());
        let json = serde_json::to_string(&config).unwrap();
        assert!(json.contains(r#""downloadDir":"/chosen/downloads""#));
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.download_dir.as_deref(), Some("/chosen/downloads"));
    }

    #[test]
    fn download_dir_resolution_prefers_override_then_system_then_home() {
        let configured = std::env::temp_dir().join("chosen");
        let configured_text = configured.to_string_lossy().into_owned();
        let override_path = resolve_download_dir_with(
            Some(&configured_text),
            Some(PathBuf::from("system")),
            Some(PathBuf::from("home")),
        )
        .unwrap();
        assert_eq!(override_path, configured);

        let system = resolve_download_dir_with(
            None,
            Some(PathBuf::from("system")),
            Some(PathBuf::from("home")),
        )
        .unwrap();
        assert_eq!(system, PathBuf::from("system"));

        let fallback = resolve_download_dir_with(None, None, Some(PathBuf::from("home"))).unwrap();
        assert_eq!(fallback, PathBuf::from("home").join("Downloads"));
        assert!(resolve_download_dir_with(None, None, None).is_err());

        let config = AppConfig {
            download_dir: Some("relative".into()),
            ..AppConfig::default()
        };
        assert!(config.resolved_download_dir().is_err());
    }

    #[test]
    fn download_dir_validation_rejects_invalid_targets_and_cleans_probe() {
        let root = unique_test_root("download-dir-validation");
        AppConfig::validate_download_dir(&root).unwrap();
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);

        let file = root.join("not-a-directory");
        fs::write(&file, b"x").unwrap();
        assert!(AppConfig::validate_download_dir(&file).is_err());
        assert!(AppConfig::validate_download_dir(&root.join("missing")).is_err());
        assert!(AppConfig::validate_download_dir(Path::new("relative")).is_err());

        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn font_family_round_trip() {
        let json = r#"{
            "projects": [],
            "defaultShell": "cmd",
            "availableShells": [],
            "uiFontSize": 13,
            "terminalFontSize": 14,
            "uiFontFamily": "Arial, sans-serif",
            "terminalFontFamily": "'JetBrainsMono Nerd Font', monospace",
            "terminalCjkFontFamily": "Sarasa Fixed SC"
        }"#;
        let config: AppConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.ui_font_family.as_deref(), Some("Arial, sans-serif"));
        assert_eq!(
            config.terminal_font_family.as_deref(),
            Some("'JetBrainsMono Nerd Font', monospace")
        );
        assert_eq!(
            config.terminal_cjk_font_family.as_deref(),
            Some("Sarasa Fixed SC")
        );
    }

    #[test]
    fn font_family_absent_is_none() {
        let json = r#"{
            "projects": [],
            "defaultShell": "cmd",
            "availableShells": [],
            "uiFontSize": 13,
            "terminalFontSize": 14
        }"#;
        let config: AppConfig = serde_json::from_str(json).unwrap();
        assert!(config.ui_font_family.is_none());
        assert!(config.terminal_font_family.is_none());
        assert!(config.terminal_cjk_font_family.is_none());
    }

    /// `locale` 是纯增量字段:旧 config.json 没有它照样读得进来,没设过时不写盘
    /// (Tauri 版读到多余键会静默忽略,但少写一个键更省心),设过之后原样往返。
    #[test]
    fn locale_是纯增量字段() {
        let legacy = r#"{
            "projects": [],
            "defaultShell": "cmd",
            "availableShells": [],
            "uiFontSize": 13,
            "terminalFontSize": 14
        }"#;
        let config: AppConfig = serde_json::from_str(legacy).unwrap();
        assert!(config.locale.is_none(), "旧配置没有该字段不许炸");
        let json = serde_json::to_string(&config).unwrap();
        assert!(
            !json.contains("locale"),
            "没选过语言就不该往磁盘上写这个键: {json}"
        );

        let with_locale = r#"{
            "projects": [],
            "defaultShell": "cmd",
            "availableShells": [],
            "uiFontSize": 13,
            "terminalFontSize": 14,
            "locale": "en"
        }"#;
        let config: AppConfig = serde_json::from_str(with_locale).unwrap();
        assert_eq!(config.locale.as_deref(), Some("en"));
        let reparsed: AppConfig =
            serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(reparsed.locale.as_deref(), Some("en"), "取值原样往返");
    }

    /// 取值认不出来时**不许**让整份配置反序列化失败 —— 那会连带丢掉项目列表。
    /// 合法性由使用点(`mt_i18n::Locale::from_code`)判,这里只保证读得进来。
    #[test]
    fn locale_取值非法不拖垮整份配置() {
        let json = r#"{
            "projects": [{"id": "1", "name": "test", "path": "/tmp"}],
            "defaultShell": "cmd",
            "availableShells": [],
            "uiFontSize": 13,
            "terminalFontSize": 14,
            "locale": "fr"
        }"#;
        let config: AppConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.projects.len(), 1, "项目列表不受连累");
        assert_eq!(config.locale.as_deref(), Some("fr"));
    }

    /// 用量面板六个偏好键是纯增量字段:旧 config.json 读得进来、没设过不写盘、
    /// 设过之后原样往返(与 `locale_是纯增量字段` 同一条口径)。
    #[test]
    fn 用量偏好是纯增量字段() {
        let legacy = r#"{
            "projects": [],
            "defaultShell": "cmd",
            "availableShells": [],
            "uiFontSize": 13,
            "terminalFontSize": 14
        }"#;
        let config: AppConfig = serde_json::from_str(legacy).unwrap();
        assert!(config.usage_scope.is_none());
        assert!(config.usage_range.is_none());
        assert!(config.usage_project.is_none());
        assert!(config.usage_auto_refresh.is_none());
        assert!(config.usage_custom_from.is_none());
        assert!(config.usage_custom_to.is_none());
        assert!(config.usage_log_columns.is_none());
        let json = serde_json::to_string(&config).unwrap();
        assert!(
            !json.contains("usage"),
            "没设过就不该往磁盘上写这些键: {json}"
        );

        let with_prefs = r#"{
            "projects": [],
            "defaultShell": "cmd",
            "availableShells": [],
            "uiFontSize": 13,
            "terminalFontSize": 14,
            "usageScope": "codex",
            "usageRange": "custom",
            "usageProject": "D:\\Git\\x",
            "usageAutoRefresh": 30,
            "usageCustomFrom": "2026-01-01",
            "usageCustomTo": "2026-02-01"
        }"#;
        let config: AppConfig = serde_json::from_str(with_prefs).unwrap();
        let reparsed: AppConfig =
            serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(reparsed.usage_scope.as_deref(), Some("codex"));
        assert_eq!(reparsed.usage_range.as_deref(), Some("custom"));
        assert_eq!(reparsed.usage_project.as_deref(), Some("D:\\Git\\x"));
        assert_eq!(reparsed.usage_auto_refresh, Some(30));
        assert_eq!(reparsed.usage_custom_from.as_deref(), Some("2026-01-01"));
        assert_eq!(reparsed.usage_custom_to.as_deref(), Some("2026-02-01"));
    }

    /// 用量偏好被手改成坏值时**不许**拖垮整份配置 —— 合法性交给使用点的白名单。
    #[test]
    fn 用量偏好取值非法不拖垮整份配置() {
        let json = r#"{
            "projects": [{"id": "1", "name": "test", "path": "/tmp"}],
            "defaultShell": "cmd",
            "availableShells": [],
            "uiFontSize": 13,
            "terminalFontSize": 14,
            "usageScope": "gemini",
            "usageRange": "all",
            "usageAutoRefresh": 7,
            "usageCustomFrom": "昨天"
        }"#;
        let config: AppConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.projects.len(), 1, "项目列表不受连累");
        assert_eq!(config.usage_scope.as_deref(), Some("gemini"));
        assert_eq!(config.usage_range.as_deref(), Some("all"));
        assert_eq!(config.usage_auto_refresh, Some(7));
    }

    /// 会话扫描停用名单是纯增量字段:老配置读得进来(= 全扫)、空表不写盘、
    /// 认不出的名字(新版本写的)原样往返。
    #[test]
    fn 会话扫描停用名单是纯增量字段() {
        let legacy = r#"{
            "projects": [],
            "defaultShell": "cmd",
            "availableShells": [],
            "uiFontSize": 13,
            "terminalFontSize": 14
        }"#;
        let config: AppConfig = serde_json::from_str(legacy).unwrap();
        assert!(config.session_scan_disabled.is_empty());
        let json = serde_json::to_string(&config).unwrap();
        assert!(
            !json.contains("sessionScanDisabled"),
            "没停用过就不该往磁盘上写这个键: {json}"
        );

        let with_list = r#"{
            "projects": [],
            "defaultShell": "cmd",
            "availableShells": [],
            "uiFontSize": 13,
            "terminalFontSize": 14,
            "sessionScanDisabled": ["codex", "grok", "未来的某家"]
        }"#;
        let config: AppConfig = serde_json::from_str(with_list).unwrap();
        let reparsed: AppConfig =
            serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(
            reparsed.session_scan_disabled,
            ["codex", "grok", "未来的某家"]
        );
    }

    #[test]
    fn terminal_ligatures_round_trip() {
        let json = r#"{
            "projects": [],
            "defaultShell": "cmd",
            "availableShells": [],
            "uiFontSize": 13,
            "terminalFontSize": 14,
            "terminalLigatures": true
        }"#;
        let config: AppConfig = serde_json::from_str(json).unwrap();
        assert!(config.terminal_ligatures);

        let serialized = serde_json::to_string(&config).unwrap();
        let reparsed: AppConfig = serde_json::from_str(&serialized).unwrap();
        assert!(reparsed.terminal_ligatures);
    }

    #[test]
    fn terminal_ligatures_absent_defaults_false() {
        let json = r#"{
            "projects": [],
            "defaultShell": "cmd",
            "availableShells": [],
            "uiFontSize": 13,
            "terminalFontSize": 14
        }"#;
        let config: AppConfig = serde_json::from_str(json).unwrap();
        assert!(!config.terminal_ligatures);
    }

    #[test]
    fn old_config_without_layout_deserializes() {
        let json = r#"{
            "projects": [{"id": "1", "name": "test", "path": "/tmp"}],
            "defaultShell": "cmd",
            "availableShells": [{"name": "cmd", "command": "cmd"}],
            "uiFontSize": 13,
            "terminalFontSize": 14
        }"#;
        let config: AppConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.projects.len(), 1);
        assert!(config.projects[0].saved_layout.is_none());
    }

    #[test]
    fn old_config_without_groups_deserializes() {
        let json = r#"{
            "projects": [{"id": "1", "name": "test", "path": "/tmp"}],
            "defaultShell": "cmd",
            "availableShells": [{"name": "cmd", "command": "cmd"}],
            "uiFontSize": 13,
            "terminalFontSize": 14
        }"#;
        let config: AppConfig = serde_json::from_str(json).unwrap();
        assert!(config.project_tree.is_none());
        assert!(config.project_groups.is_none());
        assert!(config.project_ordering.is_none());
    }

    /// **布局字段只读不写**:磁盘归属已经换给 `layout.db`(见 `mt-layout`),
    /// config.json 再写这些键就成了两个来源互相打架 —— 用户拖完分隔条、
    /// 布局库写了新值,而后任意一次配置保存又会把旧值原样刷回去。
    ///
    /// 这一条钉的是决议本身,删字段那一版把整个测试一起删掉即可。
    #[test]
    fn 布局字段不再序列化() {
        let config = AppConfig {
            layout_sizes: Some(vec![20.0, 60.0, 20.0]),
            middle_column_sizes: Some(vec![50.0, 50.0]),
            middle_column_visible: false,
            right_drawer_width: Some(400.0),
            projects: vec![ProjectConfig {
                saved_layout: Some(SavedProjectLayout {
                    tabs: vec![SavedTab {
                        custom_title: None,
                        split_layout: SavedSplitNode::Leaf {
                            active_pane_index: None,
                            pane: None,
                            panes: vec![SavedPane {
                                shell_name: "cmd".into(),
                                cwd: None,
                                ai_session: None,
                                agent_session_id: None,
                            }],
                        },
                    }],
                    active_tab_index: 0,
                }),
                ..ProjectConfig::new("p1", "proj", "/tmp")
            }],
            ..Default::default()
        };

        let json = serde_json::to_string(&config).unwrap();
        for key in [
            "savedLayout",
            "layoutSizes",
            "middleColumnSizes",
            "middleColumnVisible",
            "rightDrawerWidth",
        ] {
            assert!(!json.contains(key), "{key} 不该再写进 config.json: {json}");
        }
    }

    /// 反过来:存量 config.json 里的这些键仍要**读得进来** —— 那是一次性迁移
    /// 进 `layout.db` 的唯一入口,读不出来存量用户的布局就直接蒸发了。
    #[test]
    fn 存量布局字段仍读得进来() {
        let json = r#"{
            "projects": [{
                "id": "1", "name": "test", "path": "/tmp",
                "savedLayout": {
                    "tabs": [{"splitLayout": {"type": "leaf", "panes": [{"shellName": "cmd"}]}}],
                    "activeTabIndex": 0
                }
            }],
            "defaultShell": "cmd",
            "availableShells": [{"name": "cmd", "command": "cmd"}],
            "layoutSizes": [20, 60, 20],
            "middleColumnSizes": [40, 60],
            "middleColumnVisible": false,
            "rightDrawerWidth": 400
        }"#;
        let config: AppConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.layout_sizes, Some(vec![20.0, 60.0, 20.0]));
        assert_eq!(config.middle_column_sizes, Some(vec![40.0, 60.0]));
        assert!(!config.middle_column_visible);
        assert_eq!(config.right_drawer_width, Some(400.0));
        let layout = config.projects[0].saved_layout.as_ref().unwrap();
        assert_eq!(layout.tabs.len(), 1);
    }

    #[test]
    fn layout_round_trip() {
        let layout = SavedProjectLayout {
            tabs: vec![SavedTab {
                custom_title: Some("test".into()),
                split_layout: SavedSplitNode::Split {
                    direction: "horizontal".into(),
                    children: vec![
                        SavedSplitNode::Leaf {
                            active_pane_index: None,
                            pane: None,
                            panes: vec![SavedPane {
                                shell_name: "cmd".into(),
                                cwd: None,
                                ai_session: None,
                                agent_session_id: None,
                            }],
                        },
                        SavedSplitNode::Leaf {
                            active_pane_index: None,
                            pane: None,
                            panes: vec![SavedPane {
                                shell_name: "powershell".into(),
                                cwd: None,
                                ai_session: None,
                                agent_session_id: None,
                            }],
                        },
                    ],
                    sizes: vec![50.0, 50.0],
                },
            }],
            active_tab_index: 0,
        };
        let json = serde_json::to_string(&layout).unwrap();
        let parsed: SavedProjectLayout = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.tabs.len(), 1);
        assert_eq!(parsed.active_tab_index, 0);
    }

    #[test]
    fn migrate_old_groups_to_tree() {
        let json = r#"{
            "projects": [
                {"id": "p1", "name": "proj1", "path": "/tmp/1"},
                {"id": "p2", "name": "proj2", "path": "/tmp/2"}
            ],
            "projectGroups": [{"id": "g1", "name": "Group1", "collapsed": false, "projectIds": ["p1"]}],
            "projectOrdering": ["g1", "p2"],
            "defaultShell": "cmd",
            "availableShells": [{"name": "cmd", "command": "cmd"}],
            "uiFontSize": 13,
            "terminalFontSize": 14
        }"#;
        let config: AppConfig = serde_json::from_str(json).unwrap();
        let config = migrate_config(config);
        assert!(config.project_tree.is_some());
        assert!(config.project_groups.is_none());
        assert!(config.project_ordering.is_none());
        let tree = config.project_tree.unwrap();
        assert_eq!(tree.len(), 2);
    }

    /// 撞号事故留下的树:`[G[proj-1], proj-1]`(旧项目在组里那条被挪进目标组、
    /// 根层追加的那条成了残留)。读盘时只留深度优先第一处,分组本身与其它项目不动。
    #[test]
    fn migrate_config_去掉树里重复的项目id只留第一处() {
        let json = r#"{
            "projects": [
                {"id": "proj-1", "name": "b", "path": "/tmp/b"},
                {"id": "p2", "name": "p2", "path": "/tmp/2"}
            ],
            "projectTree": [
                "p2",
                {"id": "g1", "name": "G", "collapsed": false, "children": ["proj-1", "p2"]},
                "proj-1"
            ],
            "defaultShell": "cmd",
            "availableShells": [{"name": "cmd", "command": "cmd"}],
            "uiFontSize": 13,
            "terminalFontSize": 14
        }"#;
        let config = migrate_config(serde_json::from_str(json).unwrap());
        let tree = config.project_tree.unwrap();
        let dump = serde_json::to_string(&tree).unwrap();
        assert_eq!(
            dump,
            r#"["p2",{"id":"g1","name":"G","collapsed":false,"children":["proj-1"]}]"#
        );
    }

    fn unique_test_root(label: &str) -> PathBuf {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("mini-term-test-{label}-{ts}"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn read_config_from_recovers_from_backup_when_main_corrupted() {
        let root = unique_test_root("read-bak-recover");
        let path = root.join("config.json");
        fs::write(&path, "{ corrupted").unwrap();
        let valid = serde_json::to_string(&AppConfig {
            default_shell: "bak-shell".into(),
            ..AppConfig::default()
        })
        .unwrap();
        fs::write(root.join("config.json.bak"), &valid).unwrap();

        let got = read_config_from(&path).unwrap().unwrap();
        assert_eq!(got.default_shell, "bak-shell");
    }

    #[test]
    fn read_config_from_errors_when_main_and_backup_both_unusable() {
        let root = unique_test_root("read-bak-none");
        let path = root.join("config.json");
        fs::write(&path, "{ corrupted").unwrap();
        assert!(read_config_from(&path).is_err());
    }

    #[test]
    fn read_config_from_none_when_missing() {
        let root = unique_test_root("read-missing");
        assert!(
            read_config_from(&root.join("config.json"))
                .unwrap()
                .is_none()
        );
    }

    // NOTE: 这里曾有 `corrupted_main_never_backed_up`(钉 config.json 的 .bak 轮换
    // 判据)。配置搬进 config.db 后那条路径不存在了,备份语义改由
    // `db::tests::备份可用于恢复` / `无备份时损坏必须报错` 钉住。

    #[test]
    fn env_vars_round_trip() {
        let json = r#"{
            "projects": [{
                "id": "p1",
                "name": "proj1",
                "path": "/tmp/1",
                "envVars": [
                    {"key": "FOO", "value": "bar", "enabled": true},
                    {"key": "API_KEY", "value": "sk-xxx", "enabled": false},
                    {"key": "EMPTY", "value": ""}
                ]
            }],
            "defaultShell": "cmd",
            "availableShells": [{"name": "cmd", "command": "cmd"}],
            "uiFontSize": 13,
            "terminalFontSize": 14
        }"#;
        let config: AppConfig = serde_json::from_str(json).unwrap();
        let env_vars = &config.projects[0].env_vars;
        assert_eq!(env_vars.len(), 3);
        assert_eq!(env_vars[0].key, "FOO");
        assert_eq!(env_vars[0].value, "bar");
        assert!(env_vars[0].enabled);
        assert!(!env_vars[1].enabled);
        // enabled 字段缺省时默认 true
        assert_eq!(env_vars[2].key, "EMPTY");
        assert_eq!(env_vars[2].value, "");
        assert!(env_vars[2].enabled);

        // round-trip:再序列化再反序列化,字段顺序与值保持
        let serialized = serde_json::to_string(&config).unwrap();
        let reparsed: AppConfig = serde_json::from_str(&serialized).unwrap();
        assert_eq!(reparsed.projects[0].env_vars.len(), 3);
        assert_eq!(reparsed.projects[0].env_vars[1].value, "sk-xxx");
    }

    #[test]
    fn env_vars_absent_is_empty_and_not_serialized() {
        // 旧 config.json 无 envVars 字段 → 默认空 Vec
        let json = r#"{
            "projects": [{"id": "p1", "name": "proj1", "path": "/tmp/1"}],
            "defaultShell": "cmd",
            "availableShells": [{"name": "cmd", "command": "cmd"}],
            "uiFontSize": 13,
            "terminalFontSize": 14
        }"#;
        let config: AppConfig = serde_json::from_str(json).unwrap();
        assert!(config.projects[0].env_vars.is_empty());

        // 空 Vec 不写入 JSON,保持配置文件干净
        let serialized = serde_json::to_string(&config).unwrap();
        assert!(
            !serialized.contains("envVars"),
            "空 envVars 不应序列化进 JSON: {serialized}"
        );
    }

    /// 全局终端环境变量:缺字段读成空表、空表不落盘,有值时按 `terminalEnvVars` 往返。
    #[test]
    fn terminal_env_vars_round_trip() {
        let json = r#"{
            "projects": [],
            "defaultShell": "cmd",
            "availableShells": [{"name": "cmd", "command": "cmd"}]
        }"#;
        let mut config: AppConfig = serde_json::from_str(json).unwrap();
        assert!(config.terminal_env_vars.is_empty());
        let serialized = serde_json::to_string(&config).unwrap();
        assert!(
            !serialized.contains("terminalEnvVars"),
            "空表不应序列化: {serialized}"
        );

        config.terminal_env_vars = vec![
            ProjectEnvVar {
                key: "LANG".into(),
                value: "zh_CN.UTF-8".into(),
                enabled: true,
            },
            ProjectEnvVar {
                key: "HTTPS_PROXY".into(),
                value: "http://127.0.0.1:7890".into(),
                enabled: false,
            },
        ];
        let value = serde_json::to_value(&config).unwrap();
        assert_eq!(value["terminalEnvVars"][1]["key"], "HTTPS_PROXY");
        assert_eq!(value["terminalEnvVars"][1]["enabled"], false);
        let reparsed: AppConfig = serde_json::from_value(value).unwrap();
        assert_eq!(reparsed.terminal_env_vars, config.terminal_env_vars);
    }

    #[test]
    fn ssh_connection_id_round_trip_and_absent_default() {
        // 远程项目:sshConnectionId 有值,path 为远程 POSIX 绝对路径
        let json = r#"{
            "projects": [
                {"id": "p1", "name": "remote", "path": "/home/u/proj", "sshConnectionId": "conn-1"},
                {"id": "p2", "name": "local", "path": "D:\\Git\\x"}
            ],
            "defaultShell": "cmd",
            "availableShells": [{"name": "cmd", "command": "cmd"}],
            "uiFontSize": 13,
            "terminalFontSize": 14
        }"#;
        let config: AppConfig = serde_json::from_str(json).unwrap();
        assert_eq!(
            config.projects[0].ssh_connection_id.as_deref(),
            Some("conn-1")
        );
        assert_eq!(config.projects[0].path, "/home/u/proj");
        // 旧配置无该字段 → None(向后兼容)
        assert!(config.projects[1].ssh_connection_id.is_none());

        // round-trip:camelCase 字段名保留;None 不写入 JSON
        let serialized = serde_json::to_string(&config).unwrap();
        assert!(serialized.contains("\"sshConnectionId\":\"conn-1\""));
        assert_eq!(
            serialized.matches("sshConnectionId").count(),
            1,
            "本地项目不应序列化 sshConnectionId: {serialized}"
        );
        let reparsed: AppConfig = serde_json::from_str(&serialized).unwrap();
        assert_eq!(
            reparsed.projects[0].ssh_connection_id.as_deref(),
            Some("conn-1")
        );
    }

    #[test]
    fn ssh_groups_round_trip_and_absent_default() {
        // 显式分组列表:round-trip 保留顺序
        let json = r#"{
            "projects": [],
            "defaultShell": "cmd",
            "availableShells": [],
            "uiFontSize": 13,
            "terminalFontSize": 14,
            "sshGroups": ["内网", "客户A"]
        }"#;
        let config: AppConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.ssh_groups, vec!["内网", "客户A"]);
        let serialized = serde_json::to_string(&config).unwrap();
        let reparsed: AppConfig = serde_json::from_str(&serialized).unwrap();
        assert_eq!(reparsed.ssh_groups, vec!["内网", "客户A"]);

        // 旧配置无该字段 → 空 Vec,且空时不序列化
        let old: AppConfig = serde_json::from_str(
            r#"{"projects":[],"defaultShell":"cmd","availableShells":[],"uiFontSize":13,"terminalFontSize":14}"#,
        )
        .unwrap();
        assert!(old.ssh_groups.is_empty());
        let serialized_old = serde_json::to_string(&old).unwrap();
        assert!(
            !serialized_old.contains("sshGroups"),
            "空 sshGroups 不应序列化进 JSON: {serialized_old}"
        );
    }

    /// 命令库(issue #81)的磁盘形状:camelCase、未分组不写 `group`、空库整个不写。
    #[test]
    fn command_library_round_trip_and_absent_default() {
        let json = r#"{
            "projects": [],
            "defaultShell": "cmd",
            "availableShells": [],
            "uiFontSize": 13,
            "terminalFontSize": 14,
            "commandLibrary": {
                "commands": [
                    {"id": "cmd-1", "name": "启动 hc", "command": "cd /opt/hc && ./start.sh", "group": "部署"},
                    {"id": "cmd-2", "name": "看日志", "command": "tail -f app.log"}
                ],
                "groups": ["部署", "Docker"]
            }
        }"#;
        let config: AppConfig = serde_json::from_str(json).unwrap();
        let lib = &config.command_library;
        assert_eq!(lib.commands.len(), 2);
        assert_eq!(lib.commands[0].group.as_deref(), Some("部署"));
        assert_eq!(lib.commands[1].group, None);
        assert_eq!(lib.groups, vec!["部署", "Docker"]);

        let serialized = serde_json::to_string(&config).unwrap();
        assert!(serialized.contains("\"commandLibrary\""));
        // 未分组那条不该带 `"group":null`
        assert!(!serialized.contains("\"group\":null"), "{serialized}");
        let reparsed: AppConfig = serde_json::from_str(&serialized).unwrap();
        assert_eq!(reparsed.command_library, config.command_library);

        // 旧配置无该字段 → 空库,且空库不序列化
        let old: AppConfig = serde_json::from_str(
            r#"{"projects":[],"defaultShell":"cmd","availableShells":[],"uiFontSize":13,"terminalFontSize":14}"#,
        )
        .unwrap();
        assert!(old.command_library.is_empty());
        let serialized_old = serde_json::to_string(&old).unwrap();
        assert!(
            !serialized_old.contains("commandLibrary"),
            "空命令库不应序列化进 JSON: {serialized_old}"
        );
        // 只有空分组、没有命令,也算「非空」—— 用户刚建的组不能在重启后消失
        let mut only_group = AppConfig::default();
        only_group.command_library.groups.push("部署".into());
        assert!(!only_group.command_library.is_empty());
        assert!(
            serde_json::to_string(&only_group)
                .unwrap()
                .contains("commandLibrary")
        );
    }

    #[test]
    fn ssh_connection_uses_camel_case_and_skips_none() {
        // SshConnection 是从 mt-core 复刻过来的,序列化面必须逐字段一致,
        // 否则 config.json 在新旧两套之间往返一次就会掉字段
        let conn = SshConnection {
            id: "1".into(),
            name: "prod".into(),
            host: "10.0.0.5".into(),
            port: 2222,
            user: "root".into(),
            password: None,
            identity_file: Some("/k".into()),
            group: Some("内网".into()),
            use_system_ssh: false,
            extra: Default::default(),
        };
        let json = serde_json::to_string(&conn).unwrap();
        assert!(json.contains(r#""identityFile":"/k""#), "{json}");
        assert!(!json.contains("password"), "None 不应序列化: {json}");
        // 老配置里残留的 proxyJump 之类未知字段不许拖垮反序列化
        // (它落进 `extra`,入库前由 `db.rs` 的下线字段表剥掉)
        let parsed: SshConnection = serde_json::from_str(
            r#"{"id":"1","name":"n","host":"h","port":22,"user":"u","proxyJump":"user@bastion"}"#,
        )
        .unwrap();
        assert_eq!(parsed.port, 22);
        assert!(parsed.identity_file.is_none());
    }

    #[test]
    fn mobile_relay_round_trip_and_absent_default() {
        // 有值:camelCase 字段名往返保留
        let json = r#"{
            "projects": [],
            "defaultShell": "cmd",
            "availableShells": [],
            "uiFontSize": 13,
            "terminalFontSize": 14,
            "mobileRelay": {"relayUrl": "wss://relay.example.com", "desktopKey": "s3cret"}
        }"#;
        let config: AppConfig = serde_json::from_str(json).unwrap();
        let relay = config.mobile_relay.as_ref().unwrap();
        assert_eq!(relay.relay_url, "wss://relay.example.com");
        assert_eq!(relay.desktop_key, "s3cret");
        let serialized = serde_json::to_string(&config).unwrap();
        assert!(
            serialized.contains(r#""relayUrl":"wss://relay.example.com""#)
                && serialized.contains(r#""desktopKey":"s3cret""#),
            "{serialized}"
        );
        let reparsed: AppConfig = serde_json::from_str(&serialized).unwrap();
        let relay = reparsed.mobile_relay.unwrap();
        assert_eq!(relay.relay_url, "wss://relay.example.com");
        assert_eq!(relay.desktop_key, "s3cret");

        // 旧配置无该字段 → serde 层为 None,且 None 不序列化
        let old: AppConfig = serde_json::from_str(
            r#"{"projects":[],"defaultShell":"cmd","availableShells":[],"uiFontSize":13,"terminalFontSize":14}"#,
        )
        .unwrap();
        assert!(old.mobile_relay.is_none());
        let serialized_old = serde_json::to_string(&old).unwrap();
        assert!(
            !serialized_old.contains("mobileRelay"),
            "serde 层未配置时不应序列化 mobileRelay: {serialized_old}"
        );
    }

    #[test]
    fn desktop_key_absent_defaults_to_empty_string() {
        // v1 时代的 mobileRelay 块没有 desktopKey → 空串(= 未填,中转会拒),
        // 不能因缺字段导致整个 config 解析失败
        let json = r#"{
            "projects": [],
            "defaultShell": "cmd",
            "availableShells": [],
            "uiFontSize": 13,
            "terminalFontSize": 14,
            "mobileRelay": {"relayUrl": "wss://relay.example.com"}
        }"#;
        let config: AppConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.mobile_relay.unwrap().desktop_key, "");
    }

    #[test]
    fn launchers_absent_gets_claude_and_codex_presets() {
        // 旧 mobileRelay 块无 launchers 字段 → 预置两条
        let json = r#"{
            "projects": [],
            "defaultShell": "cmd",
            "availableShells": [],
            "uiFontSize": 13,
            "terminalFontSize": 14,
            "mobileRelay": {"relayUrl": "wss://relay.example.com"}
        }"#;
        let config: AppConfig = serde_json::from_str(json).unwrap();
        let launchers = config.mobile_relay.unwrap().launchers;
        assert_eq!(launchers.len(), 2);
        assert_eq!(launchers[0].name, "Claude");
        assert_eq!(launchers[0].command, "claude");
        assert!(launchers[0].shell.is_none());
        assert_eq!(launchers[1].name, "Codex");
        assert_eq!(launchers[1].command, "codex");
    }

    #[test]
    fn migration_fills_missing_mobile_relay_block_with_presets() {
        // 整块 mobileRelay 缺失(从未用过移动端)→ 迁移补一份缺省,面板一打开就有启动器
        let config: AppConfig = serde_json::from_str(
            r#"{"projects":[],"defaultShell":"cmd","availableShells":[],"uiFontSize":13,"terminalFontSize":14}"#,
        )
        .unwrap();
        let migrated = migrate_config(config);
        let relay = migrated.mobile_relay.expect("迁移后应补上 mobileRelay");
        assert_eq!(relay.launchers.len(), 2);
        assert_eq!(relay.relay_url, "");
        assert_eq!(relay.desktop_key, "");
    }

    #[test]
    fn migration_keeps_deliberately_emptied_launcher_list() {
        // 用户把启动器删光是有意结果,迁移不能"好心"把预置塞回去
        let config: AppConfig = serde_json::from_str(
            r#"{"projects":[],"defaultShell":"cmd","availableShells":[],"uiFontSize":13,
                "terminalFontSize":14,"mobileRelay":{"relayUrl":"","desktopKey":"","launchers":[]}}"#,
        )
        .unwrap();
        let migrated = migrate_config(config);
        assert!(migrated.mobile_relay.unwrap().launchers.is_empty());
    }

    #[test]
    fn launcher_round_trip_keeps_optional_shell() {
        // shell 绑定("在 WSL bash 里跑 claude")与留空两种形态都要往返保真
        let launchers = vec![
            AiLauncher {
                id: "l1".into(),
                name: "Claude (WSL)".into(),
                shell: Some("wsl-bash".into()),
                command: "claude".into(),
            },
            AiLauncher {
                id: "l2".into(),
                name: "Codex".into(),
                shell: None,
                command: "codex --model gpt-5".into(),
            },
        ];
        let json = serde_json::to_string(&launchers).unwrap();
        assert!(json.contains(r#""shell":"wsl-bash""#), "{json}");
        assert_eq!(
            json.matches("shell").count(),
            1,
            "未绑定 shell 的启动器不应序列化该字段: {json}"
        );
        let parsed: Vec<AiLauncher> = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, launchers);
    }

    #[test]
    fn legacy_cc_connect_field_is_ignored_and_dropped_on_save() {
        // cc-connect 集成已移除:带 ccConnect 字段的旧 config.json 必须静默加载
        // (serde 默认忽略未知字段),且重新序列化后该字段消失(升级无感自动清除)。
        let json = r#"{
            "projects": [],
            "defaultShell": "cmd",
            "availableShells": [],
            "uiFontSize": 13,
            "terminalFontSize": 14,
            "ccConnect": {
                "exePath": "C:\\tools\\cc-connect.exe",
                "configPath": "",
                "autoStart": true,
                "extraArgs": ["--verbose"],
                "projectLinks": {"p1": "proj-one"}
            }
        }"#;
        let config: AppConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.default_shell, "cmd");

        let serialized = serde_json::to_string(&config).unwrap();
        assert!(
            !serialized.contains("ccConnect"),
            "保存后不应残留 ccConnect 字段: {serialized}"
        );
    }

    #[test]
    fn nested_tree_round_trip() {
        let tree = vec![
            ProjectTreeItem::ProjectId("p1".into()),
            ProjectTreeItem::Group(ProjectGroup {
                id: "g1".into(),
                name: "Group1".into(),
                collapsed: false,
                children: vec![
                    ProjectTreeItem::ProjectId("p2".into()),
                    ProjectTreeItem::Group(ProjectGroup {
                        id: "g2".into(),
                        name: "Sub".into(),
                        collapsed: true,
                        children: vec![ProjectTreeItem::ProjectId("p3".into())],
                    }),
                ],
            }),
        ];
        let json = serde_json::to_string(&tree).unwrap();
        let parsed: Vec<ProjectTreeItem> = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.len(), 2);
    }

    // --- 写盘令牌(原 Tauri managed state ConfigToken 的等价物)---

    #[test]
    fn save_rejected_without_load() {
        // 没 load 过 → 令牌 0 → 恒拒绝,磁盘上不该出现 config.json
        let root = unique_test_root("token-never-loaded");
        let store = ConfigStore::at(root.join("config.json"));
        assert_eq!(store.current_token(), 0);
        let err = store.save(0, &AppConfig::default()).unwrap_err();
        assert!(matches!(err, SaveError::StaleToken { .. }));
        assert!(!store.path().exists());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn save_accepts_fresh_token_and_stale_one_is_rejected() {
        let root = unique_test_root("token-rotate");
        let store = ConfigStore::at(root.join("config.json"));

        let first = store.load().unwrap();
        assert_eq!(first.token, 1);
        store
            .save(
                first.token,
                &AppConfig {
                    default_shell: "first".into(),
                    ..AppConfig::default()
                },
            )
            .unwrap();

        // 别处重新加载 → 令牌轮换 → 老令牌立即作废(后写者必须重读)
        let second = store.load().unwrap();
        assert_eq!(second.token, 2);
        assert_eq!(second.config.default_shell, "first");
        let err = store.save(first.token, &AppConfig::default()).unwrap_err();
        assert!(
            matches!(
                err,
                SaveError::StaleToken {
                    provided: 1,
                    current: 2
                }
            ),
            "{err}"
        );
        // 被拒的那次不该动磁盘
        assert_eq!(store.read().default_shell, "first");
        fs::remove_dir_all(&root).ok();
    }

    /// 配置落的是 `config.db`,`config.json` 只剩 SSH 投影;每次 load 留一代库备份。
    #[test]
    fn 配置落库而_config_json_只剩投影() {
        let root = unique_test_root("save-to-db");
        let store = ConfigStore::at(root.join("config.json"));
        let token = store.load().unwrap().token;

        store
            .save(
                token,
                &AppConfig {
                    default_shell: "gen1".into(),
                    ui_font_size: 17.0,
                    ..AppConfig::default()
                },
            )
            .unwrap();

        assert!(root.join("config.db").exists(), "配置本体落在库里");
        assert!(root.join("config.db.bak").exists(), "load 后留一代库备份");
        assert_eq!(store.read().default_shell, "gen1");
        assert_eq!(store.read().ui_font_size, 17.0);

        // config.json 是投影:只有那两个键,一个设置字段都不该有
        let json = fs::read_to_string(root.join("config.json")).unwrap();
        let projection: serde_json::Value = serde_json::from_str(&json).unwrap();
        // 排序后比较:serde_json 在本工作区的 feature 统一下开了 `preserve_order`
        // (Map 是 IndexMap、保插入序),单独构建 mt-config 时却是 BTreeMap 的字典序
        // —— 断言键顺序会随「跟谁一起编译」而漂。
        let mut keys: Vec<&str> = projection
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["projects", "sshConnections"],
            "投影只该有这两个键: {json}"
        );
        assert!(
            !json.contains("defaultShell"),
            "设置不该出现在投影里: {json}"
        );
        assert!(!json.contains("uiFontSize"));

        fs::remove_dir_all(&root).ok();
    }

    /// 存量 config.json 首次启动被整份迁进库,原文件另存为 `.pre-sqlite`,
    /// 且**只迁一次** —— 迁完 config.json 就被投影覆盖,再迁一次会把库清成投影那点内容。
    #[test]
    fn 存量配置迁入库且只迁一次() {
        let root = unique_test_root("import-once");
        let path = root.join("config.json");
        let legacy = serde_json::json!({
            "projects": [
                {"id": "p1", "name": "甲", "path": "D:/a", "sshMcpEnabled": true,
                 "sshCliToken": "tok-a", "sshConnectionIds": ["c1"]},
                {"id": "p2", "name": "乙", "path": "D:/b"}
            ],
            "defaultShell": "cmd",
            "availableShells": [{"name": "cmd", "command": "cmd.exe"}],
            "uiFontSize": 15.5,
            "theme": "dark",
            "sshConnections": [
                {"id": "c1", "name": "prod", "host": "h1", "port": 22, "user": "root",
                 "password": "secret"},
                {"id": "c2", "name": "dev", "host": "h2", "port": 2222, "user": "deploy"}
            ]
        });
        fs::write(&path, serde_json::to_string_pretty(&legacy).unwrap()).unwrap();

        let store = ConfigStore::at(&path);
        let loaded = store.load().unwrap();
        assert_eq!(loaded.config.projects.len(), 2);
        assert_eq!(loaded.config.projects[0].name, "甲");
        assert_eq!(loaded.config.ui_font_size, 15.5);
        assert_eq!(loaded.config.theme, "dark");
        assert_eq!(loaded.config.ssh_connections.len(), 2);

        // 原文件存档,内容仍是完整的旧配置
        let archived = fs::read_to_string(root.join("config.json.pre-sqlite")).unwrap();
        assert!(archived.contains("uiFontSize"), "存档必须是完整旧配置");

        // 二次 load 走库,不再碰 config.json(此时它已是投影)
        let again = store.load().unwrap();
        assert_eq!(again.config.projects.len(), 2, "二次加载仍拿得到全部项目");
        assert_eq!(again.config.ui_font_size, 15.5);
        assert_eq!(again.config.theme, "dark");

        fs::remove_dir_all(&root).ok();
    }

    /// **投影必须让 sidecar 读得懂**。这里直接调 `mt-core` 那份解析器
    /// ——它就是三个 sidecar 二进制在用的同一段代码,两边隔着 crate 边界、
    /// 没有共享类型,只靠字段名对齐。少写一个 `sshCliToken` 就是 SSH 工具
    /// 集体鉴权失败,而那种故障只在装机后才暴露。
    #[test]
    fn 投影能被_sidecar_的解析器读懂() {
        let root = unique_test_root("projection-sidecar");
        let path = root.join("config.json");
        let store = ConfigStore::at(&path);
        let token = store.load().unwrap().token;

        let config = AppConfig {
            ssh_connections: vec![
                SshConnection {
                    id: "c1".into(),
                    name: "prod".into(),
                    host: "h1".into(),
                    port: 22,
                    user: "root".into(),
                    password: Some("secret".into()),
                    identity_file: None,
                    group: None,
                    // 只管主程序终端启动的开关:库里往返保留,但不进投影
                    use_system_ssh: true,
                    // 新版本写的未知字段:库里原样往返,但不许进投影
                    extra: serde_json::from_str(r#"{"jumpHost":"bastion"}"#).unwrap(),
                },
                SshConnection {
                    id: "c2".into(),
                    name: "dev".into(),
                    host: "h2".into(),
                    port: 2222,
                    user: "deploy".into(),
                    password: None,
                    identity_file: None,
                    group: None,
                    use_system_ssh: false,
                    extra: Default::default(),
                },
            ],
            projects: vec![
                ProjectConfig {
                    id: "p1".into(),
                    name: "甲".into(),
                    path: "D:/a".into(),
                    ssh_mcp_enabled: true,
                    ssh_cli_token: Some("tok-a".into()),
                    ssh_connection_ids: Some(vec!["c1".into()]),
                    ..project_stub()
                },
                ProjectConfig {
                    id: "p2".into(),
                    name: "乙".into(),
                    path: "D:/b".into(),
                    ..project_stub()
                },
            ],
            ..Default::default()
        };
        store.save(token, &config).unwrap();

        // 能力令牌 → 该项目的连接范围
        let scoped =
            mt_core::read_ssh_connections_for_token_at(Some(path.clone()), "tok-a").unwrap();
        let ids: Vec<&str> = scoped.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["c1"], "令牌必须解析到该项目的范围");
        // 凭据要完整,但投影里只能是信封;sidecar 拿同目录那把钥匙解得开
        let stored = scoped[0].password.as_deref().expect("凭据要完整");
        assert!(mt_secret::is_sealed(stored), "投影里只能是信封: {stored}");
        assert_eq!(
            mt_secret::Vault::open(&root)
                .unwrap()
                .reveal(stored)
                .unwrap(),
            "secret",
            "sidecar 只读打开同目录的密钥文件就能解"
        );

        // 连接上的未知字段只进库、不进投影:投影形状与本版本已知字段逐字一致
        let projection = fs::read_to_string(&path).unwrap();
        assert!(
            !projection.contains("jumpHost"),
            "未知字段漏进了投影: {projection}"
        );
        assert!(scoped[0].extra.is_empty());
        // 「终端使用系统 OpenSSH」开关同样不进投影(sidecar 不读它),库里仍是 true
        assert!(
            !projection.contains("useSystemSsh"),
            "终端开关漏进了投影: {projection}"
        );
        assert!(!scoped[0].use_system_ssh);
        let reloaded = store.load().unwrap().config;
        assert!(
            reloaded.ssh_connections[0].use_system_ssh,
            "开关在 config.db 里往返保留"
        );
        assert!(!reloaded.ssh_connections[1].use_system_ssh);

        // 未知令牌仍 fail closed
        assert!(mt_core::read_ssh_connections_for_token_at(Some(path.clone()), "nope").is_err());

        // MCP 那条路:按 project-id 取范围;没设范围的项目看得到全部
        let by_id = mt_core::read_ssh_connections_for_project_at(Some(path.clone()), Some("p1"));
        assert_eq!(by_id.len(), 1);
        let unscoped = mt_core::read_ssh_connections_for_project_at(Some(path), Some("p2"));
        assert_eq!(unscoped.len(), 2, "没设范围的项目仍是全部可见");

        fs::remove_dir_all(&root).ok();
    }

    fn grouped_conn(id: &str, group: Option<&str>) -> SshConnection {
        SshConnection {
            id: id.into(),
            name: format!("n-{id}"),
            host: "h".into(),
            port: 22,
            user: "u".into(),
            password: None,
            identity_file: None,
            group: group.map(str::to_string),
            use_system_ssh: false,
            extra: Default::default(),
        }
    }

    /// 有效范围 = 显式 id ∪ 组内成员:显式列表原样在前(陈旧 id 也留着),
    /// 组成员按连接表顺序追加且去重;组名两边 trim 后比;`None` 仍是全部可见。
    #[test]
    fn 有效范围是显式_id_并上整组成员() {
        let conns = vec![
            grouped_conn("a1", Some("A")),
            grouped_conn("b1", Some("B")),
            grouped_conn("a2", Some(" A ")),
            grouped_conn("u1", None),
        ];
        let project = ProjectConfig {
            ssh_connection_ids: Some(vec!["u1".into(), "a2".into(), "gone".into()]),
            ssh_connection_groups: vec!["A".into()],
            ..project_stub()
        };
        assert_eq!(
            project.effective_ssh_connection_ids(&conns),
            Some(vec!["u1".into(), "a2".into(), "gone".into(), "a1".into()])
        );

        // 没有整组关联:与显式列表逐字一致(存量项目的投影一个字节都不变)
        let plain = ProjectConfig {
            ssh_connection_ids: Some(vec!["b1".into()]),
            ..project_stub()
        };
        assert_eq!(
            plain.effective_ssh_connection_ids(&conns),
            Some(vec!["b1".into()])
        );

        // 未设范围 = 全部可见,有没有组都不去收窄它
        let all = ProjectConfig {
            ssh_connection_groups: vec!["A".into()],
            ..project_stub()
        };
        assert_eq!(all.effective_ssh_connection_ids(&conns), None);
    }

    /// 整组关联写进投影时展开成连接 id:sidecar 不认新字段也拿得到范围,
    /// 之后加进组的连接下一次保存就在范围里 —— 「组内后续新增自动可用」的那半句。
    #[test]
    fn 整组关联在投影里展开且跟随组成员变化() {
        let root = unique_test_root("projection-group-scope");
        let path = root.join("config.json");
        let store = ConfigStore::at(&path);
        let token = store.load().unwrap().token;

        let mut config = AppConfig {
            ssh_connections: vec![
                grouped_conn("a1", Some("A")),
                grouped_conn("b1", Some("B")),
                grouped_conn("u1", None),
            ],
            projects: vec![ProjectConfig {
                id: "p1".into(),
                ssh_mcp_enabled: true,
                ssh_cli_token: Some("tok-g".into()),
                ssh_connection_ids: Some(vec!["u1".into()]),
                ssh_connection_groups: vec!["A".into()],
                ..project_stub()
            }],
            ..Default::default()
        };
        store.save(token, &config).unwrap();

        let scoped_ids = |path: &PathBuf| -> Vec<String> {
            mt_core::read_ssh_connections_for_token_at(Some(path.clone()), "tok-g")
                .unwrap()
                .into_iter()
                .map(|c| c.id)
                .collect()
        };
        assert_eq!(scoped_ids(&path), ["a1", "u1"]);
        let projection = fs::read_to_string(&path).unwrap();
        assert!(
            !projection.contains("sshConnectionGroups"),
            "投影形状不许多出 sidecar 不认的字段: {projection}"
        );

        // 往 A 组里加一条、把 b1 也挪进 A:不动项目的范围设置,下一次保存即生效
        config.ssh_connections.push(grouped_conn("a2", Some("A")));
        config.ssh_connections[1].group = Some("A".into());
        store.save(token, &config).unwrap();
        assert_eq!(scoped_ids(&path), ["a1", "b1", "u1", "a2"]);

        // 库里存的仍是组名,不是展开后的 id
        let reloaded = store.read();
        assert_eq!(reloaded.projects[0].ssh_connection_groups, ["A"]);
        assert_eq!(
            reloaded.projects[0].ssh_connection_ids.as_deref(),
            Some(&["u1".to_string()][..])
        );

        fs::remove_dir_all(&root).ok();
    }

    /// 整条链路(`ConfigStore::load` → 改一项 → `ConfigStore::save`,含密码兜底封存):
    /// 新版本写进库里的未知键 / 未知字段 / 读不懂的值都活着出来,库也没进只读。
    #[test]
    fn 新版本写过的库经完整读写链路不丢东西() {
        let root = unique_test_root("forward-compat");
        let path = root.join("config.json");
        let store = ConfigStore::at(&path);
        let token = store.load().unwrap().token;
        let config = AppConfig {
            projects: vec![ProjectConfig::new("p1", "甲", "D:/a")],
            ssh_connections: vec![conn_with_plain_password("c1", "pw")],
            ..Default::default()
        };
        store.save(token, &config).unwrap();

        // 模拟更新的版本写过这个库
        {
            let db = rusqlite::Connection::open(root.join("config.db")).unwrap();
            db.execute(
                "INSERT INTO settings(key, value) VALUES('futureFeature', '{\"on\":true}')",
                [],
            )
            .unwrap();
            db.execute(
                "UPDATE settings SET value = '{\"px\":13}' WHERE key = 'uiFontSize'",
                [],
            )
            .unwrap();
            let raw: String = db
                .query_row("SELECT data FROM projects WHERE id = 'p1'", [], |r| {
                    r.get(0)
                })
                .unwrap();
            let mut project: serde_json::Value = serde_json::from_str(&raw).unwrap();
            project["futureBadge"] = serde_json::Value::Bool(true);
            db.execute(
                "UPDATE projects SET data = ?1 WHERE id = 'p1'",
                [project.to_string()],
            )
            .unwrap();
        }

        let loaded = store.load().expect("坏值不许让整库加载失败");
        assert_eq!(loaded.config.ui_font_size, default_ui_font_size());
        assert_eq!(
            loaded.config.projects[0].extra.get("futureBadge"),
            Some(&serde_json::Value::Bool(true))
        );
        let mut next = loaded.config;
        next.theme = "dark".into();
        store.save(loaded.token, &next).unwrap();

        let db = rusqlite::Connection::open(root.join("config.db")).unwrap();
        let setting = |key: &str| -> String {
            db.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .unwrap()
        };
        assert_eq!(setting("futureFeature"), r#"{"on":true}"#);
        assert_eq!(
            setting("uiFontSize"),
            r#"{"px":13}"#,
            "没改过的坏值原样留着"
        );
        assert_eq!(setting("theme"), r#""dark""#);
        let raw: String = db
            .query_row("SELECT data FROM projects WHERE id = 'p1'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(raw.contains(r#""futureBadge":true"#), "{raw}");
        let conn_raw: String = db
            .query_row(
                "SELECT data FROM ssh_connections WHERE id = 'c1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(conn_raw.contains("enc:v1:"), "密码仍是信封: {conn_raw}");
        drop(db);
        fs::remove_dir_all(&root).ok();
    }

    fn conn_with_plain_password(id: &str, password: &str) -> SshConnection {
        SshConnection {
            id: id.into(),
            name: format!("conn-{id}"),
            host: "h1".into(),
            port: 22,
            user: "root".into(),
            password: Some(password.into()),
            identity_file: None,
            group: None,
            use_system_ssh: false,
            extra: Default::default(),
        }
    }

    fn contains_bytes(hay: &[u8], needle: &[u8]) -> bool {
        hay.windows(needle.len()).any(|w| w == needle)
    }

    /// 旧版本落下的明文密码在加载时封存:库、备份、投影、存档四处**连字节都不留**
    /// (库文件走 VACUUM + WAL 截断,页内碎片与旧帧一起清掉)。
    #[test]
    fn 存量明文密码加载时封存且四处不留明文() {
        let root = unique_test_root("seal-on-load");
        let path = root.join("config.json");
        const PLAIN: &str = "pl41ntext-Hunter2";
        // 直接用库层写一份明文(绕过 ConfigStore::save 的兜底封存,模拟旧版本落下的库)
        {
            let db = crate::db::ConfigDb::open_at(&root).unwrap();
            let config = AppConfig {
                ssh_connections: vec![conn_with_plain_password("c1", PLAIN)],
                ..AppConfig::default()
            };
            db.save(&config).unwrap();
        }
        // 存量存档里也放一份明文,更早的 .bak 同样
        let archive = root.join("config.json.pre-sqlite");
        let legacy = serde_json::json!({
            "uiFontSize": 15.5,
            "sshConnections": [
                {"id": "c1", "name": "prod", "host": "h1", "port": 22, "user": "root",
                 "password": PLAIN}
            ]
        });
        fs::write(&archive, serde_json::to_string_pretty(&legacy).unwrap()).unwrap();
        fs::copy(&archive, root.join("config.json.bak")).unwrap();

        let store = ConfigStore::at(&path);
        let loaded = store.load().unwrap();
        let stored = loaded.config.ssh_connections[0]
            .password
            .clone()
            .expect("密码还在");
        assert!(mt_secret::is_sealed(&stored), "内存里已是信封: {stored}");
        assert_eq!(store.vault().unwrap().reveal(&stored).unwrap(), PLAIN);
        assert!(
            root.join(mt_secret::KEY_FILE_NAME).exists(),
            "主程序首次加载生成密钥文件"
        );

        for file in [
            "config.db",
            "config.db.bak",
            "config.json",
            "config.json.pre-sqlite",
            "config.json.bak",
        ] {
            let bytes = fs::read(root.join(file)).unwrap();
            assert!(
                !contains_bytes(&bytes, PLAIN.as_bytes()),
                "{file} 里不该再有明文"
            );
        }
        // WAL 要么已截成空,要么不存在
        if let Ok(wal) = fs::read(root.join("config.db-wal")) {
            assert!(
                !contains_bytes(&wal, PLAIN.as_bytes()),
                "WAL 旧帧里不该有明文"
            );
        }
        // 存档其余内容原样,只有密码字段换了
        let archived: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&archive).unwrap()).unwrap();
        assert_eq!(archived["uiFontSize"], 15.5);
        assert!(mt_secret::is_sealed(
            archived["sshConnections"][0]["password"].as_str().unwrap()
        ));

        // 二次加载:信封不变(不重复封存)
        let again = store.load().unwrap();
        assert_eq!(
            again.config.ssh_connections[0].password.as_deref(),
            Some(stored.as_str())
        );
        fs::remove_dir_all(&root).ok();
    }

    /// `save` 兜底:谁交来明文都会被封成信封再落盘;已是信封的原样写、不重复封存。
    #[test]
    fn 写盘兜底把明文密码封成信封() {
        let root = unique_test_root("seal-on-save");
        let store = ConfigStore::at(root.join("config.json"));
        let token = store.load().unwrap().token;
        const PLAIN: &str = "pl41ntext-Hunter2";
        let config = AppConfig {
            ssh_connections: vec![
                conn_with_plain_password("c1", PLAIN),
                conn_with_plain_password("c2", ""),
            ],
            ..AppConfig::default()
        };
        store.save(token, &config).unwrap();

        let back = store.read();
        let stored = back.ssh_connections[0].password.clone().unwrap();
        assert!(mt_secret::is_sealed(&stored), "库里只能是信封: {stored}");
        assert_eq!(store.vault().unwrap().reveal(&stored).unwrap(), PLAIN);
        assert_eq!(
            back.ssh_connections[1].password.as_deref(),
            Some(""),
            "空串不封存(表单把空当 None,这里只是形状原样)"
        );
        let projection = fs::read_to_string(root.join("config.json")).unwrap();
        assert!(!projection.contains(PLAIN), "投影里不该有明文");

        store.save(token, &back).unwrap();
        assert_eq!(
            store.read().ssh_connections[0].password.as_deref(),
            Some(stored.as_str()),
            "已是信封的原样写,不换 nonce"
        );
        fs::remove_dir_all(&root).ok();
    }

    fn relay_with_key(key: &str) -> MobileRelayConfig {
        MobileRelayConfig {
            relay_url: "wss://relay.example.com".into(),
            desktop_key: key.into(),
            ..MobileRelayConfig::default()
        }
    }

    /// 中转桌面密钥与 SSH 密码**同一时机、同一方式**迁移:旧版本落下的明文在加载时
    /// 封存,库、备份、存档连字节都不留(投影本来就不带它,顺带钉住);
    /// 存档其余内容原样,二次加载不重复封存。
    #[test]
    fn 存量明文中转密钥加载时封存且各处不留明文() {
        let root = unique_test_root("seal-relay-on-load");
        let path = root.join("config.json");
        const PLAIN: &str = "r3lay-Desktop-K3y";
        // 直接用库层写一份明文(绕过 ConfigStore::save 的兜底封存,模拟旧版本落下的库)
        {
            let db = crate::db::ConfigDb::open_at(&root).unwrap();
            let config = AppConfig {
                mobile_relay: Some(relay_with_key(PLAIN)),
                ..AppConfig::default()
            };
            db.save(&config).unwrap();
        }
        let archive = root.join("config.json.pre-sqlite");
        let legacy = serde_json::json!({
            "uiFontSize": 15.5,
            "mobileRelay": {"relayUrl": "wss://relay.example.com", "desktopKey": PLAIN}
        });
        fs::write(&archive, serde_json::to_string_pretty(&legacy).unwrap()).unwrap();
        fs::copy(&archive, root.join("config.json.bak")).unwrap();

        let store = ConfigStore::at(&path);
        let loaded = store.load().unwrap();
        let relay = loaded.config.mobile_relay.clone().expect("中转配置还在");
        assert!(
            mt_secret::is_sealed(&relay.desktop_key),
            "内存里已是信封: {}",
            relay.desktop_key
        );
        assert_eq!(
            store.vault().unwrap().reveal(&relay.desktop_key).unwrap(),
            PLAIN
        );
        assert_eq!(relay.relay_url, "wss://relay.example.com", "地址不动");

        for file in [
            "config.db",
            "config.db.bak",
            "config.json",
            "config.json.pre-sqlite",
            "config.json.bak",
        ] {
            let bytes = fs::read(root.join(file)).unwrap();
            assert!(
                !contains_bytes(&bytes, PLAIN.as_bytes()),
                "{file} 里不该再有明文"
            );
        }
        if let Ok(wal) = fs::read(root.join("config.db-wal")) {
            assert!(
                !contains_bytes(&wal, PLAIN.as_bytes()),
                "WAL 旧帧里不该有明文"
            );
        }
        let archived: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&archive).unwrap()).unwrap();
        assert_eq!(archived["uiFontSize"], 15.5);
        assert_eq!(
            archived["mobileRelay"]["relayUrl"],
            "wss://relay.example.com"
        );
        assert!(mt_secret::is_sealed(
            archived["mobileRelay"]["desktopKey"].as_str().unwrap()
        ));

        let again = store.load().unwrap();
        assert_eq!(
            again.config.mobile_relay.unwrap().desktop_key,
            relay.desktop_key,
            "二次加载信封不变(不重复封存)"
        );
        fs::remove_dir_all(&root).ok();
    }

    /// `save` 兜底:交来明文中转密钥也封成信封再落盘;空串 = 未填,原样存空。
    #[test]
    fn 写盘兜底把明文中转密钥封成信封且空串不封() {
        let root = unique_test_root("seal-relay-on-save");
        let store = ConfigStore::at(root.join("config.json"));
        let token = store.load().unwrap().token;
        const PLAIN: &str = "r3lay-Desktop-K3y";
        let config = AppConfig {
            mobile_relay: Some(relay_with_key(PLAIN)),
            ..AppConfig::default()
        };
        store.save(token, &config).unwrap();

        let stored = store.read().mobile_relay.unwrap().desktop_key;
        assert!(mt_secret::is_sealed(&stored), "库里只能是信封: {stored}");
        assert_eq!(store.vault().unwrap().reveal(&stored).unwrap(), PLAIN);
        for file in ["config.db", "config.db-wal"] {
            if let Ok(bytes) = fs::read(root.join(file)) {
                assert!(
                    !contains_bytes(&bytes, PLAIN.as_bytes()),
                    "{file} 里不该出现明文"
                );
            }
        }

        let cleared = AppConfig {
            mobile_relay: Some(relay_with_key("")),
            ..AppConfig::default()
        };
        store.save(token, &cleared).unwrap();
        assert_eq!(
            store.read().mobile_relay.unwrap().desktop_key,
            "",
            "空串是「未填」,不该变成一个信封"
        );
        fs::remove_dir_all(&root).ok();
    }

    fn notify_with_secrets(bark: &str, token: &str, url: &str) -> RemoteNotifyConfig {
        RemoteNotifyConfig {
            enabled: true,
            bark: BarkChannel {
                enabled: true,
                server: String::new(),
                device_key: bark.into(),
            },
            telegram: TelegramChannel {
                enabled: true,
                bot_token: token.into(),
                chat_id: "123456".into(),
                api_base: String::new(),
            },
            webhook: WebhookChannel {
                enabled: false,
                url: url.into(),
                body: String::new(),
            },
        }
    }

    /// 远程通知的三处凭据与中转密钥同一口径:加载时把旧版本落下的明文封存、库里
    /// 连字节都不留;`save` 兜底再封一次;空串 = 未填,不封存;非凭据字段原样。
    #[test]
    fn 远程通知凭据加载与写盘都封存且空串不封() {
        let root = unique_test_root("seal-push-secrets");
        let path = root.join("config.json");
        const BARK: &str = "BarkK3yPlain";
        const TOKEN: &str = "123:TgT0kenPlain";
        const URL: &str = "https://hook.example.com/send?key=W3bhookPlain";
        {
            let db = crate::db::ConfigDb::open_at(&root).unwrap();
            let config = AppConfig {
                remote_notify: notify_with_secrets(BARK, TOKEN, URL),
                ..AppConfig::default()
            };
            db.save(&config).unwrap();
        }

        let store = ConfigStore::at(&path);
        let loaded = store.load().unwrap();
        let notify = loaded.config.remote_notify.clone();
        let vault = store.vault().unwrap();
        for (stored, plain) in [
            (&notify.bark.device_key, BARK),
            (&notify.telegram.bot_token, TOKEN),
            (&notify.webhook.url, URL),
        ] {
            assert!(mt_secret::is_sealed(stored), "内存里已是信封: {stored}");
            assert_eq!(vault.reveal(stored).unwrap(), plain);
        }
        assert_eq!(notify.telegram.chat_id, "123456", "chat id 不是凭据,原样");
        assert!(notify.is_active());
        for file in ["config.db", "config.db.bak", "config.json"] {
            let bytes = fs::read(root.join(file)).unwrap();
            for plain in [BARK, TOKEN, URL] {
                assert!(
                    !contains_bytes(&bytes, plain.as_bytes()),
                    "{file} 里不该再有明文 {plain}"
                );
            }
        }

        // 写盘兜底:交来明文照样封;清空的凭据存空串
        let token = loaded.token;
        let config = AppConfig {
            remote_notify: notify_with_secrets(BARK, "", ""),
            ..AppConfig::default()
        };
        store.save(token, &config).unwrap();
        let back = store.read().remote_notify;
        assert!(mt_secret::is_sealed(&back.bark.device_key));
        assert_eq!(back.telegram.bot_token, "", "空串是「未填」,不该变成信封");
        assert_eq!(back.webhook.url, "");
        fs::remove_dir_all(&root).ok();
    }

    /// 全缺省时整块不落盘;旧配置缺这一块按缺省读。
    #[test]
    fn 远程通知缺省不序列化且缺字段按缺省读() {
        let json = serde_json::to_value(AppConfig::default()).unwrap();
        assert!(json.get("remoteNotify").is_none());
        // 旧配置:整份缺省配置本来就不带这个键,读回来就是「缺字段」的情形
        let config: AppConfig = serde_json::from_value(json).unwrap();
        assert!(config.remote_notify.is_default());
        assert!(!config.remote_notify.is_active());

        let mut notify = RemoteNotifyConfig {
            enabled: true,
            ..RemoteNotifyConfig::default()
        };
        assert!(!notify.is_active(), "开了总开关但一个渠道都没勾 → 不推");
        notify.webhook.enabled = true;
        assert!(notify.is_active());
        let config = AppConfig {
            remote_notify: notify.clone(),
            ..AppConfig::default()
        };
        let json = serde_json::to_value(&config).unwrap();
        assert_eq!(json["remoteNotify"]["webhook"]["enabled"], true);
        let back: AppConfig = serde_json::from_value(json).unwrap();
        assert_eq!(back.remote_notify, notify);
    }

    fn project_stub() -> ProjectConfig {
        ProjectConfig::default()
    }

    #[test]
    fn read_falls_back_to_default_without_touching_token() {
        let root = unique_test_root("read-tolerant");
        let store = ConfigStore::at(root.join("config.json"));
        fs::write(store.path(), "{ corrupted").unwrap();
        // 主+备均不可用 → 按默认配置启动,且不发令牌(默认配置永远拿不到写盘资格)
        assert!(!store.read().available_shells.is_empty());
        assert_eq!(store.current_token(), 0);
        assert!(store.load().is_err());
        assert_eq!(store.current_token(), 0);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn atomic_write_leaves_no_temp_file() {
        let root = unique_test_root("atomic-write");
        let path = root.join("x.json");
        atomic_write(&path, b"hello").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "hello");
        atomic_write(&path, b"world").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "world");
        let leftovers: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != "x.json")
            .collect();
        assert!(leftovers.is_empty(), "残留临时文件: {leftovers:?}");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn 回合diff汇总开关_缺省显示且键名为驼峰() {
        let cfg = AppConfig::default();
        assert!(
            cfg.resolved_chat_show_turn_diffs(),
            "缺省显示回合 diff 汇总卡"
        );
        // 没写过这个键：序列化里不出现，旧版本读回也不受影响
        let json = serde_json::to_value(&cfg).unwrap();
        assert!(json.get("chatShowTurnDiffs").is_none());

        let hidden = AppConfig {
            chat_show_turn_diffs: Some(false),
            ..AppConfig::default()
        };
        assert!(!hidden.resolved_chat_show_turn_diffs());
        let json = serde_json::to_value(&hidden).unwrap();
        assert_eq!(
            json.get("chatShowTurnDiffs"),
            Some(&serde_json::json!(false))
        );
        let back: AppConfig = serde_json::from_value(json).unwrap();
        assert_eq!(back.chat_show_turn_diffs, Some(false));
    }

    #[test]
    fn 提示建议开关_缺省开且键名为驼峰() {
        let cfg = AppConfig::default();
        assert!(cfg.resolved_chat_prompt_suggestions());
        assert!(
            serde_json::to_value(&cfg)
                .unwrap()
                .get("chatPromptSuggestions")
                .is_none()
        );
        let off = AppConfig {
            chat_prompt_suggestions: Some(false),
            ..AppConfig::default()
        };
        assert!(!off.resolved_chat_prompt_suggestions());
        let json = serde_json::to_value(&off).unwrap();
        assert_eq!(
            json.get("chatPromptSuggestions"),
            Some(&serde_json::json!(false))
        );
        let back: AppConfig = serde_json::from_value(json).unwrap();
        assert_eq!(back.chat_prompt_suggestions, Some(false));
    }

    #[test]
    fn 隐藏非工作项目与项目固定开关_缺省省略且驼峰往返() {
        let cfg = AppConfig::default();
        assert!(!cfg.hide_non_working_projects);
        let default_json = serde_json::to_value(&cfg).unwrap();
        assert!(default_json.get("hideNonWorkingProjects").is_none());

        let proj_default = ProjectConfig::new("p1", "Demo", "/tmp/demo");
        assert!(!proj_default.pinned);
        assert!(
            serde_json::to_value(&proj_default)
                .unwrap()
                .get("pinned")
                .is_none()
        );

        let mut pinned = ProjectConfig::new("p1", "Demo", "/tmp/demo");
        pinned.pinned = true;
        let active = AppConfig {
            hide_non_working_projects: true,
            projects: vec![pinned],
            ..AppConfig::default()
        };
        let json = serde_json::to_value(&active).unwrap();
        assert_eq!(
            json.get("hideNonWorkingProjects"),
            Some(&serde_json::json!(true))
        );
        assert_eq!(
            json["projects"][0].get("pinned"),
            Some(&serde_json::json!(true))
        );
        let back: AppConfig = serde_json::from_value(json).unwrap();
        assert!(back.hide_non_working_projects);
        assert!(back.projects[0].pinned);
    }
}
