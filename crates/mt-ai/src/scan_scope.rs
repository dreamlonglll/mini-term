//! 会话记录的扫描范围 —— 用户在设置里停用了哪几家 AI CLI 的会话扫描。
//!
//! # 为什么要有它
//!
//! 扫描入口(本机 / WSL / SSH 远程的历史列表、分支树、用量账本同步、手机端会话列表)
//! 按家逐个读会话目录。机器上残留着不再用的 CLI 的记录时(装过 codex 试了几天),每次
//! 打开历史面板、用量面板每 5s 一轮的增量同步都要把它白扫一遍。停用的那几家在这些
//! 入口里整个跳过。
//!
//! # 只管扫描
//!
//! 状态灯、输入检测、hook 注册、对话镜像、读正文、续接 / fork **都不看它**:偶尔开一次
//! 停用了的 CLI,灯照样亮、pane 上的会话照样能续,只是历史列表与用量统计里没有它。
//! 用量账本里已入账的行也不删(查询时滤掉),重新启用时账本的文件指纹还在,只补同步
//! 变动过的文件。
//!
//! # 为什么是进程级一份
//!
//! 消费者散在 mt-ai / mt-remote / mt-usage / mt-relay 四个 crate,都不依赖 mt-config。
//! 宿主(mt-app)启动时、设置变更时推一份进来,各处直接问 [`ScanScope::current`],
//! 不必把配置一路传进中转的会话列表请求里。读一次 = 一次原子读。
//!
//! 纯判定一律收 [`ScanScope`] 值参数,单测只构造值、不碰全局。

use std::sync::atomic::{AtomicU32, Ordering};

use crate::agent::AgentKind;

/// 一份扫描范围:哪几家**不**扫。按停用名单记 —— 以后新接的 agent 默认在范围内,
/// 老用户升级后什么都不用改。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanScope {
    /// 停用位图,第 `kind as u32` 位置 1 = 不扫这一家。
    disabled: u32,
}

// 位图装得下全部 agent(新接一家时这里编不过就该换宽类型)
const _: () = assert!(AgentKind::ALL.len() <= u32::BITS as usize);

const fn bit(kind: AgentKind) -> u32 {
    1 << (kind as u32)
}

impl ScanScope {
    /// 全部都扫(缺省,与引入开关之前的行为一致)。
    pub const ALL: ScanScope = ScanScope { disabled: 0 };

    /// 停用给定的这几家。
    pub fn without(kinds: impl IntoIterator<Item = AgentKind>) -> Self {
        Self {
            disabled: kinds.into_iter().fold(0, |acc, k| acc | bit(k)),
        }
    }

    /// 从配置里的停用名单(agent key,如 `"codex"`)构造。认不出的条目忽略 ——
    /// 新版本写进库的 agent 名,旧版本读到时不该因此停掉别的。
    pub fn from_disabled_keys<'a>(keys: impl IntoIterator<Item = &'a str>) -> Self {
        Self::without(keys.into_iter().filter_map(AgentKind::parse))
    }

    /// 这一家在不在扫描范围内。
    pub const fn scans(self, kind: AgentKind) -> bool {
        self.disabled & bit(kind) == 0
    }

    /// 字符串形态的 agent(账本里的 `agent` 列、会话的 `session_type`)在不在范围内。
    /// 认不出的按「在」算:扫描范围只认得出才停得掉。
    pub fn scans_agent(self, agent: &str) -> bool {
        AgentKind::parse(agent).is_none_or(|kind| self.scans(kind))
    }

    /// 停用了的那几家(按 [`AgentKind::ALL`] 的次序)。
    pub fn disabled_kinds(self) -> impl Iterator<Item = AgentKind> {
        AgentKind::ALL.into_iter().filter(move |k| !self.scans(*k))
    }

    /// 当前进程的扫描范围(宿主没推过 = 全扫)。
    pub fn current() -> Self {
        Self {
            disabled: CURRENT.load(Ordering::Relaxed),
        }
    }
}

impl Default for ScanScope {
    fn default() -> Self {
        Self::ALL
    }
}

static CURRENT: AtomicU32 = AtomicU32::new(0);

/// 宿主推进来一份新的扫描范围。真变了才返回 `true`,并作废会话列表缓存 —— 缓存只按
/// 项目路径分 key,不作废的话刚停用的那家还会在 TTL 内的列表里露面,刚启用的那家要等
/// TTL 过了才出现。扫描中途改的范围由缓存代号兜住(那一轮的结果不写回)。
pub fn set_scan_scope(scope: ScanScope) -> bool {
    let old = CURRENT.swap(scope.disabled, Ordering::Relaxed);
    if old == scope.disabled {
        return false;
    }
    crate::sessions::invalidate_session_cache();
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 缺省全扫() {
        for kind in AgentKind::ALL {
            assert!(ScanScope::ALL.scans(kind), "{kind:?}");
            assert!(ScanScope::default().scans(kind), "{kind:?}");
        }
        assert_eq!(ScanScope::ALL.disabled_kinds().count(), 0);
    }

    #[test]
    fn 停用名单按_agent_表识别() {
        let scope = ScanScope::from_disabled_keys(["codex", "Grok", "pi", "omp"]);
        assert!(scope.scans(AgentKind::Claude));
        assert!(scope.scans(AgentKind::Agy));
        assert!(!scope.scans(AgentKind::Codex));
        assert!(!scope.scans(AgentKind::Grok));
        assert!(!scope.scans(AgentKind::Pi));
        assert!(!scope.scans(AgentKind::Omp));
        assert_eq!(
            scope.disabled_kinds().collect::<Vec<_>>(),
            [
                AgentKind::Codex,
                AgentKind::Pi,
                AgentKind::Grok,
                AgentKind::Omp
            ]
        );
    }

    /// 认不出的条目(新版本写进库的名字)不影响别家。
    #[test]
    fn 认不出的停用条目忽略() {
        let scope = ScanScope::from_disabled_keys(["gemini", "", "什么鬼"]);
        assert_eq!(scope, ScanScope::ALL);
    }

    #[test]
    fn 字符串形态的_agent() {
        let scope = ScanScope::without([AgentKind::Codex]);
        assert!(!scope.scans_agent("codex"));
        assert!(!scope.scans_agent("CODEX"));
        assert!(scope.scans_agent("claude"));
        assert!(scope.scans_agent("claude-code"));
        // 认不出的按「在」算
        assert!(scope.scans_agent("gemini"));
        assert!(scope.scans_agent(""));
    }
}
