# AGENTS.md

This file provides guidance to AI coding agents (Claude Code, Codex, etc.) when working with code in this repository.

## Project Overview

**mini-term** — GPUI 原生桌面终端管理器，支持多项目、多标签、分屏布局，并能感知 AI 进程（Claude/Codex/Grok 等）状态；带移动端中转镜像与 SSH 远程项目能力。

- **UI/渲染**: [gpui-fast](https://crates.io/crates/gpui-fast) 0.1.20（Longbridge 维护的 GPUI 分支，crates.io 版；根 Cargo.toml 里以 `gpui` 为别名引用，窗口/文字后端在 `gpui-fast-platform`）+ gpui-component 0.12.0（Resizable/Modal/Input/Tree 等）
- **终端**: alacritty_terminal（VT 状态机，进程内直喂，无 IPC）+ portable-pty
- **发布形态**: Windows x64 NSIS 安装包（`scripts/windows-installer.nsi`，包内平铺 exe + `miniterm-hook` + portable-conpty + 扩展清单 `extensions.json`，全部「与 exe 同目录」；`mt-ssh-cli` / `mt-ssh-mcp` 与大语法动态库 `mt-syntax-pack` 不再随包，改为按需扩展 `ssh-tools` / `syntax-pack`；调试符号 `mini_term.pdb` 另作单独的 zip 资产，不进安装包；卸载时摘掉七家 AI 工具里的 hook 注册、删掉按需扩展目录，升级都不动）+ macOS dmg + Linux deb/tar.gz（同样带 `extensions.json`）。远端 Git helper **不再随包**，改为按需扩展（见下文「按需扩展」）：四平台 `linux-x86_64` / `linux-aarch64`（musl 静态构建）、`macos-x86_64` / `macos-aarch64` 各是一个发布资产 `mt-ext_git-helper-<platform>_<哈希>.zip`，另有每个桌面平台一个离线扩展包 `Mini-Term_<版本>_<平台键>-extensions.zip`；按 SSH 服务器平台选择，不按桌面平台选择，本机缺失时先下载、下载不成明确报错且不回落本机 Git。目标与打包范围不表示已完成所有平台或服务器环境验证
- **历史**: 项目最初是 Tauri v2 + React 实现，v1.0.0-beta 后整体删除切换到 GPUI 原生版；找旧实现看 git 历史（合并点 `236d5c1`）

## 开发命令

```bash
# 首次/换版本后：构建三个 sidecar、语法包动态库并连同便携 ConPTY 就位到 target/debug/
node scripts/stage-sidecars.mjs

# 启动开发实例（⚠️ 与装机版并跑时必须隔离数据目录）
MT_APP_DATA_DIR="$LOCALAPPDATA/mini-term-gpui-dev" cargo run -p mt-app

# 全工作区测试（2026-12 实数：59 个目标 / 4968 例 —— 目标数 = Running + Doc-tests 行数，
# 例数 = 各 `test result:` 行 passed 之和；数字只是快照，随代码增长）
cargo test --workspace

# 量化每帧 CPU / 帧时间 p50·p99 / 一帧合并了几次 invalidation（dev-only 度量工具，
# 默认不编译；档位与读数解释见 crates/mt-app/src/frame_profiler.rs 的模块注释）
cargo build -p mt-app --features frame-profiler
MT_FRAME_OVERLAY=1 MT_APP_DATA_DIR="$LOCALAPPDATA/mini-term-gpui-dev" ./target/debug/mini-term

# 查「堆里这几十 MB 是谁分的」（dev-only 采样堆剖析器，默认不编译；用 release 构建量，
# 往 MT_HEAP_PROFILE 目录放 dump.trigger 文件即导出 heap-<n>.txt，读法见
# crates/mt-app/src/heap_profiler.rs 的模块注释）
cargo build -p mt-app --release --features heap-profiler
MT_HEAP_PROFILE="$TEMP/mt-heap" MT_APP_DATA_DIR="$LOCALAPPDATA/mini-term-gpui-dev" ./target/release/mini-term

# 中转服务端协议边界测试 / sidecar 工作区
cd relay-server && cargo test
cargo build --manifest-path sidecars/Cargo.toml

# 移动端 PWA 与原生移动端 App
cd mobile && npm run build
cargo test --manifest-path mobile-app/rust/Cargo.toml
cd mobile-app && flutter analyze && flutter test

# 改文案后重新生成 i18n 字典
node crates/mt-i18n/tools/gen_from_ts.mjs

# 改 oh-my-pi / pi 扩展模板、opencode 插件模板后离线验证（Bun 运行时，omp / pi / opencode 本身不必安装）
bun run tools/omp-ext-check.ts
bun run tools/pi-ext-check.ts
bun run tools/opencode-ext-check.ts
# pi 模板再在本机装的真 pi 运行时里跑一遍（SDK + faux 假模型，不联网不花 token）
node tools/pi-ext-realrun.mjs

# 重做 README 顶部宣传片（Linux + Xvfb + lavapipe 实拍真实应用 → 逐帧合成，产物写到 docs/promo/；
# 依赖与参数见 tools/promo/README.md）
tools/promo/build.sh
```

- **便携 ConPTY**（Windows）：`main()` 在建 gpui 平台层之前调 `mt_pty::conpty::initialize_default()`，从 exe 同目录的 `portable-conpty\` 预载 Windows Terminal 1.24 的 conpty.dll，PTY 宿主于是是 `portable-conpty\x64\OpenConsole.exe` 而不是系统 `conhost.exe`。dev 实例的这个目录由上面的 `stage-sidecars.mjs` 就位到 `target/debug/`；没就位就回落系统 ConPTY——看日志里的 `[conpty-bootstrap] backend=portable|system` 一行。⚠️ 该脚本对 sidecar 与便携 ConPTY 不认 `CARGO_TARGET_DIR`：给构建另设了 target 目录时，要把 `target/debug/portable-conpty/`（连同三个 sidecar）复制到那个目录的 `debug/` 下，否则 dev 实例跑的是系统 conhost（脚本顺带编的 `mt-syntax-pack` 动态库走根 workspace 的 `cargo build`，认 `CARGO_TARGET_DIR`，直接落在该目录的 `debug/` 下）。`MT_DISABLE_PORTABLE_CONPTY=1` 跳过预载，用于开 / 关对比与排障
- 工具链由根目录 `rust-toolchain.toml` 钉死（channel + clippy/rustfmt），CI 按同一文件安装，本地 clippy 与 CI 同版本。新机器 / 新 checkout 先跑一次无参 `rustup toolchain install`（新版 rustup 已弃用「缺工具链时自动安装」）；升级工具链只改该文件的 `channel` 一处。⚠️ `.cargo/config.toml` 全局关掉了 LLVM 的 DFA jump threading（1.100.1 自带的 LLVM 23 用它把 git status 的「更改」视图编错，release 下工作区改动整条消失）：别删；手动设 `RUSTFLAGS` 环境变量会让 cargo 不读这条，要一起带上；拿掉前的验证办法见该文件注释。
- ⚠️ **禁跑 `cargo fmt`**：本仓 HEAD 非 rustfmt-clean，全仓 fmt 会重排几十个文件淹没 diff。
- ⚠️ GPUI dev 实例运行中时，`cargo build -p mt-app` / `cargo run -p mt-app` 会卡在「无法替换 target/debug/mini-term.exe」——先关实例，或给这次构建另设 `CARGO_TARGET_DIR`。`cargo test`（含 `-p mt-app` 与 `--workspace`）不受影响：mt-app 没有集成测试，只编单测 harness（`target/debug/deps/mini_term-<hash>.exe`），不产出也不替换 `mini-term.exe`。
- **远端 Git helper 的 dev 就位**：dev / 源码构建没有扩展清单，不提供下载。要在 dev 实例里用托管 Git，按 `docs/features.zh-CN.md`「远端 Git helper：源码构建」把 helper 就位到 `target/debug/remote-git-helpers/<平台>/mt-git-helper`（exe 旁旧布局，与 exe 同信任等级）或设 `MT_REMOTE_GIT_HELPERS_DIR`；要测下载 / 离线导入链路，用 `scripts/pack-extensions.mjs` 打一份产物，`MT_EXTENSIONS_MANIFEST=<extensions.json>` 指给 dev 实例、设置页把下载源指向本地 HTTP 服务。同样不认 `CARGO_TARGET_DIR`（见上一条）
- ⚠️ **别给 mt-app 加 `tests/` 目录**：包里只要有集成测试，`cargo test` 就会先把该包的 bin 编出来（给测试提供 `CARGO_BIN_EXE_*`），上面那条文件锁就又回来了。不需要 GPUI 的端到端测试放进对应的下层 crate（PTY → VT → grid 冒烟在 `crates/mt-terminal/tests/terminal_smoke.rs`）。

## 架构说明

### 工作区布局

| 目录 | 说明 |
|------|------|
| `crates/` | 主工作区（根 Cargo.toml，members = crates/*） |
| `sidecars/` | sidecar 二进制独立工作区（miniterm-hook / mt-ssh-mcp / mt-ssh-cli）。版本号自成语义——daemon 换代靠它判断，**不跟随主程序发版**，故不并入根 workspace。dev 下产物由 `scripts/stage-sidecars.mjs` 就位到主程序 exe 同目录（没有扩展清单时 exe 旁旧布局可信）；发布包里只有 `miniterm-hook` 随包，`mt-ssh-cli` / `mt-ssh-mcp` 是按需扩展 `ssh-tools`（见「按需扩展」） |
| `relay-server/` | 移动端中转服务（axum），其 `protocol` crate 被 `mt-relay` 跨工作区 path 依赖 |
| `mobile/` | 移动端 PWA（React + TS + Vite），产物由中转托管 |
| `mobile-app/` | 原生移动端 App（Flutter + `flutter_rust_bridge` v2；`mobile-app/rust/` 为独立 Rust 工作区，直链 `relay-server/protocol` 与 `crates/mt-terminal`，实现完整 v2 协议状态机、5000 行本地流式终端模拟器（兼容旧快照降级）、256 KiB 流式上传、`miniterm://` 深链；Android/iOS 原生通道承载外链、大图压缩、深链与网络感知；Android 另有 AI 完成 / 待处理系统通知与可选的「后台保持连接」前台服务，FlutterEngine 由进程持有（`EngineHolder`），完成信号是快照里桌面端下发的 `MobilePane.doneSeq`，见 `mobile-app/README.md`） |

### crates/ 各 crate 职责

| crate | 职责 |
|-------|------|
| `mt-app` | GPUI 应用壳：Workspace 组件树、AppStore 全局状态（GPUI `Entity`，持有 `sessions` 后端会话表与 `terminals` 视图表；状态模型与纯逻辑在 `mt-service::store`）、各面板/弹窗/托盘/标题栏、终端视图壳 `pane.rs`（只渲染与收键，后端是 `mt_service::terminal_session::TerminalSession`），以及原生 GUI AI 会话视图 `agent_session/`（对标 orca 原生聊天：自写 `ChatScrollerState` 虚拟时间线、消息与工具行、交互卡、输入框与排队卡、导航 rail / 会话内查找、子代理 sheet / 后台任务名册、图片 / Mermaid / 数学公式渲染；见下文「GUI AI 会话」）。下沉到 mt-service / mt-app-core 的模块在 `main.rs` 里原路径再导出（`crate::http` / `crate::pricing` 等），调用点不变。组件树图见 `main.rs` 模块注释 |
| `mt-service` | 进程内**无 GPUI** 服务运行时（见下文「服务层与 GUI 分离」）：终端会话运行时 `terminal_session`（PTY / 内置 SSH 链路 / 右键 SSH 接管层 / 输出闸 / VT 状态机 / AI 旁路 / OSC 应答与定时驱动，全部跑在 `mt_remote::shared_runtime_handle()` 上）、结构化 GUI AI 会话运行时 `agent_session`（`AgentSessionManager` 三驱动编排、冷态乐观回合、事件批归约、`agent_sessions.db` 条目级增量持久化与 300ms 合并写线程、草稿与排队持久化、历史分页、安全 Rewind / Fork、Goal 与提示建议）、核心状态模型与事件（`store`：`ProjectState` / `StoreEvent` / 重开记录 / 纯函数）、移动端中转引擎（`relay`：快照 / 镜像 / 二维码 / 启动器）、提醒状态机（`notify::DoneTracker` / `AlertPlan`）与远程推送（`remote_notify`）、扩展下载引擎（`extensions`）、共享 HTTP 客户端（`http`）、价格表拉取（`pricing`）、凭据封存接线（`secrets`）、版本自检（`update_check`）、SSH 活动抄送（`ssh_activity`）与子进程探测（`ssh_process`）。**不依赖 gpui / gpui-component / mt-ui**（`tests/layers.test.cjs` 守着），自动归入 Windows 快速单测集；`tests/headless_service_smoke.rs` 不起窗口跑真 PTY |
| `mt-app-core` | `mt-app` 下沉的非 GPUI 应用域逻辑与服务层：SplitNode 布局树与序列化、任务标记、项目树与 SSH 分组纯逻辑、会话分支森林、PTY 槽位、config/layout 后台单写者、SSH 活动抄送协议、文件树/Git 监听与 diff 算法；GUI AI 会话纯逻辑（`agent_session/`：线程与条目模型、事件归约、行投影 diff、工具汇总与 diff 归一、文件路径 / 图片 / 数学公式切段、Composer 触发 / 序列化 / 排队 / Markdown 行键、分叉、Goal、导航与查找、聊天排版 token）；终端内置 SSH 的纯逻辑：输出闸（`output_gate`）、一条 SSH 链路的连接中状态机（`shell_link`：提示队列 / 行编辑 / 预输入 / Ctrl+C 取消）、终端内行编辑器（`line_input`）、右键接管的路由表 / 准入 / 等首屏（`ssh_takeover`）。不依赖 gpui / mt-ui / mt-remote（`unsafe_code = "forbid"`），自动归入 Windows 快速单测集 |
| `mt-ui` | GPUI 渲染层：终端 view/element、主题桥。不含业务逻辑。**不依赖 mt-config / mt-i18n / mt-project**（前两者改得勤，一改就连带重编这两万多行；后者带 git2）：终端查找条文案由宿主注入（`TerminalSearchBar::new` 的 labels 参数），技术栈徽标按落盘字符串查表（`TechIcon::new(kind.as_str())`）。内嵌 Nerd Font 图标字体（`assets/fonts/`，`terminal/symbols.rs`）：Windows 上 gpui 的回退表只认系统已装字体，内嵌字体进不去，所以是渲染层逐格把主字体缺的私用区图标换成该字体的 run，不是往 `font_fallbacks` 里加名字 |
| `mt-terminal` | VT 状态机 + grid 模型（alacritty_terminal 封装）+ 移动端字节流镜像（`mirror/`：按需 4 MiB 环形日志、VT 状态快照、分批无关 `sync_cut`、FNV-1a 屏幕摘要）+ 自 `mt-ui` 下沉的按键/鼠标/滚轮编码（`mouse.rs`，含远程 `encode_remote_scroll`）。不依赖 gpui |
| `mt-pty` | PTY 生命周期（spawn/read/write/resize/kill）+ 便携 ConPTY 预载（`conpty.rs`，从 exe 旁 `portable-conpty/` LoadLibrary 预载；mt-app `main()` 启动时调一次，必须早于任何 spawn） |
| `mt-ai` | AI 感知：hook server（权威）、hook 注册（`hook_registry.rs`）、输入检测降级（`detect.rs`）、状态判定（`monitor.rs`/`perception.rs`）、会话记录读取（`sessions.rs`；本机 / WSL 历史与分支树按 `sessions/sources.rs` 的来源表遍历）、会话扫描范围（`scan_scope.rs`，见下文「会话记录扫描范围」）、终端里 Claude 派出去的子代理名册（`subagents.rs`，见下文「worktree 关联显示」）、SSH 工具 skill 按项目启停（`ssh_registry.rs`）。两个 registry 共动 `~/.claude/settings.json`，读改写统一走 `claude_settings.rs`（原子写 + 进程内串行）。往**正在跑的 AI** 里提交一条消息的写法只有 `submit.rs` 一份（正文按 bracketed paste 编码 → 等 150ms → 经 ConPTY 的 Codex 先补一个 End → 单独写 `\r`；issue #117），手机端指令与命令库「运行」共用；别写 `正文\r`，Codex 一律、Claude 超过 64 字会把回车当换行 |
| `mt-project` | 文件树、目录监听、搜索、Git（git2，vendored-openssl 必须保留；含 `git/checkpoint.rs` 非侵入式内存 index 快照、commit ref、P0-6 安全回滚与按会话清理）、外部编辑器、WSL 发行版枚举、技术栈探测与 `ProjectKind` 枚举（`project_kind`；枚举与 mt-ui 的徽标形状表同由 `crates/mt-ui/tools/gen_tech_icons.mjs` 生成，禁止手改） |
| `mt-git-helper` | 无 GPUI 的远端 Git helper：经 SSH stdio 处理版本化 Git 协议，复用 `mt-project::git` 核心，在服务器执行仓库读写操作；不提供监听端口或操作系统沙箱 |
| `mt-config` | 配置持久化(`config.db`,rusqlite)。主题包文件层再导出自 `mt-theme-packs`(`mt_config::ThemePacks` 原路径不变,目录口径 `themes_dir` 留在这里)。不依赖 gpui。`config.json` 已退化成给 sidecar 读的 SSH 投影(见下节);界面布局另见 `mt-layout` |
| `mt-extensions` | 按需扩展的本机侧（见下文「按需扩展」）：清单 `extensions.json` 解析（schema 1）、扩展根目录、`locate`（exe 旁旧布局〔仅无有效清单时〕→ helper 开发根目录 → 已装扩展）、校验安装（zip 与逐文件 sha256 + 字节数、内容寻址目录原子落位、unix 0755）、删除、启动 GC、离线包导入。**不联网**（下载那一跳在 mt-service 的 `extensions.rs`，口径同 mt-usage 的 `models_dev`），不依赖 gpui / mt-config，依赖表只许 serde/serde_json/sha2/zip/dirs（`tests/layers.test.cjs` 守着）。进程级视图 `mt_extensions::global()` 由 mt-service（扩展下载）、mt-app（`syntax_pack`）、mt-remote（helper 部署）与 mt-ai（`ssh_registry` 找 mt-ssh-cli）共用 |
| `mt-syntax-pack-abi` | 语法高亮扩展包与宿主共用的零依赖 `#![no_std]` C ABI 与 16 语言白名单（`mt_syntax_pack_entry` / `PackTable` / `LanguageEntry` / `flags::ZED_REWRITE`）；`tests/layers.test.cjs` 守门零依赖 |
| `mt-syntax-pack` | 语法高亮扩展包（`cdylib` + 测试用 `rlib`）：把 16 种大体积 tree-sitter 语法（约 31.5 MB DLL / 2.86 MB zip）拆出主程序，经 `mt_syntax_pack_entry` 导出静态表给宿主加载；`mt-app` 只许在 `[dev-dependencies]` 链它做单测，生产依赖（normal / build）由 `tests/layers.test.cjs` 禁止 |
| `mt-theme-packs` | 外置主题包的文件层：`themes/` 目录的列举 / 导入(zip + manifest sha256 校验) / 删除 / 资源读取。自 mt-config 拆出，好让 mt-ui 不经 mt-config 连带依赖 rusqlite；依赖表只许 anyhow/serde/serde_json/sha2/zip |
| `mt-layout` | 界面布局持久化(`layout.db`,rusqlite):三栏比例 / 每项目分屏树 / 窗口几何。分屏树整棵存 JSON 不拆关系表,理由见模块注释 |
| `mt-i18n` | 双语文案层。**字典源头是 `locales/*.ts`**（TS 对象字面量，随 Tauri 版下线迁入），`src/dict.rs` 由 `tools/gen_from_ts.mjs` 生成——**禁止手改 dict.rs**，改文案改 locales 后重跑生成器，`tests/consistency.rs` 的对账常量随之更新 |
| `mt-relay` | 移动端中转桌面侧：出站 WSS 长连、配对、项目快照/增量、对话镜像（`mirror.rs`）、旧版终端截屏与新版流式终端推送（`relay/terminal_stream.rs` + `TerminalScroll` 编码）、移动端指令写穿 |
| `mt-ssh` | 共享 SSH 通信层（russh 持久会话池 + SFTP 原语），主程序与 sidecar 共用；建连只看连接配置本身（`target.rs`）。⚠️ `~/.ssh` 里**只碰 `known_hosts`**：不读 `~/.ssh/config`（不认别名 / ProxyJump）、不试默认私钥 `~/.ssh/id_*`（用户明确要求，曾加过又撤回，别加回来）。`auth.rs` 依次试连接私钥 / ssh-agent / 密码、`known_hosts.rs` 认通配与 `@revoked`、`transport.rs` 建连整段限时且超时掐断传输；密码信封在 `pool::authenticate` 解开。终端里的交互式 shell 在 `shell.rs`（`open_shell` → `ShellSession`）：每个终端独占一条连接、开 pty + `shell` / `exec`，首见主机的 yes/no/指纹、密码、keyboard-interactive、私钥口令经 `ShellPrompt` 通道交给宿主在终端里问（`interact.rs` / `key_unlock.rs`，等用户的时间不计入建连超时）；建连 + 认证与会话池共用 `connect.rs`，池 / 「测试连接」/ sidecar 不带提示器，行为不变 |
| `mt-remote` | SSH 远程项目的服务层：SFTP 文件树 / 读写 / 上传下载 / 删除、远程 AI 会话扫描、远程 pane 启动预检。managed Git 负责平台匹配的 helper 部署（本机 helper 经 `mt_extensions::locate` 找；找不到是类型化的 `REMOTE_GIT_HELPER_MISSING`，在部署 deadline 之外调 mt-service 注入的补齐器（`set_helper_provisioner`）下载后自动重试一次，`missing_helper()` 解出缺的平台）、项目级授权校验（默认拒绝，绑定 SSH 端点与远端根目录，变化即重新授权）、托管 SSH Git 会话与身份失效；写结果未知时阻止后续写入，支持原通道 barrier/proof 核对及通道丢失后的只读快照，两条路径均须用户明确确认且重核快照有效性后恢复，不自动重放写操作，不将丢失原通道后的确认视为旧进程已退出。自持小 tokio 运行时，保留同步阻塞核心入口；托管 Git 的阻塞调用经异步 `run_git` 入口交给自有执行器，调用方只 await。终端内置 SSH 的宿主层在 `terminal_shell.rs`：`open_terminal_shell` 当场把 `mt_ssh::open_shell` spawn 到共享运行时（返回的 `OpeningShell` drop 即中止建连），提示通道包成不含 tokio 类型的 `TerminalPrompts` / `PromptReply`（mt-app 不直接依赖 tokio / mt-ssh），远程 pane 与右键接管的 shell 请求（`remote_shell_request` / `login_shell_request`，TERM=xterm-256color，env 只带 `COLORTERM` 与本机有的 `LANG`）；系统 OpenSSH 回退仍是 `prepare_remote_launch`。不依赖 gpui |
| `mt-secret` | SSH 密码封存：AES-256-GCM 信封 + `credential.key` 主密钥（Windows DPAPI / Unix 0600）。在 mt-core 之上，经 mt-ssh 进入 sidecar，依赖表只许 mt-core/ring/base64/serde/serde_json/zeroize（Windows 另加 DPAPI 用的 windows-sys） |
| `mt-usage` | 用量统计：会话轮次解析 / SQLite 账本 / 聚合 / 计价；哪几家接了用量统计只看 `USAGE_SOURCES` 一张表（账本同步按它遍历）；models.dev 价格表的归一 / 24h 磁盘缓存 / 降级链路（`models_dev.rs`，拉网那一跳由 mt-service 的 `pricing.rs` 注入） |
| `mt-core` | 叶子共享库（WSL UNC 解析 / SSH 提示扫描 / 原子写等）。⚠️ 依赖方向铁律：只依赖 serde/serde_json/dirs，绝不反向依赖上层 crate——它同时被三个 sidecar 与 mt-ssh 链接 |

### 服务层与 GUI 分离（`mt-service`）

分层是 `mt-app`（GPUI 壳）→ `mt-service`（进程内无 GPUI 服务运行时）→ `mt-app-core`（纯逻辑）与其余下层 crate。mt-service 不许依赖 gpui / gpui-component / mt-ui（`tests/layers.test.cjs`），所以它的单测与 `tests/headless_service_smoke.rs` 不起窗口就能跑真 PTY。

- **终端 = 会话 + 视图**：每个 pane 一个 `Arc<TerminalSession>`（`AppStore::sessions`，键是 `pty_id`）加一个 GPUI 视图 `TerminalPane`（`AppStore::terminals`）。视图只持 `Arc` 并订阅重绘信号；会话事件经 `session_pumps` 回主线程 `apply_session_event`。写入（含移动端写穿 `write_to_pane`）、resize、OSC 应答都直接走会话，不经视图；OSC 调色板查询由会话按 GUI 推下来的 `TerminalTheme::to_palette()`（`TerminalSession::set_palette`）应答。会话的后台驱动（PTY spawn、16ms 唤醒、内置 SSH 链路、接管等首屏、子进程树探测等）跑在 `mt_remote::shared_runtime_handle()` 上，不占 GPUI 主线程。
- **App 级后台服务不挂窗口**：AI 事件泵（`main.rs` 里 `apply_ai_event` → `notify::deliver_app_alert`）、移动端中转 `mobile_relay::install`、提醒中心 `AlertHub`（声音 / toast / 远程推送在 App 级兑现，窗口只订阅 `FlashRequested` 做任务栏闪烁）、hook 引导 `hook_hint::install` 都在 App 上，不归 Workspace。托盘仍归 Workspace（drop 即摘图标）。
- **生命周期仍是「关窗 = 关应用」**，不做关窗驻留：Windows / Linux 上 gpui 的 `QuitMode::Default` 在最后一个窗口关掉后自己退，macOS 由 `main.rs` 的 `on_window_closed` 补一道 `quit()`。退出时 `on_app_quit` 依次刷配置、`close_ssh_sessions`、`shutdown_all_sessions`、关 AI、`mt_remote::shutdown_on_exit`。单个 pane 收场（关闭 / 删项目 / 重连换 PTY）走 `AppStore::dispose_terminal` → `session.shutdown()`（SSH 活动抄送的 nonce 随之注销）。
- 下沉到 mt-service 的模块在 mt-app 的 `main.rs` 里原路径再导出（`crate::http` / `crate::pricing` / `crate::remote_notify` / `crate::update_check`；`crate::extensions` / `crate::secrets` / `crate::notify` / `crate::mobile_relay` 是壳层文件，`pub use` 服务层后再加 GPUI 接线）。

### PTY 数据流（进程内，无 IPC）

reader 线程读 PTY 字节直接喂 `mt-terminal` 的 VT 状态机，UI 按帧取 grid 渲染。
原 Tauri 版的 16ms 批缓冲 / 有界 channel / 4MB-1MB 双水位背压 / 30s 超时兜底整套
是为 WebView IPC 边界造的，已随架构作废；孤儿 PTY 回收同理（单进程无失引用链路）。
`Parser::advance` 同时维护移动端字节流镜像钩子（`mirror/`）：先补齐跨分片的半截 UTF-8
并按 BSU/ESU 与 2 MiB 溢出截口切段（`sync_cut`，SIMD `memchr(0x1b)` 快路径），确保
桌面端与手机端分批不同也状态一致；4 MiB 环形字节日志只在有移动端订阅时分配，退订宽限
60s 后释放。

Windows 本地 pane 多一层输入协议：ConPTY 启动时发 `CSI ? 9001h` 请求
win32-input-mode，`mt-terminal` 跟踪该模式（`TerminalEmulator::win32_input_mode`）。
两类按键由 `mt-ui::terminal::input::win32_input_bytes` 编码成
`CSI Vk;Sc;Uc;Kd;Cs;Rc _`，其余按键仍走 legacy 字节：① 传统编码表达不了的
`Shift+Enter` / `Ctrl+J`，其中 `Ctrl+J` 的 `Uc=10`（Node raw / `_getwch` 依赖非零
Uc，OMP 需上游放宽解码）；② conhost 会挂起的传统前缀。⚠️ conhost 收到过一条记录后，
就不再把写入末尾的不完整序列当按键冲掉：裸 `ESC` 与 `ESC` + `[ O DEL` 挂到下一键，
`ESC` + `] P X ^ _` 吞掉之后所有按键直到下一条 Esc 记录，所以 `Esc`、`Alt+Backspace`、
`Alt+]` 等按传统字节查表换成等价记录（`held_prefix_record`，名单是把 `ESC` + 每个
ASCII 字节喂给便携与系统 conhost 扫出来的）。前台程序对 Shift+Enter / Ctrl+J
的解释不一：`Shift+Enter` 在 Codex（crossterm 直读记录）与 OMP（自己解码 WSI）里
是换行，在 Claude Code / pi 里被 conhost 翻成 `\r`，是提交。`mt-ai` 的输入旁路
据此判定（`tracker.rs::resolve_wsi_record`）：不在 AI 会话时两条都算回车；
AI 会话里 `Ctrl+J` 算换行，`Shift+Enter` 只有 codex / omp 算换行；Esc 记录换算成
裸 Esc，清行、摘回合闩、打断都与传统 Esc 一致。非 Windows 不跟踪；
`MT_DISABLE_WIN32_INPUT_MODE=1` 可关闭。

### 终端里的 SSH（内置 russh，系统 OpenSSH 回退）

连接的「终端使用系统 OpenSSH 客户端」（`SshConnection::use_system_ssh`）没勾时，终端里的 SSH 全走
mt-ssh 的 `ShellSession`，远端字节由 mt-ssh 自己的输出线程直接喂 emulator，不经 ssh.exe、不经 ConPTY；
勾了就原样走旧实现（远程 pane 起 ssh.exe、右键连接敲 `ssh …\r` + `SshAutofill` + `quick_ssh`），一字不变。
pane 的后端分两层（`mt-service::terminal_session` 模块注释「后端」）：

- **基底**：本地 PTY（含 ssh.exe 回退的远程 pane），或内置 SSH 的远程项目 pane（`exec` 远端命令
  `cd '<path>' 2>/dev/null; exec $SHELL -l`，与回退那条同一句）；
- **接管层**：右键「SSH 连接」= 在基底上叠一条内置 SSH 会话。基底**不杀**、不给它发任何字节，它的输出
  关闸丢弃（不进 emulator / AI 感知 / git 观察，`mt-app-core::output_gate`）；先关闸再
  `TerminalEmulator::begin_takeover` 拍本地屏幕快照，会话收场后 `end_takeover` 收尾，再开闸。**断开不清屏**
  （用户要求）：本地停在提示符 / 行式输出时只把光标那一逻辑行写回原来的 grid 行（conhost 按绝对行号画，
  行号不能变），上面接远端会话的最后几行，下面的空行由 `mt-terminal::bottom` 先不露出来，看着与真的敲
  `ssh` 退出后一样；本地有程序在管屏幕（备用屏 / 鼠标上报 / 藏光标 / 滚动区域 / 光标下面还有内容）才整屏
  原样写回、远端内容推进回看。⚠️ 所以「在底部」不等于 `display_offset == 0`：滚动视口一律走
  `TerminalEmulator::scroll` / `scroll_in`，判往回翻了没有用 `scrolled_lines`，读光标行用
  `cursor_line_text`（`visible_lines` 是视口行）。
  新开的终端要等本地 PTY 回填、首屏提示符画完（光标停在字后面、静默 300ms，最多 5s）才接。
  写入 / 终端应答 / resize / 基底退出按接管阶段路由，路由表在 `mt-app-core::ssh_takeover`；
  接管中右键菜单多一项「断开 SSH」，已在接管中的终端再点连接只提示、不嵌套。

每条内置 SSH 链路一条前台任务，**严格按序**回主线程：建连提示 → 建连结果 → 远端退出；远端输出在
链路闸后暂扣，主线程画完提示、处理完建连结果才放行（提示一定先于 motd 上屏）。首见主机 / 密码 / OTP /
私钥口令在终端里读一行（`mt-app-core::line_input`）：这期间按键**只**喂行编辑器，不进 AI 输入旁路、
不发 `UserInput`、不进移动端；没在读行时 Ctrl+C 取消建连，其余按键进预输入（读行提示一出现即清空，
shell 就绪时才过旁路冲刷）。⚠️ `begin_takeover` 会关掉 win32-input-mode（键盘编码回到传统字节，
行编辑器认的就是这个），`end_takeover` 按快照还原；内置 SSH 的远程 pane 没有 ConPTY，本来就不开
（远端程序自己发 `CSI ? 9001h` 时照常跟踪）。失败 / 取消：醒目的一行进终端 —— 远程 pane 落成「退出」
（重连遮罩照常），接管则收场后再补一条 toast；收场留一行 `Connection to <host> closed.`
（断线是原因）。「SSH 已连接」灯：接管按会话生命周期报，`quick_ssh` 进程树轮询只留给回退那条。

**SSH 文件面板**（`mt-app::ssh_files` + `mt_remote::TerminalFiles` + `mt_ssh::ShellSftp`）：右键 SSH 连上后出现在该终端右侧，断开就收起。它画在 `TerminalPane` **里面**，不是 `SplitNode` 的叶子、不落盘；出现与否每次渲染时按会话真值对账（`FilesDock::sync`），不靠事件增删。

- **走终端那条已认证的连接**另开 SFTP channel，不经会话池：密码 / OTP 可能是在终端里现敲的，池子登不上去。`ShellSftp` 只握弱引用，终端收场即断，绝不另起连接。系统 OpenSSH 回退够不着 ssh.exe 手里的连接，不自动开，用户从右键菜单打开时才走会话池另登录一次。
- ⚠️ **在终端那条连接上收发文件只走 `mt_ssh::SftpChannel`**：它的在途窗口按排队时延伸缩（`mt-ssh::pace`，LEDBAT 思路），给终端让路。会话池那条固定 1 MiB 在途的流水线搬过来，512 KB/s 链路上敲一个键要等 1～2 秒才回显（实测；改后 0.15 秒以内，传输总时长不变）。守门测试 `typing_stays_responsive_while_a_file_moves_on_a_slow_link`。
- **网络卡住时**：`TerminalFiles` 全是异步的，界面线程不等网络。列目录 / 预览丢掉 future 就是取消；上传 / 下载不随窗口走，只认 `TransferControl::cancel`（界面当场放手，没传完的临时文件后台清）。单个请求等 120s，卡过 5s 才被放弃的那条 channel 不再复用；连接真断由终端的 keepalive 判，在途的当场报错（`until_ended`）。界面口径（`browse::Waiting`）：150ms 内不吭声，之后在发起的那一行 / 那颗按钮上转圈，5s 起说等了几秒；去过的目录先摆记着的那一页再核对；同一个又点一遍接着等、不从头来；同一终端重连同一台回到断开前的目录。
- **动画**：面板整块从右缘滑进滑出（`DRAWER_IN` / `DRAWER_OUT`，半路能掉头），终端只在头一帧重排一次，**不许逐帧改终端宽度**（PTY 会一路 resize）；正往外滑的不算开着、不接鼠标。鼠标进目录 / 点上一级时新旧两页按方向推移（`PANEL_SWAP`），键盘、敲路径、刷新瞬切；传输条走 `HeightReveal`。
- ⚠️ **面板开合不许让本地 PTY 跟着变宽窄**：ConPTY 与 grid 各按各的规则重排，本地提示符会画到错的行上。所以面板开着时 `TerminalPane::note_dock_bounds` 把「面板收起后」的尺寸告诉会话（`set_undocked_size`），接管期间基底一直按它，`finish_takeover` 先把 grid 调回这个尺寸再还原快照；pane 的 resize 计时器到点时取 `term_size()` 的当前值，不用排队时的旧值。守门单测是 `文件面板开合之后本地提示符还在原来那一行`（真 ConPTY + 真 PowerShell）。
- **预览只读**：远端只有 stat + 只读打开，取一份到 `remote-previews/`，按 `DocumentSource::Local { external: true }` 打开；每个文件各住一个目录。副本在本机、内容却是服务器给的，判「可不可信」一律问 `DocumentSource::is_untrusted()` 而不是 `is_remote()`：HTML 只看源码、Markdown 先清洗。文件页与页签经 `ssh_files::preview_origin` 显示远端位置，不显示那条本机路径。覆盖上传走 mt-ssh 的流水线，保留目标的权限 / 属主 / 软链。
- 面板平时 `occlude()`（外层分组点一下会把键盘抢回终端），**拖拽中不挡**，否则页签拖到面板上方时分屏落点失灵；`note_file_drag_over` 单独把面板区域排除掉。

### 持久化布局：数据目录里有什么

`{active_data_dir}`（`%APPDATA%\com.mini-term.app`，dev 实例由 `MT_APP_DATA_DIR` 覆盖）：

| 文件 | 内容 | 谁读写 |
|------|------|--------|
| `config.db` | **配置本体**（项目、SSH 连接、全部设置） | 只有主程序（`mt-config::db`） |
| `config.json` | **给 sidecar 读的 SSH 投影**，派生物 | 主程序写，三个 sidecar 二进制读 |
| `config.json.pre-sqlite` | 存量用户迁移前的完整旧配置存档，除密码与中转密钥字段封存外不删不改 | 只在回退/排查时用 |
| `config.db.bak` | 每次成功加载后留的一代库备份 | 库损坏时自动顶上 |
| `credential.key` | SSH 密码信封的主密钥（Windows 内容经 DPAPI 包裹；Unix 0600） | 主程序生成，sidecar 只读（见下节） |
| `layout.db` | 界面布局（见下节） | 只有主程序（`mt-layout`） |
| `agent_sessions.db` | 原生 GUI AI 会话记录、条目级时间线与输入草稿（见下文「GUI AI 会话」） | 只有主程序（`mt-service::agent_session::store`） |
| `agent-session-pastes/` | GUI 会话里粘贴的截图 / 转码图 / 长文本（`mt-paste-*` / `mt-image-*`），草稿与历史气泡引用它们，**不自动清理**（对齐 orca `native-chat-pastes`） | 主程序（`mt-app::agent_session`） |
| `usage.db` | 用量账本（可从 JSONL 再生） | `mt-usage` |
| `hook-server.json` | hook 端口文件 | 主程序写，sidecar 读 |
| `mini-term.log` | 装机版的 stderr/stdout（全部 `eprintln!`、panic 连同 backtrace 与模块基址、启动埋点）。只在进程没有控制台时接管，启动时超 2 MB 轮转成 `.log.1`；`MT_LOG_FILE=1` 可在控制台下强制落文件。backtrace 要解析成函数名 + 行号，把 release 资产里同版本的 `Mini-Term_<版本>_x64-pdb.zip` 解压到安装目录（`mini_term.pdb` 与 exe 同目录） | 主程序（`mt-app::logfile`） |
| `instance.lock` / `instance.window`（Windows）/ `instance.sock`（macOS、Linux） | 同一个数据目录只许一个实例（`mt-app::single_instance`）：`config.db` 按「内存里那份就是全部」写回，两个实例共用会互删对方刚加的项目与连接。第一个实例全程握着锁文件的独占锁，退出 / 崩溃由系统释放；再次启动时把已开的窗口叫到前面后退出，后两个文件就是用来找那个窗口的。锁按目录算，`MT_APP_DATA_DIR` 隔离的 dev 实例照常与装机版并跑；**没隔离就 `cargo run` 会直接切到装机版窗口并退出** | 主程序 |
| `extensions/` | **仅 dev 隔离实例**（设了 `MT_APP_DATA_DIR`）的按需扩展目录。装机版的扩展目录**不在这里**：在 `dirs::data_local_dir()/com.mini-term.app/extensions`（Windows 是 `%LOCALAPPDATA%`，Local 不是 Roaming —— 几十 MB 二进制不该进漫游配置），见下文「按需扩展」 | 主程序（`mt-extensions`） |
| `remote-previews/` | SSH 文件面板的只读预览副本，与 `extensions/` 同级，每次运行一个子目录；退出时删自己的，启动时清掉以前没删成的 | 主程序（`mt-app::ssh_files::preview`） |
| `updates/` | 在线更新安装包缓存，与 `extensions/` 同级（装机版在 `dirs::data_local_dir()/com.mini-term.app/updates`，dev 隔离实例在 `{MT_APP_DATA_DIR}/updates`）。安装包可走 `extensionsDownloadUrl` 镜像模板，但期望 SHA-256 强制取官方 GitHub API `digest` 或官方 `SHA256SUMS.txt`（fail-closed）；启动后延迟 5s 清理 `<= 当前版本` 的旧目录与 `.part-*`。Windows 正式装机版走 `setup.exe /S /LAUNCH` 静默更新并重启，真卸载删该目录、升级保留 | 主程序（`mt-app::updater`） |

⚠️ **config.db 前向兼容**：预览版与正式版会来回装、共用同一个库，所以旧版本**只删自己认识的键**，不认识的 settings 键、项目/连接行里不认识的字段（`extra`）、读不懂的键与行都原样留着（口径见 `mt-config/src/db.rs` 模块注释）。由此两条硬规矩：**删 `AppConfig` 字段时把键名加进 `db.rs` 的 `RETIRED_KEYS`**（否则库里旧值永远留着）；**下线的键名永不复用**。

### config.json 为什么还在（且必须还在）

它不再是配置的家，只剩 `sshConnections` + `projects[]` 的四个 SSH 字段。**那条 sidecar 链路不能动**：

- 三个 sidecar（`miniterm-hook` / `mt-ssh-mcp` / `mt-ssh-cli`）经 `mt_core::config_reader` 自己解析这个文件做 SSH 能力令牌的 fail-closed 鉴权，且**每次请求重读**（主程序里改「关联 SSH」范围要即时生效）
- `mt-core` 的依赖铁律是只依赖 serde/serde_json/dirs——给它加 rusqlite 就是给每次事件都冷启动的 hook 小程序静态塞进一份 SQLite
- `sidecars/src/ssh_service.rs` 那道「拒绝传输 mini-term 自己的 config.json」的安全护栏按的就是这个路径；审计日志与 IPC socket 目录也拿它的所在目录当锚点

⚠️ **改投影形状时必须同步 `mt_core::config_reader::ConfigSshView`**——两边隔着 crate 边界、没有共享类型，只靠字段名对齐。护栏是 `mt-config` 里的 `投影能被_sidecar_的解析器读懂`，它直接调 sidecar 那份解析器。

能不改形状就别改：sidecar 不随主程序发版，装机目录里的旧 sidecar 认不得新字段。「关联 SSH」的**整组关联**（`ProjectConfig::ssh_connection_groups`，组内后续新增的连接也算）就是这么接的——库里存组名，写投影时由 `ProjectConfig::effective_ssh_connection_ids` 展开成连接 id 并进 `sshConnectionIds`，每次保存重写投影，组成员变化即时生效，sidecar 一行没改。

### SSH 密码封存（`mt-secret`）

`SshConnection.password` 在库、投影、`config.db.bak`、`.pre-sqlite` 存档与 SQLite 之前的 `config.json.bak` 五处**一律是信封串** `enc:v1:<base64(nonce‖密文‖tag)>`（AES-256-GCM），明文只活在「表单 → `AppStore::upsert_ssh_connection`」那一小段与认证那一刻。主密钥 32 字节随机，存 `{active_data_dir}/credential.key`：Windows 内容经 DPAPI（当前用户范围、禁弹窗）包裹，macOS/Linux 靠 0600。

- **封存点唯一**：`AppStore::upsert_ssh_connection`（`mt-service::secrets::stored_password`，mt-app 原路径 `crate::secrets` 再导出；密码没改就沿用旧信封——信封每次 nonce 不同，换了会让 `ssh_session_identity_changed` 误判身份变了、白白作废池里的 session）。`ConfigStore::save` 另有兜底封存挡「谁忘了封」
- **解封点三处**：编辑表单回填、终端自动填充（`pane::connect_ssh` / `mt_remote::prepare_remote_launch`）、`mt-ssh::pool::authenticate`——最后一处是主程序与三个 sidecar 共用的，所以 sidecar 不需要任何自己的解封代码
- **迁移**：`ConfigStore::load` 把存量明文一次性封存并回写库，随后 `VACUUM` + `wal_checkpoint(TRUNCATE)`（SQLite 更新一行不会抹掉页内旧 cell 字节，WAL 旧帧里也躺着明文页），再做这一代 `.bak`；`.pre-sqlite` 存档与 `config.json.bak`（旧版本留的一代备份，没人再写）只改密码与中转密钥字段
- **密钥只由主程序生成**（`Vault::open_or_create`），sidecar 走 `mt_secret::global()` 懒加载：在 `mt_core::config_json_path()` 同目录**只读**打开，**刻意不认 `MT_APP_DATA_DIR`**——sidecar 读的投影本来就不认它，密钥跟着走就会拿 dev 实例的钥匙开装机版的信封。主程序在 `ConfigStore::load` 里 `mt_secret::install` 自己那把（先到先得），dev 隔离目录因此各有各的钥匙。常驻的 sidecar daemon 懒加载的钥匙解不开（`Undecryptable`）时会重读一次密钥文件，文件确实换过（主程序重建了 `credential.key`）才换上新钥匙再解一次；`install` 登记的钥匙从不重载
- **降级口径**：`reveal` 对不带 `enc:` 前缀的值原样放行（升级窗口期 sidecar 先读到旧明文投影也能连）；解不开返回 `Undecryptable`，UI 提示「请重新填写密码」，会话池报 `password unavailable`，**绝不把密文当密码送去认证**。凭据库开不起来时加载不失败，密码保持原样并在日志里喊
- **中转桌面密钥同一套**：`mobileRelay.desktopKey` 与 SSH 密码同一把钥匙、同一迁移时机（`ConfigStore::load`）与兜底封存；封存点 `AppStore::set_mobile_relay_endpoint`，解封点 `mobile_relay::install`（建连）与 `mobile_panel::open`（回填），交给 mt-relay 的是明文。空串 = 未填不封存；解不开按未填写处理（中转回「密钥不正确」后停住）并在面板就地标红
- **远程通知凭据同一套**（issue #87）：`remoteNotify` 的 Bark 设备 key / Telegram bot token / Webhook URL 与中转密钥同口径（同一迁移时机与兜底封存，空串不封存）；封存点 `AppStore::set_remote_notify_secret`，解封点 `remote_notify::build_request`（发送那一刻）与设置页回填（`settings::pages_remote_notify`）。发送走 mt-service 的 `remote_notify.rs`（判据复用 `notify::DoneTracker`，`AlertPlan.remote`），reqwest 错误一律 `without_url()`——token 就在 URL 里
- **威胁模型（诚实版）**：防的是配置文件被拷走/同步/被别的账户读到；**不防**同一账户下的本机进程（主程序自己就能无提示解密），与浏览器存密码同一档
- `mt-secret` 的依赖表只许有 mt-core / ring / base64 / serde / serde_json / zeroize，Windows 另加 DPAPI 用的 windows-sys（都是 sidecar 依赖树里已有的），它经 `mt-ssh` 进入三个 sidecar；`mt-core` 的叶子铁律不动，`SshConnection` 序列化形状一字未变

### 按需扩展（`mt-extensions` + `mt-service::extensions` + `mt-app::extensions`）

主包瘦身：远程 Git helper（阶段 A）、SSH 工具 sidecar `mt-ssh-cli` + `mt-ssh-mcp`（阶段 B，扩展 id `ssh-tools`）、语法高亮扩展包（阶段 C，扩展 id `syntax-pack`）由官方 CI 构建、与主程序**同版本**绑定，按需下载到本机。要点（细节见 `crates/mt-extensions/src/lib.rs`、`crates/mt-service/src/extensions.rs`（下载引擎 / 状态表 / 补齐器）、`crates/mt-app/src/extensions.rs`（服务事件转 GPUI：设置页刷新、toast、安装后的 SKILL.md 校正与语法包热加载）与 `crates/mt-app/src/syntax_pack.rs` 的模块注释）：

- **信任模型（定稿，别改）**：扩展清单 `extensions.json` 与 exe 同目录（macOS `Contents/MacOS/`、deb `/usr/lib/mini-term/`），同一安装器写入，信任等级**等同 exe**。任何来源（GitHub / 用户配的镜像 / 离线包）一律先按清单校验 zip 的 sha256 + 字节数，再解包、再逐文件校验 sha256 + 字节数，镜像不可信也无妨。不签名、不在编译期嵌哈希（CI 里桌面与 helper 并行编译，编译期拿不到 helper 哈希）。没有清单（dev / 源码构建）= 不提供下载与离线导入；`MT_EXTENSIONS_MANIFEST=<路径>` 给 dev / 测试指定一份。
- **查找顺序**（`Extensions::locate`）：① exe 同目录旧布局（`remote-git-helpers/<target>/mt-git-helper`、`mt-ssh-cli[.exe]` / `mt-ssh-mcp[.exe]`、语法包动态库 `mt_syntax_pack.dll` / `libmt_syntax_pack.{dylib,so}` 平铺 exe 旁）—— 视同可信、不校验清单，是 dev（stage 脚本）与源码构建的路径，**只在本机没有有效清单时认**（清单缺失 / 过新 / 读不懂）；有效清单在场（正式安装包，或 dev 用 `MT_EXTENSIONS_MANIFEST` 模拟）时一律不认，tar.gz 解压覆盖旧版目录留下的旧 helper / sidecar / 语法包压不住下载的那份 → ②（仅 helper）`MT_REMOTE_GIT_HELPERS_DIR`（显式设的环境变量，照认）→ ③ 本机已装扩展。在场却坏掉的那一层**不会**落到下一层去用别的二进制。NSIS 安装时顺手删掉安装目录里旧版本留下的 `remote-git-helpers/`、`mt-ssh-cli.exe`、`mt-ssh-mcp.exe`（不留过期副本）。
- **存放**：`{root}/<id>/<zip sha256 前 16 位>/<文件>`，`{root}` = `MT_APP_DATA_DIR` 非空时 `{它}/extensions`，否则 `dirs::data_local_dir()/com.mini-term.app/extensions`。下载暂存 `{root}/.downloads/`、解包暂存 `{root}/<id>/.tmp-<随机>/`，全部校验通过后 rename（目录在 = 装好了；解包写出的文件 mtime = 安装时刻，SKILL.md 校正靠它，见下）。内容寻址是为了 Windows 上不覆盖运行中的 exe（mt-ssh-cli 的 daemon 工作目录就是它的版本目录）。启动后台 GC：每个**已知** id 留当前清单那份 + **最近装的一份其它版本**（按版本目录里文件的最新 mtime；当前清单里没这个 id 就只留最近一份），其余版本目录与未知 id 删掉，删不掉（被占用）留到下次；删除一律先 rename 成同级 `.trash-<随机>` 再删（`store.rs::discard`），Windows 上目录里有运行中的 daemon 或已加载的 DLL 时 rename 失败 → 整个原样留着，不会删成只剩半截；**没有清单时 GC 什么都不删**。多留一份是为了预览版 / 正式版共用数据目录来回切换时不必每次重下。NSIS 真卸载删 `%LOCALAPPDATA%\com.mini-term.app\extensions`（删前纳入清场），升级不删、不清场扩展目录。
- **资产**：每个扩展一个 zip，资产名内容寻址 `mt-ext_<id>_<zip sha256 前 12 位>.zip`；每个桌面平台一个离线扩展包 `Mini-Term_<版本>_<平台键>-extensions.zip`（平台键 `windows-x64` / `macos-arm64` / `macos-x64` / `linux-x64`）。打包脚本 `scripts/pack-extensions.mjs`（零 npm 依赖、产物逐字节可复现）；它与 mt-extensions 安装代码的口径由 `crates/mt-extensions/tests/fixtures/` 夹具两头对账（`tests/packExtensions.test.cjs` + `crates/mt-extensions/tests/fixtures.rs`）。CI 里 helper 扩展 zip 只在 remote-git-helpers 作业打一次、只由 upload-helper-extensions 作业传一次；`ssh-tools` 与 `syntax-pack` 是桌面平台相关的：build-desktop 把 `mt-syntax-pack` 编到 `staging/desktop/syntax-pack/`（不进安装包与 Unix tar），package-release 每行把本平台的两个 sidecar 与语法包动态库分别打成扩展并上传（内容寻址，四行不撞名），再生成清单与离线包（见 `release.yml` 文件头）。deb 的 Depends 仍按 mt-ssh-cli / mt-ssh-mcp 算（下载后在本机跑）。
- **下载**（`mt-service::extensions`）：只在用户的显式动作里 —— 设置 →「扩展」点下载 / 全部下载，发起托管 Git 部署（缺 helper 时 mt-remote 在部署 deadline 之外调注入的补齐器，下载有 toast 进度，成功后自动重试一次部署；部署触发的失败 10 分钟内不再自动重下），「关联 SSH」保存时本机没有 mt-ssh-cli（`Origin::EnableSshTools`，toast 进度、无冷却；首次启用下载不成整步失败，更新范围下载不成则范围照存、SKILL.md 不动），或在文件预览里打开语法包里的语言时点顶部提示条的「下载」（`Origin::SyntaxBanner`，toast 进度、无冷却，直接 await oneshot）。**唯一的非显式下载**是升级自愈（`Origin::SelfHeal`），接的都是用户以前的显式选择：启动时有本地项目启用了 SSH 工具而本机没有 mt-ssh-cli，或装过语法包但清单换了一份（`Extensions::is_outdated`；从没装过、在设置页删掉了的不算）→ 后台下载，失败只记日志 + 设置页标原因、不推 toast。共享 HTTP 客户端流式写盘，累计超过清单 size 立刻断，连接 15s、60s 无数据判失败，同一扩展并发 `ensure` 去重（结果经 oneshot 交回，GPUI 任务里直接 await）。地址模板是配置键 `extensionsDownloadUrl`（空 = 默认 GitHub release，代码里不内置任何第三方代理）。
- **SSH 工具（`ssh-tools`）**：`mt_ai::ssh_registry` 经 `locate` 找 mt-ssh-cli，找不到就**绝不写** SKILL.md（`enable` 报错、启动校正跳过）。CLI 换版本 = 换内容寻址目录，SKILL.md 里的绝对路径靠启动校正收敛：旧目录被 GC 多留一份时「引用的 CLI 不在」不触发，收敛只靠「本机 CLI 的 mtime 严格更新」—— 解包文件的 mtime 是安装时刻，新装的那份更新，所以会改指；两个实例来回切时只朝较晚装的一方收敛，不来回改写。`ssh-tools` 装好（下载或离线导入，不论谁发起）后 mt-app 再跑一次校正。daemon 换代与路径无关：IPC 端点（Windows 命名管道按用户 SID、Unix socket 在 `$XDG_RUNTIME_DIR` 或 config.json 同目录）不随 exe 位置变，版本握手只换代更旧的 daemon；旧版本 daemon 在旧目录里跑时 GC 删不掉它（留到下次）。旧版 `.mcp.json` 里指向安装目录 `mt-ssh-mcp` 的历史注册不额外处理（启用 / 停用时本来就会摘除本 server 的条目）。构建可复现与语法包同理（见下一条）：sidecar 版本号本来就不跟随发版，MSVC 链接带 `/Brepro`（`sidecars/build.rs`），链进 sidecar 的代码没变时相邻两版的 `mt-ext_ssh-tools_<哈希>.zip` 应当相同，用户升级后不必重下、SKILL.md 也不必改指。
- **语法高亮扩展包（`syntax-pack`）**：主程序保留 26 种高频 / 小体积语法（gpui-component 显式开启的 22 种 feature + 常驻 `json` + `syntax_languages.rs` 的 `xml` / `ini` / `batch`），16 种大体积语法挪进 `mt-syntax-pack`（原 gpui-component 的 `cpp` / `elixir` / `php` / `ruby` / `scala` / `sql` / `zig` 7 种 + 原 `syntax_languages.rs` 的 `csharp` / `swift` / `cmake` / `proto` / `graphql` / `kotlin` / `powershell` / `dart` / `groovy` 9 种，后 9 种带 `flags::ZED_REWRITE` 交宿主重映射 query）。16 个语法 crate 均未定义 `TREE_SITTER_REUSE_ALLOCATOR`，外部扫描器直接走 C 运行时 `malloc`/`free`，tree-sitter 运行时只在宿主保留一份。宿主 `mt-app::syntax_pack` 启动时在后台 `locate`：来自扩展目录的动态库加载前经 `ring` 重算整文件 sha256 + 字节数，`libloading` 加载（Windows `LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32`，Unix `RTLD_NOW | RTLD_LOCAL`），调 `mt_syntax_pack_entry` 后按 ABI 版本 / 结构体大小 / UTF-8 / `mt_syntax_pack_abi::LANGUAGES` 白名单 / tree-sitter ABI 区间逐项核验，通过后 `mem::forget` 驻留进程（不卸载，避免 tree-sitter 静态指针悬空；Windows 上已加载的旧版 DLL 删不掉会留到下次启动 GC），再在主线程批量注册主名与别名并刷新 `watch_editor` 登记的已开编辑器与窗口。下载或离线导入（或删除把 `Failed` 复位回 `Missing`）后由 `extensions::dispatch` 调 `syntax_pack::on_extensions_changed` 热加载；缺包打开这 16 种语言按纯文本显示，有有效清单时在文件预览顶部出提示条（`render_syntax_pack_banner`），「关闭」只对本次会话生效。⚠️ **构建必须可复现**：扩展按内容寻址，字节一变用户升级后就得重下，所以 `mt-syntax-pack` / `mt-syntax-pack-abi` 的版本号写死、不跟随发版（它进 cargo 元数据哈希，macOS 上随构建目录写进 install name），MSVC 链接带 `/Brepro`（`build.rs`，否则每次写入链接时刻与随机 PDB GUID）；语法、查询、工具链都没变时，相邻两版的资产名 `mt-ext_syntax-pack_<哈希>.zip` 应当相同。内容真变了的那一版，装过的用户由 `syntax_pack::heal_if_outdated` 在后台补下、当场加载。

### 布局持久化（`layout.db`，非 `config.json`）

「启动时还原上次退出的样子」这一整块——三栏比例、中栏比例与显隐、右侧抽屉宽度、
每个项目的分屏树（含 pane 的 shell / cwd / AI 会话身份）、窗口大小位置与最大化态
——住在 `{active_data_dir}/layout.db`，由 `mt-layout` 读写。

- **为什么搬出来**：布局是交互频次的数据，config.json 是月级的。此前拖一次分隔条
  要把整份配置 `to_string_pretty` 重写 + 复制一份等大的 `.bak`（实测 64 KB 配置 →
  一次拖拽约 128 KB 落盘）；现在是一行 upsert（实测同数据 layout.db 仅 4 KB）
- **AppConfig 里那五个字段仍在，但 `skip_serializing`**：只读不写，留作一次性迁移
  入口，观察一版后连字段删除。运行期它们是 `AppStore` 手上的**内存缓存**
  （启动时被 layout.db 的值覆盖），各处 getter 照旧读它
- ⚠️ **布局迁移有个顺序陷阱**：配置迁移一完成，`config.json` 就被覆盖成 SSH 投影，
  `savedLayout` 此后只活在内存那一份 `AppConfig` 上。要是布局迁移偏偏在那一次失败，
  重试时 config 已从 `config.db` 读、`savedLayout` 全是 `None`，旧布局就永久没了。
  兜底在 `store.rs::layout_migration_fallback`——回头读 `config.json.pre-sqlite`
- **迁移幂等靠 meta 标记**，不靠「库里有没有数据」：用户把终端关光后重启，库是空的
  但迁移确实做过，按后者判会把旧布局从 config.json 里复活
- **分屏树整棵存 JSON**（`project_layout.layout_json`），与旧 `savedLayout` 逐字段一致，
  `mt-app::persist` 一行没动。不拆关系表的论证见 `mt-layout` 模块注释
- 库损坏时挪成 `layout.db.corrupt` 并重建空库；开不起来则**本次布局只在内存里活着**，
  界面照常用（与配置加载失败时的「只读模式」同一条红线）

### worktree 关联显示（运行期，不落盘）

agent 在终端 / GUI 会话里进了同簇（主项目 + 它的本机 worktree 后代，`project_tree::local_worktree_cluster`）另一个项目的目录时，pane 同时出现在那个项目里。**所有权不动**：pane 只活在属主项目的 `SplitNode` 里（持久化、关闭、计数、重开都只认属主），关联只是显示层的投影（`mt-app::store::worktree_link`）。

- **当前目录从哪来**：GUI 会话取会话摘要的 `cwd`；终端取 `AppStore::ai_cwds`，来源是 hook——`hook_server` 对 payload 的 `cwd` 去重（`HookTables::last_cwd`，且必须是存在的目录）后发 `StatusSink::cwd_changed` → `AiEvent::Cwd`，**最终** SessionEnd 时发一条 `cwd: None` 撤销；PTY 退出 / 起不来 / `dispose_terminal` 时 `forget_ai_cwd`。没开 hook 的终端不关联。迟到的目录事件对不上活 pane 一律丢。⚠️ **只认主会话自己的目录**（`HookPayload::session_cwd`）：子代理可以各有各的 worktree（Claude / grok 的 `isolation: "worktree"`），它触发的事件与主会话同一个 pane、`cwd` 却是子代理的，照收的话几个子代理并行时关联会在它们之间来回跳。判据是 `agent_id`（Claude / Codex；`claude --agent x` 的主会话只带 `agent_type`，别拿那个判）/ `subagentType`（grok）；`Notification` 一律不看目录——子代理等权限确认时 Claude 发的这条不带 `agent_id`、`cwd` 却是子代理的（2.1.354 实测）。续接用的 `SessionIdentity::cwd` 同一口径。
- **映射**：`cluster_project_at` 在簇内按路径包含取**最长匹配**，命中属主自己 = 不关联；远程项目不参与。
- **渲染**：TerminalArea / redraw / workbench 一律读 `AppStore::display_layout(project_id)`：没有关联时就是自己的布局（借用、零开销）；自己布局为空时合成一个只有关联页签的叶子；自己有布局时**不分屏**，克隆一份把关联 pane 插到**宿主组**（树内第一个叶子）的最前面，自己的页签（含新建的，`append_pane` 追加在末尾）跟在后面。两种摆法都走普通的 `render_leaf`，而且是**同一个叶子 id**：`linked_host_ids`（`RefCell`，`display_layout` 读路径里维护）记着宿主组的 id，合成叶子沿用它（没有过就现起一个），建第一个面板的几处（`new_terminal_with_cwd` / `open_agent_pane` / 重开 / 移动端后台挂 pane）用 `first_leaf_id_for` + `first_panel_leaf` 落进同一个 id，`live_node_ids` 把这些 id 算进去 —— 页签补间、切页签推移都按叶子 id 记状态，id 一换新建第一个终端 / 关掉最后一个就只剩生硬的整组替换；同理 TerminalArea 不把「没有面板 ↔ 有面板」算作切面板（否则整块推移）。关联页签用 `linked_tab_chip` 画（带「关联」徽标、副段是属主名、不能拖、没有 ×），普通分组靠 `linked_owners`（显示页签比树里这一组多出来的那几个）认出它们。宿主组显示哪一页：点关联页签记 `linked_front`（连同当时宿主组自己的活动页签），宿主组自己的活动页签此后变了（新建落在这组、关掉）或 `activate_pane` 点回宿主组自己的页签就让位；关联页签在前时控件簇换成 `↗`、聚焦 / 拖文件按属主走、最大化 / pane 拖入的锚点换成本组自己的活动页签，折叠条不列关联页签，`Workspace::target_pane` 在逻辑焦点是关联 pane 时返回 `None`（按 pane 的快捷键不落到被盖住的那页）。视图实体按 `pty_id` / 会话 id 复用同一个，绝不二开 PTY / 驱动。
- **可见性 / 焦点**：`is_agent_pane_visible`、`visible_agent_sessions`、`note_terminal_focused` / `note_agent_focused` 都要认「关联进活动项目的那个 pane」（`is_linked_into_active` / `active_linked_shown_pane`），否则 worktree 项目里看着的会话不推流式、点了不聚焦；宿主组正摆着关联页签时（`host_shows_linked`），本项目这一组被盖住的那页不算可见。项目行灯 / AI 图标 / 切换器用 `project_light_with_links` 把关联 pane 算进去。完成提醒走 `attention_target`：关联中的 pane 做完时「完成」标（`needs_attention`）只挂在 worktree 行上、不挂属主行，属主或该 worktree 是活动项目都算正看着（不挂标、不弹 toast），终端（`store/ai.rs`）与 GUI 会话（`store/agent.rs`）两条路同口径。
- **子代理的 worktree 各自亮灯**（只有本机终端里的 Claude）：名册的权威在 `mt-ai::subagents`（`SubagentTable` 住在 `HookTables` 里，每个 PTY 一份；变一次就把**整份**经 `StatusSink::subagents_changed` → `AiEvent::Subagents` → `StoreEvent::SubagentsChanged` 推上来，上层整份替换）。起止全按 2.1.354 实测：`SubagentStart` 开跑（主会话 `SendMessage` 续跑会用同一个 `agent_id` 再发一次）、`SubagentStop` 做完、带 `agent_id` 的 `StopFailure` 是 API 错误；没开过头就来的 `SubagentStop` 是压缩上下文时内部起的，不理；结束之后迟到的工具事件不许再点亮。⚠️ **Esc 打断 / `stop_task` 一个 hook 都不发**，只在它自己的记录末尾写一行 `[Request interrupted by user…]`，所以状态轮询线程每 2s 看一眼在跑的那几份记录（`subagents::poll`）。`PermissionRequest` 亮黄灯，用户在那个终端里键入即算处理过（`acknowledge_subagents`，与 pane 自己的黄灯同一处清）。
  - **显示**：`mt-app::store::subagents` 把 `isolated`（目录不是主会话那个）的子代理合成 pane（`mt-app-core::subagent_tabs`，会话标识 `subagent:{pty}:{agent_id}`），并进 `linked_panes`，灯 / AI 图标 / `display_layout` / 切换器就都走关联页签那一套；它**不在任何布局树里**，按 pane id 操作的入口先问 `is_subagent_pane`。`LinkedPane::owner_pane_id` 是派出它的那个终端（`↗` 跳过去）。开跑时自动摆到宿主组前面，正看着的那一页不换。宿主组摆着关联 / 子代理页签时，本项目被盖住的那页既不能拿键盘、也不能当快捷键的目标（`active_visible_pane` / `is_covered_by_linked`），否则打的字进了看不见的终端。
  - **正文**：`mt-service::agent_session::SubagentTranscript` 边长边读 `{主会话记录去掉扩展名}/subagents/agent-<id>.jsonl`（只读新增的部分、按行首跳过又长又用不上的附件行、主会话搬桶时跟过去），经 `ClaudeStreamParser` + `reduce_event` 得出 `AgentThreadState`。**不进 `AgentSessionManager`**：那边的会话会落库、进移动端快照、参与完成提醒。视图是 `AgentSessionView` 的只读来源（`agent_session/subagent_view.rs` 的 `SessionSource`）：给会话视图加会改动会话的动作时，要先看 `read_only()`。视图只留最近看过的 8 个，再点开时重读。
  - 没接的：GUI 会话（名册按 PTY 编号记，它没有）、Codex（没注册子代理的起止事件，只会亮、不会灭）、Grok（事件里没有能对上的 id）。
- **GUI 会话目录会变**：Claude 驱动从根帧（无 `parent_tool_use_id`）的 `EnterWorktree` / `ExitWorktree` 结构化结果（`worktreePath` / `restoredCwd`）与 `system/init.cwd` 发 `DriverEvent::WorkingDirectoryChanged`，reducer 改会话 `cwd` 并落库——Claude 会把会话记录搬到 worktree 的桶里，不跟着改 `--resume` 就找不到。每回合的 `TurnDiffRef::GitCheckpoint` 记下当时的 `cwd`（旧数据缺省 = 会话目录），回合 diff / 回滚 / 「回到此处」按回合自己的目录开仓库（`manager::checkpoint_dir`）。
- **手动切目录**（输入框底部分支芯片 `agent_session/workspace_chip.rs`，额度条左边；可切时左键弹出会话所属项目的 Worktree 管理弹窗 `git::worktree::open_for_session`，带 `SessionTarget` 时「当前」按会话目录认、点行 / 创建后切换改的是会话目录而不是激活项目；不可切时芯片只读、左键不响应；右键复制分支名 / 路径）：只在 `AgentThreadState::workspace_switchable()`（没回合、没排队、不是分叉 / 待 Rewind、Claude 没有 CLI 会话 id）时可切，`AgentSessionManager::change_workspace` 改 `cwd`、清 `cli_session_id`、脱离驱动再按需重连，`project_id` 不变（页签仍归原项目，靠关联出现在 worktree 项目里）。⚠️ 预热连接与切目录有竞态：`SessionSlot::workspace_epoch` 在切目录时 +1，`ensure_connected` 连上后发现代号变了就关掉这条旧连接（Codex / agy 的共享进程按 cwd 分池，旧连接留着会挂错目录）。面板矮到 `DockFitLevel::Composer` 起就不画这一项。
- **会话面板**（`session_panel.rs` + `mt-app-core::worktree_sessions`）：本机来源对 `[活动项目, 它的本机 worktree 后代]` 逐路径并行查再合并，按 `(agent, id)` 去重时留**查询次序靠后**（更深的 worktree）那条——文件实际在那个桶里；每行带 `AiSession::project_path`（`skip_serializing_if`，协议形状不变），预览 / 删除 / 续接都按它，续接开的 pane 仍归活动项目。WSL / SSH 远程 / 分支边扫描只查项目自己的路径。

### GUI AI 会话（`agent_session`）

原生聊天页签，与终端页签同级挂在 `SplitNode::Leaf` 里（`PaneState.agent_session_id`，随布局进 `layout.db`），界面操作对标 stablyai/orca 的原生聊天（终端联动、账户 / 用量 / 外链类外置功能不做，范围与逐批取舍见 `docs/plans/2026-12-10-orca-parity-roadmap.md`）。分层照常：视图 `mt-app::agent_session`、服务 `mt-service::agent_session`、纯逻辑 `mt-app-core::agent_session`。

- **四家驱动**（`mt-service::agent_session::{claude,codex,agy,pi}`，子进程走 `transport::spawn_stdio_process`：与终端同一份基础环境 `mt_pty::terminal_base_env`、去掉 `MINITERM_PTY_ID`、Windows 下 `CREATE_NO_WINDOW` + Job Object；可执行文件按那份 `PATH` 的顺序解析、与终端敲命令一致——**不许跨目录先抢 `.exe`**，否则 Codex 桌面版附带的旧 `codex.exe` 会压住用户升级过的 npm `codex.cmd`）：Claude Code `stream-json` 双向控制协议，每会话一个按需进程（必须 `--permission-prompt-tool stdio`，严禁 `--bare`——会跳过 OAuth）；Codex `app-server --stdio` 共享常驻进程，按 `threadId` 多路复用；agy `agy acp`（ACP / JSON-RPC 2.0）共享进程池，按 `sessionId` 分发；pi `pi --mode rpc`（严格 JSONL）每会话一个按需进程，见下一条。真 CLI 的 e2e 在 `crates/mt-service/tests/agent_session_real_e2e.rs`（默认 `#[ignore]`；pi 那条用隔离 `PI_CODING_AGENT_DIR` + faux 假模型扩展，不联网不花 token）。
- **pi 驱动**（`mt-service::agent_session::pi`，照 orca `src/main/pi/rpc/*`）：命令按 `id` 关联回包、并发处理；`prompt` 的回包在预检后才到（可能等扩展对话框），不设超时，所以发送 / 打断 / 切模型都先克隆 `Arc` 再放掉 `driver_handle` 锁去等。回合收尾以 `agent_settled`（或 `agent_end{willRetry:false}`）之后的 `get_state` 空闲核对为准；运行中插话走 `prompt.streamingBehavior = "steer"`；扩展对话框 `extension_ui_request`（confirm / select / input / editor）映射成审批 / 提问卡（卡片标题用 pi 给的），`notify` / `setStatus` 等忽略；`/compact [说明]` 走 RPC `compact`；技能以 `/skill:名字 参数` 开头发。续接先用 `mt_ai::sessions::find_pi_session_file` 找会话文件再 `--session <文件>`，fork 用 `--fork <文件>`——**不用 `--session <id>`**（跨项目命中时 pi 会在 stdout 上提问、卡住握手）；找不到文件开新上下文并在时间线里说明。「回到此处」/ 回复分叉与 agy 同口径（新上下文 / 首条消息带对话）。⚠️ pi 1.9.0 的启动竞态：扩展注册的 provider 赶不上选默认模型时整个进程模型一直是 `unknown`（实测约 1/20），可用模型里却有它——握手按「会话自带 → pi 设置默认 → 第一个可用」补选（`pick_startup_model`），一个可用模型都没有才报没登录。bash 的退出码在 `result.structuredContent.exit_code`，edit 收尾换成 `details.patch` 的精确补丁。驱动落盘为 `"pi"`，旧版本读不懂按 Claude 处理。
- **权限档**（`PermissionMode::modes_for`）：Claude 请求审批 / 接受编辑 / 代我审批 / 完全访问，Codex 无「接受编辑」，agy 无「完全访问」，pi 只有「完全访问」（没有审批事件，工具一律直接跑；只有一档的驱动输入框不显示权限下拉，`has_permission_picker`）；Plan 独立于权限档。⚠️ Claude **只有以完全访问档启动**才加 `--dangerously-skip-permissions`，其余档只传 `--permission-mode`，任何档都不带 `--allow-dangerously-skip-permissions`（照 orca）；中途切完全访问会被 CLI 拒，退到「代我审批」并出警告，意图只在内存里、下次拉起进程时以完全访问启动（`claude_permission_args` / `claude_permission_ladder`）。Codex 完全访问 = `approval=never` + `danger-full-access` 沙箱。
- **新会话沿用上次配置**（`mt-app-core::agent_session::session_preset`）：用户经模型 / 强度选择器或权限下拉（`AgentSessionManager::set_model` / `set_effort` / `set_plan_base_mode`）切换后，把该会话此刻的**整套**配置记成这家驱动的预设（模型与强度是一对，不拆开记；Plan 不进预设，Plan 期间记退出后回到的档；进出 Plan 的 `set_permission_mode` 不记），桌面直开与移动端发起的新会话都按 `new_session_defaults(driver)` 起步，权限档不在该驱动选择器里时退回「代我审批」。存 `agent_driver_presets` 表（v8）。⚠️ Codex 新线程的 `thread/start` 会回报 config.toml 的默认强度，会话自带强度时以会话的为准（`codex_start_effort`），否则握手一完预设强度就被冲掉。
- **提示建议**（设置键 `chatPromptSuggestions`，缺省开）：Claude 走 initialize 请求里的 `promptSuggestions: true`，**不用 `--prompt-suggestions` 启动参数**（旧 CLI 遇到不认识的参数直接退出）；Codex 回合结束后发一次 `thread/sample`。建议只在内存（`#[serde(skip)]`）。

持久化在 `{active_data_dir}/agent_sessions.db`（与 `config.db`、`layout.db` 隔离，Schema v8），由 `mt-service::agent_session::store` 与后台合并写线程 `AgentPersistWriter` 维护。⚠️ **前向兼容口径同 config.db**：预览版 / 正式版来回装共用这个库——`schema_version` 只升不降，新列一律 `ensure_column` 补、旧版本照样读写别的列；新字段一律 `serde(default, skip_serializing_if)`，新枚举值要有旧版本读得懂的落盘形态（如 `ToolStatus::Interrupted` 写成 `failed` + `endedAs`，`PermissionMode::FullAccess` 旧版读成请求审批），未知值宽容反序列化：

- **表结构**：`agent_driver_presets`（v8，每家驱动最后一次的模型 / 强度 / 权限档，见上「新会话沿用上次配置」；旧版本不认识这张表，原样留着）；`agent_threads`（会话元数据与状态；v5 加 `pending_rewind`，v6 加 `extras_json`——Plan 前档位、模型 / effort 目录、排队消息、Goal、异步提问等逐字段宽容解析的杂项，v7 加 `fork_json` 分叉来源）、`agent_turns`（回合元数据与 checkpoint 引用，v5 加 `cli_anchor`）、`agent_items`（条目级增量行，按 `(thread_id, turn_seq, item_idx)` 主键写单条，流式输出不再整轮重写 JSON）、`agent_drafts`（每会话输入框草稿文本、行内 pill、附件与引用）。
- **合并写入与分页**：高频 delta 经 `AgentPersistWriter` 在后台单写者线程上按 300ms 窗口合并落盘，会话完成 / 切换 / 关闭 / 退出前同步 flush；重启恢复只载入每个已开标签最新约 300 行（`load_all_open_tabs_paged`），更早回合在时间线滚动到顶附近按页预取（前插时锚定视口不跳动）。⚠️ **内存里只有尾部一页时，整轮替换绝不能删库里没载入的老回合**：`ThreadWritePatch` 的 `TurnsReplace { from_seq }` 只删 `seq >= from_seq`（`has_older_turns` 时取已载入的第一回合），驱动回放的历史（`HistoryLoaded`）在有未载入老回合时一律不采纳（`reducer::should_adopt_driver_history`）。
- **中断收尾与故障隔离**：启动加载时把上次异常退出留下的 `InProgress` 回合统一标为 `Interrupted`、未完成工具标 `Failed`，并记一条带「继续」动作的系统提示，不卡死在运行态；同时后台扫描并清理**本实例命名空间下**已不存在会话遗留的 checkpoint 孤儿引用；库损坏时挪成 `.corrupt` 并重建空库，不阻断主界面启动。
- **Git Checkpoint 安全约束（P0-6）**：每回合前后各拍一张快照，基于纯内存 index 构造孤立 commit 对象写入 `refs/miniterm/checkpoints/<实例命名空间>/<会话>/turn-<seq>-{before,after}`，不改写用户 `.git/index` 与工作区；跳过 `> 16 MiB` 大文件并记录在 `TurnDiffRef::GitCheckpoint::skipped_large_files` 中，每会话最多保留 30 个回合 ref。**实例命名空间**（`CheckpointNamespace`）= 规范化数据目录的 FNV-1a 64 位哈希：dev 隔离实例与装机版对同一仓库各扫各的，孤儿清扫不会删对方的 ref（早期无命名空间的旧 ref 不认领也不清扫）。执行「回到此处」文件回滚时先检查同仓库是否存在其它运行中会话（有则拒绝），回滚强制 `update_index(false)` 保护暂存区、跳过大文件；**回滚范围逐回合取**（`mt_project::git::plan_restore`）：该回合 before/after 快照之间真的变了的路径，有编辑工具（成功的）触及路径时再取交集——不会把回合结束后用户自己改的文件一起回滚；同一文件被几个要撤销的回合改过，恢复成最早改它的那一回合之前。⚠️ **只删证明得了是回合新建的**（before 树里没有、after 树里有）：忽略文件（`.env`）与超大文件从来不进快照，单凭「before 里没有」就删会删掉用户早就有的文件。⚠️ `CheckoutBuilder::path` 收的是 pathspec 不是路径，要经 `exact_pathspec` 转义（`[id].tsx` 会连带匹配 `i.tsx`，`#` 开头的被当注释丢掉后等于没给范围、整个工作区被强制检出）。回合后的快照是异步拍的，`DriverEvent::TurnDiffUpdated` 带 `turn_seq` 指名回合，不许按「最后一个回合」挂。
- **「回到此处」续接上下文**：截断后会话不会丢掉 agent 上下文，而是记一条持久化意图 `PendingRewind`（存在 `agent_threads.pending_rewind`，重启后仍在），下次连接时兑现：Codex 用 `thread/fork` 的 `lastTurnId`（保留的最后一回合 id）分叉，Claude 用 `--resume <id> --fork-session --resume-session-at <assistant uuid>`（锚点是 stream-json 主线 `assistant` 消息的 `uuid`，回合结束时由 `DriverEvent::TurnAnchor` 落到 `agent_turns.cli_anchor`），agy 与拿不到锚点的回合（旧数据、乐观回合）只能开新上下文（`Fresh`）——这时 toast 明确告诉用户 agent 不再记得保留的对话；分叉失败也退到新上下文并在时间线里留一条提示。意图在采纳一个**不同的** CLI 会话 id 时才清掉（`reducer::adopt_cli_session_id`）。截断进未载入范围时先从库里回填一页，回合序号不会从 1 重新数。
- **其它运行期约束**：Codex Plan 模式每回合在 `turn/start` 带 `sandboxPolicy: readOnly`（中途切到 Plan 也生效，切回来恢复线程自己的写策略，`codex::codex_turn_sandbox_policy`；线程自己的策略**只有 `workspaceWrite` 能沿用**，以完全访问建的线程降档后必须真的进沙箱）；Codex 自己开的回合（在跑的会话目标）不经 `turn/start`，沿用线程上的设置，所以切权限档与设定 / 恢复目标之前要用 `thread/settings/update` 把新档装到线程上（`CodexServerPool::sync_thread_permissions`，已经一致就不发；装不上不开目标）；关闭仍在运行 / 等确认的标签会先打断该回合（限时 3s）再脱离驱动，再清掉该会话的 checkpoint ref；GUI 里的回滚、「回到此处」与回合 diff 都在 background executor 上跑 git，不占 GPUI 主线程。
- **Claude 回合收尾与压缩**（照 orca）：进程以 `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS=1` 启动，主线 `system/session_state_changed: idle` 是权威的回合结束——回合发出后 CLI 报过 `running` 又报 `idle` 却没给 `result`（停止后直接回空闲等）就以 idle 收尾（停过记中断、否则记完成），不再一直停在「执行中 / 压缩中 / 停止中」；只认 `running` 之后的 idle，上一回合迟到的 idle 不会关掉刚发出的下一条。压缩态只认主线 `status` 帧（子代理自己压缩不点亮主线活动行，子代理的 `compact_boundary` 也不画分隔行），idle 一到压缩态清掉。`compact_result: "failed"` 先扣着：`/compact` 失败或回合随后失败才出「上下文压缩失败」，`too_few_groups` 这类 CLI 放弃后照常跑完的不报。插话不带 `priority`，CLI 默认在下一步边界并入同一请求（2.1.340 实测，压缩中插话不会中止压缩）。真 CLI 回归：`agent_session_real_e2e.rs` 的 `claude_real_auto_compaction_mid_turn_settles`（把自动压缩阈值压到 45k 触发回合中途压缩）。
- **`/compact` 三家各走各的**（判定统一用 `mt-app-core` 的 `compact_command_instructions`）：Claude 原样作为用户消息（CLI 自己解释，说明照传）；**Codex 必须走 `thread/compact/start`**——app-server 的 `turn/start` / `turn/steer` 不解释斜杠命令，`/compact` 走那里只会被模型当普通文本回一句话（0.175 实测），压缩作为一个回合推回（`turn/started` 认领乐观回合 → `contextCompaction` 条目 → `turn/completed`），协议不收说明（丢弃）；agy 作为 `session/prompt` 发出，1.5.29 实测**不发 `compaction_update`、不回话**，只有一条压缩前的 stale `usage_update` 后 `end_turn`，所以发出即点亮「压缩中」、正常收尾补分隔行（带说明时 agy 压缩完把说明当一句话回复，分隔行落在回复前，回复后的读数保留），agent 自己报了 `failed` 出失败行。`/compact` 从不插话：运行中按插话发的一律排队，排队卡「立即发送」退成打断并发送。
- **SSH 交互浮层**（AI 经 `mt-ssh-cli` 的调用，同终端 pane 那一套，规格见 `docs/specs/ssh-activity-overlay-v1.md`「扩展：GUI 会话页签」）：抄送地址按会话登记（`FeedOwner::Agent`，会话活着期间不变、`close_tab` 注销），Claude / pi 拉起时注入进程环境，Codex 经 `thread/start|resume|fork` 的 `config` 覆盖 `shell_environment_policy.set.MINITERM_SSH_FEED` 按线程注入；agy 共用一个进程，只能注入进程级共享地址，调用归属由 `AgentSessionManager::route_shared_ssh_call` 按在跑的工具判（多个 agy 会话同时调用可能记错）。⚠️ `transport::spawn_stdio_process` 必须剔除宿主进程环境里的 `MINITERM_SSH_FEED`（同 `MINITERM_PTY_ID`），否则从 mini-term 终端里启动的实例会把 GUI 会话的调用抄送到宿主实例的终端浮层上。

GPUI 侧踩过的坑（视图层都有守门测试或注释，改之前先看）：

- **`group_hover` 里不能切 display**（`.hidden()` / `.flex()` 等）：gpui-fast 的组 hitbox 在 paint 阶段才登记，prepaint 时读不到悬停、`display:none` 的子树整枝跳过 prepaint，paint 时又按可见去画 → `must call prepaint before paint` abort。悬停显隐用 visibility / opacity 叠放（`composer::hover_swap_icons`）或 `on_hover` 记状态后条件渲染；守门单测 `group_hover_里不切_display` 扫全 `src/`。
- **Input / Textarea 的动作先吃键**：↑ ↓ Tab Enter Esc 等绑成组件动作，处理完不冒泡，冒泡阶段的 `on_key_down` 收不到——输入卡、rail 列表、查找条一律在**捕获阶段**截（`capture_action` / 捕获阶段 key_down）。同理 gpui 先分发键位动作再分发 key_down：和全局键位同键的会话内快捷键（如 `Ctrl+F` 查找）要在聊天根节点 `on_action` 接，否则被 Workspace 的终端动作吞掉。
- **Windows 主线程的栈是 `mt-app/build.rs` 拉到 8 MB 的**（`/STACK`，链接器默认 1 MB；Linux / macOS 本来就是 8 MB），别删：GPUI 的绘制按元素树逐层递归，每多套一层 `div` 约多吃 30 KB 栈，release 也一样；会话正文外面就套着三十来层，1 MB 时一条六层的列表就让整个进程「main has overflowed its stack」退出，没有 panic 可接，页签又随启动恢复、一打开就再崩。量最高水位：读主线程 TEB 的 `StackBase - StackLimit`。
- **`window.use_asset` 等只能在排版 / 绘制阶段调**（它取 `current_view()`，事件回调里没有在画的视图会 panic）：图片 / Mermaid / 数学公式都在元素的排版绘制路径里取，事件回调只记状态再 `cx.notify()`。另：视图自己的监听器跑在它的 `update` 里，回头 `view.read` 会双重借用 panic（面板右键菜单为此改成按会话 ID 构造）。
- 新依赖 `latex-rust ~2.1.1`（仅 mt-app，`default-features = false, features = ["std"]`）：LaTeX → SVG 再交 gpui `SvgRenderer`，内嵌 STIX Two Math 字体约 819 KB；钉 2.1.x 是因为 3.x 要 rustc 1.99。
- **鼠标悬停移动时的整窗出帧有封顶**（`mt-app::hover_pace`，仅 Windows）：悬停高亮每跨一行就是一次整窗重画，引擎判定「高频输入」后 1 秒内还会把没变的画面重复提交（`high_rate_input`，0.1.23 仍没有开关），高刷屏 + 核显上关掉动画光移动鼠标 GPU 就 90%+。做法是主窗口子类化、在 `WM_PAINT` 上按「前台帧率」（低于 60 按 60 算，再对齐到屏幕刷新率的整分频：144Hz 屏上是 48）压帧，到点由线程补画；引擎每画完一帧会多发一次空的 `WM_PAINT`，不许算进名额；拍长必须与水波纹 `mt_ui::wave` 同一把尺子（`motion::align_to_refresh`），两边不一致波纹的帧就时早时晚；鼠标输入不丢，点击 / 滚轮 / 拖拽 / 键盘后 600ms 内不限。`MT_DISABLE_HOVER_PACING=1` 关掉做对比。⚠️ 量这类问题别在隐藏桌面上直接投 `WM_MOUSEMOVE` 就下结论：真光标不在窗口里，Windows 会立刻回一条 `WM_MOUSELEAVE`，每次移动都变成进出各一次整窗重画（假象）。
- **永续动画不许 `with_animation(..).repeat()`**（连同内部就是它的 gpui-component `ShimmerText` / `Spinner`）：它每帧 `request_animation_frame` = `cx.notify(AgentSessionView)`，一颗转圈就让整个会话视图按屏幕刷新率重建、AI 跑多久满帧多久。转圈 / 呼吸 / 扫光用 `agent_session/pulse.rs`（相位取 `mt_ui::motion` 低频泵），守门单测 `永续动画不走逐帧重绘` 扫全 `src/`。泵分两档：转圈走 `pulse_phase`（前台 10fps）；呼吸 / 扫光这类连续动画走 `pulse_phase_smooth`（顺滑档，跟随设置页「前台帧率」、默认 30、封顶 60，`redraw::set_frame_rates` 下发）——10fps 下它们一顿一顿看得出来。顺滑档的快拍只 notify 登记了顺滑动画的 view，前台没有顺滑动画即退回 10fps；后台 2fps、最小化停泵不变。
- **解析 Markdown 只经 `file_viewer/md_parse.rs` 的 `parse_markdown`**：`markdown` 1.0.0 遇到 `------\nStep 1\n------\n------\nStep 2` 这类日志写法会 panic，解析跑在窗口过程里，展开穿不过去就是整个应用退出。守门单测 `markdown_只经受保护的入口解析` 扫全 `src/`；全局 panic 钩子对这里接得住的 panic 不抓栈（流式时每 33ms 一次）。
- **行投影里的 Markdown 清洗走 `agent_session/md_memo.rs`**：投影流式时每 33ms 整段重跑，`sanitize_session_markdown` 是一次完整 GFM 解析，直接调会让旧回合每次重新解析（100 条回复 ≈ 18~28ms / 次）。定稿文本用 `session_markdown(text, true)` / `PathLinks::linkify`，流式中的那条传 `false`。
- **会话里的图片别用 `img(path)` / `ImgResourceLoader`**（也别给 gpui-component `AttachmentMedia::src` 传路径，它内部就是 `img(path)`）：gpui 按原图尺寸整张解码，资源缓存与图集纹理都不会自己放（E2E 截图曾把装机版内存撑到 1~4 GB；160 张 1600×1000 截图的会话实测修复前 2.1 GB / 显存 1.07 GB 且关标签不放，修复后 0.39 GB / 0.22 GB、关标签回到启动水平）。缩略图、输入框附件栏与正文图片走 `agent_session/chat_image_cache.rs` 的 `ChatImageAsset`（按显示框降采样，缩略图先居中裁成框的比例；最后一个用过它的会话视图释放时才放），查看器原图走 `ChatFullImage`（翻走 / 查看器实体释放就放，进程级记账）。正文 ```mermaid 图同理，走 `ChatMermaidAsset` + `ViewImages::use_mermaid`，别直接 `use_asset::<MermaidAsset>`：那份与文件预览共用缓存条目、从不放（30 张流程图的会话翻一遍内存 +140 MB、显存 +250 MB，关标签一点不退）。**别加按时间 / 按预算的淘汰**：视图保留与滚动层（`list` 留着视口上下各两屏的行）会让「这几帧没画到」的图仍在场景里，这时摘纹理 DirectX 后端会崩。

### 会话记录扫描范围（设置 →「会话记录」）

用户可按 AI CLI 停用会话记录扫描（配置键 `sessionScanDisabled`，记**停用**名单，新接的 agent 默认在范围内）。停用的那家在这些入口里**整个跳过、不碰它的目录**：本机 / WSL / SSH 远程的历史列表、分支树（含自记账边补标题）、用量账本同步与查询、手机端会话列表（走同一个 `get_ai_sessions`）。

- **只管扫描**：状态灯、输入检测、hook 注册、对话镜像、读正文、续接 / fork 都不看它
- **进程级一份**：`mt_ai::ScanScope`，mt-app 在 `AppStore::assemble`（任何扫描之前）与 `set_session_scan_enabled` 时推进来；范围变了会作废会话列表缓存并推进代号。各 crate 直接问 `ScanScope::current()`，纯函数一律收 `ScanScope` 值参数，单测不碰全局
- **用量账本不删行**：停用期间已入账的行留着，`query_sessions_in` 整会话滤掉；重新启用后文件指纹还在，只补同步变动过的文件。滤在 Rust 侧而不是 SQL 里 —— 两条窗口查询的参数形状与执行计划有单测钉着
- 新接一家要扫会话记录：在 `mt-ai::sessions::sources`（本机 / WSL / 分支）或 `mt-usage::USAGE_SOURCES` 里挂一行；SSH 远程在 `mt-remote::sessions::REMOTE_SOURCES`

### AI 状态判定（idle / ai-idle / ai-working）

hook 上报（`mt-ai::hook_server`）一旦启用即为权威，退出以 SessionEnd 为准；无 hook 时降级为输入检测（`mt-ai::detect` 识别键入的 `claude`/`codex`/`opencode`/`pi`/`grok`/`omp`/`agy` 命令，含 ↑ 历史/Tab 补全的行快照兜底与输出回扫）+ 输出活跃度轮询。非 hook 的例外有三条：

1. **用户打断**：Claude 在 Esc/Ctrl+C 中断时不发任何事件（官方文档明示 `Stop` 不触发），由写入侧识别裸 Esc/Ctrl+C 后调 `note_user_interrupt` 把 hook 状态收敛为 ai-idle，cause=`Interrupt` 不算完成。
2. **停摆兜底**（`stall_settle_target`）：hook 停在 ai-working 且状态与 PTY 输出双双静默 10s 时收敛——此前触发过退出（Ctrl+D/双击 Ctrl+C/`/exit` 且之后无 hook 事件扶正）判为已退出 → `idle`/cause=`StallExit`，否则 → `ai-idle`/cause=`Stall`；正等用户批准的 pane（上次 cause 属 attention 类，如 Codex 的 `PermissionRequest`）豁免，否则黄灯会被抹掉。
3. **退出兜底**（`monitor::exit_settle_due`，只对没有 SessionEnd 的 agent，即 `AgentSpec::session_end_hook=false` 的 agy）：hook 状态停在 ai-idle、输入检测已判退出（agy 是 Ctrl+D 连按两次 / `/exit` / `/quit`）、状态与输出双双静默 10s → 视同 SessionEnd 清掉 hook 状态，回落 idle/cause=`StallExit`。

**铁律**：三条兜底都把结论**落盘**进 hook 状态，触发一次即收敛、不再摆动——无记忆兜底（假完成每 20~50s 重复播报）是踩过的坑，别回去。

降级路径（无 hook，`hook_enabled` 缺省就是关的）的完成播报同一条铁律：用户在 AI 会话里提交一行才给 pane 上**回合闩**（`SessionTracker::take_turn`），这一回合第一个 ai-working→ai-idle 下降沿不带成因（UI 认作完成）并摘闩；没人提交过的下降沿（启动 banner、TUI 空闲期零星重绘）与同一回合之后的下降沿一律带 cause=`Quiet`，不播报。裸 Esc / Ctrl+C / 退出摘闩——被打断的回合不算做完。

**PTY 死了（退出 / 没起来）error 是终态**：store 当场撤出 mt-ai 的 500ms 轮询（`AiBridge::remove_pane`）、清掉它的完成记录，`apply_ai_event` 对 error pane 的迟到事件一律不收；只有重连换一条新 PTY 才离开。

**界面上的灯是五档**（`mt-app::tree::StatusLight`）：`PaneStatus` 四态（后端与移动端协议口径，不加值）再叠 `attention` 位，多出第五档「等你处理」（实心圆 + 叹号，`ui::color_attention`），优先级 error > attention > ai-working > ai-idle > idle。页签、折叠标题条、悬停预览、项目行、切换器、终端列表竖条、边条全局徽标、会话列表都按它画。

### 移动端中转体系（`relay-server/` + `mobile/` + `mobile-app/` + `mt-relay`）

- `relay-server/protocol`：桌面端、中转与原生移动端 App（`mobile-app/rust`）共享的协议消息 crate（JSON over WebSocket，serde camelCase，版本号握手校验，当前 v2）；PWA 侧 TypeScript 类型在 `mobile/src/protocol.ts` 手写镜像，两侧字段必须同步维护
- `relay-server/server`：axum 中转，只做转发不落盘；桌面端接入需携带 `MT_RELAY_DESKTOP_KEY`（未配置即拒绝一切桌面连接，fail-closed）
- **流式实时终端（仅原生 App，issue #116 方案 B）**：桌面端在 `SessionsSnapshot` 宣告 `supports_terminal_stream` 能力门控；原生 App 收到后走 `SubscribeTerminalStream` → `TerminalStreamReset`（VT 快照，默认 3000 行历史）+ `TerminalStreamData`（原始 PTY 字节增量，512 KiB / 32 条在途窗口由 `TerminalStreamAck` 流控）+ `TerminalStreamDigest`（2s 静止后 FNV-1a 摘要对账防分叉），在手机端 `mt-terminal` 中维护 5000 行本地回滚、30Hz tick 合帧与惯性滚动，支持断线 `resume` 续接；alt screen 下纵向滑动经 `TerminalScroll` 由桌面端按鼠标报告/应用光标键模式编码写回 PTY。旧桌面或旧中转（字段缺省 `false`）自动降级到旧 `SubscribeTerminal` / `TerminalScreen` 截屏路径；PWA 保持截屏路径并在列表与终端视图附「在 App 中打开」引导
- **AI 启动器**：桌面端配置的具名 `{名称, shell?, 命令}`，移动端只按 id 引用、看得到名字，命令文本从不经过移动端或中转（ADR 0002 的边界）
- 部署见 `docs/deploy-relay.zh-CN.md`（英文版 `docs/deploy-relay.md`）

## 注意事项

- **不可信的路径碰盘之前先问 `mt_core::path_key::is_foreign_share`**（终端输出、AI 回复、Markdown / HTML / SVG 里写的路径都算）：Windows 上 stat 一下 `\\host\share\…` 就会去连那台主机、自动交出当前账户的 NTLM 凭据，悬停和自动加载的图片都能触发。只放行与项目根 / 会话 cwd / 文档目录在同一个共享上的。项目内读写统一经 `mt_project::fs::verify_under_project_root`，已经带这道检查；UNC 的写法很多（斜杠混写、`\\?\UNC\`、`\\.\UNC\`），别自己写 `starts_with`。同理，自定义图片资源转交 gpui 解码一律走 `mt-app::svg_guard::load_image`，自己生成的 SVG 走 `strip_external_refs` —— usvg 会把 `<image href>` 当本机路径去读
- Grok 的 hook 接入与另外两家有两处结构性差异，改动前先看 `mt-ai::hook_registry::register_grok_hooks` 的注释：① grok 默认还会扫描 `~/.claude/settings.json` 的 hooks（Claude 兼容层），同一事件会来两趟，sidecar 靠 `GROK_SESSION_ID` + 是否带 argv 丢弃兼容层那趟（只注册了 Claude 的用户必须放行——那是唯一来源，判据落在原生 hook 文件是否在场）；② 注册进 `~/.grok/hooks/` 的命令必须是**不含空格的裸文件名**（hook 二进制随注册复制进该目录），带空格会被 grok 丢给 shell，而 Windows 上具体是 git-bash/pwsh/powershell/cmd 由环境决定、四家引号语义互斥；事件名改由 grok 注入的 `GROK_HOOK_EVENT` 传递
- oh-my-pi（omp）的 hook **不走 sidecar**：它的扩展点是 Bun 进程内加载的 TS 模块，`mt-ai::hook_registry` 把自带的 `crates/mt-ai/assets/miniterm-omp.ts` 整份写进 `~/.omp/agent/extensions/miniterm.ts`，扩展在 omp 进程内 `fetch` 本地 hook 服务器、事件名翻译成与 Claude 同名的 PascalCase。两条硬约束：① **只有 `ctx.mode === "tui"` 的主会话上报**——omp 的子代理是同进程内的独立会话，会重新绑定所有扩展工厂，照常上报会把父会话误报成完成；② 打断后的 `agent_end` 以 `Stop` + `reason: aborted` 上报，hook server 落成 cause=`Interrupt`。模板里 `pi.on(...)` 的事件集与 `OMP_HOOK_EVENTS`、上报的事件名与 `OMP_REPORTED_EVENTS` 都有单测逐条对账，改模板先改常量
- pi（earendil-works/pi，omp 的上游）同样走进程内 TS 扩展（`TsExtension`，写进 `~/.pi/agent/extensions/miniterm.ts`），但模板是另一份 `crates/mt-ai/assets/miniterm-pi.ts`，**两份不能互换**（对照实测：omp 模板装进 pi 会在 API 重试中途误报 StopFailure、漏掉权限对话框）：① 回合结束只认 `agent_settled`（pi ≥ 0.80.4）——`agent_end` 在自动重试 / 压缩重试 / 排队消息时一回合会来多次；② 没有 `session_switch`，换会话与 `/reload` 都是 `session_shutdown`(reason) 拆旧运行时 + 新运行时 `session_start`，只有 `quit` 是退出、`new/resume/fork` 打 `clear` 墓碑、`reload` 不报；③ 没有审批事件，扩展对话框走 `ui_prompt_start/end`（pi ≥ 0.84.4），只在回合进行中映射成 Elicitation 黄灯。对账常量是 `PI_HOOK_EVENTS` / `PI_REPORTED_EVENTS`。omp 也认 `PI_CODING_AGENT_DIR`，设了它两家共用同一个 `miniterm.ts`，归属按模板里的 `const AGENT = "…"` 认（`TsExtension::owns`）——别改掉模板里这一行，否则启动自愈会互相改写对方的注册。验证除了 `tools/pi-ext-check.ts`（伪事件总线），还有 `tools/pi-ext-realrun.mjs`（本机装的 pi 的 SDK + pi-ai 的 `fauxProvider`，`session.bindExtensions({ mode: "tui" })` 在真运行时里离线跑）
- OpenCode **只适配 2.x**（npm 包 `@opencode/cli`；1.x 的 `opencode-ai` 插件写法 2.x 加载器直接拒收，用户拍板不做 1.x），同样走进程内 TS 插件（`TsExtension`），模板 `crates/mt-ai/assets/miniterm-opencode.ts` 写进 `{OPENCODE_CONFIG_DIR 或 (XDG_CONFIG_HOME 或 ~/.config)/opencode}/plugins/miniterm/tui.ts`（Windows 同样是 `~/.config`；目录插件按根目录文件名认部件，只放 `tui.ts` 即可，不需要 server 部件与 package.json；新开的 TUI 直接加载、后台服务不用重启）。硬约束全来自 2.4.2 实测：① 装的是插件的 **TUI 部件**（`export default { id, setup(ctx) }`，跑在终端里那个 opencode 进程）——2.x 默认每用户一个**共享后台服务**，会话与 server 部件都跑在那里，环境变量是第一个拉起服务的终端那份，server 部件读到的 `MINITERM_PTY_ID` 是错的；② 事件走 `ctx.data.listen(({ details: { type, data } }))`：`session.execution.started/succeeded/failed/interrupted(reason)`、`permission.asked/replied`、`form.created/replied/cancelled`（提问工具）；`session.idle` 在 2.x 已不发；③ **只报当前看着的那个根会话**（`ctx.ui.router.current()`，300ms 轮询——切标签不发事件），后台标签的事件一律不报；换会话 / 回首页先给旧会话打 `SessionEnd(clear)`、再 `SessionStart`，并按换进来那个会话此刻的状态补报一次（`ctx.data.session.status/permission.list/form.list`，恢复出来的会话缓存要过一两秒才同步，换会话后 5s 内继续核对）；④ **子代理总在后台跑**：父会话派出子代理后自己的 execution 立刻 succeeded，子代理收尾时父会话被 `background-result` 自动拉起再跑一轮——父会话 succeeded 时还有子代理（`session.created` 带 `parentID`）未收尾就**延后**，子代理全部收尾后父会话没在 1.5s 内被拉起才补记 Stop；子代理的权限框 / 提问归到根会话点黄灯；⑤ Esc 两次打断 = `interrupted(reason=user)`、拒绝权限也会中断回合，都按 `Stop` + `reason: aborted` 上报（不算完成），`superseded` 不报；⑥ 退出（空输入框单次 Ctrl+C 即退）时 opencode **会 await 插件清理函数返回的 Promise**，`SessionEnd(exit)` 在那里发得出去，所以 `AgentSpec::session_end_hook = true`。会话 id 只来自 hook（opencode 仍没有可解析的会话记录 / 镜像 / 历史），续接命令 `opencode -s {id}`。opencode 2.x 自己也输出 OSC 7501（`state=working/blocked/clear`，带 `id=` 的每个标签一条 + 不带 id 的汇总一条），但成功与打断都只是 `clear`、分不出完成，`observe_osc_status` 仍只接 agy。对账常量是 `OPENCODE_HOOK_EVENTS`（模板里的 `case "…":`，模板别的地方不许出现这个写法）/ `OPENCODE_REPORTED_EVENTS`
- Antigravity CLI（`agy`，Google）走 sidecar 的 shell 命令 hook，写进全局 `~/.gemini/config/hooks.json` 里 mini-term 专属的 `"mini-term"` 组（顶层键是组名，别家的组与键序原样保留；`ANTIGRAVITY_GEMINI_DIR` 实测不改这个位置）。硬约束全来自 agy 1.5.12 实测，改动前先读 `hook_registry` 的 agy 段与 `sessions/agy.rs` 模块注释：① **只注册 `PreInvocation` 与 `Stop`**，**绝不能注册 `PreToolUse`**——agy 要求 hook 往 stdout 输出 JSON，sidecar 对 agy 一律输出 `{}`，而 `PreToolUse` 的 `{}` = 拒绝执行工具；② sidecar 认 agy 要「`ANTIGRAVITY_CONVERSATION_ID` 非空 **且** payload 带 `conversationId`」两个判据（防与 grok 等互相嵌套时继承环境变量误判），`lastUserInput` 正文不转发、只留 `has_user_input` 布尔位；③ 子代理（`invoke_subagent`）也触发全局 hook、带自己的会话 id，`has_user_input=false` 的事件整条丢弃；主会话以 `Stop(fullyIdle=false)` 收尾时（后台子代理还在跑）完成**延后**：主会话再有事件就作废、以它自己的 Stop 为准，否则等该 pane 记下的在跑子代理全部收尾（子代理的 Stop）时补记那次 Stop——实测两种时序都有，只认前一种会让「主会话答完、子代理还在收尾」的回合永远不播报完成；④ Esc 打断、退出、权限框、提问框都**不发 hook**——打断走 `note_user_interrupt`，退出走上面的第三条兜底，Ctrl+D 要连按两次才退（`AgentSpec::double_ctrl_d_exit`）；**权限确认框与提问框改由 OSC 7501（Program Status Protocol）直通补齐**（`mt-terminal::osc7501` 只读流式扫描 + 原样回发 `ESC ] 7501 ; ? ST` 能力探测，`mt-ai::observe_osc_status` 仅接 `app=antigravity/agy`）：`state=blocked:kind=permission` → `PermissionRequest`、`kind=question` → `Elicitation`（同弹窗指纹去重，离开或换内容立刻放行），`working`/`done`/`error`/`idle`/`clear` 共用同一 `HookState` + `StatusEmitter` 去重（退出窗口 3s 内屏蔽 agy 临退时再吐的 `state=idle`；未开 hook / WSL / SSH 远程也一并受益）。便携 ConPTY 与 Unix/WSL/SSH 靠能力探测自动握手，仅 Windows 回落系统 `conhost.exe` 时 ConPTY 吞掉输入应答，由 `mt-app-core::osc7501::agy_env_fallback` 仅在本地非 WSL 且系统 ConPTY 下注入 `AGY_CLI_OSC7501=on` 兜底；`MT_DISABLE_OSC7501=1` 可整体关闭。会话索引是 SQLite（`~/.gemini/antigravity-cli/conversation_summaries.db`，只读打开 WAL 库），正文 `brain/<id>/.system_generated/logs/transcript_full.jsonl` 在上下文压缩时**整份重写**：镜像的续读游标带「偏移前 64 字节锚」识别重写，用量账本对 agy 只增不删（按 `agy:{step_index}@{created_at}` 去重）。移动端镜像支持 `ask_question` 提问卡片（`PLANNER_RESPONSE` 落盘后即出卡，与后续 `GENERIC` 回执 / `ERROR_MESSAGE` 打断顺序对账，`↑`/`↓` + `Enter` 逐题作答、遵循 DECCKM 光标键模式）；agy 会话不支持从面板删除；历史列表与正文覆盖本机、WSL（经本地临时快照读 9P 上的 WAL 索引库）与 SSH 远程（经 SFTP 拉取索引快照），用量统计与镜像只覆盖本机来源
- Claude/Codex/pi/Grok/OMP/agy 有移动镜像可解析的本机会话记录（`mt-ai::sessions::agent_has_session_log`）。OMP 18.x 的记录位于 `{omp_agent_dir}/sessions/{编码 cwd}/{timestamp}_{session-id}.jsonl`，镜像按 hook session id 精确定位，解析 `message` 的 user/assistant/toolResult 与 assistant `toolCall(name=ask)`；pi 镜像不出提问卡片。pi 与 OMP 的本地定位与行解析共用 `sessions/omp.rs`（`PiFlavor`）；pi 只有 `--{绝对路径}--` 编码，OMP 另有 temp/home 相对桶。两者的桌面历史共用 `sessions/pi_history.rs`，与 hook 无关：OMP 读物理首行的 `type=title` 槽（旧文件读 header 标题），pi 读 `session_info`；正文沿 `parentId` 展示当前对话分支，标题槽不是树条目。OMP 不支持从面板删除记录，也未接用量统计；pi 已接本机用量统计（含 `assistant` 与 `usage` / `compaction` / `branch_summary` 用量，按 `entry.id@ts` 防 `/fork` 重算，共享目录时按格式证据与 OMP 隔离）；两者均未接会话谱系。opencode 这类**没有可解析会话记录**的 agent（opencode 有 hook，但会话存在它后台服务的库里）拿得到状态徽章与移动端指令，但没有对话镜像——镜像必须跳过启发式绑定，否则会把同项目其它 agent 的最新会话贴到该 pane 上
- pi 系会话的目录发现和头部 `cwd` 校验共用物理项目身份；OMP 新旧桶的同 ID 副本按修改时间、桶优先级、路径固定排序，列表与正文按同一顺序选择。两家共享 `sessions` 根时用标题槽 / 模型记录等格式证据分辨归属，无法识别的绝对路径桶旧记录不进入列表、镜像或 pi 删除目标。OMP 正文按 `activeLeafId` 重放持久化选枝，`null` 表示无活动叶子，不把后台用量追加误作活动分支。
- Grok 的会话记录形态与另外两家不同：一个会话是**一整个目录**（`{grok_home}/sessions/{URL 编码的 cwd}/{session-id}/`，正文 `updates.jsonl` 是 ACP 更新流，一条消息拆成多个 chunk 行、攒到边界才成一条；元信息在 `summary.json`）。定位项目走**解码目录名**而非编码项目路径，详见 `mt-ai::sessions` 的 Grok 段注释
- GPUI 迁移期的逐批决策与「记档不修」清单在 `docs/gpui-migration-progress.md`——改到相关模块（拖拽/托盘/标题栏/关窗/toast 等）前先查该文档对应批次的记档，很多「看起来是 bug」的行为是评审定稿的取舍
- 领域术语表在 `CONTEXT.md`（会话/会话来源/项目等 ubiquitous language）
