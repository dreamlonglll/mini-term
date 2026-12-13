//! 各家 agent 的「会话来源」表 —— 本机历史列表、WSL 历史列表与分支树扫描按表遍历。
//!
//! 此前这三个入口各自逐家写死一串调用(`get_claude_sessions` / `get_codex_sessions` /
//! ……),加一家、停一家都要去每个入口里改。现在:
//!
//! - **一家能从哪几处扫**只看这里的三张表:[`LOCAL`](本机历史)、[`WSL`](WSL 发行版
//!   内的历史)、[`LINEAGE`](分支边);
//! - **扫不扫**由遍历处问 [`ScanScope`](用户在设置里停用的几家整个跳过,见
//!   [`crate::scan_scope`]);
//! - 各家的扫描实现仍住在自己的模块里(`codex.rs` / `grok.rs` / `agy_history.rs` /
//!   `pi_history.rs` / `lineage.rs`,Claude 在 `mod.rs`),表里只挂函数指针。
//!
//! SSH 远程(mt-remote,异步 SFTP)与用量账本(mt-usage)各有自己的来源实现,同样按
//! [`ScanScope`] 跳过;它们不在这里登记,是因为扫描代码本来就不在本 crate。
//!
//! 新接一家:写好扫描函数,在对应的表里挂一行。`表与能力位对账` 会提醒「接了历史面板
//! (`AgentSpec::history`)却没进 [`LOCAL`]」这类漏挂。

use std::path::Path;

use crate::agent::AgentKind;
use crate::scan_scope::ScanScope;

use super::agy_history::{get_agy_sessions, get_wsl_agy_sessions_in};
use super::codex::{get_codex_sessions, get_codex_sessions_in};
use super::grok::get_grok_sessions;
use super::lineage::{scan_claude_lineage, scan_codex_lineage};
use super::omp::PiFlavor;
use super::pi_history::get_pi_family_sessions;
use super::{
    AiSession, LineageEdge, MAX_WSL_CLAUDE_SESSION_FILES_TO_SCAN,
    MAX_WSL_CODEX_SESSION_FILES_TO_SCAN, PathStyle, get_claude_sessions, get_claude_sessions_in,
};

/// 本机历史:列出项目(Windows / 本机路径)在这一家里的会话。
pub(super) struct LocalSource {
    pub kind: AgentKind,
    pub list: fn(project_path: &str) -> Vec<AiSession>,
}

/// WSL 历史:在发行版的一个候选 home(`\\wsl$\<distro>\home\<user>` 之类)下列出
/// 项目(发行版内的 POSIX 路径)的会话,结果带上 `distro` 来源标识。
pub(super) struct WslSource {
    pub kind: AgentKind,
    pub list: fn(home: &Path, unix_cwd: &str, distro: &str) -> Vec<AiSession>,
}

/// 分支树:扫出项目里这一家的 fork 边。
pub(super) struct LineageSource {
    pub kind: AgentKind,
    pub scan: fn(project_path: &str) -> Vec<LineageEdge>,
}

/// 本机历史的全部来源。次序 = 改造前 `get_ai_sessions` 里的调用次序(结果随后按
/// 时间戳重排,次序只影响同一时刻的并列项)。
pub(super) const LOCAL: &[LocalSource] = &[
    LocalSource {
        kind: AgentKind::Claude,
        list: get_claude_sessions,
    },
    LocalSource {
        kind: AgentKind::Codex,
        list: get_codex_sessions,
    },
    LocalSource {
        kind: AgentKind::Grok,
        list: get_grok_sessions,
    },
    LocalSource {
        kind: AgentKind::Pi,
        list: list_pi_sessions,
    },
    LocalSource {
        kind: AgentKind::Omp,
        list: list_omp_sessions,
    },
    LocalSource {
        kind: AgentKind::Agy,
        list: get_agy_sessions,
    },
];

/// WSL 历史的全部来源(grok / pi / omp 的 WSL 来源未接)。
pub(super) const WSL: &[WslSource] = &[
    WslSource {
        kind: AgentKind::Claude,
        list: list_wsl_claude_sessions,
    },
    WslSource {
        kind: AgentKind::Codex,
        list: list_wsl_codex_sessions,
    },
    WslSource {
        kind: AgentKind::Agy,
        list: get_wsl_agy_sessions_in,
    },
];

/// 分支边的全部来源(只有 claude / codex 的会话记录里有 fork 指针)。
pub(super) const LINEAGE: &[LineageSource] = &[
    LineageSource {
        kind: AgentKind::Claude,
        scan: scan_claude_lineage,
    },
    LineageSource {
        kind: AgentKind::Codex,
        scan: scan_codex_lineage,
    },
];

/// 本机历史:范围内各家的会话(未排序、未截断)。
pub(super) fn list_local(project_path: &str, scope: ScanScope) -> Vec<AiSession> {
    list_local_in(LOCAL, project_path, scope)
}

/// WSL 历史:在一个候选 home 下,范围内各家的会话(未排序、未截断)。
pub(super) fn list_wsl(
    home: &Path,
    unix_cwd: &str,
    distro: &str,
    scope: ScanScope,
) -> Vec<AiSession> {
    list_wsl_in(WSL, home, unix_cwd, distro, scope)
}

/// 范围内还有没有哪家带 WSL 来源(一家都没有就不必去枚举发行版里的 home)。
pub(super) fn wsl_in_scope(scope: ScanScope) -> bool {
    WSL.iter().any(|source| scope.scans(source.kind))
}

/// 分支边:范围内各家扫出来的边。
pub(super) fn scan_lineage(project_path: &str, scope: ScanScope) -> Vec<LineageEdge> {
    scan_lineage_in(LINEAGE, project_path, scope)
}

// 遍历本身与表分开:单测拿一张「停用的那家一调就 panic」的假表验证跳过是真跳过
// (不是调了再丢结果)。

fn list_local_in(table: &[LocalSource], project_path: &str, scope: ScanScope) -> Vec<AiSession> {
    table
        .iter()
        .filter(|source| scope.scans(source.kind))
        .flat_map(|source| (source.list)(project_path))
        .collect()
}

fn list_wsl_in(
    table: &[WslSource],
    home: &Path,
    unix_cwd: &str,
    distro: &str,
    scope: ScanScope,
) -> Vec<AiSession> {
    table
        .iter()
        .filter(|source| scope.scans(source.kind))
        .flat_map(|source| (source.list)(home, unix_cwd, distro))
        .collect()
}

fn scan_lineage_in(
    table: &[LineageSource],
    project_path: &str,
    scope: ScanScope,
) -> Vec<LineageEdge> {
    table
        .iter()
        .filter(|source| scope.scans(source.kind))
        .flat_map(|source| (source.scan)(project_path))
        .collect()
}

fn list_pi_sessions(project_path: &str) -> Vec<AiSession> {
    get_pi_family_sessions(PiFlavor::Pi, project_path)
}

fn list_omp_sessions(project_path: &str) -> Vec<AiSession> {
    get_pi_family_sessions(PiFlavor::Omp, project_path)
}

fn list_wsl_claude_sessions(home: &Path, unix_cwd: &str, distro: &str) -> Vec<AiSession> {
    get_claude_sessions_in(
        home,
        unix_cwd,
        PathStyle::Unix,
        MAX_WSL_CLAUDE_SESSION_FILES_TO_SCAN,
        Some(distro),
    )
}

fn list_wsl_codex_sessions(home: &Path, unix_cwd: &str, distro: &str) -> Vec<AiSession> {
    get_codex_sessions_in(
        home,
        unix_cwd,
        PathStyle::Unix,
        MAX_WSL_CODEX_SESSION_FILES_TO_SCAN,
        Some(distro),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds<T>(table: &[T], kind: impl Fn(&T) -> AgentKind) -> Vec<AgentKind> {
        table.iter().map(kind).collect()
    }

    /// 接了历史面板(`AgentSpec::history`)的恰好都在本机来源表里,一家不漏、不多。
    #[test]
    fn 表与能力位对账() {
        let with_history: Vec<_> = AgentKind::ALL
            .into_iter()
            .filter(|k| k.spec().history)
            .collect();
        let mut local = kinds(LOCAL, |s| s.kind);
        local.sort_by_key(|k| *k as u32);
        assert_eq!(local, with_history);
    }

    /// 同一张表里一家只挂一次(挂两次就是同一批会话列两遍)。WSL / 分支来源都是
    /// 本机来源的子集 —— 没有本机历史的 agent 不该在别的入口里冒出来。
    #[test]
    fn 表内不重复且是本机来源的子集() {
        let local = kinds(LOCAL, |s| s.kind);
        for table in [
            local.clone(),
            kinds(WSL, |s| s.kind),
            kinds(LINEAGE, |s| s.kind),
        ] {
            for (i, kind) in table.iter().enumerate() {
                assert!(!table[i + 1..].contains(kind), "{kind:?} 挂了两次");
                assert!(local.contains(kind), "{kind:?} 不在本机来源表里");
            }
        }
    }

    /// 改造前三个入口里的调用次序与覆盖面原样保留。
    #[test]
    fn 来源与改造前一致() {
        assert_eq!(
            kinds(LOCAL, |s| s.kind),
            [
                AgentKind::Claude,
                AgentKind::Codex,
                AgentKind::Grok,
                AgentKind::Pi,
                AgentKind::Omp,
                AgentKind::Agy
            ]
        );
        assert_eq!(
            kinds(WSL, |s| s.kind),
            [AgentKind::Claude, AgentKind::Codex, AgentKind::Agy]
        );
        assert_eq!(
            kinds(LINEAGE, |s| s.kind),
            [AgentKind::Claude, AgentKind::Codex]
        );
    }

    fn session(kind: AgentKind) -> AiSession {
        AiSession {
            id: format!("{}-1", kind.key()),
            session_type: kind.key().to_string(),
            title: String::new(),
            timestamp: String::new(),
            model: None,
            wsl_distro: None,
            ssh_connection_id: None,
            project_path: None,
        }
    }

    fn edge(kind: AgentKind) -> LineageEdge {
        LineageEdge {
            agent: kind.key().to_string(),
            session_id: "child".into(),
            parent_session_id: "parent".into(),
            fork_point_uuid: None,
            branch_title: None,
        }
    }

    // 假表:codex 那一行一调就 panic,停用 codex 后整张表照常跑完 = 真没调
    fn claude_local(_: &str) -> Vec<AiSession> {
        vec![session(AgentKind::Claude)]
    }
    fn codex_local(_: &str) -> Vec<AiSession> {
        panic!("停用的 codex 不该被扫")
    }
    fn claude_wsl(_: &Path, _: &str, _: &str) -> Vec<AiSession> {
        vec![session(AgentKind::Claude)]
    }
    fn codex_wsl(_: &Path, _: &str, _: &str) -> Vec<AiSession> {
        panic!("停用的 codex 不该被扫")
    }
    fn claude_lineage(_: &str) -> Vec<LineageEdge> {
        vec![edge(AgentKind::Claude)]
    }
    fn codex_lineage(_: &str) -> Vec<LineageEdge> {
        panic!("停用的 codex 不该被扫")
    }

    const FAKE_LOCAL: &[LocalSource] = &[
        LocalSource {
            kind: AgentKind::Claude,
            list: claude_local,
        },
        LocalSource {
            kind: AgentKind::Codex,
            list: codex_local,
        },
    ];
    const FAKE_WSL: &[WslSource] = &[
        WslSource {
            kind: AgentKind::Claude,
            list: claude_wsl,
        },
        WslSource {
            kind: AgentKind::Codex,
            list: codex_wsl,
        },
    ];
    const FAKE_LINEAGE: &[LineageSource] = &[
        LineageSource {
            kind: AgentKind::Claude,
            scan: claude_lineage,
        },
        LineageSource {
            kind: AgentKind::Codex,
            scan: codex_lineage,
        },
    ];

    /// 停用的那家**不调**它的扫描函数(不是调完再丢结果),其余照常。
    #[test]
    fn 停用的来源不调() {
        let scope = ScanScope::without([AgentKind::Codex]);
        let local = list_local_in(FAKE_LOCAL, "/p", scope);
        assert_eq!(
            local
                .iter()
                .map(|s| s.session_type.as_str())
                .collect::<Vec<_>>(),
            ["claude"]
        );
        let wsl = list_wsl_in(FAKE_WSL, Path::new("/home/u"), "/p", "Ubuntu", scope);
        assert_eq!(wsl.len(), 1);
        let edges = scan_lineage_in(FAKE_LINEAGE, "/p", scope);
        assert_eq!(
            edges.iter().map(|e| e.agent.as_str()).collect::<Vec<_>>(),
            ["claude"]
        );
    }

    /// 全部停用 = 一家都不扫。
    #[test]
    fn 全部停用时一个来源都不调() {
        let none = ScanScope::without(AgentKind::ALL);
        assert!(list_local_in(FAKE_LOCAL, "/p", none).is_empty());
        assert!(list_wsl_in(FAKE_WSL, Path::new("/h"), "/p", "Ubuntu", none).is_empty());
        assert!(scan_lineage_in(FAKE_LINEAGE, "/p", none).is_empty());
        // 真表同样:全部停用时不碰任何会话目录
        assert!(list_local("/no/such/project", none).is_empty());
        assert!(list_wsl(Path::new("/no/such/home"), "/p", "Ubuntu", none).is_empty());
        assert!(scan_lineage("/no/such/project", none).is_empty());
    }

    /// 全扫时假表里两家都调(反证上一条的 panic 守卫确实接在路上)。
    #[test]
    #[should_panic(expected = "停用的 codex 不该被扫")]
    fn 全扫时两家都调() {
        let _ = list_local_in(FAKE_LOCAL, "/p", ScanScope::ALL);
    }
}
