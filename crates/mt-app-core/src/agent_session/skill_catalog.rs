//! 技能目录的加载状态（R1#24），照 orca：
//! - `use-native-chat-skills.ts`：每次打开 `/` 或 `$` 菜单都重新扫一遍；有上次的目录就先照它列、
//!   后台再问（`paneDiscoveryCache`），没有就是「Loading skills...」；扫描失败而手上没有目录时是
//!   「Couldn't load skills」+ Retry，手上有目录时失败的那次重扫不打扰（留着上次的列表）；
//! - `structured-agent-session-command-refresh.ts`：后台在查新技能时，一次刷新跑满 150ms 才显示
//!   「Checking for new skills...」（常见的重开在这之内就答完，什么都不重画），显示过的在刷新结束后
//!   再留 250ms（新列表紧跟着到）；
//! - `NativeChatAutocompleteMenus.tsx:60-133`：状态行（加载中 / 失败）排在 Skills 分组里；
//!   没有任何匹配、目录也已就绪时才给空文案，正在查新技能时空文案换成「Checking...」并带转圈；
//! - `native-chat-picker-empty-text.ts`：空文案三选一。
//!
//! mini-term 的技能目录是管理器按会话在本机磁盘上扫出来的（`mt_ai::skills`，三家 agent 各有来源），
//! 驱动握手时报上来的技能（Codex `skills/list`）也并进同一份 `available_skills`。

use std::time::{Duration, Instant};

/// 一次技能扫描为什么没成（orca `errorKind`：`timeout` / 其余）。界面上同一句「Couldn't load skills」。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkillScanFailure {
    /// 超过时限还没扫完（orca 本机兜底 18s，`DISCOVERY_BACKSTOP_TIMEOUT_MS`）。
    TimedOut,
    /// 扫描任务异常结束（panic）。
    Crashed,
}

/// 管理器按会话记的技能目录扫描进度（只在内存里，不落盘）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SkillCatalogScan {
    /// 至少有一次扫描成功收尾（扫出来的列表可以是空的）。
    pub loaded: bool,
    /// 有一次扫描正在跑。
    pub inflight: bool,
    /// 在跑的时候又有人要扫：这次收尾后紧接着再扫一次（不并发扫同一个会话）。
    pub rerun: bool,
    /// 上一次扫描没成；之后有一次成功就清掉。
    pub failure: Option<SkillScanFailure>,
}

impl SkillCatalogScan {
    /// 要扫一次。已经有一次在跑就不另开（orca 被动刷新复用在跑的那次），只记下收尾后再扫一次；
    /// 返回是否该现在开扫。
    pub fn begin(&mut self) -> bool {
        if self.inflight {
            self.rerun = true;
            return false;
        }
        self.inflight = true;
        true
    }

    /// 点了 Retry（orca `retry`）：清掉失败、要扫一次。返回是否该现在开扫。
    pub fn retry(&mut self) -> bool {
        self.failure = None;
        self.begin()
    }

    /// 一次扫描收尾。返回是否紧接着再扫一次（在跑期间又有人要扫过）。
    pub fn finish(&mut self, result: Result<(), SkillScanFailure>) -> bool {
        match result {
            Ok(()) => {
                self.loaded = true;
                self.failure = None;
            }
            Err(failure) => self.failure = Some(failure),
        }
        if std::mem::take(&mut self.rerun) {
            self.inflight = true;
            true
        } else {
            self.inflight = false;
            false
        }
    }
}

/// 补全菜单看到的技能目录状态（orca `skillStatus` + `skillsChecking`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkillPickerStatus {
    /// 手上还没有目录，正在扫（或还没扫过，打开菜单就会扫）：「Loading skills…」。
    Loading,
    /// 手上没有目录，上一次扫描没成：「Couldn't load skills」+ Retry。
    Failed,
    /// 有目录（可以是空的）；`checking` = 后台正在重扫。
    Ready { checking: bool },
}

/// 目录状态：扫成过一次、或驱动已经报上来技能，都算有目录（orca：会话自己报的技能不看磁盘扫描）；
/// 有目录时失败的重扫不显示（留着上次的列表）。
pub fn skill_picker_status(scan: &SkillCatalogScan, has_skills: bool) -> SkillPickerStatus {
    if scan.loaded || has_skills {
        SkillPickerStatus::Ready {
            checking: scan.inflight,
        }
    } else if !scan.inflight && scan.failure.is_some() {
        SkillPickerStatus::Failed
    } else {
        SkillPickerStatus::Loading
    }
}

/// 没有任何匹配时那一行的文案（orca `nativeChatPickerEmptyText`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerEmptyText {
    /// 「Checking for new skills…」（带转圈）。
    CheckingSkills,
    /// 「No matching skills」：`$` 菜单（只列技能）。
    NoSkills,
    /// 「No matching commands or skills」：`/` 菜单、这个 agent 有技能。
    NoCommandsOrSkills,
    /// 「No matching commands」：`/` 菜单、这个 agent 没有技能。
    NoCommands,
}

/// 空文案三选一；正在查新技能（且这个 agent 有技能）时换成「Checking…」。
pub fn picker_empty_text(
    commands_enabled: bool,
    skills_enabled: bool,
    checking: bool,
) -> PickerEmptyText {
    if checking && skills_enabled {
        PickerEmptyText::CheckingSkills
    } else if !commands_enabled {
        PickerEmptyText::NoSkills
    } else if skills_enabled {
        PickerEmptyText::NoCommandsOrSkills
    } else {
        PickerEmptyText::NoCommands
    }
}

/// 技能分组里的状态行（orca `PickerStatus`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkillMenuStatusRow {
    /// 「Loading skills…」+ 转圈。
    Loading,
    /// 「Couldn't load skills」+ Retry。
    Failed,
}

/// `/` 与 `$` 菜单里跟技能目录有关的两行：状态行与空文案（同一时刻最多出一行）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SkillMenuLayout {
    pub status_row: Option<SkillMenuStatusRow>,
    pub empty: Option<PickerEmptyText>,
}

impl SkillMenuLayout {
    /// 空文案那一行带转圈（正在查新技能）。
    pub fn empty_busy(&self) -> bool {
        self.empty == Some(PickerEmptyText::CheckingSkills)
    }
}

/// 按目录状态与本次列出来的条目排出状态行与空文案（orca `NativeChatPickerMenu`）：
/// - 加载中 / 失败：Skills 分组里一行状态，不给空文案；
/// - 目录就绪、命令与技能都没有匹配：给空文案；`checking_visible`（见 [`SkillCheckingIndicator`]）
///   时换成「Checking for new skills…」。
///
/// `commands_enabled`：这个菜单列命令（`/` 菜单）；`skills_enabled`：这个 agent 有技能。
pub fn skill_menu_layout(
    status: SkillPickerStatus,
    checking_visible: bool,
    has_items: bool,
    commands_enabled: bool,
    skills_enabled: bool,
) -> SkillMenuLayout {
    match status {
        SkillPickerStatus::Loading if skills_enabled => SkillMenuLayout {
            status_row: Some(SkillMenuStatusRow::Loading),
            empty: None,
        },
        SkillPickerStatus::Failed if skills_enabled => SkillMenuLayout {
            status_row: Some(SkillMenuStatusRow::Failed),
            empty: None,
        },
        _ if has_items => SkillMenuLayout::default(),
        _ => SkillMenuLayout {
            status_row: None,
            empty: Some(picker_empty_text(
                commands_enabled,
                skills_enabled,
                checking_visible,
            )),
        },
    }
}

/// 后台刷新跑满这么久才显示「Checking for new skills…」（orca `CHECKING_SHOWN_AFTER_MS`）。
pub const SKILL_CHECKING_SHOW_AFTER: Duration = Duration::from_millis(150);
/// 显示过的「Checking…」在刷新结束后再留这么久（orca `CHECKING_HELD_AFTER_MS`）。
pub const SKILL_CHECKING_HOLD: Duration = Duration::from_millis(250);

/// 「Checking for new skills…」的显隐（每次打开菜单重来）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SkillCheckingIndicator {
    visible: bool,
    /// 这一轮刷新从什么时候开始（还没显示时用来算 150ms）。
    started_at: Option<Instant>,
    /// 刷新结束后收起的时刻（显示过才有）。
    hide_at: Option<Instant>,
}

impl SkillCheckingIndicator {
    pub fn visible(&self) -> bool {
        self.visible
    }

    /// 按此刻「后台在不在刷新」推进。返回还要等多久再推进一次（到点会翻：该显示了 / 该收起了），
    /// 不会再变时返回 `None`。
    pub fn update(&mut self, checking: bool, now: Instant) -> Option<Duration> {
        if checking {
            // 收起前又开始刷新：接着显示（orca 开始时 `clearTimeout(hidden)`）
            self.hide_at = None;
            if self.visible {
                return None;
            }
            let started = *self.started_at.get_or_insert(now);
            let elapsed = now.saturating_duration_since(started);
            if elapsed >= SKILL_CHECKING_SHOW_AFTER {
                self.visible = true;
                None
            } else {
                Some(SKILL_CHECKING_SHOW_AFTER - elapsed)
            }
        } else {
            self.started_at = None;
            if !self.visible {
                return None;
            }
            let hide_at = *self.hide_at.get_or_insert(now + SKILL_CHECKING_HOLD);
            if now >= hide_at {
                self.visible = false;
                self.hide_at = None;
                None
            } else {
                Some(hide_at - now)
            }
        }
    }
}

/// 这次是不是新打开了 `/` 或 `$` 菜单（换了触发词，或之前没开着）：是就刷新技能目录
/// （orca `onPickerOpened` / 每次打开清 `checkedThisOpen`）。同一个触发词里接着打字、目录刷新后
/// 重算菜单都不算，免得一边扫一边又起一次。
pub fn skill_menu_opened(prev_trigger_key: Option<&str>, trigger_key: &str) -> bool {
    prev_trigger_key != Some(trigger_key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 扫描进度_在跑时不并发_收尾后补扫一次_成功清失败() {
        let mut scan = SkillCatalogScan::default();
        assert!(scan.begin(), "第一次：开扫");
        assert!(!scan.begin(), "在跑：不另开");
        assert!(!scan.begin());
        assert!(scan.rerun);
        // 收尾：要补扫一次，仍算在跑
        assert!(scan.finish(Ok(())));
        assert!(scan.loaded && scan.inflight && !scan.rerun);
        assert!(!scan.finish(Err(SkillScanFailure::TimedOut)));
        assert!(!scan.inflight);
        assert_eq!(scan.failure, Some(SkillScanFailure::TimedOut));
        assert!(scan.loaded, "失败的重扫不抹掉已有目录");
        assert!(scan.begin());
        assert!(!scan.finish(Ok(())));
        assert_eq!(scan.failure, None, "成功一次就清掉失败");
    }

    #[test]
    fn retry_清掉失败并开扫_在跑时只记补扫() {
        let mut scan = SkillCatalogScan::default();
        scan.begin();
        scan.finish(Err(SkillScanFailure::Crashed));
        assert_eq!(skill_picker_status(&scan, false), SkillPickerStatus::Failed);
        assert!(scan.retry());
        assert_eq!(scan.failure, None);
        assert_eq!(
            skill_picker_status(&scan, false),
            SkillPickerStatus::Loading
        );
        assert!(!scan.retry(), "在跑：不另开");
        assert!(scan.rerun);
    }

    #[test]
    fn 目录状态_没有目录时加载中或失败_有目录时只看在不在重扫() {
        let mut scan = SkillCatalogScan::default();
        assert_eq!(
            skill_picker_status(&scan, false),
            SkillPickerStatus::Loading,
            "还没扫过：打开菜单就会扫，先显示加载中"
        );
        scan.begin();
        assert_eq!(
            skill_picker_status(&scan, false),
            SkillPickerStatus::Loading
        );
        assert_eq!(
            skill_picker_status(&scan, true),
            SkillPickerStatus::Ready { checking: true },
            "驱动报上来了技能：算有目录，在扫只是查新技能"
        );
        scan.finish(Err(SkillScanFailure::TimedOut));
        assert_eq!(skill_picker_status(&scan, false), SkillPickerStatus::Failed);
        assert_eq!(
            skill_picker_status(&scan, true),
            SkillPickerStatus::Ready { checking: false },
            "有目录时失败的重扫不打扰"
        );
        scan.begin();
        scan.finish(Ok(()));
        assert_eq!(
            skill_picker_status(&scan, false),
            SkillPickerStatus::Ready { checking: false },
            "扫成了、列表为空也算就绪"
        );
        scan.begin();
        assert_eq!(
            skill_picker_status(&scan, false),
            SkillPickerStatus::Ready { checking: true }
        );
        scan.finish(Err(SkillScanFailure::Crashed));
        assert_eq!(
            skill_picker_status(&scan, false),
            SkillPickerStatus::Ready { checking: false },
            "扫成过一次后失败的重扫留着上次的（空）列表"
        );
    }

    #[test]
    fn 空文案三选一_查新技能时换成checking() {
        use PickerEmptyText::*;
        assert_eq!(picker_empty_text(true, true, false), NoCommandsOrSkills);
        assert_eq!(picker_empty_text(true, false, false), NoCommands);
        assert_eq!(picker_empty_text(false, true, false), NoSkills);
        assert_eq!(picker_empty_text(true, true, true), CheckingSkills);
        assert_eq!(picker_empty_text(false, true, true), CheckingSkills);
        assert_eq!(
            picker_empty_text(true, false, true),
            NoCommands,
            "没有技能的 agent 不说在查技能"
        );
    }

    #[test]
    fn 菜单布局_状态行与空文案() {
        use PickerEmptyText::*;
        use SkillPickerStatus::*;
        let loading = skill_menu_layout(Loading, false, true, true, true);
        assert_eq!(loading.status_row, Some(SkillMenuStatusRow::Loading));
        assert_eq!(loading.empty, None, "加载中不给空文案");
        let loading_empty = skill_menu_layout(Loading, false, false, false, true);
        assert_eq!(loading_empty.status_row, Some(SkillMenuStatusRow::Loading));
        assert_eq!(loading_empty.empty, None);
        let failed = skill_menu_layout(Failed, false, false, true, true);
        assert_eq!(failed.status_row, Some(SkillMenuStatusRow::Failed));
        assert_eq!(failed.empty, None);

        let ready = Ready { checking: true };
        assert_eq!(
            skill_menu_layout(ready, true, true, true, true),
            SkillMenuLayout::default(),
            "有条目：什么都不加（查新技能只体现在空文案上）"
        );
        let checking = skill_menu_layout(ready, true, false, true, true);
        assert_eq!(checking.empty, Some(CheckingSkills));
        assert!(checking.empty_busy());
        let not_yet = skill_menu_layout(ready, false, false, true, true);
        assert_eq!(not_yet.empty, Some(NoCommandsOrSkills), "还没到 150ms");
        assert!(!not_yet.empty_busy());
        assert_eq!(
            skill_menu_layout(Ready { checking: false }, false, false, false, true).empty,
            Some(NoSkills)
        );
        // 没有技能的 agent：不出技能状态行
        assert_eq!(
            skill_menu_layout(Loading, false, false, true, false).empty,
            Some(NoCommands)
        );
    }

    #[test]
    fn checking_跑满150ms才显示_收尾后再留250ms() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut ind = SkillCheckingIndicator::default();
        assert_eq!(ind.update(false, t0), None);
        assert!(!ind.visible());

        // 很快答完：从来不显示
        assert_eq!(ind.update(true, t0), Some(ms(150)));
        assert_eq!(ind.update(true, t0 + ms(100)), Some(ms(50)));
        assert_eq!(ind.update(false, t0 + ms(120)), None);
        assert!(!ind.visible());

        // 慢：150ms 后显示，收尾后留 250ms
        let t1 = t0 + ms(1000);
        assert_eq!(ind.update(true, t1), Some(ms(150)));
        assert_eq!(ind.update(true, t1 + ms(150)), None);
        assert!(ind.visible());
        assert_eq!(ind.update(false, t1 + ms(400)), Some(ms(250)));
        assert!(ind.visible());
        assert_eq!(ind.update(false, t1 + ms(500)), Some(ms(150)));
        // 收起前又开始刷新：接着显示
        assert_eq!(ind.update(true, t1 + ms(550)), None);
        assert!(ind.visible());
        assert_eq!(ind.update(false, t1 + ms(600)), Some(ms(250)));
        assert_eq!(ind.update(false, t1 + ms(850)), None);
        assert!(!ind.visible());
    }

    #[test]
    fn 换了触发词才算新打开菜单() {
        assert!(skill_menu_opened(None, "slash:0"));
        assert!(!skill_menu_opened(Some("slash:0"), "slash:0"));
        assert!(skill_menu_opened(Some("slash:0"), "slash:4"));
        assert!(skill_menu_opened(Some("file:2"), "skill:2"));
    }
}
