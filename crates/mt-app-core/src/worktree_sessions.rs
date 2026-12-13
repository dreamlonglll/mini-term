//! 会话面板的「项目 + 它的 git worktree 子项目」合并查询(纯逻辑)。
//!
//! git worktree 设为项目后是挂在主项目下的子项目(`ProjectConfig::parent_project_id`)。
//! 各家 AI CLI 的会话记录按启动目录归档(Claude 按 cwd 编码分桶、Codex / pi / OMP / Grok
//! 认 cwd 全等),在 worktree 里跑的会话按主项目根是列不出来的。会话面板于是对
//! `[项目自己] + 它的全部本机 worktree 后代` 各查一遍本机会话列表,再在这里合成一张表:
//!
//! ```text
//! session_query_paths(projects, 活动项目) → [项目根, worktree 1, worktree 2 …]
//!                         ↓ 面板在后台逐路径 mt_ai::sessions::get_ai_sessions
//! merge_session_lists([(路径, 会话表) …], 上限) → 去重 + 填查询路径 + 时间降序 + 截断
//! ```
//!
//! 规则对任何项目都一样:活动项目本身是 worktree 时,查的是它自己 + 它自己的后代。
//! SSH 远程后代不在本机查(远程会话走 `mt_remote`,面板只按活动项目自己的路径查)。

use std::collections::HashMap;

use mt_ai::sessions::AiSession;
use mt_config::ProjectConfig;
use mt_core::path_key::windows_eq_key;

/// 会话面板要查的一个本机路径。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionQueryPath {
    /// 查询用的项目路径(原样取自配置)。
    pub path: String,
    /// `None` = 活动项目自己;`Some(名字)` = 挂在它下面的 worktree 子项目(行尾标记用)。
    pub worktree: Option<String>,
}

/// 活动项目的会话查询路径:项目自己在前,随后是它的本机 worktree 后代(深度优先,
/// 保持 `projects` 原序;祖先总排在后代前面)。
///
/// - 项目不存在 → 空表;
/// - 项目自己是 SSH 远程项目 → 只有它自己(远程来源整个走另一条路);
/// - 后代里的 SSH 远程项目跳过;与已收路径相同(Windows 语义比较)的后代跳过。
pub fn session_query_paths(projects: &[ProjectConfig], project_id: &str) -> Vec<SessionQueryPath> {
    let Some(project) = projects.iter().find(|p| p.id == project_id) else {
        return Vec::new();
    };
    let mut out = vec![SessionQueryPath {
        path: project.path.clone(),
        worktree: None,
    }];
    if project.ssh_connection_id.is_some() {
        return out;
    }
    let mut seen = vec![windows_eq_key(&project.path)];
    for id in crate::project_tree::worktree_descendants(projects, project_id) {
        let Some(child) = projects.iter().find(|p| p.id == id) else {
            continue;
        };
        if child.ssh_connection_id.is_some() || child.path.trim().is_empty() {
            continue;
        }
        let key = windows_eq_key(&child.path);
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        out.push(SessionQueryPath {
            path: child.path.clone(),
            worktree: Some(child.name.clone()),
        });
    }
    out
}

/// 查询路径里的 worktree 那一项(`source` 是会话行的 [`AiSession::project_path`])。
/// 项目自己 / 对不上任何一项 → `None`(该行不画 worktree 标记)。
pub fn worktree_query_of<'a>(
    paths: &'a [SessionQueryPath],
    source: Option<&str>,
) -> Option<&'a SessionQueryPath> {
    let key = windows_eq_key(source?);
    paths
        .iter()
        .find(|q| q.worktree.is_some() && windows_eq_key(&q.path) == key)
}

/// 会话行来自 worktree 时返回它的查询路径(续接要起在那里);来自 `root` 自己或没带
/// 查询路径时返回 `None`(沿用面板原来的口径)。
pub fn worktree_source<'a>(session: &'a AiSession, root: Option<&str>) -> Option<&'a str> {
    let source = session.project_path.as_deref()?;
    match root {
        Some(root) if windows_eq_key(root) == windows_eq_key(source) => None,
        _ => Some(source),
    }
}

/// 把逐路径查到的会话表合成一张。`lists` 的次序 = [`session_query_paths`] 的次序
/// (项目根在前,祖先在后代前)。
///
/// - 每条会话填上自己的查询路径([`AiSession::project_path`]);
/// - 按 `(session_type, id)` 去重。同一条会话出现在多个路径下(典型:Claude 会话起于
///   项目根、中途进了 `.claude/worktrees/<名>` 这个 worktree —— 文件被搬进 worktree 的桶,
///   项目根的列表靠「Claude worktree 桶」也收了它),**留次序靠后的那条**:worktree 优先于
///   项目根、后代优先于祖先,也就是更具体、文件实际所在的那个目录 —— `claude --resume`
///   只认文件所在的桶;同一路径下重复时留时间戳更新的那条;
/// - 按时间戳降序(ISO 8601 字符串比较,与 `mt_ai` 同口径;稳定排序,并列时项目根的
///   在前),截到 `cap` 条。
pub fn merge_session_lists(lists: Vec<(String, Vec<AiSession>)>, cap: usize) -> Vec<AiSession> {
    // 每条:(查询次序, 会话)
    let mut merged: Vec<(usize, AiSession)> = Vec::new();
    let mut index: HashMap<(String, String), usize> = HashMap::new();
    for (order, (path, sessions)) in lists.into_iter().enumerate() {
        for mut session in sessions {
            session.project_path = Some(path.clone());
            let key = (session.session_type.clone(), session.id.clone());
            match index.get(&key) {
                Some(&at) => {
                    let (kept_order, kept) = &merged[at];
                    if order > *kept_order
                        || (order == *kept_order && session.timestamp > kept.timestamp)
                    {
                        merged[at] = (order, session);
                    }
                }
                None => {
                    index.insert(key, merged.len());
                    merged.push((order, session));
                }
            }
        }
    }
    let mut out: Vec<AiSession> = merged.into_iter().map(|(_, s)| s).collect();
    out.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));
    out.truncate(cap);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(id: &str, path: &str, parent: Option<&str>) -> ProjectConfig {
        ProjectConfig {
            parent_project_id: parent.map(str::to_string),
            ..ProjectConfig::new(id, format!("{id}-name"), path)
        }
    }

    fn session(kind: &str, id: &str, ts: &str) -> AiSession {
        AiSession {
            id: id.to_string(),
            session_type: kind.to_string(),
            title: format!("{kind}:{id}"),
            timestamp: ts.to_string(),
            model: None,
            wsl_distro: None,
            ssh_connection_id: None,
            project_path: None,
        }
    }

    fn paths(qs: &[SessionQueryPath]) -> Vec<(&str, Option<&str>)> {
        qs.iter()
            .map(|q| (q.path.as_str(), q.worktree.as_deref()))
            .collect()
    }

    #[test]
    fn 查询路径是项目自己加本机_worktree_后代() {
        let mut remote = project("r", "/srv/x", Some("p"));
        remote.ssh_connection_id = Some("conn".into());
        let projects = vec![
            project("p", r"D:\Git\x", None),
            project("w1", r"D:\Git\x\.worktrees\a", Some("p")),
            project("other", r"D:\Git\y", None),
            project("w2", r"D:\Git\x-b", Some("p")),
            // 嵌套:w1 下面再挂一个
            project(
                "w1a",
                r"D:\Git\x\.worktrees\a\.claude\worktrees\n",
                Some("w1"),
            ),
            remote,
            // 与项目根同一路径(大小写 / 尾斜杠不同)的后代不重复查
            project("dup", r"d:/git/X/", Some("p")),
            project("other-child", r"D:\Git\y-c", Some("other")),
        ];
        assert_eq!(
            paths(&session_query_paths(&projects, "p")),
            vec![
                (r"D:\Git\x", None),
                (r"D:\Git\x\.worktrees\a", Some("w1-name")),
                (
                    r"D:\Git\x\.worktrees\a\.claude\worktrees\n",
                    Some("w1a-name")
                ),
                (r"D:\Git\x-b", Some("w2-name")),
            ]
        );
        // 规则通用:活动项目本身是 worktree 时,查它自己 + 它自己的后代
        assert_eq!(
            paths(&session_query_paths(&projects, "w1")),
            vec![
                (r"D:\Git\x\.worktrees\a", None),
                (
                    r"D:\Git\x\.worktrees\a\.claude\worktrees\n",
                    Some("w1a-name")
                ),
            ]
        );
        // 没有 worktree 的项目 = 只查自己(与改动前一致)
        assert_eq!(
            paths(&session_query_paths(&projects, "w2")),
            vec![(r"D:\Git\x-b", None)]
        );
        assert!(session_query_paths(&projects, "nope").is_empty());
    }

    #[test]
    fn 远程项目只查自己() {
        let mut root = project("p", "/home/u/x", None);
        root.ssh_connection_id = Some("conn".into());
        let mut child = project("w", "/home/u/x-wt", Some("p"));
        child.ssh_connection_id = Some("conn".into());
        assert_eq!(
            paths(&session_query_paths(&[root, child], "p")),
            vec![("/home/u/x", None)]
        );
    }

    #[test]
    fn 合并去重时留更具体的_worktree_那条并填查询路径() {
        let root = r"D:\Git\x".to_string();
        let wt = r"D:\Git\x\.claude\worktrees\a".to_string();
        let merged = merge_session_lists(
            vec![
                (
                    root.clone(),
                    vec![
                        session("claude", "moved", "2026-12-01T00:00:00Z"),
                        session("codex", "c1", "2026-12-03T00:00:00Z"),
                    ],
                ),
                (
                    wt.clone(),
                    vec![
                        session("claude", "moved", "2026-12-01T00:00:00Z"),
                        session("claude", "native", "2026-12-02T00:00:00Z"),
                        // 同 id 不同 agent 不算重复
                        session("codex", "moved", "2026-11-30T00:00:00Z"),
                    ],
                ),
            ],
            120,
        );
        let got: Vec<(&str, &str, Option<&str>)> = merged
            .iter()
            .map(|s| {
                (
                    s.session_type.as_str(),
                    s.id.as_str(),
                    s.project_path.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                ("codex", "c1", Some(root.as_str())),
                ("claude", "native", Some(wt.as_str())),
                ("claude", "moved", Some(wt.as_str())),
                ("codex", "moved", Some(wt.as_str())),
            ]
        );
    }

    #[test]
    fn 同一路径下重复时留时间戳更新的那条() {
        let merged = merge_session_lists(
            vec![(
                "p".into(),
                vec![
                    session("claude", "s", "2026-12-01T00:00:00Z"),
                    session("claude", "s", "2026-12-05T00:00:00Z"),
                    session("claude", "s", "2026-12-03T00:00:00Z"),
                ],
            )],
            120,
        );
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].timestamp, "2026-12-05T00:00:00Z");
        // 后代路径里的旧副本也压过祖先路径里的新副本:看的是目录,不是时间
        let newer = session("claude", "s", "2026-12-09T00:00:00Z");
        let older = session("claude", "s", "2026-12-01T00:00:00Z");
        let merged = merge_session_lists(
            vec![("p".into(), vec![newer]), ("w".into(), vec![older])],
            120,
        );
        assert_eq!(merged[0].project_path.as_deref(), Some("w"));
    }

    #[test]
    fn 合并后按时间降序截到上限() {
        // 日期 1 / 3 / 5 / 7 / 9 号;worktree 那边同一天晚 12 小时
        let day = |i: usize, hour: &str| format!("2026-12-0{}T{hour}:00:00Z", i * 2 + 1);
        let lists = vec![
            (
                "p".to_string(),
                (0..5)
                    .map(|i| session("claude", &format!("p{i}"), &day(i, "00")))
                    .collect(),
            ),
            (
                "w".to_string(),
                (0..5)
                    .map(|i| session("codex", &format!("w{i}"), &day(i, "12")))
                    .collect(),
            ),
        ];
        let merged = merge_session_lists(lists, 4);
        let ids: Vec<&str> = merged.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["w4", "p4", "w3", "p3"]);
        assert!(merge_session_lists(Vec::new(), 4).is_empty());
    }

    #[test]
    fn worktree_来源与标记按路径语义比较() {
        let qs = vec![
            SessionQueryPath {
                path: r"D:\Git\x".into(),
                worktree: None,
            },
            SessionQueryPath {
                path: r"D:\Git\x\.worktrees\a".into(),
                worktree: Some("a".into()),
            },
        ];
        // 项目自己那一项不算 worktree
        assert!(worktree_query_of(&qs, Some(r"d:/git/x/")).is_none());
        assert_eq!(
            worktree_query_of(&qs, Some("D:/Git/X/.worktrees/A"))
                .and_then(|q| q.worktree.as_deref()),
            Some("a")
        );
        assert!(worktree_query_of(&qs, Some(r"D:\Git\elsewhere")).is_none());
        assert!(worktree_query_of(&qs, None).is_none());

        let mut s = session("claude", "s", "");
        assert_eq!(worktree_source(&s, Some(r"D:\Git\x")), None, "没带查询路径");
        s.project_path = Some(r"D:\Git\x\".into());
        assert_eq!(worktree_source(&s, Some(r"d:/git/x")), None, "就是项目根");
        s.project_path = Some(r"D:\Git\x\.worktrees\a".into());
        assert_eq!(
            worktree_source(&s, Some(r"D:\Git\x")),
            Some(r"D:\Git\x\.worktrees\a")
        );
        assert_eq!(
            worktree_source(&s, None),
            Some(r"D:\Git\x\.worktrees\a"),
            "面板没有项目路径时按会话自己的"
        );
    }
}
