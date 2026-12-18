//! 项目分组树的**纯函数层**。逐条对照 `src/utils/projectTree.ts`。
//!
//! # 为什么单独一个模块
//!
//! 那边 ~420 行、零外部依赖,是整个分组功能里最好测的部分:深度判定、环路防护、
//! 展平顺序全是纯计算。放进 `store.rs` 会被 `Context<AppStore>` 污染成只能在
//! gpui 环境里跑的代码,单测就写不动了。
//!
//! # 与 TS 侧的两处结构性差异
//!
//! 1. **不需要 `deepCloneTree`**。TS 那边所有树操作都就地改,而 zustand 的状态
//!    必须换新对象才触发订阅,于是每个 action 开头都得先深拷贝。Rust 侧直接
//!    `&mut Vec<ProjectTreeItem>` 改 config 本体,`cx.notify()` 单独通知 ——
//!    深拷贝纯属浪费,故意不移植。
//! 2. **`getDepth` 用 `Option<usize>` 而不是 `-1`**。语义一致,少一个哨兵值。
//!
//! 磁盘格式(`config.projectTree`)一个字都不改:这里只读写
//! [`mt_config::ProjectTreeItem`],它的 `#[serde(untagged)]` 布局与装机版互读互写。

use std::collections::HashSet;

use mt_config::{AppConfig, ProjectConfig, ProjectGroup, ProjectTreeItem};

/// 分组嵌套上限(含项目那一层)。与 `projectTree.ts:3` 同值。
pub const MAX_DEPTH: usize = 3;

/// before/after 落点 → 插入下标。
///
/// `dragged_idx` 只在被拖项**原本就在同一父级**时才传:先删后插会让它后面的
/// 元素统统前移一格,所以下标要补偿 1(`ProjectList.tsx:592-595` 的那三行)。
pub fn insert_index(target_idx: usize, dragged_idx: Option<usize>, after: bool) -> usize {
    let mut idx = if after { target_idx + 1 } else { target_idx };
    if let Some(dragged_idx) = dragged_idx
        && dragged_idx < idx
    {
        idx -= 1;
    }
    idx
}

// ─── 节点类型判断 ─────────────────────────────────────────────

pub fn item_id(item: &ProjectTreeItem) -> &str {
    match item {
        ProjectTreeItem::ProjectId(id) => id,
        ProjectTreeItem::Group(group) => &group.id,
    }
}

pub fn is_group(item: &ProjectTreeItem) -> bool {
    matches!(item, ProjectTreeItem::Group(_))
}

// ─── 树查询 ───────────────────────────────────────────────────

/// 节点在树中的深度(0 = 顶层)。找不到 = `None`(TS 侧的 `-1`)。
pub fn get_depth(tree: &[ProjectTreeItem], target_id: &str) -> Option<usize> {
    fn walk(items: &[ProjectTreeItem], target: &str, depth: usize) -> Option<usize> {
        for item in items {
            if item_id(item) == target {
                return Some(depth);
            }
            if let ProjectTreeItem::Group(group) = item
                && let Some(found) = walk(&group.children, target, depth + 1)
            {
                return Some(found);
            }
        }
        None
    }
    walk(tree, target_id, 0)
}

/// 子树占用的**额外**深度层数:项目 → 0、空组 → 0、含项目的组 → 1、含子组的组 → 2+。
pub fn get_subtree_max_depth(item: &ProjectTreeItem) -> usize {
    let ProjectTreeItem::Group(group) = item else {
        return 0;
    };
    if group.children.is_empty() {
        return 0;
    }
    group
        .children
        .iter()
        .map(get_subtree_max_depth)
        .max()
        .unwrap_or(0)
        + 1
}

/// `ancestor_id` 是不是 `target_id` 的祖先(拖组进自己的子孙 = 自环,必须挡)。
pub fn is_descendant(tree: &[ProjectTreeItem], ancestor_id: &str, target_id: &str) -> bool {
    let Some(ancestor) = find_group_in_tree(tree, ancestor_id) else {
        return false;
    };
    contains_id(&ancestor.children, target_id)
}

/// 树里(任意深度)有没有这个 id —— 项目与分组都算。
pub fn contains_id(items: &[ProjectTreeItem], id: &str) -> bool {
    items.iter().any(|item| {
        item_id(item) == id
            || match item {
                ProjectTreeItem::Group(group) => contains_id(&group.children, id),
                ProjectTreeItem::ProjectId(_) => false,
            }
    })
}

/// 落进组里(`inside`)合法吗:无自环 且 落地后深度不超 [`MAX_DEPTH`]。
pub fn can_drop(
    tree: &[ProjectTreeItem],
    target_group_id: &str,
    dragged: &ProjectTreeItem,
) -> bool {
    let dragged_id = item_id(dragged);
    if dragged_id == target_group_id {
        return false;
    }
    if is_group(dragged) && is_descendant(tree, dragged_id, target_group_id) {
        return false;
    }
    let Some(target_depth) = get_depth(tree, target_group_id) else {
        return false;
    };
    target_depth + 1 + get_subtree_max_depth(dragged) <= MAX_DEPTH
}

/// 落到目标**旁边**(`before` / `after`)合法吗 —— 项目怎么放都行;拖「组」要挡
/// 两件事:自环与超深。自环 = 目标行落在被拖分组自己的子树里(Inside 落点的
/// [`can_drop`] 有同一道检查):放行的话 [`move_item_in_tree`] 摘下分组后目标
/// 随子树一起消失,失败兜底救得回节点、救不回它「本该在哪」。
pub fn can_drop_at(tree: &[ProjectTreeItem], target_id: &str, dragged: &ProjectTreeItem) -> bool {
    if !is_group(dragged) {
        return true;
    }
    let dragged_id = item_id(dragged);
    if dragged_id == target_id || is_descendant(tree, dragged_id, target_id) {
        return false;
    }
    let Some(parent_id) = find_parent_group_id(tree, target_id) else {
        return get_subtree_max_depth(dragged) <= MAX_DEPTH;
    };
    let Some(parent_depth) = get_depth(tree, &parent_id) else {
        return true;
    };
    parent_depth + 1 + get_subtree_max_depth(dragged) <= MAX_DEPTH
}

/// 节点所在的父组 id。顶层 → `None`,找不到也 → `None`(与 TS 同口径)。
pub fn find_parent_group_id(tree: &[ProjectTreeItem], target_id: &str) -> Option<String> {
    fn walk(
        items: &[ProjectTreeItem],
        target: &str,
        parent: Option<&str>,
    ) -> Option<Option<String>> {
        for item in items {
            if item_id(item) == target {
                return Some(parent.map(str::to_string));
            }
            if let ProjectTreeItem::Group(group) = item
                && let Some(found) = walk(&group.children, target, Some(&group.id))
            {
                return Some(found);
            }
        }
        None
    }
    // 外层 `Option` = 找没找到,内层 = 父组是谁。两层一起压平正是 TS 的返回值。
    walk(tree, target_id, None).flatten()
}

pub fn find_group_in_tree<'a>(
    tree: &'a [ProjectTreeItem],
    group_id: &str,
) -> Option<&'a ProjectGroup> {
    for item in tree {
        if let ProjectTreeItem::Group(group) = item {
            if group.id == group_id {
                return Some(group);
            }
            if let Some(found) = find_group_in_tree(&group.children, group_id) {
                return Some(found);
            }
        }
    }
    None
}

/// [`find_group_in_tree`] 的可变版。TS 侧那个 `updateGroupInTree(tree, id, updater)`
/// 在 Rust 里退化成「拿到 `&mut` 自己改」,少一层闭包。
pub fn find_group_in_tree_mut<'a>(
    tree: &'a mut [ProjectTreeItem],
    group_id: &str,
) -> Option<&'a mut ProjectGroup> {
    for item in tree {
        if let ProjectTreeItem::Group(group) = item {
            if group.id == group_id {
                return Some(group);
            }
            if let Some(found) = find_group_in_tree_mut(&mut group.children, group_id) {
                return Some(found);
            }
        }
    }
    None
}

/// 组内总项目数,**含嵌套子组里的项目**(分组行尾那个 `(3)`)。
pub fn count_projects_in_group(group: &ProjectGroup) -> usize {
    group
        .children
        .iter()
        .map(|child| match child {
            ProjectTreeItem::Group(inner) => count_projects_in_group(inner),
            ProjectTreeItem::ProjectId(_) => 1,
        })
        .sum()
}

/// 树里是否包含任意分组。
pub fn has_any_group(tree: &[ProjectTreeItem]) -> bool {
    tree.iter()
        .any(|item| matches!(item, ProjectTreeItem::Group(_)))
}

/// 树里是否存在至少一个处于展开态的分组（递归检查子组）。
pub fn has_any_expanded_group(tree: &[ProjectTreeItem]) -> bool {
    for item in tree {
        if let ProjectTreeItem::Group(group) = item
            && (!group.collapsed || has_any_expanded_group(&group.children))
        {
            return true;
        }
    }
    false
}

/// 批量设置树中全部分组的折叠态，返回实际发生状态切换的分组 id 列表（外层在前）。
pub fn set_all_groups_collapsed(tree: &mut [ProjectTreeItem], collapsed: bool) -> Vec<String> {
    fn walk(items: &mut [ProjectTreeItem], collapsed: bool, changed: &mut Vec<String>) {
        for item in items {
            if let ProjectTreeItem::Group(group) = item {
                if group.collapsed != collapsed {
                    group.collapsed = collapsed;
                    changed.push(group.id.clone());
                }
                walk(&mut group.children, collapsed, changed);
            }
        }
    }
    let mut changed = Vec::new();
    walk(tree, collapsed, &mut changed);
    changed
}

/// 收集某个分组下的全部存活项目 id（递归包含嵌套子组中的项目，以及它们各自下挂的
/// worktree 后代项目），去重并保持树顺序。给折叠分组聚合状态指示器用。
pub fn group_descendant_project_ids(
    tree: &[ProjectTreeItem],
    projects: &[ProjectConfig],
    group_id: &str,
) -> Vec<String> {
    let Some(group) = find_group_in_tree(tree, group_id) else {
        return Vec::new();
    };
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<String> = Vec::new();

    fn walk(
        items: &[ProjectTreeItem],
        projects: &[ProjectConfig],
        seen: &mut HashSet<String>,
        out: &mut Vec<String>,
    ) {
        for item in items {
            match item {
                ProjectTreeItem::Group(g) => walk(&g.children, projects, seen, out),
                ProjectTreeItem::ProjectId(id) => {
                    if !projects.iter().any(|p| &p.id == id) {
                        continue;
                    }
                    if seen.insert(id.clone()) {
                        out.push(id.clone());
                    }
                    for desc in worktree_descendants(projects, id) {
                        if seen.insert(desc.clone()) {
                            out.push(desc);
                        }
                    }
                }
            }
        }
    }

    walk(&group.children, projects, &mut seen, &mut out);
    out
}

/// 节点在**它自己那一层**里的下标(before/after 落点要拿它算插入位)。
pub fn index_in_parent(
    tree: &[ProjectTreeItem],
    parent_group_id: Option<&str>,
    id: &str,
) -> Option<usize> {
    let siblings = match parent_group_id {
        None => tree,
        Some(gid) => &find_group_in_tree(tree, gid)?.children[..],
    };
    siblings.iter().position(|item| item_id(item) == id)
}

// ─── 树操作(就地改) ──────────────────────────────────────────

/// 摘掉一个节点并把它交出来。找不到 → `None`(调用方据此判「是不是子项目」)。
pub fn remove_from_tree(tree: &mut Vec<ProjectTreeItem>, id: &str) -> Option<ProjectTreeItem> {
    for i in 0..tree.len() {
        if item_id(&tree[i]) == id {
            return Some(tree.remove(i));
        }
        if let ProjectTreeItem::Group(group) = &mut tree[i]
            && let Some(found) = remove_from_tree(&mut group.children, id)
        {
            return Some(found);
        }
    }
    None
}

/// 插到指定组里(`None` = 根层)。`index` 缺省 = 追加到末尾,越界自动收到末尾。
/// 返回值 = 目标组找到没有。
pub fn insert_into_tree(
    tree: &mut Vec<ProjectTreeItem>,
    target_group_id: Option<&str>,
    item: ProjectTreeItem,
    index: Option<usize>,
) -> bool {
    let Some(group_id) = target_group_id else {
        let idx = index.unwrap_or(usize::MAX).min(tree.len());
        tree.insert(idx, item);
        return true;
    };
    match find_group_in_tree_mut(tree, group_id) {
        Some(group) => {
            let idx = index.unwrap_or(usize::MAX).min(group.children.len());
            group.children.insert(idx, item);
            true
        }
        None => false,
    }
}

/// 删组:**组员(含子组)原位晋升到父级**,一个都不删。
pub fn remove_group_and_promote_children(tree: &mut Vec<ProjectTreeItem>, group_id: &str) -> bool {
    for i in 0..tree.len() {
        if let ProjectTreeItem::Group(group) = &tree[i] {
            if group.id == group_id {
                let ProjectTreeItem::Group(group) = tree.remove(i) else {
                    unreachable!("刚判过是分组");
                };
                for (offset, child) in group.children.into_iter().enumerate() {
                    tree.insert(i + offset, child);
                }
                return true;
            }
        } else {
            continue;
        }
        let ProjectTreeItem::Group(group) = &mut tree[i] else {
            unreachable!("刚判过是分组");
        };
        if remove_group_and_promote_children(&mut group.children, group_id) {
            return true;
        }
    }
    false
}

/// `AppStore::move_item` 的树侧全部语义:把节点(项目或分组)移到
/// `target_group_id` 里的 `index` 位置。`None` 目标 = 根层;`index` 缺省 = 末尾。
/// 返回值 = 这次有没有真的动过树(或 `projects`)。
///
/// 三条边界:
/// - **自环先验**:目标组是被移动节点自己或其子孙时直接拒绝、原树不动。
///   必须在摘之前判 —— 摘下分组后目标随子树一起消失,只剩失败兜底可走,
///   而兜底只保得住节点、保不住位置。
/// - **树里找不到**(对照 `store.ts:1296-1313`):worktree 子项目(按设计不在
///   树里,位置由父项目派生)与树外孤儿项目([`get_ordered_tree`] 的收尾兜底
///   把它顶在根层显示的那种)都以裸 id 入树 —— 前者语义是「脱离父项目」,
///   后者是给已损坏的树一次自愈机会:孤儿看得见却移不动才是死路。
///   `projects` 里也没有这个 id → 什么都不做。
/// - **目标组找不到**(分组被并发删掉):退回根层末尾,且放回的必须是摘下来的
///   **原节点** —— 按 id 合成 `ProjectId` 的话,摘下来的是分组时组名与组员
///   就地蒸发,只留一个指向不存在项目的幽灵 id。
pub fn move_item_in_tree(
    tree: &mut Vec<ProjectTreeItem>,
    projects: &mut [ProjectConfig],
    item_id: &str,
    target_group_id: Option<&str>,
    index: Option<usize>,
) -> bool {
    if let Some(gid) = target_group_id
        && (gid == item_id || is_descendant(tree, item_id, gid))
    {
        return false;
    }
    let removed = match remove_from_tree(tree, item_id) {
        Some(item) => item,
        None => {
            let Some(project) = projects.iter_mut().find(|p| p.id == item_id) else {
                return false;
            };
            project.parent_project_id = None;
            ProjectTreeItem::ProjectId(item_id.to_string())
        }
    };
    let backup = removed.clone();
    if !insert_into_tree(tree, target_group_id, removed, index) {
        insert_into_tree(tree, None, backup, None);
    }
    true
}

// ─── 渲染展平 ─────────────────────────────────────────────────

/// 展平后的一行。TS 侧的 `OrderedItem` 直接携带 `ProjectConfig` / `ProjectGroup`
/// 引用,Rust 里那会把 `&AppConfig` 的生命周期钉进渲染闭包 —— 只带 id 与
/// 渲染必需的几个字段,项目本体由调用方按 id 取。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrderedItem {
    Project {
        id: String,
        depth: usize,
        parent_group_id: Option<String>,
        /// worktree 子项目(`parentProjectId` 有值),它不在树里、位置是派生的。
        is_child: bool,
    },
    Group {
        id: String,
        name: String,
        collapsed: bool,
        /// 递归含子组的项目数(行尾括号里那个数)。
        count: usize,
        depth: usize,
        parent_group_id: Option<String>,
    },
}

impl OrderedItem {
    /// 只给单测用:生产侧一律 `match` 出变体自己那几个字段。
    #[cfg(test)]
    fn id(&self) -> &str {
        match self {
            OrderedItem::Project { id, .. } | OrderedItem::Group { id, .. } => id,
        }
    }
}

/// 递归展平树为带 depth / parentGroupId 的有序列表。对照 `projectTree.ts:221-282`。
///
/// 三条不显然的规则,逐条抄自那边的注释:
/// - **折叠组不递归 children**(但它们仍算「在树里」,见下一条);
/// - worktree 子项目紧随父项目之后、depth + 1 注入,`pushed` 兼做环路保护;
/// - 收尾兜底判据必须是「在不在完整树里」而**不是**「有没有被 push 过」——
///   折叠组里的项目一个都没 push,拿 `pushed` 判会让它们统统跑到列表底部去。
pub fn get_ordered_tree(config: &AppConfig) -> Vec<OrderedItem> {
    get_ordered_tree_with_open_groups(config, &HashSet::new())
}

/// 同 [`get_ordered_tree`]，但把 `force_open_groups` 里的折叠分组临时视作展开
/// （分组自身的 `OrderedItem::Group.collapsed` 仍保留真实值，供分组收起动画画最后一程）。
pub fn get_ordered_tree_with_open_groups(
    config: &AppConfig,
    force_open_groups: &HashSet<String>,
) -> Vec<OrderedItem> {
    let mut result: Vec<OrderedItem> = Vec::new();
    let mut pushed: Vec<String> = Vec::new();

    // parentProjectId → 子项目 id 列表(保持 config.projects 的原序)
    let children_by_parent: Vec<(String, Vec<String>)> = {
        let mut map: Vec<(String, Vec<String>)> = Vec::new();
        for p in &config.projects {
            let Some(parent) = p.parent_project_id.as_ref() else {
                continue;
            };
            match map.iter_mut().find(|(k, _)| k == parent) {
                Some((_, list)) => list.push(p.id.clone()),
                None => map.push((parent.clone(), vec![p.id.clone()])),
            }
        }
        map
    };

    fn push_project(
        id: &str,
        depth: usize,
        parent_group_id: Option<&str>,
        is_child: bool,
        children_by_parent: &[(String, Vec<String>)],
        pushed: &mut Vec<String>,
        result: &mut Vec<OrderedItem>,
    ) {
        if pushed.iter().any(|p| p == id) {
            return;
        }
        pushed.push(id.to_string());
        result.push(OrderedItem::Project {
            id: id.to_string(),
            depth,
            parent_group_id: parent_group_id.map(str::to_string),
            is_child,
        });
        let Some((_, children)) = children_by_parent.iter().find(|(k, _)| k == id) else {
            return;
        };
        for child in children {
            push_project(
                child,
                depth + 1,
                parent_group_id,
                true,
                children_by_parent,
                pushed,
                result,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn walk(
        items: &[ProjectTreeItem],
        depth: usize,
        parent_group_id: Option<&str>,
        config: &AppConfig,
        force_open_groups: &HashSet<String>,
        children_by_parent: &[(String, Vec<String>)],
        pushed: &mut Vec<String>,
        result: &mut Vec<OrderedItem>,
    ) {
        for item in items {
            match item {
                ProjectTreeItem::Group(group) => {
                    result.push(OrderedItem::Group {
                        id: group.id.clone(),
                        name: group.name.clone(),
                        collapsed: group.collapsed,
                        count: count_projects_in_group(group),
                        depth,
                        parent_group_id: parent_group_id.map(str::to_string),
                    });
                    if !group.collapsed || force_open_groups.contains(&group.id) {
                        walk(
                            &group.children,
                            depth + 1,
                            Some(&group.id),
                            config,
                            force_open_groups,
                            children_by_parent,
                            pushed,
                            result,
                        );
                    }
                }
                ProjectTreeItem::ProjectId(id) => {
                    if config.projects.iter().any(|p| &p.id == id) {
                        push_project(
                            id,
                            depth,
                            parent_group_id,
                            false,
                            children_by_parent,
                            pushed,
                            result,
                        );
                    }
                }
            }
        }
    }

    let empty: Vec<ProjectTreeItem> = Vec::new();
    let tree = config.project_tree.as_ref().unwrap_or(&empty);
    walk(
        tree,
        0,
        None,
        config,
        force_open_groups,
        &children_by_parent,
        &mut pushed,
        &mut result,
    );

    // 收尾兜底:既不在树里、父项目也不存在的项目追加到顶层,保证不凭空消失。
    let mut in_tree: Vec<String> = Vec::new();
    fn collect_ids(items: &[ProjectTreeItem], out: &mut Vec<String>) {
        for item in items {
            match item {
                ProjectTreeItem::Group(group) => collect_ids(&group.children, out),
                ProjectTreeItem::ProjectId(id) => out.push(id.clone()),
            }
        }
    }
    collect_ids(tree, &mut in_tree);

    for p in &config.projects {
        if pushed.iter().any(|id| id == &p.id) {
            continue;
        }
        if in_tree.iter().any(|id| id == &p.id) {
            continue; // 折叠组里的项目:在树中,只是视图上隐藏
        }
        if let Some(parent) = p.parent_project_id.as_ref()
            && config.projects.iter().any(|q| &q.id == parent)
        {
            continue;
        }
        push_project(
            &p.id,
            0,
            None,
            false,
            &children_by_parent,
            &mut pushed,
            &mut result,
        );
    }

    result
}

// ─── 揭示 ─────────────────────────────────────────────────────

/// 要让某个项目的行出现在侧栏里,得先展开哪些**折叠着的**分组(外层在前)。
///
/// 位置口径与 [`get_ordered_tree`] 同一套:
/// - 在树里 → 它的祖先分组链;
/// - worktree 子项目不在树里、紧随父项目渲染 → 沿 `parentProjectId` 往上找到
///   在树里的那一代,取那一代的祖先链(`seen` 兼做环路保护,与展平里 `pushed`
///   同一个用途);
/// - 根层 / 树外孤儿(收尾兜底顶在根层)/ 查无此项 → 空,什么都不用展开。
///
/// 只交出 `collapsed` 的那几层 —— 本来就展开着的组不碰,省得白写一次盘。
pub fn collapsed_ancestors(config: &AppConfig, project_id: &str) -> Vec<String> {
    /// 树里找项目节点,沿途经过的分组压进 `path`(找到时 `path` 就是祖先链)。
    fn chain<'a>(
        items: &'a [ProjectTreeItem],
        target: &str,
        path: &mut Vec<&'a ProjectGroup>,
    ) -> bool {
        for item in items {
            match item {
                ProjectTreeItem::ProjectId(id) => {
                    if id == target {
                        return true;
                    }
                }
                ProjectTreeItem::Group(group) => {
                    path.push(group);
                    if chain(&group.children, target, path) {
                        return true;
                    }
                    path.pop();
                }
            }
        }
        false
    }

    let empty: Vec<ProjectTreeItem> = Vec::new();
    let tree = config.project_tree.as_ref().unwrap_or(&empty);
    let mut current = project_id;
    let mut seen: Vec<&str> = Vec::new();
    loop {
        let mut path: Vec<&ProjectGroup> = Vec::new();
        if chain(tree, current, &mut path) {
            return path
                .into_iter()
                .filter(|g| g.collapsed)
                .map(|g| g.id.clone())
                .collect();
        }
        // 不在树里:worktree 子项目跟着父项目走;父项目不存在 = 孤儿,顶在根层
        seen.push(current);
        let parent = config
            .projects
            .iter()
            .find(|p| p.id == current)
            .and_then(|p| p.parent_project_id.as_deref());
        match parent {
            Some(parent)
                if !seen.contains(&parent) && config.projects.iter().any(|p| p.id == parent) =>
            {
                current = parent;
            }
            _ => return Vec::new(),
        }
    }
}

// ─── Worktree 项目簇：后代查询、折叠过滤与树轨拓扑 ──────────

/// 某项目沿 `parent_project_id` 往上的全部存活祖先项目 id（父在前、祖父在后，带环路保护）。
/// 父项目不在 `projects` 里的孤儿返回空。
pub fn worktree_ancestors(projects: &[ProjectConfig], project_id: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen: Vec<&str> = vec![project_id];
    let mut current = project_id;
    while let Some(parent) = projects
        .iter()
        .find(|p| p.id == current)
        .and_then(|p| p.parent_project_id.as_deref())
    {
        if seen.contains(&parent) || !projects.iter().any(|p| p.id == parent) {
            break;
        }
        out.push(parent.to_string());
        seen.push(parent);
        current = parent;
    }
    out
}

/// 某项目下挂的全部 worktree 后代项目 id（深度优先，保持 `projects` 原序，带环路保护）。
pub fn worktree_descendants(projects: &[ProjectConfig], parent_id: &str) -> Vec<String> {
    fn walk(
        projects: &[ProjectConfig],
        parent: &str,
        seen: &mut Vec<String>,
        out: &mut Vec<String>,
    ) {
        for p in projects {
            if p.parent_project_id.as_deref() == Some(parent) && !seen.iter().any(|id| id == &p.id)
            {
                seen.push(p.id.clone());
                out.push(p.id.clone());
                walk(projects, &p.id, seen, out);
            }
        }
    }
    let mut seen = vec![parent_id.to_string()];
    let mut out = Vec::new();
    walk(projects, parent_id, &mut seen, &mut out);
    out
}

/// pane 的属主项目 `owner_id` 里，此刻工作目录 `cwd` 落进了同一 worktree 簇里的哪个**别的**
/// 项目（簇 = 最顶层祖先 + 它的全部 worktree 后代）。
///
/// - 按整段比、取**最长匹配**：Claude Code 把 worktree 建在 `<项目根>/.claude/worktrees/<名>`，
///   就在主项目目录里面，不取最长会把它误判成主项目；
/// - 最长匹配就是属主自己（cwd 在属主目录或其子目录里、没进任何更深的 worktree）→ `None`；
/// - 只认本地项目（SSH 远程项目的路径是 POSIX 远端路径，与本机 cwd 不可比）。
pub fn worktree_project_containing(
    projects: &[ProjectConfig],
    owner_id: &str,
    cwd: &str,
) -> Option<String> {
    cluster_project_at(projects, owner_id, cwd).filter(|id| id != owner_id)
}

/// `project_id` 所在的 worktree 簇：最顶层祖先 + 它的全部 worktree 后代（祖先在前、后代按
/// [`worktree_descendants`] 的顺序），只含本地项目（SSH 远程项目的路径不是本机路径）。
pub fn local_worktree_cluster(projects: &[ProjectConfig], project_id: &str) -> Vec<String> {
    if !projects.iter().any(|p| p.id == project_id) {
        return Vec::new();
    }
    let root = worktree_ancestors(projects, project_id)
        .pop()
        .unwrap_or_else(|| project_id.to_string());
    let mut cluster = vec![root.clone()];
    cluster.extend(worktree_descendants(projects, &root));
    cluster.retain(|id| {
        projects
            .iter()
            .find(|p| &p.id == id)
            .is_some_and(|p| p.ssh_connection_id.is_none() && !p.path.trim().is_empty())
    });
    cluster
}

/// `cwd` 落在 `project_id` 所在 worktree 簇里的哪个项目（整段比、取最长匹配，可以是它自己）。
/// 本项目是远程项目、`cwd` 为空或不在簇内任何项目里 → `None`。
pub fn cluster_project_at(
    projects: &[ProjectConfig],
    project_id: &str,
    cwd: &str,
) -> Option<String> {
    use crate::workbench::paths::{PathSemantics, is_within};

    let owner = projects.iter().find(|p| p.id == project_id)?;
    if owner.ssh_connection_id.is_some() || cwd.trim().is_empty() {
        return None;
    }
    let sem = PathSemantics::for_document(false);
    let cwd_path = std::path::Path::new(cwd);
    let trimmed_len = |path: &str| path.trim_end_matches(['/', '\\']).len();
    local_worktree_cluster(projects, project_id)
        .iter()
        .filter_map(|id| projects.iter().find(|p| &p.id == id))
        .filter(|p| is_within(cwd_path, std::path::Path::new(&p.path), sem))
        .max_by_key(|p| trimmed_len(&p.path))
        .map(|p| p.id.clone())
}

/// 在 [`get_ordered_tree`] 展平结果基础上，裁掉落在已折叠父项目（`collapsed_worktrees`）
/// 之下的 worktree 后代行。父项目与分组行本身原样保留。
pub fn filter_collapsed_worktrees(
    ordered: Vec<OrderedItem>,
    projects: &[ProjectConfig],
    collapsed_worktrees: &HashSet<String>,
) -> Vec<OrderedItem> {
    if collapsed_worktrees.is_empty() {
        return ordered;
    }
    ordered
        .into_iter()
        .filter(|item| match item {
            OrderedItem::Group { .. } => true,
            OrderedItem::Project {
                id, is_child: true, ..
            } => !worktree_ancestors(projects, id)
                .iter()
                .any(|anc| collapsed_worktrees.contains(anc)),
            OrderedItem::Project { .. } => true,
        })
        .collect()
}

/// 一行项目在 worktree 视觉簇里的角色。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectClusterRole {
    /// 普通独立项目（无 worktree 子项，自身也不是子项）。
    Standalone,
    /// 挂有 worktree 但当前折叠收起的父项目。
    CollapsedParent { child_count: usize },
    /// 挂有 worktree 且当前展开的父项目（微容器头部）。
    ExpandedParent { child_count: usize },
    /// 展开微容器里的 worktree 子项目。
    Child {
        /// 所属簇头（最顶层父项目）的 id。
        root_parent_id: String,
        /// 所属簇头的缩进层级（用于把树轨对齐到父项目领位图标中心）。
        root_depth: usize,
        /// 相对簇头的嵌套层数（直接子项 = 1，孙项 = 2…）。
        rel_depth: usize,
        /// 这一层上是不是最后一个兄弟（决定画 `╰─` 还是 `├─`）。
        is_last_sibling: bool,
        /// 是不是整个微容器的最后一行（决定闭合底边框与底部圆角）。
        is_last_in_cluster: bool,
        /// 多层嵌套时，哪些祖先层在下方还有兄弟需要延续竖线（长度 = `rel_depth - 1`）。
        ancestor_continues: Vec<bool>,
    },
}

/// 为当前可见展平表计算每行的 worktree 视觉簇角色（与 `ordered` 等长，分组行对应 `None`）。
pub fn compute_cluster_roles(
    ordered: &[OrderedItem],
    projects: &[ProjectConfig],
    collapsed_worktrees: &HashSet<String>,
) -> Vec<Option<ProjectClusterRole>> {
    let mut roles: Vec<Option<ProjectClusterRole>> = Vec::with_capacity(ordered.len());
    // 当前正在展开的簇头 `(root_parent_id, root_depth)`。
    let mut current_root: Option<(String, usize)> = None;

    for (i, item) in ordered.iter().enumerate() {
        match item {
            OrderedItem::Group { .. } => {
                current_root = None;
                roles.push(None);
            }
            OrderedItem::Project {
                id,
                depth,
                is_child: false,
                ..
            } => {
                let child_count = worktree_descendants(projects, id).len();
                if child_count == 0 {
                    current_root = None;
                    roles.push(Some(ProjectClusterRole::Standalone));
                } else if collapsed_worktrees.contains(id) {
                    current_root = None;
                    roles.push(Some(ProjectClusterRole::CollapsedParent { child_count }));
                } else {
                    let has_visible_child = matches!(
                        ordered.get(i + 1),
                        Some(OrderedItem::Project { is_child: true, .. })
                    );
                    if has_visible_child {
                        current_root = Some((id.clone(), *depth));
                        roles.push(Some(ProjectClusterRole::ExpandedParent { child_count }));
                    } else {
                        current_root = None;
                        roles.push(Some(ProjectClusterRole::CollapsedParent { child_count }));
                    }
                }
            }
            OrderedItem::Project {
                depth,
                is_child: true,
                ..
            } => {
                let Some((root_id, root_depth)) = current_root.as_ref() else {
                    roles.push(Some(ProjectClusterRole::Standalone));
                    continue;
                };
                let rel_depth = depth.saturating_sub(*root_depth).max(1);
                let is_last_in_cluster = !matches!(
                    ordered.get(i + 1),
                    Some(OrderedItem::Project { is_child: true, .. })
                );
                let has_next_at_depth = |target_depth: usize| -> bool {
                    for next in &ordered[i + 1..] {
                        match next {
                            OrderedItem::Project {
                                depth: nd,
                                is_child: true,
                                ..
                            } => {
                                if *nd == target_depth {
                                    return true;
                                }
                                if *nd < target_depth {
                                    return false;
                                }
                            }
                            _ => return false,
                        }
                    }
                    false
                };
                let is_last_sibling = !has_next_at_depth(*depth);
                let ancestor_continues =
                    ((root_depth + 1)..*depth).map(has_next_at_depth).collect();
                roles.push(Some(ProjectClusterRole::Child {
                    root_parent_id: root_id.clone(),
                    root_depth: *root_depth,
                    rel_depth,
                    is_last_sibling,
                    is_last_in_cluster,
                    ancestor_continues,
                }));
            }
        }
    }

    roles
}

/// 展平表里某个项目名下**实际带着**几行 worktree 子项（含多层嵌套）。
///
/// 剪枝视图（「隐藏非工作的项目」）下挂着的 worktree 可能被滤掉一部分甚至全部，折叠胶囊的
/// 计数与「有没有东西可折」得按这个数来，不能按配置里的后代总数。传进来的表必须是**还没**经
/// [`filter_collapsed_worktrees`] 裁过的那一份，否则折着的簇恒为 0。
pub fn worktree_rows_under(ordered: &[OrderedItem], project_id: &str) -> usize {
    let Some((at, own_depth)) = ordered.iter().enumerate().find_map(|(i, item)| match item {
        OrderedItem::Project { id, depth, .. } if id == project_id => Some((i, *depth)),
        _ => None,
    }) else {
        return 0;
    };
    ordered[at + 1..]
        .iter()
        .take_while(|item| {
            matches!(item, OrderedItem::Project { depth, is_child: true, .. } if *depth > own_depth)
        })
        .count()
}

// ─── 过滤展平（行内筛选 / 隐藏非工作的项目） ────────────

/// [`filter_ordered_tree`] 怎么对待分组的折叠态（两种都不改写配置里的 `collapsed`）。
#[derive(Debug, Clone, Copy)]
pub enum FilterFolds<'a> {
    /// 全展开视角：折叠分组里的命中项也铺出来，保留的分组行 `collapsed` 恒为 `false`。
    /// 行内筛选用 —— 它是临时的，命中项必须一眼看得见。
    ExpandAll,
    /// 认真实折叠态：折着的分组只留组名行（`collapsed` 为真实值，`count` 仍是剪枝后的
    /// 项目数）。「隐藏非工作的项目」用 —— 它是长期开着的浏览视图，折叠得照常能用。
    ///
    /// `force_open` 里的折叠分组临时照样输出子项，供收起动画画最后一程（同
    /// [`get_ordered_tree_with_open_groups`]）。
    Respect { force_open: &'a HashSet<String> },
}

/// 按状态条件与关键词过滤项目树，返回剪枝后的展平列表。
///
/// 语义要点：
/// - 分组折叠态按 `folds` 处理（见 [`FilterFolds`]）；worktree 簇一律铺开，要认折叠由调用方
///   再过一道 [`filter_collapsed_worktrees`]；
/// - `status_ok(project_id)`：项目是否满足状态芯片筛选（如「全部」「AI 活跃」「远程」）；
/// - `text_active` + `project_text_match` / `group_text_match`：
///   - 分组名命中关键词时，该分组下所有满足 `status_ok` 的项目均视为命中；
///   - 父项目命中时，连同旗下满足 `status_ok` 的 worktree 后代一并保留；
///   - 仅 worktree 子项目命中时，保留其祖先父项目作为上下文头，仅挂命中的子项；
/// - 不含任何保留项目的分组整组裁掉；保留的分组行 `count` 为当前过滤结果中该分组保留的
///   项目总数（含子组与保留的 worktree，与折叠与否无关）。
pub fn filter_ordered_tree(
    config: &AppConfig,
    folds: FilterFolds<'_>,
    status_ok: &dyn Fn(&str) -> bool,
    text_active: bool,
    project_text_match: &dyn Fn(&str) -> bool,
    group_text_match: &dyn Fn(&str) -> bool,
) -> Vec<OrderedItem> {
    let children_by_parent: Vec<(String, Vec<String>)> = {
        let mut map: Vec<(String, Vec<String>)> = Vec::new();
        for p in &config.projects {
            let Some(parent) = p.parent_project_id.as_ref() else {
                continue;
            };
            match map.iter_mut().find(|(k, _)| k == parent) {
                Some((_, list)) => list.push(p.id.clone()),
                None => map.push((parent.clone(), vec![p.id.clone()])),
            }
        }
        map
    };

    #[allow(clippy::too_many_arguments)]
    fn filter_project_subtree(
        id: &str,
        depth: usize,
        parent_group_id: Option<&str>,
        is_child: bool,
        inherited_text_hit: bool,
        children_by_parent: &[(String, Vec<String>)],
        status_ok: &dyn Fn(&str) -> bool,
        text_active: bool,
        project_text_match: &dyn Fn(&str) -> bool,
        seen: &mut HashSet<String>,
    ) -> (Vec<OrderedItem>, usize) {
        if !seen.insert(id.to_string()) {
            return (Vec::new(), 0);
        }
        let own_text_hit = !text_active || inherited_text_hit || project_text_match(id);
        let self_matched = status_ok(id) && own_text_hit;
        // 父项目本身已因文本命中（且非仅因状态未命中）→ 子项继承文本命中（仍受 status_ok 约束）
        let child_inherit_text = inherited_text_hit || (self_matched && text_active);

        let mut child_rows = Vec::new();
        let mut child_count = 0usize;
        if let Some((_, children)) = children_by_parent.iter().find(|(k, _)| k == id) {
            for child in children {
                let (rows, cnt) = filter_project_subtree(
                    child,
                    depth + 1,
                    parent_group_id,
                    true,
                    child_inherit_text,
                    children_by_parent,
                    status_ok,
                    text_active,
                    project_text_match,
                    seen,
                );
                child_rows.extend(rows);
                child_count += cnt;
            }
        }

        if !self_matched && child_count == 0 {
            return (Vec::new(), 0);
        }

        let mut out = Vec::with_capacity(1 + child_rows.len());
        out.push(OrderedItem::Project {
            id: id.to_string(),
            depth,
            parent_group_id: parent_group_id.map(str::to_string),
            is_child,
        });
        out.extend(child_rows);
        (out, 1 + child_count)
    }

    #[allow(clippy::too_many_arguments)]
    fn walk(
        items: &[ProjectTreeItem],
        depth: usize,
        parent_group_id: Option<&str>,
        inherited_group_hit: bool,
        config: &AppConfig,
        folds: FilterFolds<'_>,
        children_by_parent: &[(String, Vec<String>)],
        status_ok: &dyn Fn(&str) -> bool,
        text_active: bool,
        project_text_match: &dyn Fn(&str) -> bool,
        group_text_match: &dyn Fn(&str) -> bool,
        seen: &mut HashSet<String>,
    ) -> (Vec<OrderedItem>, usize) {
        let mut out = Vec::new();
        let mut total_projects = 0usize;

        for item in items {
            match item {
                ProjectTreeItem::Group(group) => {
                    let group_hit =
                        inherited_group_hit || (text_active && group_text_match(&group.id));
                    let (child_rows, kept) = walk(
                        &group.children,
                        depth + 1,
                        Some(&group.id),
                        group_hit,
                        config,
                        folds,
                        children_by_parent,
                        status_ok,
                        text_active,
                        project_text_match,
                        group_text_match,
                        seen,
                    );
                    if kept > 0 {
                        let (collapsed, show_children) = match folds {
                            FilterFolds::ExpandAll => (false, true),
                            FilterFolds::Respect { force_open } => (
                                group.collapsed,
                                !group.collapsed || force_open.contains(&group.id),
                            ),
                        };
                        out.push(OrderedItem::Group {
                            id: group.id.clone(),
                            name: group.name.clone(),
                            collapsed,
                            count: kept,
                            depth,
                            parent_group_id: parent_group_id.map(str::to_string),
                        });
                        if show_children {
                            out.extend(child_rows);
                        }
                        total_projects += kept;
                    }
                }
                ProjectTreeItem::ProjectId(id) => {
                    if !config.projects.iter().any(|p| &p.id == id) {
                        continue;
                    }
                    let (rows, kept) = filter_project_subtree(
                        id,
                        depth,
                        parent_group_id,
                        false,
                        inherited_group_hit,
                        children_by_parent,
                        status_ok,
                        text_active,
                        project_text_match,
                        seen,
                    );
                    out.extend(rows);
                    total_projects += kept;
                }
            }
        }
        (out, total_projects)
    }

    let empty: Vec<ProjectTreeItem> = Vec::new();
    let tree = config.project_tree.as_ref().unwrap_or(&empty);
    let mut seen: HashSet<String> = HashSet::new();
    let (mut result, _) = walk(
        tree,
        0,
        None,
        false,
        config,
        folds,
        &children_by_parent,
        status_ok,
        text_active,
        project_text_match,
        group_text_match,
        &mut seen,
    );

    // 与 get_ordered_tree 同口径兜底：不在树中且无存活父项目的顶层孤儿项目
    let mut in_tree: HashSet<String> = HashSet::new();
    fn collect_ids(items: &[ProjectTreeItem], out: &mut HashSet<String>) {
        for item in items {
            match item {
                ProjectTreeItem::Group(g) => collect_ids(&g.children, out),
                ProjectTreeItem::ProjectId(id) => {
                    out.insert(id.clone());
                }
            }
        }
    }
    collect_ids(tree, &mut in_tree);

    for p in &config.projects {
        if seen.contains(&p.id) || in_tree.contains(&p.id) {
            continue;
        }
        if let Some(parent) = p.parent_project_id.as_ref()
            && config.projects.iter().any(|q| &q.id == parent)
        {
            continue;
        }
        let (rows, _) = filter_project_subtree(
            &p.id,
            0,
            None,
            false,
            false,
            &children_by_parent,
            status_ok,
            text_active,
            project_text_match,
            &mut seen,
        );
        result.extend(rows);
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_config::ProjectConfig;

    fn proj(id: &str) -> ProjectTreeItem {
        ProjectTreeItem::ProjectId(id.to_string())
    }

    fn group(id: &str, children: Vec<ProjectTreeItem>) -> ProjectTreeItem {
        ProjectTreeItem::Group(ProjectGroup {
            id: id.to_string(),
            name: format!("组{id}"),
            collapsed: false,
            children,
        })
    }

    /// 把树画成一行文本,方便断言(`ProjectTreeItem` 没有 `PartialEq`,
    /// 而给 mt-config 加 derive 会碰磁盘格式那一层 —— 不动它)。
    fn dump(tree: &[ProjectTreeItem]) -> String {
        tree.iter()
            .map(|item| match item {
                ProjectTreeItem::ProjectId(id) => id.clone(),
                ProjectTreeItem::Group(g) => {
                    format!("{}[{}]", g.id, dump(&g.children))
                }
            })
            .collect::<Vec<_>>()
            .join(",")
    }

    fn project_cfg(id: &str, parent: Option<&str>) -> ProjectConfig {
        ProjectConfig {
            parent_project_id: parent.map(str::to_string),
            ..ProjectConfig::new(id, id, format!("/tmp/{id}"))
        }
    }

    fn config_with(projects: Vec<ProjectConfig>, tree: Option<Vec<ProjectTreeItem>>) -> AppConfig {
        AppConfig {
            projects,
            project_tree: tree,
            ..AppConfig::default()
        }
    }

    // ─── 深度与子树 ───────────────────────────────────────────

    #[test]
    fn 深度按层数从零起算() {
        let tree = vec![
            proj("a"),
            group("g1", vec![proj("b"), group("g2", vec![proj("c")])]),
        ];
        assert_eq!(get_depth(&tree, "a"), Some(0));
        assert_eq!(get_depth(&tree, "g1"), Some(0));
        assert_eq!(get_depth(&tree, "b"), Some(1));
        assert_eq!(get_depth(&tree, "g2"), Some(1));
        assert_eq!(get_depth(&tree, "c"), Some(2));
        assert_eq!(get_depth(&tree, "查无此项"), None);
    }

    /// 项目 0、空组 0、含项目的组 1、含子组的组 2 —— 与 TS 注释逐字一致。
    #[test]
    fn 子树额外深度四档() {
        assert_eq!(get_subtree_max_depth(&proj("a")), 0);
        assert_eq!(get_subtree_max_depth(&group("g", vec![])), 0);
        assert_eq!(get_subtree_max_depth(&group("g", vec![proj("a")])), 1);
        assert_eq!(
            get_subtree_max_depth(&group("g", vec![group("h", vec![proj("a")])])),
            2
        );
    }

    // ─── 环路与深度防护 ───────────────────────────────────────

    #[test]
    fn 组不能落进自己的后代() {
        let tree = vec![group("g1", vec![group("g2", vec![])])];
        let dragged = tree[0].clone();
        assert!(is_descendant(&tree, "g1", "g2"));
        assert!(!can_drop(&tree, "g2", &dragged), "拖 g1 进 g2 = 自环");
        assert!(!can_drop(&tree, "g1", &dragged), "拖进自己也不行");
    }

    #[test]
    fn 落进组内不得超过最大深度() {
        // g1[g2[g3]] 已经用满三层:再往 g3 里放任何东西都超限
        let tree = vec![group("g1", vec![group("g2", vec![group("g3", vec![])])])];
        assert_eq!(get_depth(&tree, "g3"), Some(2));
        // 项目落进 g3 → 深度 3,正好 = MAX_DEPTH,合法
        assert!(can_drop(&tree, "g3", &proj("p")));
        // 空组落进 g3 → 2+1+0 = 3,合法
        assert!(can_drop(&tree, "g3", &group("新", vec![])));
        // 含项目的组落进 g3 → 2+1+1 = 4,超限
        assert!(!can_drop(&tree, "g3", &group("新", vec![proj("p")])));
    }

    #[test]
    fn 落到旁边只对组做深度判定() {
        let tree = vec![group("g1", vec![group("g2", vec![proj("p")])])];
        // 项目怎么放都合法
        assert!(can_drop_at(&tree, "g2", &proj("x")));
        // 「含子组、子组里还有项目」= 额外 2 层
        let 两层 = group("新", vec![group("内", vec![proj("x")])]);
        assert_eq!(get_subtree_max_depth(&两层), 2);
        // 放到 g2 旁边 → 父级 g1 深度 0,0+1+2 = 3,合法
        assert!(can_drop_at(&tree, "g2", &两层));
        // 同样的组放到 p 旁边 → 父级 g2 深度 1,1+1+2 = 4,超限
        assert!(!can_drop_at(&tree, "p", &两层));
        // 顶层旁边:只看子树自身层数,2 <= 3
        assert!(can_drop_at(&tree, "g1", &两层));
    }

    #[test]
    fn 目标不在树里一律拒绝落进去() {
        let tree = vec![proj("a")];
        assert!(!can_drop(&tree, "查无此组", &proj("a")));
    }

    // ─── 增删移 ───────────────────────────────────────────────

    #[test]
    fn 摘节点递归进分组() {
        let mut tree = vec![
            proj("a"),
            group("g1", vec![proj("b"), group("g2", vec![proj("c")])]),
        ];
        let removed = remove_from_tree(&mut tree, "c").expect("c 在 g2 里");
        assert_eq!(item_id(&removed), "c");
        assert_eq!(dump(&tree), "a,g1[b,g2[]]");
        assert!(remove_from_tree(&mut tree, "c").is_none(), "摘过就没了");
    }

    #[test]
    fn 摘掉分组会把子树一起带走() {
        let mut tree = vec![group("g1", vec![proj("a"), proj("b")]), proj("c")];
        let removed = remove_from_tree(&mut tree, "g1").expect("g1 在顶层");
        assert_eq!(get_subtree_max_depth(&removed), 1);
        assert_eq!(dump(&tree), "c");
    }

    #[test]
    fn 插入下标越界收到末尾() {
        let mut tree = vec![proj("a"), proj("b")];
        assert!(insert_into_tree(&mut tree, None, proj("c"), Some(99)));
        assert_eq!(dump(&tree), "a,b,c");
        assert!(insert_into_tree(&mut tree, None, proj("d"), Some(0)));
        assert_eq!(dump(&tree), "d,a,b,c");
        assert!(insert_into_tree(&mut tree, None, proj("e"), None));
        assert_eq!(dump(&tree), "d,a,b,c,e");
    }

    #[test]
    fn 插入找不到目标组时返回假且不改树() {
        let mut tree = vec![proj("a")];
        assert!(!insert_into_tree(
            &mut tree,
            Some("查无此组"),
            proj("b"),
            None
        ));
        assert_eq!(dump(&tree), "a");
    }

    #[test]
    fn 插入递归进嵌套子组() {
        let mut tree = vec![group("g1", vec![group("g2", vec![])])];
        assert!(insert_into_tree(&mut tree, Some("g2"), proj("x"), None));
        assert_eq!(dump(&tree), "g1[g2[x]]");
    }

    /// 删组不删项目:组员**原位**晋升到父级,顺序不变。
    #[test]
    fn 删组组员原位晋升() {
        let mut tree = vec![
            proj("头"),
            group("g1", vec![proj("a"), group("g2", vec![proj("b")])]),
            proj("尾"),
        ];
        assert!(remove_group_and_promote_children(&mut tree, "g1"));
        assert_eq!(dump(&tree), "头,a,g2[b],尾");
    }

    #[test]
    fn 删嵌套子组也走同一条路() {
        let mut tree = vec![group(
            "g1",
            vec![proj("a"), group("g2", vec![proj("b"), proj("c")])],
        )];
        assert!(remove_group_and_promote_children(&mut tree, "g2"));
        assert_eq!(dump(&tree), "g1[a,b,c]");
        assert!(!remove_group_and_promote_children(&mut tree, "查无此组"));
    }

    #[test]
    fn 改名与折叠走可变查找() {
        let mut tree = vec![group("g1", vec![group("g2", vec![])])];
        let g2 = find_group_in_tree_mut(&mut tree, "g2").expect("在");
        g2.name = "新名".into();
        g2.collapsed = true;
        let g2 = find_group_in_tree(&tree, "g2").expect("在");
        assert_eq!(g2.name, "新名");
        assert!(g2.collapsed);
        assert!(find_group_in_tree_mut(&mut tree, "查无此组").is_none());
    }

    // ─── 计数 / 定位 ──────────────────────────────────────────

    #[test]
    fn 组内计数递归含子组() {
        let tree = vec![group(
            "g1",
            vec![proj("a"), group("g2", vec![proj("b"), proj("c")])],
        )];
        let g1 = find_group_in_tree(&tree, "g1").expect("在");
        assert_eq!(count_projects_in_group(g1), 3);
        let g2 = find_group_in_tree(&tree, "g2").expect("在");
        assert_eq!(count_projects_in_group(g2), 2);
    }

    #[test]
    fn 父组定位顶层为空() {
        let tree = vec![
            proj("a"),
            group("g1", vec![proj("b"), group("g2", vec![proj("c")])]),
        ];
        assert_eq!(find_parent_group_id(&tree, "a"), None);
        assert_eq!(find_parent_group_id(&tree, "g1"), None);
        assert_eq!(find_parent_group_id(&tree, "b").as_deref(), Some("g1"));
        assert_eq!(find_parent_group_id(&tree, "g2").as_deref(), Some("g1"));
        assert_eq!(find_parent_group_id(&tree, "c").as_deref(), Some("g2"));
        assert_eq!(find_parent_group_id(&tree, "查无此项"), None);
    }

    #[test]
    fn 同级下标按父组取() {
        let tree = vec![proj("a"), group("g1", vec![proj("b"), proj("c")])];
        assert_eq!(index_in_parent(&tree, None, "a"), Some(0));
        assert_eq!(index_in_parent(&tree, None, "g1"), Some(1));
        assert_eq!(index_in_parent(&tree, Some("g1"), "c"), Some(1));
        assert_eq!(index_in_parent(&tree, Some("g1"), "a"), None);
        assert_eq!(index_in_parent(&tree, Some("查无此组"), "a"), None);
    }

    // ─── 展平 ─────────────────────────────────────────────────

    #[test]
    fn 展平带深度与父组() {
        let config = config_with(
            vec![project_cfg("p1", None), project_cfg("p2", None)],
            Some(vec![proj("p1"), group("g1", vec![proj("p2")])]),
        );
        let ordered = get_ordered_tree(&config);
        assert_eq!(
            ordered,
            vec![
                OrderedItem::Project {
                    id: "p1".into(),
                    depth: 0,
                    parent_group_id: None,
                    is_child: false,
                },
                OrderedItem::Group {
                    id: "g1".into(),
                    name: "组g1".into(),
                    collapsed: false,
                    count: 1,
                    depth: 0,
                    parent_group_id: None,
                },
                OrderedItem::Project {
                    id: "p2".into(),
                    depth: 1,
                    parent_group_id: Some("g1".into()),
                    is_child: false,
                },
            ]
        );
    }

    /// 折叠组不递归 children,但组里的项目**不能**被兜底追加到底部。
    #[test]
    fn 折叠组里的项目不跑到列表底部() {
        let mut tree = vec![group("g1", vec![proj("p1")]), proj("p2")];
        let ProjectTreeItem::Group(g) = &mut tree[0] else {
            unreachable!()
        };
        g.collapsed = true;
        let config = config_with(
            vec![project_cfg("p1", None), project_cfg("p2", None)],
            Some(tree),
        );
        let ordered = get_ordered_tree(&config);
        let ids: Vec<&str> = ordered.iter().map(|item| item.id()).collect();
        assert_eq!(ids, vec!["g1", "p2"], "p1 藏在折叠组里,不该冒到底部");
    }

    /// worktree 子项目紧随父项目、深度 +1,且**不进树**。
    #[test]
    fn 子项目紧随父项目注入() {
        let config = config_with(
            vec![
                project_cfg("p1", None),
                project_cfg("wt", Some("p1")),
                project_cfg("p2", None),
            ],
            Some(vec![proj("p1"), proj("p2")]),
        );
        let ordered = get_ordered_tree(&config);
        assert_eq!(
            ordered.iter().map(|i| i.id()).collect::<Vec<_>>(),
            vec!["p1", "wt", "p2"]
        );
        assert_eq!(
            ordered[1],
            OrderedItem::Project {
                id: "wt".into(),
                depth: 1,
                parent_group_id: None,
                is_child: true,
            }
        );
    }

    /// 组里的父项目:子项目跟着进组,`parentGroupId` 继承父项目那一份。
    #[test]
    fn 组内父项目的子项目继承父组() {
        let config = config_with(
            vec![project_cfg("p1", None), project_cfg("wt", Some("p1"))],
            Some(vec![group("g1", vec![proj("p1")])]),
        );
        let ordered = get_ordered_tree(&config);
        assert_eq!(
            ordered[2],
            OrderedItem::Project {
                id: "wt".into(),
                depth: 2,
                parent_group_id: Some("g1".into()),
                is_child: true,
            }
        );
    }

    /// `parentProjectId` 互指的坏配置不能让展平无限递归。
    #[test]
    fn 父子互指不死循环() {
        let config = config_with(
            vec![project_cfg("a", Some("b")), project_cfg("b", Some("a"))],
            Some(Vec::new()),
        );
        let ordered = get_ordered_tree(&config);
        // 两个都有"存活的父项目",兜底一个都不追加 —— 关键是**跑得完**
        assert!(ordered.len() <= 2);
    }

    /// 父项目丢了的孤儿子项目回到顶层,不凭空消失。
    #[test]
    fn 孤儿子项目兜底回顶层() {
        let config = config_with(
            vec![project_cfg("wt", Some("已删除的父项目"))],
            Some(Vec::new()),
        );
        let ordered = get_ordered_tree(&config);
        assert_eq!(
            ordered,
            vec![OrderedItem::Project {
                id: "wt".into(),
                depth: 0,
                parent_group_id: None,
                is_child: false,
            }]
        );
    }

    /// 树里有、projects 里没有的僵尸 id 直接跳过(不渲染空行)。
    #[test]
    fn 树里的僵尸_id_跳过() {
        let config = config_with(
            vec![project_cfg("p1", None)],
            Some(vec![proj("已删除"), proj("p1")]),
        );
        let ordered = get_ordered_tree(&config);
        let ids: Vec<&str> = ordered.iter().map(|i| i.id()).collect();
        assert_eq!(ids, vec!["p1"]);
    }

    // ─── 揭示 ─────────────────────────────────────────────────

    fn collapsed_group(id: &str, children: Vec<ProjectTreeItem>) -> ProjectTreeItem {
        let ProjectTreeItem::Group(mut g) = group(id, children) else {
            unreachable!()
        };
        g.collapsed = true;
        ProjectTreeItem::Group(g)
    }

    /// 根层项目、本来就展开着的组里的项目:一层都不用动。
    #[test]
    fn 揭示_可见的项目不展开任何组() {
        let config = config_with(
            vec![project_cfg("p1", None), project_cfg("p2", None)],
            Some(vec![proj("p1"), group("g1", vec![proj("p2")])]),
        );
        assert!(collapsed_ancestors(&config, "p1").is_empty());
        assert!(collapsed_ancestors(&config, "p2").is_empty());
    }

    /// 多级嵌套:只交出折叠着的那几层,外层在前;夹在中间的展开组不碰。
    #[test]
    fn 揭示_多级嵌套只交出折叠层且外层在前() {
        let config = config_with(
            vec![project_cfg("p", None), project_cfg("旁", None)],
            Some(vec![collapsed_group(
                "g1",
                vec![
                    proj("旁"),
                    group("g2", vec![collapsed_group("g3", vec![proj("p")])]),
                ],
            )]),
        );
        assert_eq!(collapsed_ancestors(&config, "p"), vec!["g1", "g3"]);
        assert_eq!(collapsed_ancestors(&config, "旁"), vec!["g1"]);
    }

    /// worktree 子项目不在树里,按父项目的位置算;孙辈同理。
    #[test]
    fn 揭示_子项目跟着父项目所在的组() {
        let config = config_with(
            vec![
                project_cfg("父", None),
                project_cfg("子", Some("父")),
                project_cfg("孙", Some("子")),
            ],
            Some(vec![collapsed_group("g1", vec![proj("父")])]),
        );
        assert_eq!(collapsed_ancestors(&config, "子"), vec!["g1"]);
        assert_eq!(collapsed_ancestors(&config, "孙"), vec!["g1"]);
    }

    /// 孤儿(父项目没了,兜底顶在根层)、父子互指、查无此项:都没有组可展开,且跑得完。
    #[test]
    fn 揭示_孤儿与坏配置不展开() {
        let config = config_with(
            vec![
                project_cfg("孤儿", Some("已删除的父项目")),
                project_cfg("a", Some("b")),
                project_cfg("b", Some("a")),
            ],
            Some(vec![collapsed_group("g1", vec![])]),
        );
        assert!(collapsed_ancestors(&config, "孤儿").is_empty());
        assert!(collapsed_ancestors(&config, "a").is_empty());
        assert!(collapsed_ancestors(&config, "查无此项").is_empty());
        // 还没有过分组(`projectTree` 缺省)也一样
        let config = config_with(vec![project_cfg("p", None)], None);
        assert!(collapsed_ancestors(&config, "p").is_empty());
    }

    /// 与展平口径对账:把交出来的组展开之后,目标行确实出现在展平表里。
    #[test]
    fn 揭示_展开之后目标出现在展平表里() {
        let mut config = config_with(
            vec![
                project_cfg("p", None),
                project_cfg("wt", Some("p")),
                project_cfg("外", None),
            ],
            Some(vec![
                proj("外"),
                collapsed_group(
                    "g1",
                    vec![group("g2", vec![collapsed_group("g3", vec![proj("p")])])],
                ),
            ]),
        );
        let visible = |config: &AppConfig, id: &str| {
            get_ordered_tree(config).iter().any(|item| item.id() == id)
        };
        assert!(!visible(&config, "wt"), "前提:目标藏在折叠组里");
        let groups = collapsed_ancestors(&config, "wt");
        let tree = config.project_tree.as_mut().expect("有树");
        for id in &groups {
            find_group_in_tree_mut(tree, id)
                .expect("交出来的是树里的组")
                .collapsed = false;
        }
        assert!(visible(&config, "wt"));
        assert!(visible(&config, "p"));
        assert!(
            collapsed_ancestors(&config, "wt").is_empty(),
            "展开过就不再交出"
        );
    }

    // ─── store 五个 action 的组合语义 ─────────────────────────
    //
    // `AppStore::{create_group,remove_group,rename_group,toggle_group_collapse,
    // move_item}` 是「本模块的函数 + save/notify」两步,拿不到 `Context<AppStore>`
    // 的地方就直接测那一步组合 —— 语义全在这儿,store 那层只是搬运。

    /// `create_group`:新组一律**追加到末尾**,父组找不到就静默丢弃(不改树)。
    #[test]
    fn 建组追加末尾且父组缺失时丢弃() {
        let mut tree = vec![proj("a")];
        assert!(insert_into_tree(&mut tree, None, group("g1", vec![]), None));
        assert_eq!(dump(&tree), "a,g1[]");
        assert!(insert_into_tree(
            &mut tree,
            Some("g1"),
            group("g2", vec![]),
            None
        ));
        assert_eq!(dump(&tree), "a,g1[g2[]]");
        // 父组不存在 → 返回 false,树原样
        assert!(!insert_into_tree(
            &mut tree,
            Some("没这组"),
            group("g3", vec![]),
            None
        ));
        assert_eq!(dump(&tree), "a,g1[g2[]]");
    }

    /// `move_item` 的项目入组:先摘后插,原位置不留残影。
    #[test]
    fn 项目入组() {
        let mut tree = vec![proj("p1"), proj("p2"), group("g1", vec![])];
        let item = remove_from_tree(&mut tree, "p1").expect("p1 在顶层");
        assert!(insert_into_tree(&mut tree, Some("g1"), item, None));
        assert_eq!(dump(&tree), "p2,g1[p1]");
    }

    /// 「移出分组」= `moveItem(id, null)`:插到**根层末尾**。
    #[test]
    fn 项目出组到根层末尾() {
        let mut tree = vec![group("g1", vec![proj("p1")]), proj("p2")];
        let item = remove_from_tree(&mut tree, "p1").expect("p1 在 g1 里");
        assert!(insert_into_tree(&mut tree, None, item, None));
        assert_eq!(dump(&tree), "g1[],p2,p1");
    }

    /// 同级重排:先删后插的位移补偿(`crate::dnd::insert_index`)必须真的补上,
    /// 否则「往下拖一格」会变成原地不动。
    #[test]
    fn 同级重排补偿位移() {
        let mut tree = vec![proj("a"), proj("b"), proj("c")];
        // 把 a 拖到 b 之后
        let target_idx = index_in_parent(&tree, None, "b").expect("b 在");
        let dragged_idx = index_in_parent(&tree, None, "a");
        let idx = insert_index(target_idx, dragged_idx, true);
        let item = remove_from_tree(&mut tree, "a").expect("a 在");
        assert!(insert_into_tree(&mut tree, None, item, Some(idx)));
        assert_eq!(dump(&tree), "b,a,c");
    }

    /// 反向(往上拖)不补偿。
    #[test]
    fn 反向重排不补偿() {
        let mut tree = vec![proj("a"), proj("b"), proj("c")];
        // 把 c 拖到 a 之前
        let target_idx = index_in_parent(&tree, None, "a").expect("a 在");
        let dragged_idx = index_in_parent(&tree, None, "c");
        let idx = insert_index(target_idx, dragged_idx, false);
        let item = remove_from_tree(&mut tree, "c").expect("c 在");
        assert!(insert_into_tree(&mut tree, None, item, Some(idx)));
        assert_eq!(dump(&tree), "c,a,b");
    }

    /// 拖一整个分组进另一个分组:子树跟着走,顺序不乱。
    #[test]
    fn 分组带子树整体入组() {
        let mut tree = vec![
            group("g1", vec![proj("p1"), proj("p2")]),
            group("g2", vec![]),
        ];
        assert!(can_drop(&tree, "g2", &tree[0].clone()));
        let item = remove_from_tree(&mut tree, "g1").expect("g1 在");
        assert!(insert_into_tree(&mut tree, Some("g2"), item, None));
        assert_eq!(dump(&tree), "g2[g1[p1,p2]]");
    }

    /// `can_drop_at` 的自环:组不能落到**自己子树里任何一行**的旁边。
    /// 这里放行过一次真实事故:摘下组后目标随子树消失,整组被兜底降格毁掉。
    #[test]
    fn 组不能落到自己子树成员旁边() {
        let tree = vec![
            group("g1", vec![proj("p1"), group("g2", vec![proj("p2")])]),
            proj("外"),
        ];
        let dragged = tree[0].clone();
        assert!(!can_drop_at(&tree, "p1", &dragged), "直接子项目旁");
        assert!(!can_drop_at(&tree, "g2", &dragged), "子组旁");
        assert!(!can_drop_at(&tree, "p2", &dragged), "孙辈旁");
        assert!(!can_drop_at(&tree, "g1", &dragged), "自己旁边");
        assert!(can_drop_at(&tree, "外", &dragged), "子树之外照常");
    }

    /// `move_item_in_tree` 的自环先验:目标是自己或子孙 → 拒绝且原树一动不动。
    #[test]
    fn 移动目标为自己或子孙时原树不动() {
        let mut tree = vec![group("g1", vec![proj("p1"), group("g2", vec![])])];
        let mut projects = vec![project_cfg("p1", None)];
        assert!(!move_item_in_tree(
            &mut tree,
            &mut projects,
            "g1",
            Some("g1"),
            None
        ));
        assert!(!move_item_in_tree(
            &mut tree,
            &mut projects,
            "g1",
            Some("g2"),
            None
        ));
        assert_eq!(dump(&tree), "g1[p1,g2[]]");
    }

    /// 目标组被并发删掉:整棵**原样**退回根层末尾,组名与组员一个不丢。
    #[test]
    fn 目标组消失时分组原样退回根层() {
        let mut tree = vec![group("g1", vec![proj("p1"), proj("p2")]), proj("外")];
        let mut projects: Vec<ProjectConfig> = Vec::new();
        assert!(move_item_in_tree(
            &mut tree,
            &mut projects,
            "g1",
            Some("查无此组"),
            None
        ));
        assert_eq!(dump(&tree), "外,g1[p1,p2]");
    }

    /// 树外孤儿项目(渲染兜底顶在根层显示的那种)也能移进组 —— 坏数据一次拖动自愈;
    /// 项目表里也没有的 id(如毁组事故残留的幽灵 id)仍然什么都不做。
    #[test]
    fn 树外孤儿项目移动时收编入组() {
        let mut tree = vec![group("g1", vec![])];
        let mut projects = vec![project_cfg("孤儿", None)];
        assert!(move_item_in_tree(
            &mut tree,
            &mut projects,
            "孤儿",
            Some("g1"),
            None
        ));
        assert_eq!(dump(&tree), "g1[孤儿]");
        assert!(!move_item_in_tree(
            &mut tree,
            &mut projects,
            "查无此项",
            None,
            None
        ));
        assert_eq!(dump(&tree), "g1[孤儿]");
    }

    /// worktree 子项目移动 = 脱离父项目:清 `parentProjectId` 并以裸 id 入树。
    #[test]
    fn 子项目移动即脱离父项目() {
        let mut tree = vec![proj("父"), group("g1", vec![])];
        let mut projects = vec![project_cfg("父", None), project_cfg("子", Some("父"))];
        assert!(move_item_in_tree(
            &mut tree,
            &mut projects,
            "子",
            Some("g1"),
            None
        ));
        assert_eq!(dump(&tree), "父,g1[子]");
        assert_eq!(projects[1].parent_project_id, None);
    }

    // ─── 磁盘格式 ─────────────────────────────────────────────

    /// **红线**:本模块造出来的树,序列化后必须与装机版(Tauri)的
    /// `config.projectTree` 逐字同形 —— 项目是裸字符串、分组是 camelCase 对象。
    /// `#[serde(untagged)]` 的 variant 顺序换一下这里就红。
    #[test]
    fn 树的磁盘形态与装机版一致() {
        let mut tree: Vec<ProjectTreeItem> = Vec::new();
        insert_into_tree(&mut tree, None, proj("proj-1"), None);
        insert_into_tree(
            &mut tree,
            None,
            ProjectTreeItem::Group(ProjectGroup {
                id: "group-1".into(),
                name: "工作".into(),
                collapsed: false,
                children: Vec::new(),
            }),
            None,
        );
        insert_into_tree(&mut tree, Some("group-1"), proj("proj-2"), None);
        let json = serde_json::to_string(&tree).expect("序列化");
        assert_eq!(
            json,
            r#"["proj-1",{"id":"group-1","name":"工作","collapsed":false,"children":["proj-2"]}]"#
        );
        // 反过来也读得回来(装机版写的那份进得来)
        let back: Vec<ProjectTreeItem> = serde_json::from_str(&json).expect("反序列化");
        assert_eq!(dump(&back), "proj-1,group-1[proj-2]");
    }

    // ─── Worktree 项目簇：后代、折叠过滤与树轨拓扑 ────────────

    #[test]
    fn worktree祖先与后代查询含多层与防环() {
        let projects = vec![
            project_cfg("p", None),
            project_cfg("c1", Some("p")),
            project_cfg("g1", Some("c1")),
            project_cfg("c2", Some("p")),
            project_cfg("orphan", Some("missing")),
            project_cfg("cyc_a", Some("cyc_b")),
            project_cfg("cyc_b", Some("cyc_a")),
        ];
        assert_eq!(worktree_descendants(&projects, "p"), vec!["c1", "g1", "c2"]);
        assert_eq!(worktree_descendants(&projects, "c1"), vec!["g1"]);
        assert!(worktree_descendants(&projects, "c2").is_empty());

        assert_eq!(worktree_ancestors(&projects, "g1"), vec!["c1", "p"]);
        assert_eq!(worktree_ancestors(&projects, "c1"), vec!["p"]);
        assert!(worktree_ancestors(&projects, "p").is_empty());
        assert!(worktree_ancestors(&projects, "orphan").is_empty());
        // 互指不死循环
        assert_eq!(worktree_ancestors(&projects, "cyc_a"), vec!["cyc_b"]);
        assert_eq!(worktree_descendants(&projects, "cyc_a"), vec!["cyc_b"]);
    }

    #[test]
    fn cwd映射到同簇worktree项目取最长匹配且不认属主自身() {
        let at = |id: &str, parent: Option<&str>, path: &str| ProjectConfig {
            parent_project_id: parent.map(str::to_string),
            ..ProjectConfig::new(id, id, path)
        };
        let mut remote = at("remote", Some("p"), "/srv/repo-wt");
        remote.ssh_connection_id = Some("ssh-1".into());
        let projects = vec![
            at("p", None, "/work/repo"),
            // Claude Code 的 worktree 就建在主项目目录里
            at("cw", Some("p"), "/work/repo/.claude/worktrees/feat-x"),
            at("w2", Some("p"), "/work/repo-w2"),
            at("g", Some("w2"), "/work/repo-w2/nested"),
            at("other", None, "/work/other"),
            remote,
        ];
        let map = |owner: &str, cwd: &str| worktree_project_containing(&projects, owner, cwd);

        // 主项目里的终端进了 worktree：认 worktree（不被外层主项目截胡）
        assert_eq!(
            map("p", "/work/repo/.claude/worktrees/feat-x/src"),
            Some("cw".into())
        );
        assert_eq!(map("p", "/work/repo-w2"), Some("w2".into()));
        // 嵌套 worktree 取最深那个
        assert_eq!(map("p", "/work/repo-w2/nested/a"), Some("g".into()));
        // 还在属主自己目录里 → 不关联
        assert_eq!(map("p", "/work/repo/src"), None);
        assert_eq!(map("cw", "/work/repo/.claude/worktrees/feat-x/a"), None);
        // worktree 项目里的终端回到主项目 / 进了兄弟 worktree：同簇都认
        assert_eq!(map("cw", "/work/repo"), Some("p".into()));
        assert_eq!(
            map("w2", "/work/repo/.claude/worktrees/feat-x"),
            Some("cw".into())
        );
        // 簇外的项目、按整段比的前缀、远程项目都不认
        assert_eq!(map("p", "/work/other"), None);
        assert_eq!(map("p", "/work/repo-w2x"), None);
        assert_eq!(map("p", "/srv/repo-wt"), None);
        assert_eq!(map("remote", "/srv/repo-wt"), None);
        assert_eq!(map("p", ""), None);
        assert_eq!(map("missing", "/work/repo-w2"), None);

        // 簇:顶层祖先在前、远程项目不进;从哪个成员问都是同一簇
        assert_eq!(
            local_worktree_cluster(&projects, "g"),
            vec!["p", "cw", "w2", "g"]
        );
        assert_eq!(local_worktree_cluster(&projects, "other"), vec!["other"]);
        assert!(local_worktree_cluster(&projects, "missing").is_empty());
        // 芯片标签用的「cwd 落在哪个项目」可以是属主自己
        assert_eq!(
            cluster_project_at(&projects, "p", "/work/repo/src").as_deref(),
            Some("p")
        );
        assert_eq!(
            cluster_project_at(&projects, "p", "/work/repo/.claude/worktrees/feat-x").as_deref(),
            Some("cw")
        );
        assert_eq!(cluster_project_at(&projects, "p", "/elsewhere"), None);
    }

    #[test]
    fn 折叠父项目裁剪全部worktree后代并切换角色() {
        let config = config_with(
            vec![
                project_cfg("solo", None),
                project_cfg("p", None),
                project_cfg("wt1", Some("p")),
                project_cfg("wt2", Some("p")),
                project_cfg("after", None),
            ],
            Some(vec![proj("solo"), proj("p"), proj("after")]),
        );

        // 默认展开
        let empty = HashSet::new();
        let ordered =
            filter_collapsed_worktrees(get_ordered_tree(&config), &config.projects, &empty);
        assert_eq!(
            ordered.iter().map(|i| i.id()).collect::<Vec<_>>(),
            vec!["solo", "p", "wt1", "wt2", "after"]
        );
        let roles = compute_cluster_roles(&ordered, &config.projects, &empty);
        assert_eq!(
            roles,
            vec![
                Some(ProjectClusterRole::Standalone),
                Some(ProjectClusterRole::ExpandedParent { child_count: 2 }),
                Some(ProjectClusterRole::Child {
                    root_parent_id: "p".into(),
                    root_depth: 0,
                    rel_depth: 1,
                    is_last_sibling: false,
                    is_last_in_cluster: false,
                    ancestor_continues: vec![],
                }),
                Some(ProjectClusterRole::Child {
                    root_parent_id: "p".into(),
                    root_depth: 0,
                    rel_depth: 1,
                    is_last_sibling: true,
                    is_last_in_cluster: true,
                    ancestor_continues: vec![],
                }),
                Some(ProjectClusterRole::Standalone),
            ]
        );

        // 折叠父项目后，后代裁掉、角色切为 CollapsedParent
        let collapsed: HashSet<String> = ["p".to_string()].into_iter().collect();
        let visible =
            filter_collapsed_worktrees(get_ordered_tree(&config), &config.projects, &collapsed);
        assert_eq!(
            visible.iter().map(|i| i.id()).collect::<Vec<_>>(),
            vec!["solo", "p", "after"]
        );
        let collapsed_roles = compute_cluster_roles(&visible, &config.projects, &collapsed);
        assert_eq!(
            collapsed_roles,
            vec![
                Some(ProjectClusterRole::Standalone),
                Some(ProjectClusterRole::CollapsedParent { child_count: 2 }),
                Some(ProjectClusterRole::Standalone),
            ]
        );
    }

    #[test]
    fn 组内父项目与多层嵌套子项的树轨拓扑正确() {
        let config = config_with(
            vec![
                project_cfg("p", None),
                project_cfg("c1", Some("p")),
                project_cfg("gc", Some("c1")),
                project_cfg("c2", Some("p")),
            ],
            Some(vec![group("g1", vec![proj("p")])]),
        );
        let empty = HashSet::new();
        let ordered = get_ordered_tree(&config);
        let roles = compute_cluster_roles(&ordered, &config.projects, &empty);
        assert_eq!(roles[0], None); // g1
        assert_eq!(
            roles[1],
            Some(ProjectClusterRole::ExpandedParent { child_count: 3 })
        );
        assert_eq!(
            roles[2],
            Some(ProjectClusterRole::Child {
                root_parent_id: "p".into(),
                root_depth: 1,
                rel_depth: 1,
                is_last_sibling: false,
                is_last_in_cluster: false,
                ancestor_continues: vec![],
            })
        );
        assert_eq!(
            roles[3],
            Some(ProjectClusterRole::Child {
                root_parent_id: "p".into(),
                root_depth: 1,
                rel_depth: 2,
                is_last_sibling: true,
                is_last_in_cluster: false,
                ancestor_continues: vec![true],
            })
        );
        assert_eq!(
            roles[4],
            Some(ProjectClusterRole::Child {
                root_parent_id: "p".into(),
                root_depth: 1,
                rel_depth: 1,
                is_last_sibling: true,
                is_last_in_cluster: true,
                ancestor_continues: vec![],
            })
        );
    }

    #[test]
    fn 临时展开集合让折叠组保留收起态标志同时输出子项() {
        let mut tree = vec![group("g1", vec![proj("p1"), group("g2", vec![proj("p2")])])];
        if let ProjectTreeItem::Group(g) = &mut tree[0] {
            g.collapsed = true;
            if let ProjectTreeItem::Group(inner) = &mut g.children[1] {
                inner.collapsed = true;
            }
        }
        let config = config_with(
            vec![project_cfg("p1", None), project_cfg("p2", None)],
            Some(tree),
        );
        let force: HashSet<String> = ["g1".to_string()].into_iter().collect();
        let ordered = get_ordered_tree_with_open_groups(&config, &force);
        // g1 临时展开输出 p1 与 g2，但 g1 自身仍标记 collapsed=true，且内部折叠的 g2 不展开
        assert_eq!(
            ordered.iter().map(|i| i.id()).collect::<Vec<_>>(),
            vec!["g1", "p1", "g2"]
        );
        assert!(matches!(
            ordered[0],
            OrderedItem::Group {
                collapsed: true,
                ..
            }
        ));
    }

    // ─── 分组批量折展、后代收集与行内过滤 ────────────────────

    #[test]
    fn 全折全展批量设置并只返回真实变动的分组() {
        let mut tree = vec![
            group(
                "g1",
                vec![proj("p1"), collapsed_group("g2", vec![proj("p2")])],
            ),
            collapsed_group("g3", vec![]),
        ];
        assert!(has_any_group(&tree));
        assert!(has_any_expanded_group(&tree));

        let changed = set_all_groups_collapsed(&mut tree, true);
        assert_eq!(changed, vec!["g1"]);
        assert!(!has_any_expanded_group(&tree));

        // 再次全折：无变化
        assert!(set_all_groups_collapsed(&mut tree, true).is_empty());

        // 全展：三个都变
        let changed = set_all_groups_collapsed(&mut tree, false);
        assert_eq!(changed, vec!["g1", "g2", "g3"]);
        assert!(has_any_expanded_group(&tree));
    }

    #[test]
    fn 分组后代项目收集递归含子组与worktree并跳僵尸() {
        let tree = vec![group(
            "g1",
            vec![proj("p1"), proj("僵尸"), group("g2", vec![proj("p2")])],
        )];
        let projects = vec![
            project_cfg("p1", None),
            project_cfg("wt1", Some("p1")),
            project_cfg("wt1_sub", Some("wt1")),
            project_cfg("p2", None),
            project_cfg("wt2", Some("p2")),
        ];
        assert_eq!(
            group_descendant_project_ids(&tree, &projects, "g1"),
            vec!["p1", "wt1", "wt1_sub", "p2", "wt2"]
        );
        assert_eq!(
            group_descendant_project_ids(&tree, &projects, "g2"),
            vec!["p2", "wt2"]
        );
        assert!(group_descendant_project_ids(&tree, &projects, "不存在").is_empty());
    }

    #[test]
    fn 行内过滤临时展开折叠组并正确裁剪空组与worktree() {
        let tree = vec![
            collapsed_group("g_work", vec![proj("p_main"), proj("p_other")]),
            group("g_empty", vec![proj("p_miss")]),
            proj("p_solo"),
        ];
        let projects = vec![
            project_cfg("p_main", None),
            project_cfg("wt_hit", Some("p_main")),
            project_cfg("wt_miss", Some("p_main")),
            project_cfg("p_other", None),
            project_cfg("p_miss", None),
            project_cfg("p_solo", None),
        ];
        let config = config_with(projects, Some(tree));

        // 1) 仅 worktree 子项命中：带出折叠的 g_work 与父项目 p_main，仅挂 wt_hit；裁掉 g_empty 与 p_solo
        let filtered = filter_ordered_tree(
            &config,
            FilterFolds::ExpandAll,
            &|_| true,
            true,
            &|id| id == "wt_hit",
            &|_| false,
        );
        assert_eq!(
            filtered.iter().map(|i| i.id()).collect::<Vec<_>>(),
            vec!["g_work", "p_main", "wt_hit"]
        );
        assert!(matches!(
            filtered[0],
            OrderedItem::Group {
                collapsed: false,
                count: 2,
                ..
            }
        ));

        // 2) 分组名命中 + 状态过滤：保留该组所有满足状态的项目及其 worktree
        let by_group = filter_ordered_tree(
            &config,
            FilterFolds::ExpandAll,
            &|id| id == "p_other" || id == "wt_hit",
            true,
            &|_| false,
            &|gid| gid == "g_work",
        );
        assert_eq!(
            by_group.iter().map(|i| i.id()).collect::<Vec<_>>(),
            vec!["g_work", "p_main", "wt_hit", "p_other"]
        );

        // 3) 纯状态过滤（无关键词）：仅父项目满足状态，不带出未满足状态的子项
        let by_status = filter_ordered_tree(
            &config,
            FilterFolds::ExpandAll,
            &|id| id == "p_main" || id == "p_solo",
            false,
            &|_| false,
            &|_| false,
        );
        assert_eq!(
            by_status.iter().map(|i| i.id()).collect::<Vec<_>>(),
            vec!["g_work", "p_main", "p_solo"]
        );
    }

    #[test]
    fn 过滤认折叠态时折着的组只留组名行且计数不变() {
        let tree = vec![
            collapsed_group(
                "g_shut",
                vec![
                    proj("p_main"),
                    proj("p_miss"),
                    collapsed_group("g_inner", vec![proj("p_deep")]),
                ],
            ),
            group("g_open", vec![proj("p_open")]),
            collapsed_group("g_empty", vec![proj("p_miss2")]),
        ];
        let projects = vec![
            project_cfg("p_main", None),
            project_cfg("wt_hit", Some("p_main")),
            project_cfg("wt_miss", Some("p_main")),
            project_cfg("p_miss", None),
            project_cfg("p_deep", None),
            project_cfg("p_open", None),
            project_cfg("p_miss2", None),
        ];
        let config = config_with(projects, Some(tree));
        let status_ok = |id: &str| matches!(id, "p_main" | "wt_hit" | "p_deep" | "p_open");
        let rows = |folds: FilterFolds<'_>| {
            filter_ordered_tree(&config, folds, &status_ok, false, &|_| false, &|_| false)
        };
        let ids = |rows: &[OrderedItem]| {
            rows.iter()
                .map(|i| i.id().to_string())
                .collect::<Vec<String>>()
        };

        // 折着的组：子项不铺、也不会被兜底逻辑当孤儿甩到列表底部；没有命中项的组照样裁掉
        let none = HashSet::new();
        let shut = rows(FilterFolds::Respect { force_open: &none });
        assert_eq!(ids(&shut), vec!["g_shut", "g_open", "p_open"]);
        assert!(matches!(
            shut[0],
            OrderedItem::Group {
                collapsed: true,
                count: 3,
                ..
            }
        ));
        assert!(matches!(
            shut[1],
            OrderedItem::Group {
                collapsed: false,
                count: 1,
                ..
            }
        ));

        // 收起动画最后一程：只放开点名的那一层，仍标记收起态、仍只出剪枝后的行
        let force: HashSet<String> = ["g_shut".to_string()].into_iter().collect();
        let closing = rows(FilterFolds::Respect { force_open: &force });
        assert_eq!(
            ids(&closing),
            vec!["g_shut", "p_main", "wt_hit", "g_inner", "g_open", "p_open"]
        );
        assert!(matches!(
            closing[0],
            OrderedItem::Group {
                collapsed: true,
                count: 3,
                ..
            }
        ));

        // 全展开视角不受折叠态影响
        assert_eq!(
            ids(&rows(FilterFolds::ExpandAll)),
            vec![
                "g_shut", "p_main", "wt_hit", "g_inner", "p_deep", "g_open", "p_open"
            ]
        );
    }

    #[test]
    fn 展平表里数得出某项目实际带着几行worktree() {
        let projects = vec![
            project_cfg("p", None),
            project_cfg("wt1", Some("p")),
            project_cfg("wt1_sub", Some("wt1")),
            project_cfg("wt2", Some("p")),
            project_cfg("q", None),
        ];
        let config = config_with(projects, Some(vec![proj("p"), proj("q")]));
        let all = get_ordered_tree(&config);
        assert_eq!(worktree_rows_under(&all, "p"), 3);
        assert_eq!(worktree_rows_under(&all, "wt1"), 1);
        assert_eq!(worktree_rows_under(&all, "wt2"), 0);
        assert_eq!(worktree_rows_under(&all, "q"), 0);
        assert_eq!(worktree_rows_under(&all, "查无此项"), 0);

        // 剪掉一部分后按剩下的数
        let kept = filter_ordered_tree(
            &config,
            FilterFolds::ExpandAll,
            &|id| matches!(id, "p" | "wt2"),
            false,
            &|_| false,
            &|_| false,
        );
        assert_eq!(worktree_rows_under(&kept, "p"), 1);
    }
}
