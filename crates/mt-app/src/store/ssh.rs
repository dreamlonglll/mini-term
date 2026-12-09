//! SSH 相关的 `AppStore` 方法。原 `store.rs` 里那个独立的 `impl AppStore` 块
//! 整块搬来(含块前的段注释),逻辑一行未改。

use std::collections::HashSet;
use std::path::PathBuf;

use gpui::{App, Context, Task};
use mt_config::{ProjectConfig, SshConnection};

use crate::i18n::tr;
use crate::tree::{PaneState, PaneStatus};

use super::events::StoreChanged;
use super::{AppStore, ConfigSection, ProjectState, SshAssocOutcome, StoreEvent};

// ===========================================================================
// SSH(audit #28,BB-a 批)
// ===========================================================================
//
// 三块:① 连接表 / 分组 CRUD(`SshModal.tsx` 的 `persist` 那一串);
// ② 远程项目(`AddRemoteProjectModal.tsx` + `remoteProject.ts`);
// ③ 「关联 SSH」的启用/停用(`SshAssocModal.tsx::handleSave`);
// 外加断线重连(`PaneGroup.tsx::handleReconnect` + `resetPaneForReconnect`)。
//
// BB-b 已把消费方全部接上(三个弹窗 + 远程项目 UI + 断线遮罩 + 文件树/会话
// 面板的远程分流),BB-a 留的 `allow(dead_code)` 随之删除 —— 从此这里多一个
// 没人调的函数就会在 `cargo check` 里红。
/// Whether a connection edit was rejected before any save, or saved without its password.
pub enum SshSaveError {
    NotSaved(String),
    PasswordUnavailable(String),
}

impl SshSaveError {
    pub fn message(&self) -> &str {
        match self {
            Self::NotSaved(message) | Self::PasswordUnavailable(message) => message,
        }
    }
}

impl AppStore {
    /// 已保存的 SSH 连接(`config.sshConnections`)。
    pub fn ssh_connections(&self) -> &[SshConnection] {
        &self.config.ssh_connections
    }

    /// 显式创建的 SSH 分组名(允许空组;连接的 `group` 字段仍是归属单一来源)。
    pub fn ssh_groups(&self) -> &[String] {
        &self.config.ssh_groups
    }

    /// 新增或更新一条连接(按 id 判定,`SshModal.tsx::handleSave`)。
    ///
    /// **立即落盘**而不是 500ms 防抖:原版这条路是 `await saveConfigToDisk`,
    /// 密码/私钥路径这类东西不该在防抖窗口里被一次崩溃吃掉。
    ///
    /// 改动落库后,若「连到哪台机器、以什么身份登录」变了就**作废池里那条
    /// session**:池键是纯 `connection.id`,不作废的话旧服务器的连接会一直被
    /// 复用到 reaper 回收(idle 10min / lifetime 2h)。判据见
    /// [`crate::ssh_conn::ssh_session_identity_changed`]。
    /// (只作废本进程的池;三个 sidecar 各自独立进程独立池,不在这条链路上。)
    ///
    /// **密码在这里封存**:表单交来的是明文,落进 `config` 之前换成 `mt-secret` 信封
    /// (没改的沿用旧信封,判据见 [`crate::secrets::stored_password`])。封存失败就
    /// **不存密码**(其余字段照存)并把原因交给调用方提示 —— 宁可让用户再填一次,
    /// 也不把明文写进库。
    /// Errors are display-ready: blocked target changes save nothing; sealing failures
    /// preserve the connection without its password and explain that distinction.
    pub fn upsert_ssh_connection(
        &mut self,
        conn: SshConnection,
        cx: &mut Context<Self>,
    ) -> Result<(), SshSaveError> {
        let source_change = mt_remote::remote_git_source_change_guard();
        if self.config.ssh_connections.iter().any(|existing| {
            existing.id == conn.id && super::projects::remote_git_endpoint_changed(existing, &conn)
        }) && self.config.projects.iter().any(|project| {
            project.ssh_connection_id.as_deref() == Some(conn.id.as_str())
                && self.remote_git_source_pending(project)
        }) {
            return Err(SshSaveError::NotSaved(
                crate::i18n::t("gitHistory", "recoverySourceBlocked").to_string(),
            ));
        }
        let mut conn = conn;
        let id = conn.id.clone();
        let mut seal_error = None;
        if let Some(plain) = conn.password.take().filter(|p| !p.is_empty()) {
            let existing = self
                .config
                .ssh_connections
                .iter()
                .find(|c| c.id == id)
                .and_then(|c| c.password.as_deref());
            match crate::secrets::stored_password(&plain, existing) {
                Ok(stored) => conn.password = Some(stored),
                Err(err) => seal_error = Some(err),
            }
        }
        let mut identity_changed = false;
        match self
            .config
            .ssh_connections
            .iter_mut()
            .find(|c| c.id == conn.id)
        {
            Some(slot) => {
                identity_changed = crate::ssh_conn::ssh_session_identity_changed(slot, &conn);
                // 表单只认识本版本的字段:新版本写进来的未知字段从旧条目上接过来,
                // 否则编辑一次连接就把它们抹了(见 mt-config `db.rs`「前向兼容」段)
                if conn.extra.is_empty() {
                    conn.extra = std::mem::take(&mut slot.extra);
                }
                *slot = conn;
            }
            None => self.config.ssh_connections.push(conn),
        }
        if identity_changed {
            mt_remote::invalidate_connection(&id);
            self.config
                .revoke_remote_git_permissions_for_connection(&id);
        }
        self.config.clear_invalid_remote_git_permissions();
        crate::git::backend::sync_remote_git_permissions(&self.config);
        drop(source_change);
        self.save_config_now();
        cx.changed(StoreEvent::Config(ConfigSection::SshConnections));
        match seal_error {
            Some(err) => Err(SshSaveError::PasswordUnavailable(crate::i18n::tr!(
                "sshModal",
                "passwordSealFailed",
                error = err
            ))),
            None => Ok(()),
        }
    }

    /// 删除一条连接(二次确认由调用方做 —— 原版同款)。
    ///
    /// **不级联清理**引用它的项目 / `sshConnectionIds`:原版就是这个语义,
    /// 远程项目因此进入「断链」错误态(仍可见、可删),关联范围静默收窄。
    ///
    /// 但**池里那条 session 必须无条件作废** —— 连接都删了还留着一条活的 TCP
    /// 长连(以及 home / gitignore 缓存)没有任何道理,且新建一条同 id 的连接
    /// (id 由调用方生成,理论上可复用)会直接命中旧机器的 session。
    pub fn remove_ssh_connection(&mut self, id: &str, cx: &mut Context<Self>) {
        let source_change = mt_remote::remote_git_source_change_guard();
        if let Some(source) = self.config.projects.iter().find(|project| {
            project.ssh_connection_id.as_deref() == Some(id)
                && self.remote_git_source_pending(project)
        }) {
            self.notify_remote_git_source_blocked(&source.id, cx);
            return;
        }
        let before = self.config.ssh_connections.len();
        self.config.ssh_connections.retain(|c| c.id != id);
        if self.config.ssh_connections.len() == before {
            return;
        }
        mt_remote::invalidate_connection(id);
        self.config.revoke_remote_git_permissions_for_connection(id);
        crate::git::backend::sync_remote_git_permissions(&self.config);
        drop(source_change);
        self.save_config_now();
        cx.changed(StoreEvent::Config(ConfigSection::SshConnections));
    }

    /// 复制一条连接(二次确认由调用方做),返回副本的 id;源连接不在了返回 `None`。
    ///
    /// 副本叫 `原名 (N)`、紧跟在原连接后面,其余字段连同密码信封原样照抄 —— 规则与
    /// 「为什么信封不走 [`Self::upsert_ssh_connection`]」见
    /// [`crate::ssh_conn::duplicate_connection`]。
    ///
    /// 不纳入任何项目的**显式**关联范围(新增连接不自动纳入已有项目,见
    /// [`crate::ssh_conn::plan_assoc_save`]);整组关联了它所在分组的项目则自然看得到 ——
    /// 那正是整组关联的意思。
    pub fn duplicate_ssh_connection(
        &mut self,
        source_id: &str,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let connections = &self.config.ssh_connections;
        // 对既有连接去重:id 撞上就是顶掉一条老连接(与表单新增同一条)
        let new_id = crate::tree::gen_unique_id("ssh", |id| connections.iter().any(|c| c.id == id));
        let next = crate::ssh_conn::duplicate_connection(connections, source_id, new_id.clone())?;
        self.config.ssh_connections = next;
        self.save_config_now();
        cx.changed(StoreEvent::Config(ConfigSection::SshConnections));
        Some(new_id)
    }

    /// 新建一个空分组(重名则只切选中态,由调用方处理)。返回是否真的新建了。
    pub fn create_ssh_group(&mut self, name: &str, cx: &mut Context<Self>) -> bool {
        let name = name.trim();
        if name.is_empty() {
            return false;
        }
        let exists = self
            .config
            .ssh_groups
            .iter()
            .any(|n| n.trim() == name)
            || self
                .config
                .ssh_connections
                .iter()
                .any(|c| c.group.as_deref().map(str::trim) == Some(name));
        if exists {
            return false;
        }
        self.config.ssh_groups.push(name.to_string());
        self.save_config_now();
        cx.changed(StoreEvent::Config(ConfigSection::SshConnections));
        true
    }

    /// 分组改名:连接归属改名 + `sshGroups` 同步替换。
    /// 重命名为已有组名时**自然合并、去重**(原版 `renameGroup` 的注释原话)。
    ///
    /// 整组关联了旧组的项目跟着改:改成新名字 → 关联随名字走;并进已有组 → 旧组成员
    /// 摊成显式 id(不让项目借合并多看到目标组原有的连接)。规则见
    /// [`crate::ssh_conn::regroup_project_scopes`]。
    pub fn rename_ssh_group(&mut self, old_name: &str, new_name: &str, cx: &mut Context<Self>) {
        let next = new_name.trim();
        if next.is_empty() || next == old_name {
            return;
        }
        let merging = crate::ssh_conn::build_group_buckets(
            &self.config.ssh_connections,
            &self.config.ssh_groups,
        )
        .group_names()
        .iter()
        .any(|g| g == next);
        crate::ssh_conn::regroup_project_scopes(
            &mut self.config.projects,
            &self.config.ssh_connections,
            old_name,
            (!merging).then_some(next),
        );
        self.config.ssh_groups =
            crate::ssh_conn::merge_ssh_groups_on_rename(&self.config.ssh_groups, old_name, next);
        for c in &mut self.config.ssh_connections {
            if c.group.as_deref().map(str::trim).filter(|g| !g.is_empty()) == Some(old_name) {
                c.group = Some(next.to_string());
            }
        }
        self.save_config_now();
        cx.changed(StoreEvent::Config(ConfigSection::SshConnections));
    }

    /// 解散分组:组里的连接回落「未分组」,组名从 `sshGroups` 移除(连接不删)。
    ///
    /// 整组关联了它的项目把组内此刻的连接摊成显式 id —— 整理分组不该顺手收走
    /// agent 正在用的连接(见 [`crate::ssh_conn::regroup_project_scopes`])。
    pub fn dissolve_ssh_group(&mut self, name: &str, cx: &mut Context<Self>) {
        crate::ssh_conn::regroup_project_scopes(
            &mut self.config.projects,
            &self.config.ssh_connections,
            name,
            None,
        );
        self.config.ssh_groups.retain(|n| n.trim() != name);
        for c in &mut self.config.ssh_connections {
            if c.group.as_deref().map(str::trim).filter(|g| !g.is_empty()) == Some(name) {
                c.group = None;
            }
        }
        self.save_config_now();
        cx.changed(StoreEvent::Config(ConfigSection::SshConnections));
    }

    /// 把一条连接挪进某个分组(`group = None` = 挪到未分组)。
    pub fn move_ssh_connection_to_group(
        &mut self,
        conn_id: &str,
        group: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let target = group.map(str::trim).filter(|g| !g.is_empty());
        let Some(conn) = self
            .config
            .ssh_connections
            .iter_mut()
            .find(|c| c.id == conn_id)
        else {
            return;
        };
        let current = conn.group.as_deref().map(str::trim).filter(|g| !g.is_empty());
        if current == target {
            return;
        }
        conn.group = target.map(str::to_string);
        self.save_config_now();
        cx.changed(StoreEvent::Config(ConfigSection::SshConnections));
    }

    /// 把一条连接拖到另一条连接的前 / 后(右栏行间排序)。落到别的桶里的连接
    /// 前后 = 顺带改归属。算法与「为什么按桶拍平」见
    /// [`crate::ssh_conn::reorder_connection`];那边返回 `None`(原位 / id 不存在)
    /// 时这里什么都不动、也不落盘。
    ///
    /// 不作废池里的 session:顺序与分组都不在
    /// [`crate::ssh_conn::ssh_session_identity_changed`] 的判据里。
    pub fn reorder_ssh_connection(
        &mut self,
        dragged_id: &str,
        target_id: &str,
        after: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(next) = crate::ssh_conn::reorder_connection(
            &self.config.ssh_connections,
            &self.config.ssh_groups,
            dragged_id,
            target_id,
            after,
        ) else {
            return;
        };
        self.config.ssh_connections = next;
        self.save_config_now();
        cx.changed(StoreEvent::Config(ConfigSection::SshConnections));
    }

    // --- 远程项目 ---

    /// 这个项目是 SSH 远程项目吗(`remoteProject.ts::isRemoteProject`)。
    pub fn is_remote_project(&self, project_id: &str) -> bool {
        self.project(project_id)
            .is_some_and(crate::ssh_conn::is_remote_project)
    }

    /// 远程项目引用的连接;**断链**(连接被删)时 `None`。
    ///
    /// 返回克隆而不是引用:调用方多半要把它丢进 `background_executor`
    /// (`mt_remote` 的入口全是阻塞函数,见那个 crate 的线程口径)。
    pub fn remote_connection_of(&self, project_id: &str) -> Option<SshConnection> {
        let project = self.project(project_id)?;
        crate::ssh_conn::remote_connection(project, &self.config.ssh_connections).cloned()
    }

    /// pane 显示名的两段口径:`(主段, 副段)`。tab 栏、项目预览浮层、右键菜单
    /// 共用这一个出口,防各处漂移。
    ///
    /// - **主段** = 自定义名 > 远程连接名 > shell 名(`remoteProject.ts::paneDisplayLabel`,
    ///   算法在 `pure::pane_primary_label_of`)。这是「这个 pane 是什么」的身份段,
    ///   **永远不含**终端自报的标题 —— 改名弹窗的预填只该看它(拿拼好的一行去
    ///   预填的话,用户一点「重命名」就会把 shell 自动灌的那半截目录当成自己的
    ///   名字存下来);
    /// - **副段** = shell 通过 OSC 0/2 报上来的窗口标题,`None` = 这个 pane 不显示副段。
    ///   四道闸见 [`osc_subtitle`]:开关(`config.tabTitleFollowsShell`,缺省开)或
    ///   tab 上正显示 AI 品牌图标(`pure::subtitle_enabled`)、有自定义名、标题为空、
    ///   标题是 shell 自己的默认标题。
    ///
    /// 渲染层拿两段是为了**分别排版**(副段该更小更淡、该先被挤掉);
    /// 只要一行文本的调用点走 [`Self::pane_display_label`]。
    pub fn pane_title_parts(&self, project_id: &str, pane: &PaneState) -> (String, Option<String>) {
        if let Some(sid) = pane.agent_session_id.as_ref() {
            let primary = pane
                .custom_title
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| self.agent_summaries.get(sid).map(|s| s.title.clone()))
                .unwrap_or_else(|| pane.shell_name.clone());
            return (primary, None);
        }
        super::pure::pane_title_parts_of(
            self.project(project_id),
            &self.config.ssh_connections,
            pane,
            super::pure::subtitle_enabled(&self.config, pane),
        )
    }

    /// 只要 pane 的**身份段**(`pane_title_parts` 的主段):自定义名 > 远程连接名 > shell 名。
    ///
    /// 给「点名」用的地方:关闭 / 关窗确认框里的名字、改名弹窗的预填、移动端快照的标题。
    /// 这些地方此前直接取 `PaneState::label()`(自定义名 > shell 名),远程项目的 pane 于是
    /// 被叫成「cmd」/「pwsh」,而页签上写的是连接名。不拼副段:终端自报的标题随每条命令
    /// 变,点名时用不上,快照里带上它还会让移动端跟着频繁重发。
    pub fn pane_primary_label(&self, project_id: &str, pane: &PaneState) -> String {
        if let Some(sid) = pane.agent_session_id.as_ref() {
            return pane
                .custom_title
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| self.agent_summaries.get(sid).map(|s| s.title.clone()))
                .unwrap_or_else(|| pane.shell_name.clone());
        }
        super::pure::pane_primary_label_of(
            self.project(project_id),
            &self.config.ssh_connections,
            pane,
        )
    }

    /// [`Self::pane_title_parts`] 拼成一行:`主段` 或 `主段 · 副段`。
    ///
    /// 菜单项、拖影、预览浮层这些「只有一行文本可用」的地方走这条。
    pub fn pane_display_label(&self, project_id: &str, pane: &PaneState) -> String {
        let (primary, sub) = self.pane_title_parts(project_id, pane);
        super::pure::join_title_parts(&primary, sub.as_deref())
    }

    /// 添加一个 SSH 远程项目并返回它的 id(`AddRemoteProjectModal.tsx::handleSave`
    /// 的落盘那一半 —— 远程路径的 `~` 展开与目录校验由调用方先跑
    /// [`mt_remote::validate_dir`],这里只接**已 canonicalize 的绝对路径**)。
    ///
    /// - `name` 为空时取路径末段(再取不到就用整条路径),与原版一字不差;
    /// - 远程项目**不参与** [`Self::find_project_by_path`] 的去重(那条判据显式
    ///   排除了 `ssh_connection_id.is_some()` 的项目):两台机器上的
    ///   `/home/u/proj` 是两个项目;
    /// - `target_group` 非空时落进该分组(分组折叠由调用方展开)。
    pub fn add_remote_project(
        &mut self,
        name: &str,
        connection_id: &str,
        remote_path: &str,
        target_group: Option<&str>,
        cx: &mut Context<Self>,
    ) -> String {
        let final_name = crate::ssh_conn::remote_project_name(name, remote_path);
        let id = self.fresh_project_id();
        self.config.projects.push(ProjectConfig {
            ssh_connection_id: Some(connection_id.to_string()),
            ..ProjectConfig::new(id.clone(), final_name, remote_path)
        });
        let tree = self.config.project_tree.get_or_insert_with(Vec::new);
        tree.push(mt_config::ProjectTreeItem::ProjectId(id.clone()));
        self.project_states.insert(id.clone(), ProjectState::new());
        self.expanded_dirs.insert(id.clone(), HashSet::new());
        if let Some(group_id) = target_group {
            self.move_item(&id, Some(group_id), None, cx);
        }
        self.save_config_now();
        cx.emit(StoreEvent::ProjectTreeChanged);
        cx.changed(StoreEvent::ProjectsChanged);
        id
    }

    // --- 「关联 SSH」(SSH 工具 = CLI + Skill)---

    /// 把「关联 SSH」的结果写回项目配置(`SshAssocModal.tsx` 落盘那一段)。
    ///
    /// 范围**始终存显式 id 列表**,不用 `None` 表示「全选」—— 见
    /// [`crate::ssh_conn::plan_assoc_save`] 里那条 v0.6.3 承诺。整组关联的组名另存
    /// (`groups`),写 sidecar 投影时才展开。
    ///
    /// 关联到的组顺手登记进 `sshGroups`(显式分组):否则组里的连接一旦全挪走,
    /// 这个组就从界面上消失了,而项目还关联着它 —— 用户再也看不到、也解散不了它,
    /// 哪天新建一个同名组,权限就悄悄回来了。
    pub fn set_project_ssh_assoc(
        &mut self,
        project_id: &str,
        enabled: bool,
        project_token: Option<String>,
        scope: Vec<String>,
        groups: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.config.projects.iter_mut().find(|p| p.id == project_id) else {
            return;
        };
        project.ssh_mcp_enabled = enabled;
        project.ssh_cli_token = if enabled { project_token } else { None };
        project.ssh_connection_ids = if enabled { Some(scope) } else { None };
        project.ssh_connection_groups = if enabled { groups } else { Vec::new() };
        let mut groups_registered = false;
        for name in project.ssh_connection_groups.clone() {
            if !self.config.ssh_groups.iter().any(|g| g.trim() == name) {
                self.config.ssh_groups.push(name);
                groups_registered = true;
            }
        }
        self.save_config_now();
        cx.changed(StoreEvent::ProjectsChanged);
        if groups_registered {
            cx.changed(StoreEvent::Config(ConfigSection::SshConnections));
        }
    }

    /// 「关联 SSH」保存的**完整**动作:算计划 → 后台跑注册器 → 回主线程落配置。
    ///
    /// 返回 `Task`,BB-b 的弹窗 `await` 它拿结果:`Ok(None)` = 什么都没做
    /// (从未启用且这次也没勾),`Ok(Some(outcome))` = 已落盘,按
    /// [`SshAssocOutcome::silent`] 决定弹不弹提示。
    ///
    /// **注册器是阻塞文件 IO**(还要写 home 下的 Codex / Claude 配置),
    /// 全程在 `background_executor` 上,主线程只负责最后那一次 `set_...`。
    ///
    /// dev 实例(本实例写 `config.json` 投影的目录不是 sidecar 读的那个)由注册器自己
    /// 识别并跳过一切文件改动,关联照常存进本实例配置;结果里 `registry_skipped = true`,
    /// 提示框据此补一句说明(这种结果不走静默)。
    ///
    /// `checked` 是**单勾**的连接(已剔除被整组罩住的那些),`groups` 是整组勾选的组名。
    pub fn apply_ssh_assoc(
        &mut self,
        project_id: &str,
        checked: Vec<String>,
        groups: Vec<String>,
        cx: &mut Context<Self>,
    ) -> Task<Result<Option<SshAssocOutcome>, String>> {
        let Some(project) = self.project(project_id).cloned() else {
            return Task::ready(Ok(None));
        };
        let connections = &self.config.ssh_connections;
        let plan = crate::ssh_conn::plan_assoc_save(&project, &checked, &groups, connections);
        // 提示文案里的「N 个连接」数的是**此刻实际可见**的(单勾 ∪ 组内成员)
        let scope_len = crate::ssh_conn::effective_scope(&checked, &groups, connections)
            .iter()
            .filter(|id| connections.iter().any(|c| &c.id == *id))
            .count();
        let total_len = connections.len();
        let project_id = project_id.to_string();
        let project_dir = project.path.clone();
        let existing_token = project.ssh_cli_token.clone();
        let projection_dir = self.projection_dir();

        cx.spawn(async move |this, cx| {
            let outcome = match plan {
                crate::ssh_conn::AssocPlan::NoOp => return Ok(None),
                crate::ssh_conn::AssocPlan::Enable {
                    silent,
                    was_enabled,
                } => {
                    // 阶段 B:mt-ssh-cli 是按需扩展 ssh-tools。本机没有就先下载(进度推 toast,
                    // 不阻塞主线程:oneshot 在这个前台任务里 await)。dev 隔离实例不写 SKILL.md,
                    // 用不着 CLI。下载不成:首次启用整步失败(什么都不存,弹窗留着可重试);
                    // 更新范围则范围照存、SKILL.md 不动(理由见 `SshAssocOutcome::cli_missing`)。
                    // 无论哪条路都**绝不**写引用不存在 CLI 的 SKILL.md(注册器自己也再拦一道)
                    let projection = projection_dir.clone();
                    let needs_cli = cx
                        .background_executor()
                        .spawn(async move {
                            mt_ai::ssh_registry::projection_reaches_sidecar(&projection)
                                && !mt_ai::ssh_registry::ssh_cli_available()
                        })
                        .await;
                    let mut cli_missing = None;
                    if needs_cli {
                        let fetched = crate::extensions::ensure(
                            mt_extensions::ComponentId::SshTools,
                            crate::extensions::Origin::EnableSshTools,
                        )
                        .await
                        .unwrap_or_else(|_| Err(crate::extensions::task_vanished()));
                        if let Err(error) = fetched {
                            let reason = crate::extensions::describe(&error);
                            if !was_enabled {
                                return Err(tr!("sshAssoc", "cliMissingError", reason = reason));
                            }
                            cli_missing = Some(reason);
                        }
                    }
                    let res = if cli_missing.is_some() {
                        mt_ai::ssh_registry::EnableResult {
                            message: "SSH 工具扩展没装上:只更新了范围,SKILL.md 未改动".to_string(),
                            project_token: existing_token
                                .clone()
                                .map(|token| token.trim().to_string())
                                .filter(|token| !token.is_empty())
                                .unwrap_or_default(),
                            registry_skipped: false,
                        }
                    } else {
                        let dir = project_dir.clone();
                        let token = existing_token.clone();
                        let projection = projection_dir.clone();
                        cx.background_executor()
                            .spawn(async move {
                                mt_ai::ssh_registry::enable(&dir, token.as_deref(), &projection)
                            })
                            .await?
                    };
                    SshAssocOutcome {
                        enabled: true,
                        was_enabled,
                        silent: silent && !res.registry_skipped && cli_missing.is_none(),
                        scope_len,
                        total_len,
                        group_count: groups.len(),
                        project_token: Some(res.project_token).filter(|token| !token.is_empty()),
                        registry_skipped: res.registry_skipped,
                        cli_missing,
                        message: res.message,
                    }
                }
                crate::ssh_conn::AssocPlan::Disable => {
                    let dir = project_dir.clone();
                    let projection = projection_dir.clone();
                    let res = cx
                        .background_executor()
                        .spawn(async move { mt_ai::ssh_registry::disable(&dir, &projection) })
                        .await?;
                    SshAssocOutcome {
                        enabled: false,
                        was_enabled: true,
                        silent: false,
                        scope_len: 0,
                        total_len,
                        group_count: 0,
                        project_token: None,
                        registry_skipped: res.registry_skipped,
                        cli_missing: None,
                        message: res.message,
                    }
                }
            };
            let (scope, groups) = if outcome.enabled {
                (checked, groups)
            } else {
                (Vec::new(), Vec::new())
            };
            let token = outcome.project_token.clone();
            let enabled = outcome.enabled;
            this.update(cx, |store: &mut AppStore, cx| {
                store.set_project_ssh_assoc(&project_id, enabled, token, scope, groups, cx);
            })
            .map_err(|e| e.to_string())?;
            Ok(Some(outcome))
        })
    }

    /// 本实例写 `config.json`(给 sidecar 读的 SSH 投影)的目录。
    fn projection_dir(&self) -> PathBuf {
        self.config_store
            .path()
            .parent()
            .map(PathBuf::from)
            .unwrap_or_default()
    }

    /// 启动时的 SSH 工具自愈 + SKILL.md 校正(main.rs 调一次)。
    ///
    /// 有项目启用了 SSH 工具、本机却没有 `mt-ssh-cli`(从随包 sidecar 的旧版本升级上来,或用户
    /// 在设置里删了 `ssh-tools` 扩展)→ 后台下载 `ssh-tools`(**唯一的非显式下载**,
    /// [`crate::extensions::Origin::SelfHeal`]:进度只在设置页、失败只记日志 + 设置页标原因,
    /// 不推 toast)。这时**不**跑校正 —— CLI 不在时不能把 SKILL.md 改指过去;装好后
    /// `extensions` 的 `Installed` 事件会再调 [`Self::reconcile_ssh_skills_in_background`]。
    /// CLI 在就直接校正。
    pub fn heal_ssh_tools_on_startup(&self, cx: &App) {
        if self.ssh_reconcile_targets().is_empty() {
            return;
        }
        let store = AppStore::global(cx).downgrade();
        let task = cx.background_executor().spawn(async move {
            if mt_ai::ssh_registry::ssh_cli_available() {
                return true;
            }
            let id = mt_extensions::ComponentId::SshTools;
            if crate::extensions::extensions().component(id).is_none() {
                tracing::warn!(
                    "[ssh_skill] 有项目启用了 SSH 工具但本机没有 mt-ssh-cli,且本构建的扩展清单里没有 \
                     ssh-tools(dev / 源码构建请先跑 stage-sidecars.mjs):跳过自愈与启动校正"
                );
                return false;
            }
            tracing::info!("[ssh_skill] 有项目启用了 SSH 工具但本机没有 mt-ssh-cli:后台下载 ssh-tools");
            // 结果不在这里等:装好后 Installed 事件触发校正;失败由下载服务记日志、设置页标原因
            drop(crate::extensions::ensure(
                id,
                crate::extensions::Origin::SelfHeal,
            ));
            false
        });
        cx.spawn(async move |cx| {
            if task.await {
                let _ = store.update(cx, |store, cx| store.reconcile_ssh_skills_in_background(cx));
            }
        })
        .detach();
    }

    /// 启动校正的对象:开启了「关联 SSH」且带令牌的**本地**项目。
    fn ssh_reconcile_targets(&self) -> Vec<mt_ai::ssh_registry::SkillReconcileTarget> {
        self.config
            .projects
            .iter()
            .filter(|project| {
                project.ssh_mcp_enabled && !crate::ssh_conn::is_remote_project(project)
            })
            .filter_map(|project| {
                let token = project.ssh_cli_token.as_deref()?.trim();
                (!token.is_empty()).then(|| mt_ai::ssh_registry::SkillReconcileTarget {
                    project_dir: project.path.clone(),
                    project_token: token.to_string(),
                })
            })
            .collect()
    }

    /// 校正项目里的 SKILL.md(模板升级 / 令牌漂移 / CLI 换了位置):后台跑一次,
    /// 结果只进日志,不拦启动。启动时经 [`Self::heal_ssh_tools_on_startup`] 调;`ssh-tools`
    /// 扩展装好(下载 / 离线导入)后再调一次。
    ///
    /// 只看开启了「关联 SSH」且带令牌的**本地**项目 —— 远程 SSH 项目的目录在远端,
    /// 本机没有它的 SKILL.md。判据与写法全在
    /// [`mt_ai::ssh_registry::reconcile_skill_files_on_startup`](dev 实例它自己跳过;本机 CLI
    /// 不在时它也什么都不改)。
    pub fn reconcile_ssh_skills_in_background(&self, cx: &App) {
        let targets = self.ssh_reconcile_targets();
        if targets.is_empty() {
            return;
        }
        let projection_dir = self.projection_dir();
        cx.background_executor()
            .spawn(async move {
                mt_ai::ssh_registry::reconcile_skill_files_on_startup(&targets, &projection_dir);
            })
            .detach();
    }

    // =======================================================================
    // 断线重连(exitedPtyIds 体系的写侧)
    // =======================================================================

    // 原版 `store.ts::clearPtyExited` 在这里**刻意没有对应物**:
    // GPUI 侧唯一的调用时机是重连,而 `reset_pane_for_reconnect` 走的
    // `dispose_terminal` 已经把退出登记连同标记/游标一起摘了(见那边的注释)。
    // 再留一个公开的单点摘除函数只会多一条会漂移的路。

    /// 远程 pane 重连:回收旧 PTY(连同标记/退出登记),就地起一条新的。
    ///
    /// 对应 `PaneGroup.tsx::handleReconnect` + `store.ts::resetPaneForReconnect`
    /// 那一对。原版是「置 `ptyId=undefined` + `status=idle`,让懒创建 effect
    /// 重新 `create_pty`」两步;GPUI 侧 PTY 是即时创建的,于是并成一步 ——
    /// **可观察行为完全一致**(旧终端连同回滚缓冲一并销毁,新会话从空屏开始)。
    ///
    /// 选清屏而非保留历史,理由照抄原版:新 PTY 的输出从头开始,旧 buffer 的
    /// 光标/滚动状态与新会话无法衔接,保留反而会出现「半屏旧内容 + 新登录横幅」
    /// 的错位;且 dispose 一并回收标记,链路与关 tab 完全一致,无新状态机。
    ///
    /// 返回新 PTY 编号;项目/pane 不在了返回 `None`。
    /// **本地 pane 同样适用** —— 原版覆盖层只画在远程 pane 上,但动作本身与
    /// 「远程」无关,判定留给调用方:远程走 `terminal_area` 的断线覆盖层,本地 shell
    /// 退出 / 起不来走 pane 底部那条「重新启动」(`pane::TerminalPane::request_restart`)。
    pub fn reset_pane_for_reconnect(
        &mut self,
        project_id: &str,
        pane_id: &str,
        cx: &mut Context<Self>,
    ) -> Option<u32> {
        let project = self.project(project_id)?.clone();
        let old_pty = self
            .project_states
            .get(project_id)
            .and_then(|s| s.pane(pane_id))
            .and_then(|p| p.pty_id);
        // dispose 里已经做了:kill 子进程 + 清标记与游标 + 摘退出登记
        // (`clearMarkersForPty` / `clearPtyExited` 在原版是分开两调,这里同源)
        if let Some(old) = old_pty {
            self.dispose_terminal(old, cx);
        }

        let (shell_name, cwd) = {
            let pane = self
                .project_states
                .get(project_id)
                .and_then(|s| s.pane(pane_id))?;
            (pane.shell_name.clone(), pane.cwd.clone())
        };
        let shell = self.resolve_shell(Some(&shell_name))?;
        let new_pty = self.start_pty(&project, &shell, cwd.as_deref(), cx);

        let state = self.project_states.get_mut(project_id)?;
        let pane = state.pane_mut(pane_id)?;
        pane.pty_id = Some(new_pty);
        pane.status = PaneStatus::Idle;
        pane.attention = false;
        // 上一条 PTY 的退出码随它一起作废(见 `PaneState::clean_exit`)
        pane.clean_exit = false;
        pane.ssh_connected = None;
        // 旧 shell 报的标题属于上一条会话,新 shell 起来会自己重报;留着的话,
        // 不设标题的 shell 会一直顶着上一条连接的目录名
        pane.osc_title = None;
        // notify 由 `after_layout_change` 收尾(它另发 `LayoutChanged`)
        cx.emit(StoreEvent::PaneStatusChanged);
        self.after_layout_change(project_id, cx);
        Some(new_pty)
    }
}
