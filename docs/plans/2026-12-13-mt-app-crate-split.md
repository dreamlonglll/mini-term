# mt-app 拆 crate：实测、目标分层与实施路线（2026-12-13）

> **来由**：用户 12-13 提出「mt-app 太大导致编译很慢」，要求整理拆分方案，交给其他 agent 实施。
> **基线**：编译耗时在 `main` @ `aeda1827`（干净工作区）上实测；依赖图在 `main` @ `6e28b232` 的工作区上复核。全部数字都是快照，动手前先重跑配套脚本。
> **配套脚本**：[mt-app-crate-split/app_layers.cjs](./mt-app-crate-split/app_layers.cjs)（模块分层检查）、[mt-app-crate-split/measure.sh](./mt-app-crate-split/measure.sh)（编译耗时实测）。
> **状态**：方案已定，未开工。每个阶段做完把结果记到文末「进度记录」。

## 0. 结论

- `mt-app` 是**单 crate**，不是单文件：249 个文件、23.3 万行（生产约 18.2 万、测试约 5.1 万，1528 个测试），占主工作区约 44%。rustc 以 crate 为编译单元，把大文件拆小**不改变**编译时间，本方案不涉及文件级拆分。
- 拆分可行。77 个顶层单元（76 个模块加 `main.rs`）里有 53 个互相成环（占 93% 的行数），所以现在一刀也切不下去；但环很细，按 §3 的目标分层只有 **157 处**生产代码引用要解开（§4）。
- 收益要摆正（§7）：改一行再编只从约 12s 降到 8~10s，因为链接 4s 与 cargo 启动 1s 是固定的；主要收益在大范围重编、按特性跑测试、发版构建的并行度，以及分层从此由编译器强制。
- 路线是「先在 crate 内解环，再搬文件」（§6）。解环是主要工作量，期间 crate 仍是一个，每一步都能独立回归；搬运是机械动作。

## 1. 实测

机器：Windows 11、32 逻辑核、rustc 1.98.1、dev 档（`debug = "line-tables-only"`，依赖 `opt-level = 1`）。前六行由 `measure.sh` 量出。

| 场景 | 耗时 |
|---|---|
| 改一行后 `cargo build -p mt-app` | 11.5~17s |
| 改一行后 `cargo check -p mt-app` | 5.1s |
| `mt-app` 落后几个提交后追平（增量，只重编它一个 crate） | 58s |
| 冷态（`CARGO_INCREMENTAL=0`）`mt-app` 单元 build | 41s |
| 冷态 `mt-app` 单元 check（纯前端） | 17.6s |
| 测试 harness：touch 后 `cargo test -p mt-app --no-run` | 14.7s |
| 增量 build 的构成（轮询 `rustc` / `link.exe` 进程存活区间） | cargo ≈1s + rustc 链接前 ≈6.3s + 链接 ≈4.1s |
| 同上，改用工具链自带的 `rust-lld`（`-C linker=rust-lld.exe`） | 链接 ≈3.1s，总时间不变量级 |

读数：

- **前端不是瓶颈**。冷态 check 整个 crate 才 17.6s，增量空转约 5s。
- **链接是固定成本**。142 MB 的 exe 加 274 MB 的 PDB，`link.exe` 约 4.1s；换 `rust-lld` 只省 1s，不值得单独做。
- **并行前端用不了**。`-Z threads` 在 1.98.1 stable 上不可用，工具链又钉死在 stable。
- **单 crate 的真实代价是串行**：
  - 前端单线程跑，32 核闲着。
  - bin crate 不参与 pipelining，必须等所有依赖 codegen 完才能开工。冷态那次 `mt-app` 在第 76.6s 才开始。
  - 测试 harness 是把 23 万行按 `cfg(test)` 再编一遍。
  - release 档 `codegen-units = 1`，18 万行生产代码是一个 LLVM 模块。
- **发版构建未归因**。v1.14.26-pre 那次发版「Build GPUI app (+ syntax pack)」一步：Windows 22.7 分钟、macOS x64 37.3 分钟、Linux 10.3 分钟、macOS arm64 7.2 分钟。其中 `mt-app` 占多少没有数据，阶段 0 补。

## 2. 依赖现状

- 77 个顶层单元（`main.rs` 的 76 个 `mod` 加它自己），其中 53 个、约 21.7 万行在同一个强连通分量里；另有一个 4 模块的小环（`dialog_host` / `native_view` / `overlay_motion` / `popover_reveal`，目标分层里同属一个 crate，不用解）。不在环里的只有 20 个小模块（`ui` / `i18n` / `overlay` / `menu` / `dnd` / 各 motion 等，合计约 1.2 万行）。
- 成环的枢纽：`store`（被 44 个模块依赖，自己又依赖 20 个）、`workbench_area`（被 16 个依赖，自己依赖 `git` / `file_viewer` / `terminal_area`）、`hotkeys`（被 8 个依赖，绑定表又引用各特性的 action）、`toast`（被 16 个依赖，点击动作又跳去设置页、更新弹窗）。
- 大模块之间都是个位数引用。例：`store` → `agent_session` 3 处、`git` → `file_viewer` 5 处、`agent_session` → `workbench_area` 12 处（只有 `open_active_file` 与 `activate_terminal_page` 两个函数）。
- 定义模块之外没有 `impl AppStore` / `impl TerminalPane` / `impl AgentSessionView` / `impl FileViewer` 这类 inherent impl，搬 crate 不会撞孤儿规则。
- 可见性：`pub(crate)` 262 处、`pub(super)` 1622 处（模块树内部，不受影响）、裸 `pub` 约 1800 处。

## 3. 目标分层

```text
mt-app（bin，壳）
 ├─ mt-app-agent ──┐
 ├─ mt-app-git ────┼─ mt-app-viewer ─┐
 └─────────────────┴─────────────────┴─ mt-app-state ─ mt-app-kit ─ mt-ui / mt-i18n / mt-service / mt-app-core / …
```

规则：只许依赖更底层；`mt-app-git` 与 `mt-app-agent` 同级、互不依赖；向上的调用一律走端口（§4）；壳是唯一认识所有 crate 的地方。

| crate（暂名） | 模块 | 行数 |
|---|---|---|
| `mt-app-kit` | `ui` `i18n` `overlay` `menu` `dnd` `spin_dot` `date_picker` `motion` `motion_kit` `fold_motion` `height_reveal` `segment_slider` `tab_expansion` `frost` `dialog_host` `native_view` `overlay_motion` `popover_reveal` `prompt` | 1.5 万 |
| `mt-app-state` | `store` `notify` `toast` `pane` `pane_actions` `redraw` `secrets` `extensions` `theme` `clipboard` `terminal_links` `ssh_quick_connect` `ssh_activity` `branch_family` `fs_ops` `hotkeys` `mobile_relay` | 2.6 万 |
| `mt-app-viewer` | `file_viewer` `image_lightbox` `syntax_pack` `syntax_languages` `mermaid_compat` | 2.5 万 |
| `mt-app-git` | `git` | 4.4 万 |
| `mt-app-agent` | `agent_session` | 4.7 万 |
| `mt-app`（壳） | 其余全部：`main` `workspace` `workbench_area` `terminal_area` `project_list` `file_tree` `settings` `usage_panel` `pane_preview` `modal` 及各面板、托盘、更新器等 | 7.7 万 |

说明：

- 名字是暂定的。已有的 `mt-app-core` 是无 GPUI 的纯逻辑，新 crate 别再叫 base / core。
- 这份映射就是 `app_layers.cjs` 里的 `LAYERS` 表，改映射要两边一起改。
- `pane_preview` 与 `modal` 留在壳：前者画 GUI 会话预览，要用 `agent_session` 的图标、`ChatTokens` 与 `tool_words`（20 处），放进 `mt-app-state` 反而多出 20 处违规。
- `mt-app-agent` 依赖 `mt-app-viewer`（Mermaid 资源、`sanitize_session_markdown`、`LineTarget`，5 处），所以预览器必须先于 GUI 会话搬出。
- 各层用到的主要外部依赖，写新 `Cargo.toml` 时参考：

| crate | 除 gpui / gpui-component / mt-ui 之外 |
|---|---|
| `mt-app-kit` | `wry` / `gpui-webview`（`native_view`）、`windows`（`frost` / `native_view`）、`mt-remote`（`prompt` 5 处）、`mt-project`（`dnd`）、`mt-app-core`（`tree` / `project_tree`） |
| `mt-app-state` | `mt-config` `mt-service` `mt-ai` `mt-remote` `mt-app-core` `mt-project` `mt-pty` `mt-terminal` `mt-layout` `mt-relay` `mt-extensions` `mt-core`、`windows`（`clipboard`） |
| `mt-app-viewer` | `markdown` `mermaid-rs-renderer` `tree-sitter*` `libloading` `mt-syntax-pack-abi` `image` `wry` `webview2-com` `reqwest`、`mt-project` `mt-remote` `mt-extensions`；dev 依赖 `mt-syntax-pack` `ropey` |
| `mt-app-git` | `mt-remote`（110 处）`mt-project` `mt-config` `mt-app-core` |
| `mt-app-agent` | `mt-app-core`（143 处）`mt-service` `mt-config` `image` `latex-rust` |

## 4. 解环清单（157 处生产引用）

完整清单用 `node docs/plans/mt-app-crate-split/app_layers.cjs --full` 现算，下面按解法归类。另有 22 处测试代码引用，见 §5「测试」。

157 数的是 `crate::…` 引用点：67 条 `use` 导入加 90 处行内全路径。被导入的符号在正文里另有约 200 次使用（粗估），其中 `hotkeys.rs` 一个文件占一半以上——它整模块导入 `git::changes` 等再逐条引用 action。估工作量按「引用点 + 这些使用点」算。

### A. 快捷键绑定表引用各模块的 action（57 处）

`hotkeys.rs` 的 `binding_for_with(id, keystroke, cx)` 是一个 `match id { "newTerminal" => make_binding(keystroke, NewTerminal, …), … }`，连同 `internal_bindings()` 一起引用了：

- `main.rs` 的 36 个 action（`actions!(mini_term, […])` 与 `SelectPane`）
- `git` 的 `changes` / `conflict` / `diff` / `file_history` / `history` / `stash` 与 `branches::BranchPopup*`（10 处）
- `agent_session` 的 `AgentComposer*` 与三个 context 常量（6 处）
- `command_library` / `project_switcher` / `quick_open` / `search_modal` 各 1 处，`file_viewer::git_change_key_bindings` 1 处

解法：

1. `main.rs` 的 action 定义挪到 `mt-app-state` 的 `actions` 模块，`main.rs` 原路径再导出。namespace 是显式写的 `mini_term`，动作名不变，用户已存的改键不受影响。
2. `hotkeys` 留在 `mt-app-state` 的部分：`HOTKEYS` 表、`Overrides`、标签与判定函数、`load_binding` / `make_binding`。
3. 「id → 具体 action」改成注册表：各 crate 在自己的 `init(cx)` 里登记绑定器（`fn(id, keystroke, cx) -> Option<KeyBinding>`），`bind_keys` / `apply_overrides` 遍历注册表。`store` 调 `hotkeys::apply_overrides` 的那 4 处同层，不用动。

### B. 特性调 `workbench_area` 的入口函数（32 处）

| 调用方 | 处数 | 用到的入口 |
|---|---|---|
| `agent_session` | 12 | `open_active_file`、`activate_terminal_page` |
| `git` | 9 | `project_has_dirty_documents`、`refocus_current_page`、`activate_terminal_page`、`DocumentKey` 及 diff 页签一组 |
| `file_viewer` | 7 | `is_viewer_active`、`close_document_viewer`、`local_document_source`、`open_document_source` |
| `pane` / `store` / `terminal_links` / `toast` | 各 1 | `is_pty_visible`、`project_has_dirty_documents`、`open_active_file`、`activate_terminal_page` |

这些函数现在就是「从 `Global` 里取 `Entity<WorkbenchArea>` 再转发」的自由函数（`workbench_area.rs:486-510`），没安装工作区时有兜底值（`is_pty_visible` → `true` 等），单测依赖这一点。

解法：

- 多方共用的入口挪到 `mt-app-state` 的端口模块：定义 `WorkbenchHost` trait 加 `Global`，保留同名自由函数与原来的兜底语义；壳里的 `WorkbenchArea` 在 `install` 时注册实现。
- 只有一家用的入口由那一家自己定义宿主 trait，壳实现：预览器的四个文档入口归 `mt-app-viewer`，diff 页签那组归 `mt-app-git`。
- 入参类型 `LineTarget` 下沉到 `mt-app-state`（`terminal_links` 也要用它）。

### C. 图标与样式常量（9 处）

- `git::ui::ICON_BRANCH`（`agent_session`）、`git::ui::ICON_CHECK` / `ICON_COPY`（`file_viewer`）、`git::ui`（`prompt`）
- `pane_preview::preview_style`（`agent_session`、`ssh_quick_connect`）
- `activity_bar::SETTINGS`（`pane_actions` 2 处）、`activity_bar::SSH`（`ssh_activity`）

解法：挪进 `mt-app-kit`，原位置再导出。

### D. `store` 向上调用（18 处）

| 引用 | 处数 | 解法 |
|---|---|---|
| `git::backend::sync_remote_git_permissions` | 4 | 函数体只遍历配置调 `mt_remote::set_project_git_permission`，不碰 GPUI，挪到 `mt-app-state` |
| `git::watch::{forget_pane, set_ai_pane}` | 2 | `git::watch` 是 `mt_app_core::git::watch` 的再导出，直接改引用路径 |
| `agent_session::{AgentSessionView, AgentViewEvent}` | 3 | 见下 |
| `command_library::{merge_groups_on_rename, normalize_group, run_payload}` | 3 | 纯函数，下沉 |
| `crate::app_data_dir` | 1 | 是 `mt_config::active_data_dir` 的一行包装，挪到 `mt-app-state` |
| `crate::persist` / `crate::project_tree` | 3 | 脚本误记（不带子路径的再导出引用），不用改 |
| `updater::set_download_template`、`project_list::reveal` | 各 1 | 改成发 `StoreEvent` 由壳订阅，或注册回调 |

GUI 会话视图表：`store` 对 `AgentSessionView` 只做三件事——`AgentSessionView::new(…)`、`view.read(cx).contains_focus(window, cx)`、订阅 `AgentViewEvent::Focused`（`store/agent.rs:231-271`）。两种改法：

- **推荐**：`mt-app-state` 定义视图工厂（`Global` 里的函数指针）与类型擦除的句柄（视图、焦点判定、焦点事件），`mt-app-agent` 的 `init` 注册工厂。`agent_view()` 返回类型变了的调用点只有 `terminal_area` 的渲染与 `agent_session` 自己的测试，用 `downcast` 取回具体类型。
- 备选：把 `agent_views` 表整个搬进 `mt-app-agent` 自己的 `Global`，`store` 只留 `agent_summaries`。

### E. toast 点击跳转（6 处）

`toast.rs` 引用 `settings::{open_settings, SettingsPage}`（3 处）、`updater::active_release`、`update_dialog::open`、`project_list::reveal`。

解法：toast 按钮只带动作枚举，壳注册处理器。`SettingsPage` 枚举与「打开设置页」的端口放到 `mt-app-state`，`extensions` 与 `file_viewer` 也在用（见 G）。

### F. 预览器 → Git diff 入口（5 处）

`file_viewer/git_blame.rs`、`git_gutter.rs`、`mod.rs` 调 `git::diff::{open_file_diff, open_text_diff, open_commit_diff_loading, DiffFile, TextDiffSpec}`。

解法：方向固定为 Git 依赖预览器。预览器定义「开 diff」的钩子，参数用预览器自己的轻量结构，`mt-app-git` 的 `init` 安装实现。

### G. 零散（30 处）

| 引用 | 处数 | 解法方向 |
|---|---|---|
| `extensions` → `syntax_pack::{language_count, language_list, on_extensions_changed}` | 3 | 扩展安装后的回调改成注册式 |
| `extensions` → `git::watch::{request_refresh, Subscriber}` | 2 | 同 D，直接引用 `mt_app_core::git::watch` |
| `extensions` → `settings::SettingsPage` | 1 | 随 E 下沉 |
| `file_viewer` → `settings::{open_settings, SettingsPage::Editor}` | 2 | 随 E 的端口 |
| `file_viewer` → `file_tree::{has_focus, download_remote_file}` | 2 | 走预览器的宿主 trait |
| `agent_session` → `file_tree::reveal_in_tree` | 2 | 并入 B 的端口 |
| `agent_session` → `crate::{TerminalSearch, app_data_dir}` | 2 | 随 A、D 下沉后自然消失 |
| `git` → `remote_directory_picker::open` | 1 | 端口，或把 `remote_directory_picker` 归到 `mt-app-state` |
| `ssh_quick_connect` → `project_switcher::{fuzzy_match, next_cursor}` | 2 | 小工具函数下沉 |
| `ssh_quick_connect` → `ssh_panel::{open, open_adding}`、`ssh_assoc::open` | 3 | 端口，或把 `ssh_quick_connect` 留在壳 |
| `pane_actions` → `mobile_panel::open` | 2 | 端口 |
| `pane_actions` → `agent_session::driver_vendor` | 1 | 小函数下沉 |
| `mobile_relay` → `mobile_panel::MobilePanel`、`mobile_attach::land_job_for_pane` | 3 | 端口，或把这部分 GPUI 接线留在壳 |
| `branch_family` → `session_panel::jump_to_session` | 1 | 端口 |
| `terminal_links` → `file_viewer::LineTarget` | 1 | 随 B 下沉 |
| `clipboard` → `crate::tr`、`theme` → `crate::app_data_dir` | 各 1 | 改引用路径 |

## 5. 搬运手法

**原路径再导出**。仓库已经在这么做：`main.rs` 用 `pub(crate) use mt_app_core::{…}` 把下沉的模块挂回原路径。新 crate 的 `lib.rs` 同理，把更底层 crate 的模块按原名导出到自己的 crate 根：

```rust
// mt-app-git/src/lib.rs
pub(crate) use mt_app_kit::{fold_motion, i18n, menu, prompt, ui /* … */};
pub(crate) use mt_app_state::{notify, store, toast /* … */};
```

于是搬过去的文件里 `crate::store::AppStore`、`crate::ui::ui()` 这些路径一字不改，改动只剩 `git mv` 与可见性。壳的 `main.rs` 也按原名再导出各 crate（`pub(crate) use mt_app_git as git;`）。

**可见性**。跨 crate 用到的 `pub(crate)` 条目改 `pub`，模块本身改 `pub mod`。让编译器报错来驱动，别批量替换。

**每个 crate 一个 `init(cx)`**。登记端口实现、快捷键绑定器、视图工厂；壳在启动时按层序调用。

**依赖与构建配置**：

- `windows` 的 feature 列表、`wry` / `webview2-com` / `gpui-webview`、`tree-sitter-*`、`latex-rust` 等跟着用到它们的模块走（§3 的表）。
- `gpui-component` 的 22 个 `tree-sitter-*` feature 是给文件预览器开的，随 `mt-app-viewer`。
- `build.rs`（图标与清单资源）、`frame-profiler` / `heap-profiler` 两个 feature、`[[bin]]` 留在壳。
- 每个带 gpui 测试的 crate 都要 `[dev-dependencies] gpui = { workspace = true, features = ["test-support"] }`。

**测试**：

- 跨 crate 的测试辅助不能再挂 `#[cfg(test)]`（它只对被测 crate 自己生效），改成 `test-support` feature，与 gpui 同一手法。已知有：`AppStore::git_test_store`、`AppStore::set_test_layout`、`set_agent_summary_title_for_test`、`menu::{open_entries_snapshot, activate_open_item, is_open}`、`WorkbenchTabBar::test_terminal_tab_left`。
- 跨特性的测试挪到壳，或改成不依赖对方。22 处里主要是：`agent_session` 的测试用 `workbench_area`（6）、`terminal_area`（2）、`main`（2）；`file_viewer` 的测试用 `workbench_area`（2）、`project_list`（2）；`tab_expansion` 的测试用 `file_viewer`（3）。

## 6. 阶段

每个阶段的通用验收：`cargo test --workspace` 全绿、`node --test tests/` 全绿、CI 的变更行 rustfmt / clippy 门禁通过（§8）、`app_layers.cjs --max <当前值>` 不回升、跑一次 `measure.sh` 把读数记到「进度记录」、更新 `AGENTS.md` 的 crate 表与测试计数。

| 阶段 | 做什么 | 完成标志 |
|---|---|---|
| 0 护栏 | 把 `app_layers.cjs` 接成守门测试（`tests/` 下，上限取当时的生产违规数，只许降）；release 构建加 `--timings` 并上传报告，拿到发版构建里 `mt-app` 的占比 | 守门测试进 CI；有一份 release timings 报告 |
| 1 `mt-app-kit` | 19 个模块搬出，只有 `prompt` → `git::ui` 1 处要先解。用它验证「原路径再导出」、`test-support` feature、守门测试改造（§8）这三件事 | 新 crate 独立通过测试；`tests/layers.test.cjs` 加上新层的规则 |
| 2 crate 内解环 | 157 → 0，按 §4 的 A~G 逐类提交，不搬文件 | `app_layers.cjs --max 0` 通过，守门上限改成 0 |
| 3 `mt-app-state` | 17 个模块搬出 | 同阶段 1 |
| 4 特性 crate | 依次搬 `mt-app-viewer` → `mt-app-agent` → `mt-app-git`，每搬一个量一次 | 三个 crate 各自 `cargo test -p <crate>` 可独立跑 |
| 5 壳瘦身（可选） | 壳还剩 7.7 万行且在关键路径末端；候选 `file_tree` + `search_modal` + `quick_open`、`settings` + `env_vars`、`usage_panel` 等 | 看阶段 4 的实测决定做不做 |

排期上的约束：

- 阶段 2 的 A~G 互相独立，可以并行，但 `hotkeys.rs`、`store/*.rs`、`workbench_area.rs`、`toast.rs` 是多类共用的热点文件，按文件划分归属而不是按类别。
- 阶段 3、4 的每次搬运都要动根 `Cargo.toml`、`Cargo.lock`、`main.rs`，只能串行合入。
- **止损点**：搬完 `mt-app-viewer` 与 `mt-app-agent` 后对照 §7 的估算。达不到就停，已经搬出的不必回退。

## 7. 预期收益（估算）

按实测的每千行开销线性折算：冷态前端约 0.1s，增量空转约 0.035s，链接 4.1s 与 cargo 启动 1s 不变。都是估算，以每阶段的 `measure.sh` 读数为准。

| 场景 | 现状（实测） | 拆后（估算） |
|---|---|---|
| 改 GUI 会话 / Git 里一行 → build | 11.5s | 8~9s |
| 改 `store` / 基础控件一行 → build | 11.5s | 9~10s（下游全部重跑，但并行） |
| 大范围重编（冷态 41s / 增量追平 58s） | 41~58s | 25~35s |
| 单个特性的测试 harness（touch 后） | 14.7s | 约 5s |
| release 构建 | 未归因 | 多个 crate 并行优化，量级待阶段 0 的数据 |

为什么日常体感改善有限：最近 400 个触及 `mt-app` 的提交里，只有 48% 只落在单层，46% 会碰 `mt-app-state` 那一层、28% 会碰 `mt-app-kit`（按早一版映射统计，量级不变）。改底层、下游全部重跑是常态。改动最频繁的模块依次是 `agent_session`、`store`、`file_viewer`、`git`、`settings`、`terminal_area`。

## 8. 本仓特有的坑

- **搬运的文件在 CI 变更行门禁里整份算新增**。`check_changed_rustfmt.mjs` 逐文件 `git diff base HEAD -- <新路径>`，单路径下 git 认不出重命名，整份文件都是变更行；而本仓 HEAD 不是 rustfmt-clean，又禁跑 `cargo fmt`。做法沿用之前拆大文件的口径：搬过去的文件逐个 `rustfmt --edition 2024 <文件>`，存量 clippy 告警一并清掉。
- **扫 `src/` 的守门单测会缩小覆盖面**。下面几条都以 `CARGO_MANIFEST_DIR/src` 为根，文件搬走后只扫得到所在 crate，要改成扫全部 GUI crate：
  - `agent_session/e2e_fix_tests.rs:263`（`group_hover_里不切_display`）
  - `agent_session/pulse.rs:440`（`永续动画不走逐帧重绘`）
  - `i18n.rs:644`（`用到的每个_key_两种语言都在`；它断言扫到的 key 多于 1000 个，搬走后会直接红，不会静默）
  - `store/events.rs:70`（只扫 `src/store`，随 `store` 一起搬即可）
- **`pub(crate)` 改 `pub` 之后丢掉 `dead_code` 检查**。lib crate 的 `pub` 条目没人用也不报。只放宽确实跨 crate 的那些。
- **特性 crate 之间的边要有守门**。Cargo 只拦循环依赖，拦不住 `mt-app-git` 去依赖 `mt-app-agent`。在 `tests/layers.test.cjs` 的 `MEMBER_ALLOWLISTS` 里给每个新 crate 写明允许依赖的工作区成员。
- **别给壳加 `tests/` 目录**。`AGENTS.md` 那条对 bin crate `mt-app` 仍然成立；新的 lib crate 不受这条限制。
- **主干上的并行开发**。`agent_session` 等目录每天都有提交，搬运加逐文件 rustfmt 会降低 git 的重命名相似度，长期分支必然冲突。每次搬运用短分支、当天合入，搬之前和正在改该目录的任务打招呼。
- **CI 的测试分组**。`.github/scripts/non_gpui_packages.mjs` 按是否依赖 gpui 自动归类，新 crate 都带 gpui，Windows 快速单测集不变；Linux 的 `cargo test --workspace` 会从 1 个 GUI 测试二进制变成 6 个，各自链接一份 gpui。
- **文档**。`AGENTS.md` 的「crates/ 各 crate 职责」表、「服务层与 GUI 分离」一节、`cargo test --workspace` 的目标数与例数，每个阶段合入时同步。仓库里其它按路径提到 `crates/mt-app/src/…` 的地方都是注释或测试夹具字符串，不影响构建。

## 9. 已排除与未评估

- **换链接器**（已实测排除）：`rust-lld` 只比 `link.exe` 快 1s。
- **并行前端**（已确认不可用）：`-Z threads` 是 nightly-only。
- **只拆文件不拆 crate**：对编译时间没有影响。
- **动态链接 dev 构建**（未评估）：把 gpui 等大依赖做成 dylib 可以缩短链接，但 Windows 上单个 DLL 的导出符号上限是 65535，这棵依赖树很可能超限。

## 进度记录

| 日期 | 阶段 | 提交 | `app_layers` 生产违规 | 改一行 build | 冷态 `mt-app` 单元 | 测试 harness | 备注 |
|---|---|---|---|---|---|---|---|
| 2026-12-13 | 基线 | `aeda1827` / `6e28b232` | 157 | 11.5~17s | 41s | 14.7s | 方案定稿 |
