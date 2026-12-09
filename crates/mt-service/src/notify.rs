//! AI 完成 / 待确认通知的状态机与平台提醒。
//!
//! 对照 `src/store.ts` 的 `updatePaneStatusByPty` 第 3~4 段与
//! `src/utils/aiCompletion.ts`,把三件事搬过来:
//!
//! | TS 侧 | 这里 |
//! |---|---|
//! | `isAiCompletion` | [`is_completion`](+ [`DoneTracker::apply`] 里「不经过 ai-working 的回合收尾」) |
//! | `isAttentionRise` | [`is_attention_rise`] |
//! | `unreadDonePaneIds` / `aiDoneOrder` | [`DoneTracker`](另加页签绿点用的 `unseen`) |
//! | `pickAttentionTarget`(attentionTarget.ts) | [`pick_attention_target`] |
//! | `playNotificationSound` / `requestUserAttention` | mt-app 的 `notify::play_sound` / `notify::flash_taskbar` |
//!
//! **托盘不做**(交付范围里明确排除),于是 `syncTrayStatus` / `collectAiProjects`
//! 没有搬。`unreadDonePaneIds` 的消费方因此从「托盘绿灯」改成了壳内的未读计数
//! 与「跳到下一个待办」,判据(看窗口焦点)原样保留 —— 托盘补上时不必再改这里。

use std::collections::{HashMap, HashSet};

use mt_app_core::tree::PaneStatus;

/// hook 事件名里唯一表示「这一轮任务真的做完了」的成因。
///
/// `StopFailure` / `PermissionRequest` / `Notification` / `Elicitation` /
/// `Interrupt` / `Stall` 同样落 ai-idle,但它们是「又要你来处理一下」而不是完成,
/// 播报即误报(判据与 `src/utils/aiCompletion.ts` 逐字同源)。
const COMPLETION_CAUSE: &str = "Stop";

/// 这次状态变化是否构成「AI 任务完成」—— **下降沿**那一种。
///
/// `cause == None` 表示这次变化来自无 hook 的降级路径(WSL / SSH / hook 关闭),
/// 那条路径压根收不到事件名,下降沿是它唯一的完成信号,必须放行 —— 否则这些
/// pane 会彻底收不到完成通知。降级路径上**不是**完成的下降沿(没人提交过就冒出来的
/// 零星重绘脉冲)由 mt-ai 带上 `Quiet` 成因发来,在这里自然落进「有成因但不是 Stop」。
///
/// 不经过 ai-working 的回合收尾(Claude 授权被拒后直接 Stop)没有下降沿,这里认不出,
/// 由 [`DoneTracker::apply`] 结合完成记录补判 —— 那一条要看账本,不是纯边沿判据。
pub fn is_completion(old: PaneStatus, new: PaneStatus, cause: Option<&str>) -> bool {
    if old != PaneStatus::AiWorking || new != PaneStatus::AiIdle {
        return false;
    }
    match cause {
        None => true,
        Some(c) => c == COMPLETION_CAUSE,
    }
}

/// 「AI 转入待确认」的**上升沿** —— 待确认提醒的唯一判据。
///
/// 不能只看 `is_attention_cause`:后端 `StatusEmitter` 把 attention 类事件显式
/// 排除在去重之外,同一次待确认会连推多条,按 cause 判会一次待确认响好几声。
pub fn is_attention_rise(prev_attention: bool, cause: Option<&str>) -> bool {
    cause.map(mt_ai::is_attention_cause).unwrap_or(false) && !prev_attention
}

/// 一次状态变化的全部输入(纯数据,方便单测)。
pub struct StatusTransition<'a> {
    pub pane_id: &'a str,
    pub old_status: PaneStatus,
    pub new_status: PaneStatus,
    /// 变化**前**该 pane 的 attention 标记(黄灯是否已亮)。
    pub old_attention: bool,
    /// hook 事件名;无 hook 的降级路径为 `None`。
    pub cause: Option<&'a str>,
    /// 主窗口是否聚焦 —— 只影响「未读完成」的计入,不影响提示音/闪烁。
    pub window_focused: bool,
    /// 这个 pane 此刻是不是键盘焦点 pane。与 `window_focused` 同真 = 用户正盯着它,
    /// 完成了也不在页签上打「还没看」的绿点(见 [`DoneTracker`] 的 `unseen`)。
    pub pane_focused: bool,
    /// 该 pane 所属项目是否就是当前激活项目(决定要不要弹 toast)。
    pub project_active: bool,
}

/// 通知开关(取自 `AppConfig`,原样透传)。
#[derive(Clone, Copy, Debug)]
pub struct NotifyPrefs {
    pub sound: bool,
    pub flash: bool,
    pub popup: bool,
    /// 远程通知(issue #87)真会往外推:总开关开着且至少勾了一个渠道
    /// (`RemoteNotifyConfig::is_active`)。
    pub remote: bool,
}

/// toast 的口径。前五种与旧版 `AiCompletionNotification['kind']` 同集
/// (旧版 `kind` 缺省即 [`Completion`](Self::Completion),`store.ts:1035` 的判据
/// 显式把 `undefined` 算进完成态);末两种是 GPUI 版加的通用档(Git 面板的结果 toast)。
///
/// [`AlertPlan`] 只会产出前两种 —— 其余由别处直接推(见 mt-app 的 `toast`)。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    /// AI 任务完成。
    Completion,
    /// AI 停下来等你批权限 / 填表单 / 这轮因 API 错误结束。
    Attention,
    /// 信息提示：WSL 启动器替换、远程项目暂不支持搜索等非错误状态。
    WslInfo,
    /// 移动端发起了一个新会话(`mobileStartSession.ts`)。
    MobileSession,
    /// 长文本转存 / 远程上传失败(`terminalCache.ts:690-695`)。
    PasteError,
    /// 通用的信息提示(`i` 图标、点击只关闭、正文取 `message`)。外观同 [`Self::WslInfo`],
    /// 名字不再借用 WSL 的语义。
    Info,
    /// 通用的失败 / 需要留意(`!` 图标、错误色、点击只关闭、正文取 `message`)。外观同
    /// [`Self::PasteError`]。
    Error,
}

impl ToastKind {
    /// 圆形图标里那个字符。**原版就是文本字符**(`ToastContainer.tsx:53`),
    /// 不是 svg —— 照抄反而与原版一字不差。(2026-09-19 补记:入口已挂
    /// `gpui_kit_assets::Assets`,「绕开本仓没注册 `AssetSource`」那条附带理由
    /// 作废;原版本来就没有图标资产,这里照旧用文本。)
    pub fn icon_char(self) -> &'static str {
        match self {
            Self::Completion => "✓",
            Self::Attention | Self::PasteError | Self::Error => "!",
            Self::WslInfo | Self::MobileSession | Self::Info => "i",
        }
    }

    /// 点这条 toast 要不要顺带切到那个项目。
    ///
    /// `wsl-info` 只陈述当前状态、`paste-error` 的项目就在眼前 —— 两者点击
    /// **仅关闭**(`ToastContainer.tsx:35-38`)。WSL 启动提示仍使用占位项目 id，
    /// 其它信息提示可以携带真实项目 id，但同样不跳转。
    pub fn jumps_to_project(self) -> bool {
        matches!(
            self,
            Self::Completion | Self::Attention | Self::MobileSession
        )
    }

    /// 正文取自 `message` 字段吗(`false` = 按 kind 取固定文案)。
    /// 判定链照抄 `ToastContainer.tsx:57-63`。
    pub fn uses_message(self) -> bool {
        matches!(
            self,
            Self::WslInfo | Self::MobileSession | Self::PasteError | Self::Info | Self::Error
        )
    }
}

/// 这次变化要执行的提醒动作。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AlertPlan {
    pub sound: bool,
    pub flash: bool,
    pub toast: Option<ToastKind>,
    /// 项目行上的绿色「完成」标(只有完成才置,待确认不置 —— 语义对不上)。
    pub mark_needs_attention: bool,
    /// 推一条远程通知(只会是 [`ToastKind::Completion`] / [`ToastKind::Attention`])。
    ///
    /// 判据与本地三个通道**同源**(完成的下降沿 / 待确认的上升沿),但不看本地开关、
    /// 也不看是不是激活项目 —— 人不在电脑前时「就在眼前的项目」这条理由不成立。
    /// 推不推只看远程通知自己的开关(不做「人离开了没有」的判断)。
    pub remote: Option<ToastKind>,
}

impl AlertPlan {
    pub fn is_empty(&self) -> bool {
        *self == AlertPlan::default()
    }
}

/// 完成账本:未读集合 + 未看集合 + 完成序号。
///
/// 三份口径**故意不同**:
/// - `unread`:看**窗口**焦点 —— 托盘绿灯与边条的未读数。窗口聚焦时完成的任务
///   用户正看着,不算未读;窗口一聚焦整份清空(旧版语义:人回到窗口前了,托盘的
///   「有新回答」该灭)。
/// - `unseen`:看**这个 pane** 有没有被看过 —— 页签上的绿点。完成时用户若正盯着它
///   (窗口聚焦且它是焦点 pane)就不记,之后只有把焦点交给它才消
///   ([`Self::mark_seen`])。窗口聚焦**不清**这一份:回到窗口后,哪几个页签是
///   「做完了还没看」的得还看得出来 —— 旧版的页签点跟着 `unread` 走,人一回来就
///   全灭,等于只在窗口失焦时有用。
/// - `order`:不看焦点(点状态灯时窗口必然聚焦),只记「谁先做完」,用于「先完成的先跳」。
///
/// 三份共用一个撤销判据:pane **离开完成态**(重新开工 / 转入待确认 / 会话结束 /
/// 出错)时一并作废。ai-idle 上的其它事件 —— 闲置提醒(Claude 完成约 60s 后的
/// `idle_prompt` 通知)、打断、停摆收敛、降级路径的空闲脉冲 —— 不改变「上一回合
/// 做完了还没人处理」这件事,记录原样保留(旧版任何非完成事件都撤 `order`,于是
/// 「跳到下一件待办」里的完成项只活一分钟)。
#[derive(Default)]
pub struct DoneTracker {
    unread: HashSet<String>,
    unseen: HashSet<String>,
    order: HashMap<String, u64>,
    /// 单调发号器。取序号而不是时间戳:同一批完成事件常落在同一毫秒里。
    seq: u64,
    /// 每个 pane 累计「播报过的完成」次数 —— 原生移动端通知的唯一信号
    /// (经快照 `MobilePane.done_seq` 下发,手机看到变大就发「任务完成」)。
    ///
    /// 与 `order` 不同,它**不随离开完成态作废**:是单调计数,不是「此刻做完了没」。
    /// 判据就是 [`Self::apply`] 里那个 `completion`(与本地提示音 / 远程通知同一下降沿,
    /// 同一回合重复的 Stop 不再 +1),不看任何通知开关 —— 手机推不推由手机自己的开关定。
    /// PTY 死掉([`Self::forget`])也不清:pane 还在,重连后接着数;只有 pane 关掉
    /// ([`Self::retain_panes`])才撤。
    completions: HashMap<String, u64>,
}

impl DoneTracker {
    /// 吃进一次状态变化,更新三份账并给出提醒动作。
    pub fn apply(&mut self, t: &StatusTransition<'_>, prefs: &NotifyPrefs) -> AlertPlan {
        let attention = t.cause.map(mt_ai::is_attention_cause).unwrap_or(false);
        // 不经过 ai-working 的回合收尾:Claude 的授权请求把状态落在 ai-idle,用户
        // 拒绝后它直接结束回合发 Stop —— ai-idle → ai-idle,没有下降沿,纯边沿判据
        // 认不出,此前每次都漏播。**只在这个 pane 手上没有完成记录时才算**:授权请求
        // (attention)已经把旧记录撤了,而同一回合重复的 Stop 会撞上刚记下的那条被挡住,
        // 不会再响一声。
        let idle_turn_end = t.cause == Some(COMPLETION_CAUSE)
            && t.old_status == PaneStatus::AiIdle
            && t.new_status == PaneStatus::AiIdle
            && !self.order.contains_key(t.pane_id);
        let completion = is_completion(t.old_status, t.new_status, t.cause) || idle_turn_end;
        // hook 的 Stop 是权威信号:同一回合重复的 Stop 不播报,但照样记账。
        let done = t.cause == Some(COMPLETION_CAUSE) || completion;
        // 离开完成态:一个 pane 任一时刻只贡献一种灯 —— 转入待确认/异常时旧的「完成」
        // 作废,否则同一个 pane 黄绿双计;重新开工 / 会话结束同理。
        let leaves_done = attention
            || matches!(
                t.new_status,
                PaneStatus::AiWorking | PaneStatus::Idle | PaneStatus::Error
            );

        if leaves_done {
            self.unread.remove(t.pane_id);
            self.unseen.remove(t.pane_id);
            self.order.remove(t.pane_id);
        } else if done {
            if !t.window_focused {
                self.unread.insert(t.pane_id.to_string());
            }
            if !(t.window_focused && t.pane_focused) {
                self.unseen.insert(t.pane_id.to_string());
            }
            // 已在队列里的不重新发号:同一次任务的多个 Stop 不该把它挤到队尾。
            if !self.order.contains_key(t.pane_id) {
                self.seq += 1;
                self.order.insert(t.pane_id.to_string(), self.seq);
            }
        }

        if completion {
            *self.completions.entry(t.pane_id.to_string()).or_insert(0) += 1;
        }

        let mut plan = AlertPlan::default();
        if completion {
            // 提示音与任务栏闪烁不区分激活项目
            plan.sound = prefs.sound;
            plan.flash = prefs.flash;
            if !t.project_active {
                plan.mark_needs_attention = true;
                if prefs.popup {
                    plan.toast = Some(ToastKind::Completion);
                }
            }
            if prefs.remote {
                plan.remote = Some(ToastKind::Completion);
            }
        } else if is_attention_rise(t.old_attention, t.cause) {
            // 待确认固定随完成通知的三个通道提醒,没有单独的开关
            plan.sound = prefs.sound;
            plan.flash = prefs.flash;
            // 不设 needsAttention:那是项目行上绿色的「完成」标,语义对不上
            if !t.project_active && prefs.popup {
                plan.toast = Some(ToastKind::Attention);
            }
            if prefs.remote {
                plan.remote = Some(ToastKind::Attention);
            }
        }
        plan
    }

    /// 这个 pane 的 PTY 死了(退出 / 没起来):三份账一起撤,与 [`Self::apply`] 里
    /// 「落 error 即离开完成态」同一口径。旧版 `pty-exit` 走的是同一个
    /// `updatePaneStatusByPty('error')`,账本随之更新;GPUI 版退出不经过 AI 事件那条路,
    /// 得在这里补上 —— 否则死掉的终端还挂着「做完了没看」的绿点、「跳到下一件待办」
    /// 还会往它身上跳。
    pub fn forget(&mut self, pane_id: &str) {
        self.unread.remove(pane_id);
        self.unseen.remove(pane_id);
        self.order.remove(pane_id);
    }

    /// pane 关掉后撤出三份账 —— 否则计数会往一个已经不存在的 pane 上跳,
    /// 几张表也会随开关终端无界增长(旧版 `setProjectLayout` 的同一段)。
    pub fn retain_panes(&mut self, live: &HashSet<String>) {
        self.unread.retain(|id| live.contains(id));
        self.unseen.retain(|id| live.contains(id));
        self.order.retain(|id, _| live.contains(id));
        self.completions.retain(|id, _| live.contains(id));
    }

    /// 这个 pane 累计播报过几次「完成」(见 `completions` 字段注释)。
    pub fn completion_count(&self, pane_id: &str) -> u64 {
        self.completions.get(pane_id).copied().unwrap_or(0)
    }

    pub fn unread_count(&self) -> usize {
        self.unread.len()
    }

    pub fn is_unread(&self, pane_id: &str) -> bool {
        self.unread.contains(pane_id)
    }

    /// 只清托盘口径的 `unread`。页签绿点(`unseen`)**不动**:它按 pane 逐个
    /// 「看过」才消,见类型注释。
    pub fn clear_unread(&mut self) {
        self.unread.clear();
    }

    /// 页签绿点:这个 pane 做完了、用户还没把焦点给过它。
    pub fn is_unseen(&self, pane_id: &str) -> bool {
        self.unseen.contains(pane_id)
    }

    /// 用户看到这个 pane 了(窗口聚焦时焦点落到它身上)。返回「绿点有没有因此熄灭」。
    pub fn mark_seen(&mut self, pane_id: &str) -> bool {
        self.unseen.remove(pane_id)
    }

    pub fn order(&self) -> &HashMap<String, u64> {
        &self.order
    }
}

/// 挑目标用的一条 pane 快照。
///
/// `Copy` 是给「一份 `Vec<PaneRef>` 喂给多个聚合器」用的(见
/// mt-app 的 `AppStore::title_bar_snapshot`):
/// 字段全是 `&str` 与 Copy 标量,复制一条就是几个字长。
#[derive(Clone, Copy)]
pub struct PaneRef<'a> {
    pub project_id: &'a str,
    pub pane_id: &'a str,
    pub status: PaneStatus,
    pub attention: bool,
}

/// 「下一件该我做的事」在哪个 pane(`src/utils/attentionTarget.ts` 的搬运)。
///
/// 优先级:待确认/异常 > 已完成(最先完成的排最前)> 处理中。
pub fn pick_attention_target<'a>(
    panes: impl IntoIterator<Item = PaneRef<'a>>,
    order: &HashMap<String, u64>,
) -> Option<(String, String)> {
    let mut attention: Option<(String, String)> = None;
    let mut done: Option<(String, String, u64)> = None;
    let mut working: Option<(String, String)> = None;

    for p in panes {
        if p.status == PaneStatus::Error || p.attention {
            attention.get_or_insert_with(|| (p.project_id.to_string(), p.pane_id.to_string()));
            continue;
        }
        match order.get(p.pane_id) {
            Some(&seq) => {
                if done.as_ref().map(|d| seq < d.2).unwrap_or(true) {
                    done = Some((p.project_id.to_string(), p.pane_id.to_string(), seq));
                }
            }
            None if p.status == PaneStatus::AiWorking => {
                working.get_or_insert_with(|| (p.project_id.to_string(), p.pane_id.to_string()));
            }
            None => {}
        }
    }

    attention
        .or_else(|| done.map(|(a, b, _)| (a, b)))
        .or(working)
}

/// 任务栏角标此刻代表的那个 pane:点任务栏图标该跳去的地方。
///
/// 只认角标上会亮的两档,口径与 `collect_ai_projects`(托盘 / 角标计数)逐条对齐:
/// 待确认/异常 > **未读**完成(`is_unread`,最先完成的排最前)。处理中、已经看过的
/// 完成一律不算 —— 角标上不亮它们,点下去就不该跳(与 [`pick_attention_target`] 的
/// 「下一件待办」不同:那个连处理中与已读完成都会兜底挑上)。
pub fn pick_badge_target<'a>(
    panes: impl IntoIterator<Item = PaneRef<'a>>,
    order: &HashMap<String, u64>,
    is_unread: impl Fn(&str) -> bool,
) -> Option<(String, String)> {
    let mut done: Option<(String, String, u64)> = None;
    for p in panes {
        if p.status == PaneStatus::Error || p.attention {
            return Some((p.project_id.to_string(), p.pane_id.to_string()));
        }
        if p.status == PaneStatus::AiWorking || !is_unread(p.pane_id) {
            continue;
        }
        let seq = order.get(p.pane_id).copied().unwrap_or(u64::MAX);
        if done.as_ref().is_none_or(|d| seq < d.2) {
            done = Some((p.project_id.to_string(), p.pane_id.to_string(), seq));
        }
    }
    done.map(|(project, pane, _)| (project, pane))
}

#[cfg(test)]
mod toast_kind_tests {
    use super::*;

    /// 图标字符 / 跳转语义 / 正文来源三张表,逐 kind 对着
    /// `ToastContainer.tsx:42-63` 钉死。
    #[test]
    fn 五种_kind_的图标与点击语义() {
        use ToastKind::*;
        assert_eq!(Completion.icon_char(), "✓");
        assert_eq!(Attention.icon_char(), "!");
        assert_eq!(PasteError.icon_char(), "!");
        assert_eq!(WslInfo.icon_char(), "i");
        assert_eq!(MobileSession.icon_char(), "i");

        assert!(Completion.jumps_to_project());
        assert!(Attention.jumps_to_project());
        assert!(MobileSession.jumps_to_project());
        assert!(
            !WslInfo.jumps_to_project(),
            "wsl-info 的 projectId 是占位串"
        );
        assert!(!PasteError.jumps_to_project(), "粘贴失败的项目就在眼前");
        assert!(!Info.jumps_to_project() && !Error.jumps_to_project());

        assert!(!Completion.uses_message());
        assert!(!Attention.uses_message());
        assert!(WslInfo.uses_message());
        assert!(MobileSession.uses_message());
        assert!(PasteError.uses_message());

        // 通用两档与借用的那两档外观一致
        assert_eq!(Info.icon_char(), WslInfo.icon_char());
        assert_eq!(Error.icon_char(), PasteError.icon_char());
        assert!(Info.uses_message() && Error.uses_message());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prefs() -> NotifyPrefs {
        NotifyPrefs {
            sound: true,
            flash: true,
            popup: true,
            remote: false,
        }
    }

    /// 只开远程通知、本地三个通道全关。
    fn remote_only() -> NotifyPrefs {
        NotifyPrefs {
            sound: false,
            flash: false,
            popup: false,
            remote: true,
        }
    }

    fn transition<'a>(
        old: PaneStatus,
        new: PaneStatus,
        cause: Option<&'a str>,
    ) -> StatusTransition<'a> {
        StatusTransition {
            pane_id: "pane-1",
            old_status: old,
            new_status: new,
            old_attention: false,
            cause,
            window_focused: false,
            pane_focused: false,
            project_active: false,
        }
    }

    /// 完成判据:只有下降沿 + (无成因 | Stop) 才算完成。
    #[test]
    fn 完成判据只认下降沿与_stop() {
        use PaneStatus::*;
        assert!(
            is_completion(AiWorking, AiIdle, None),
            "无 hook 的降级路径必须放行"
        );
        assert!(is_completion(AiWorking, AiIdle, Some("Stop")));
        assert!(!is_completion(AiWorking, AiIdle, Some("StopFailure")));
        assert!(!is_completion(AiWorking, AiIdle, Some("PermissionRequest")));
        assert!(
            !is_completion(AiWorking, AiIdle, Some("Stall")),
            "停摆兜底不是完成"
        );
        assert!(
            !is_completion(AiWorking, AiIdle, Some("Interrupt")),
            "用户打断不是完成"
        );
        assert!(
            !is_completion(AiIdle, AiIdle, Some("Stop")),
            "没有下降沿不算"
        );
        assert!(!is_completion(AiWorking, Idle, None));
    }

    /// 待确认提醒只认上升沿:黄灯已亮时再来同类事件不再响。
    #[test]
    fn 待确认提醒只响上升沿() {
        assert!(is_attention_rise(false, Some("PermissionRequest")));
        assert!(!is_attention_rise(true, Some("PermissionRequest")));
        assert!(!is_attention_rise(false, Some("Stop")));
        assert!(!is_attention_rise(false, None));
    }

    #[test]
    fn 完成时按开关给出三通道提醒() {
        let mut tracker = DoneTracker::default();
        let plan = tracker.apply(
            &transition(PaneStatus::AiWorking, PaneStatus::AiIdle, Some("Stop")),
            &prefs(),
        );
        assert!(plan.sound && plan.flash);
        assert_eq!(plan.toast, Some(ToastKind::Completion));
        assert!(plan.mark_needs_attention);
        assert_eq!(tracker.unread_count(), 1, "窗口没聚焦 → 计未读");
        assert!(tracker.order().contains_key("pane-1"));
    }

    /// 激活项目里的完成不弹 toast(就在眼前),但提示音照响。
    #[test]
    fn 激活项目的完成不弹_toast() {
        let mut tracker = DoneTracker::default();
        let mut t = transition(PaneStatus::AiWorking, PaneStatus::AiIdle, Some("Stop"));
        t.project_active = true;
        let plan = tracker.apply(&t, &prefs());
        assert!(plan.sound);
        assert_eq!(plan.toast, None);
        assert!(!plan.mark_needs_attention);
    }

    /// 窗口聚焦时完成不计未读,但完成序号照记(两份口径不同)。
    #[test]
    fn 窗口聚焦时完成不计未读但照样排队() {
        let mut tracker = DoneTracker::default();
        let mut t = transition(PaneStatus::AiWorking, PaneStatus::AiIdle, None);
        t.window_focused = true;
        tracker.apply(&t, &prefs());
        assert_eq!(tracker.unread_count(), 0);
        assert!(tracker.order().contains_key("pane-1"));
    }

    /// 转入待确认时旧的「完成未读」作废 —— 同一 pane 不许黄绿双计。
    #[test]
    fn 转入待确认撤销完成未读() {
        let mut tracker = DoneTracker::default();
        tracker.apply(
            &transition(PaneStatus::AiWorking, PaneStatus::AiIdle, Some("Stop")),
            &prefs(),
        );
        assert_eq!(tracker.unread_count(), 1);

        let plan = tracker.apply(
            &transition(
                PaneStatus::AiIdle,
                PaneStatus::AiIdle,
                Some("PermissionRequest"),
            ),
            &prefs(),
        );
        assert_eq!(tracker.unread_count(), 0);
        assert!(tracker.order().is_empty(), "待确认同样撤出完成排队");
        assert_eq!(plan.toast, Some(ToastKind::Attention));
        assert!(!plan.mark_needs_attention, "待确认不点项目行的完成标");
    }

    /// 移动端完成计数:与播报同一判据(下降沿 / 不经 ai-working 的 Stop),
    /// 不看任何通知开关;同一回合重复的 Stop、打断、停摆、待确认都不 +1;
    /// 离开完成态不作废、PTY 死掉不清,只有 pane 关掉才撤。
    #[test]
    fn 移动端完成计数与播报同源且单调() {
        let off = NotifyPrefs {
            sound: false,
            flash: false,
            popup: false,
            remote: false,
        };
        let mut tracker = DoneTracker::default();
        assert_eq!(tracker.completion_count("pane-1"), 0);

        // 第一回合完成:开关全关也计数
        let plan = tracker.apply(
            &transition(PaneStatus::AiWorking, PaneStatus::AiIdle, Some("Stop")),
            &off,
        );
        assert!(
            !plan.sound && !plan.flash && plan.toast.is_none() && plan.remote.is_none(),
            "本地 / 远程开关全关时各通道都不提醒(项目行完成标不归开关管)"
        );
        assert_eq!(tracker.completion_count("pane-1"), 1);

        // 同一回合重复的 Stop 不再 +1
        tracker.apply(
            &transition(PaneStatus::AiIdle, PaneStatus::AiIdle, Some("Stop")),
            &off,
        );
        assert_eq!(tracker.completion_count("pane-1"), 1);

        // 打断 / 停摆 / 待确认都不是完成
        for cause in ["Interrupt", "Stall", "PermissionRequest", "Quiet"] {
            tracker.apply(
                &transition(
                    PaneStatus::AiIdle,
                    PaneStatus::AiWorking,
                    Some("UserPromptSubmit"),
                ),
                &off,
            );
            tracker.apply(
                &transition(PaneStatus::AiWorking, PaneStatus::AiIdle, Some(cause)),
                &off,
            );
            assert_eq!(tracker.completion_count("pane-1"), 1, "{cause} 不算完成");
        }

        // 授权被拒后直接 Stop(ai-idle → ai-idle):补判为完成,计数 +1
        tracker.apply(
            &transition(PaneStatus::AiIdle, PaneStatus::AiIdle, Some("Stop")),
            &off,
        );
        assert_eq!(tracker.completion_count("pane-1"), 2);

        // 重新开工 / PTY 死掉都不清计数(单调)
        tracker.apply(
            &transition(
                PaneStatus::AiIdle,
                PaneStatus::AiWorking,
                Some("UserPromptSubmit"),
            ),
            &off,
        );
        tracker.forget("pane-1");
        assert_eq!(tracker.completion_count("pane-1"), 2);

        // 降级路径(无成因)的下降沿同样计数
        tracker.apply(
            &transition(PaneStatus::AiWorking, PaneStatus::AiIdle, None),
            &off,
        );
        assert_eq!(tracker.completion_count("pane-1"), 3);

        // pane 关掉才撤
        tracker.retain_panes(&HashSet::new());
        assert_eq!(tracker.completion_count("pane-1"), 0);
    }

    /// 又开始干活 → 撤出完成排队(否则状态灯会往一个正在跑的 pane 上跳)。
    #[test]
    fn 重新开工撤出完成排队() {
        let mut tracker = DoneTracker::default();
        tracker.apply(
            &transition(PaneStatus::AiWorking, PaneStatus::AiIdle, Some("Stop")),
            &prefs(),
        );
        tracker.apply(
            &transition(
                PaneStatus::AiIdle,
                PaneStatus::AiWorking,
                Some("UserPromptSubmit"),
            ),
            &prefs(),
        );
        assert!(tracker.order().is_empty());
    }

    /// 同一次任务的多个 Stop 不重新发号,也不再响第二声。
    #[test]
    fn 重复_stop_不改完成序号() {
        let mut tracker = DoneTracker::default();
        let t = transition(PaneStatus::AiWorking, PaneStatus::AiIdle, Some("Stop"));
        tracker.apply(&t, &prefs());
        let first = tracker.order()["pane-1"];
        // 第二条 Stop:已经是 ai-idle 了,没有下降沿,但 cause 仍是权威完成信号
        let plan = tracker.apply(
            &transition(PaneStatus::AiIdle, PaneStatus::AiIdle, Some("Stop")),
            &prefs(),
        );
        assert_eq!(tracker.order()["pane-1"], first);
        assert!(
            plan.is_empty(),
            "手上已有完成记录 → 不是新的回合收尾,不播报"
        );
    }

    /// Claude 授权被拒后直接结束回合:ai-idle(待确认)→ ai-idle(Stop),没有下降沿。
    /// 此前漏播一次完成;授权请求已把旧完成记录撤掉,这一条 Stop 就是新回合的收尾。
    #[test]
    fn 授权被拒后直接收尾也算完成() {
        let mut tracker = DoneTracker::default();
        // 上一回合的完成记录(用户看过了也还在,等下一次离开完成态才撤)
        tracker.apply(
            &transition(PaneStatus::AiWorking, PaneStatus::AiIdle, Some("Stop")),
            &prefs(),
        );
        // 新一回合:开工 → 要授权(Claude 落 ai-idle + 黄灯)
        tracker.apply(
            &transition(
                PaneStatus::AiIdle,
                PaneStatus::AiWorking,
                Some("UserPromptSubmit"),
            ),
            &prefs(),
        );
        let plan = tracker.apply(
            &transition(
                PaneStatus::AiWorking,
                PaneStatus::AiIdle,
                Some("PermissionRequest"),
            ),
            &prefs(),
        );
        assert_eq!(plan.toast, Some(ToastKind::Attention));
        assert!(tracker.order().is_empty());
        // 拒绝 → 直接 Stop
        let plan = tracker.apply(
            &transition(PaneStatus::AiIdle, PaneStatus::AiIdle, Some("Stop")),
            &prefs(),
        );
        assert!(plan.sound && plan.flash, "回合收尾要播报");
        assert_eq!(plan.toast, Some(ToastKind::Completion));
        assert!(tracker.order().contains_key("pane-1"));
        assert!(tracker.is_unseen("pane-1"));
    }

    /// 其它 ai-idle 事件不算完成,也不撤完成记录:闲置提醒(Claude 完成约 60s 后的
    /// idle_prompt)、打断、停摆收敛、降级路径的空闲脉冲(`Quiet`)。
    #[test]
    fn ai_idle_上的非完成事件保留完成记录() {
        for cause in ["Notification", "Interrupt", "Stall", "Quiet"] {
            let mut tracker = DoneTracker::default();
            tracker.apply(
                &transition(PaneStatus::AiWorking, PaneStatus::AiIdle, Some("Stop")),
                &prefs(),
            );
            let plan = tracker.apply(
                &transition(PaneStatus::AiIdle, PaneStatus::AiIdle, Some(cause)),
                &prefs(),
            );
            assert!(plan.is_empty(), "{cause} 不播报");
            assert!(tracker.order().contains_key("pane-1"), "{cause} 不撤完成序");
            assert!(tracker.is_unread("pane-1"), "{cause} 不撤未读");
            assert!(tracker.is_unseen("pane-1"), "{cause} 不撤页签绿点");
        }
    }

    /// 降级路径没人提交过就冒出来的下降沿(TUI 空闲期的零星重绘)带 `Quiet` 成因,
    /// 不是完成:不播报、不记账。
    #[test]
    fn 降级路径的空闲脉冲不算完成() {
        let mut tracker = DoneTracker::default();
        let plan = tracker.apply(
            &transition(PaneStatus::AiWorking, PaneStatus::AiIdle, Some("Quiet")),
            &prefs(),
        );
        assert!(plan.is_empty());
        assert!(tracker.order().is_empty());
        assert!(!tracker.is_unseen("pane-1"));
        // 对照:同样的下降沿不带成因(本回合用户提交过)照旧是完成
        let plan = tracker.apply(
            &transition(PaneStatus::AiWorking, PaneStatus::AiIdle, None),
            &prefs(),
        );
        assert!(plan.sound);
    }

    /// 重新开工 / 会话结束 → 三份账一起撤(移动端下发指令让它重新跑时,
    /// 页签上不该一边转圈一边挂着「做完了没看」)。
    #[test]
    fn 离开完成态三份账一起撤() {
        use PaneStatus::*;
        for (new, cause) in [
            (AiWorking, Some("UserPromptSubmit")),
            (AiWorking, None),
            (Idle, Some("SessionEnd")),
            (Error, None),
        ] {
            let mut tracker = DoneTracker::default();
            tracker.apply(&transition(AiWorking, AiIdle, Some("Stop")), &prefs());
            tracker.apply(&transition(AiIdle, new, cause), &prefs());
            assert!(!tracker.is_unread("pane-1"), "{new:?}");
            assert!(!tracker.is_unseen("pane-1"), "{new:?}");
            assert!(tracker.order().is_empty(), "{new:?}");
        }
    }

    /// 页签绿点只在「用户没盯着这个 pane」时记:窗口聚焦 + 它是焦点 pane 才算盯着。
    #[test]
    fn 页签绿点看的是这个_pane_有没有被盯着() {
        let done = || transition(PaneStatus::AiWorking, PaneStatus::AiIdle, Some("Stop"));

        // 正盯着:不记绿点,也不计未读
        let mut tracker = DoneTracker::default();
        let mut t = done();
        t.window_focused = true;
        t.pane_focused = true;
        tracker.apply(&t, &prefs());
        assert!(!tracker.is_unseen("pane-1"));
        assert!(!tracker.is_unread("pane-1"));

        // 窗口聚焦但焦点在别的 pane:记绿点(页签上看得出是它做完了),不计未读
        let mut tracker = DoneTracker::default();
        let mut t = done();
        t.window_focused = true;
        tracker.apply(&t, &prefs());
        assert!(tracker.is_unseen("pane-1"));
        assert!(!tracker.is_unread("pane-1"));

        // 窗口失焦:两份都记;窗口回来清的是未读,绿点要等焦点给到它
        let mut tracker = DoneTracker::default();
        tracker.apply(&done(), &prefs());
        tracker.clear_unread();
        assert!(!tracker.is_unread("pane-1"));
        assert!(
            tracker.is_unseen("pane-1"),
            "回到窗口后还看得出是哪个做完了"
        );
        assert!(tracker.mark_seen("pane-1"));
        assert!(!tracker.is_unseen("pane-1"));
        assert!(!tracker.mark_seen("pane-1"), "已经看过了 → 没有变化");
        assert!(tracker.order().contains_key("pane-1"), "看过不撤完成序");
    }

    #[test]
    fn 开关关掉后不发提醒() {
        let mut tracker = DoneTracker::default();
        let prefs = NotifyPrefs {
            sound: false,
            flash: false,
            popup: false,
            remote: false,
        };
        let plan = tracker.apply(
            &transition(PaneStatus::AiWorking, PaneStatus::AiIdle, Some("Stop")),
            &prefs,
        );
        assert!(!plan.sound && !plan.flash && plan.toast.is_none());
        assert!(plan.remote.is_none());
        assert!(plan.mark_needs_attention, "项目行的完成标不受通知开关管辖");
        assert_eq!(tracker.unread_count(), 1, "记账与提醒是两件事");
    }

    /// 远程通知与本地通道各管各的:本地全关也照推;激活项目、窗口聚焦、正盯着这个
    /// pane 都不拦(人在不在电脑前不判断)。
    #[test]
    fn 远程通知不看本地开关与焦点() {
        let mut tracker = DoneTracker::default();
        let mut t = transition(PaneStatus::AiWorking, PaneStatus::AiIdle, Some("Stop"));
        t.project_active = true;
        t.window_focused = true;
        t.pane_focused = true;
        let plan = tracker.apply(&t, &remote_only());
        assert_eq!(plan.remote, Some(ToastKind::Completion));
        assert!(!plan.sound && !plan.flash && plan.toast.is_none());
        assert!(!plan.is_empty(), "只有远程一项也得交给调用方兑现");

        let plan = tracker.apply(
            &transition(
                PaneStatus::AiIdle,
                PaneStatus::AiIdle,
                Some("PermissionRequest"),
            ),
            &remote_only(),
        );
        assert_eq!(plan.remote, Some(ToastKind::Attention));
    }

    /// 远程通知沿用同一套去重:重复 Stop、黄灯已亮时的同类事件、非完成的 ai-idle
    /// 事件一律不推 —— 手机上的误报比本地响一声代价大得多。
    #[test]
    fn 远程通知沿用本地的去重口径() {
        let mut tracker = DoneTracker::default();
        let done = transition(PaneStatus::AiWorking, PaneStatus::AiIdle, Some("Stop"));
        assert!(tracker.apply(&done, &remote_only()).remote.is_some());
        let again = transition(PaneStatus::AiIdle, PaneStatus::AiIdle, Some("Stop"));
        assert!(tracker.apply(&again, &remote_only()).remote.is_none());
        for cause in ["Notification", "Interrupt", "Stall", "Quiet"] {
            let t = transition(PaneStatus::AiIdle, PaneStatus::AiIdle, Some(cause));
            assert!(
                tracker.apply(&t, &remote_only()).remote.is_none(),
                "{cause}"
            );
        }

        let mut t = transition(
            PaneStatus::AiWorking,
            PaneStatus::AiIdle,
            Some("PermissionRequest"),
        );
        t.old_attention = true;
        assert!(
            tracker.apply(&t, &remote_only()).remote.is_none(),
            "黄灯已亮 → 不再推"
        );
    }

    /// 窗口聚焦时「未读」清空,但完成排队**不动** —— 两份口径本来就不同,
    /// 顺手把 order 也清了的话「跳到下一件待办」会一下子没了目标。
    #[test]
    fn 聚焦清未读不动完成排队() {
        let mut tracker = DoneTracker::default();
        tracker.apply(
            &transition(PaneStatus::AiWorking, PaneStatus::AiIdle, Some("Stop")),
            &prefs(),
        );
        assert_eq!(tracker.unread_count(), 1);
        tracker.clear_unread();
        assert_eq!(tracker.unread_count(), 0);
        assert!(!tracker.is_unread("pane-1"));
        assert!(tracker.order().contains_key("pane-1"));
    }

    /// PTY 死了(退出 / 没起来):三份账一起撤,与「落 error 即离开完成态」同口径。
    #[test]
    fn 终端死了撤掉它的完成记录() {
        let mut tracker = DoneTracker::default();
        tracker.apply(
            &transition(PaneStatus::AiWorking, PaneStatus::AiIdle, Some("Stop")),
            &prefs(),
        );
        tracker.forget("pane-1");
        assert!(!tracker.is_unread("pane-1"));
        assert!(!tracker.is_unseen("pane-1"));
        assert!(tracker.order().is_empty());
    }

    #[test]
    fn 关掉的_pane_撤出三份账() {
        let mut tracker = DoneTracker::default();
        tracker.apply(
            &transition(PaneStatus::AiWorking, PaneStatus::AiIdle, Some("Stop")),
            &prefs(),
        );
        tracker.retain_panes(&HashSet::new());
        assert_eq!(tracker.unread_count(), 0);
        assert!(!tracker.is_unseen("pane-1"));
        assert!(tracker.order().is_empty());
    }

    #[test]
    fn 挑目标按待确认_完成_处理中排序() {
        let mut order = HashMap::new();
        order.insert("p-done-late".to_string(), 9u64);
        order.insert("p-done-early".to_string(), 2u64);

        let panes = || {
            vec![
                PaneRef {
                    project_id: "proj-a",
                    pane_id: "p-working",
                    status: PaneStatus::AiWorking,
                    attention: false,
                },
                PaneRef {
                    project_id: "proj-a",
                    pane_id: "p-done-late",
                    status: PaneStatus::AiIdle,
                    attention: false,
                },
                PaneRef {
                    project_id: "proj-b",
                    pane_id: "p-done-early",
                    status: PaneStatus::AiIdle,
                    attention: false,
                },
            ]
        };

        // 没有待确认 → 取最先完成的那个
        assert_eq!(
            pick_attention_target(panes(), &order),
            Some(("proj-b".into(), "p-done-early".into()))
        );

        // 有待确认 → 待确认优先
        let mut with_attention = panes();
        with_attention.push(PaneRef {
            project_id: "proj-c",
            pane_id: "p-attention",
            status: PaneStatus::AiIdle,
            attention: true,
        });
        assert_eq!(
            pick_attention_target(with_attention, &order),
            Some(("proj-c".into(), "p-attention".into()))
        );

        // 只剩处理中 → 回落处理中
        assert_eq!(
            pick_attention_target(
                vec![PaneRef {
                    project_id: "proj-a",
                    pane_id: "p-working",
                    status: PaneStatus::AiWorking,
                    attention: false,
                }],
                &HashMap::new()
            ),
            Some(("proj-a".into(), "p-working".into()))
        );

        // 全空闲 → 没有目标
        assert_eq!(
            pick_attention_target(
                vec![PaneRef {
                    project_id: "proj-a",
                    pane_id: "p-idle",
                    status: PaneStatus::Idle,
                    attention: false,
                }],
                &HashMap::new()
            ),
            None
        );
    }

    #[test]
    fn 角标目标只认待确认与未读完成() {
        let mut order = HashMap::new();
        order.insert("p-read-early".to_string(), 1u64);
        order.insert("p-unread-late".to_string(), 7u64);
        order.insert("p-unread-early".to_string(), 3u64);
        let unread = ["p-unread-late", "p-unread-early"];
        let is_unread = |id: &str| unread.contains(&id);

        let pane = |project_id, pane_id, status, attention| PaneRef {
            project_id,
            pane_id,
            status,
            attention,
        };
        let panes = || {
            vec![
                pane("proj-a", "p-working", PaneStatus::AiWorking, false),
                pane("proj-a", "p-read-early", PaneStatus::AiIdle, false),
                pane("proj-b", "p-unread-late", PaneStatus::AiIdle, false),
                pane("proj-c", "p-unread-early", PaneStatus::AiIdle, false),
            ]
        };

        // 已读的完成再早也不算:取未读里最先完成的
        assert_eq!(
            pick_badge_target(panes(), &order, is_unread),
            Some(("proj-c".into(), "p-unread-early".into()))
        );

        // 待确认 / 异常优先于未读完成
        let mut with_attention = panes();
        with_attention.push(pane("proj-d", "p-error", PaneStatus::Error, false));
        assert_eq!(
            pick_badge_target(with_attention, &order, is_unread),
            Some(("proj-d".into(), "p-error".into()))
        );

        // 只剩处理中与已读完成(角标转圈或不亮)→ 没有目标,不兜底
        assert_eq!(
            pick_badge_target(
                vec![
                    pane("proj-a", "p-working", PaneStatus::AiWorking, false),
                    pane("proj-a", "p-read-early", PaneStatus::AiIdle, false),
                ],
                &order,
                is_unread
            ),
            None
        );

        // 未读但又开工了:与计数口径一致,处理中的不算完成
        let rework = vec![pane(
            "proj-b",
            "p-unread-late",
            PaneStatus::AiWorking,
            false,
        )];
        assert_eq!(pick_badge_target(rework, &order, is_unread), None);
    }
}
