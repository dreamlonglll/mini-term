//! 字典一致性体检 —— 守住四条不变量，任何一条破了都是「界面上会看见」的 bug。
//!
//! 1. zh / en 的 key 集合完全一致（缺条目 = 界面中英混排）
//! 2. 同一 key 的 `{占位符}` 集合两语言一致（不一致 = 某语言下参数显示不出来）
//! 3. 没有空文案（空串 = 界面上一块空白，比显示 key 还难查）
//! 4. 条目总数与生成器当时数出来的对账常量相等（防后续增删漏改）
//!
//! 另外还验证生成器承诺的数据布局（key 有序、命名空间有序），
//! 因为 `t()` 的二分查找**依赖这个不变量**，一旦排序丢了会静默查不到。

use std::collections::{BTreeMap, BTreeSet};

use mt_i18n::{
    Locale, Namespace, dict, interpolate, lookup, namespace, namespaces, t_args_in, t_in, t_path,
};

/// TS 侧 `crates/mt-i18n/locales/*.ts` 数出来的对账数字（生成器 2026-08-29 跑出）：
/// 32 个命名空间文件（`locales/index.ts` 里 32 条 import 一一对上），
/// 每种语言 840 条叶子文案。改字典后重跑生成器，这里的数字随 dict.rs 一起更新。
///
/// 727 → 735：M 批(mt-app 消费批)补齐 GPUI 侧 8 条缺 key 文案
/// （`paneGroup.shellExited` / `settings.terminal.fontSizeNewOnly` /
/// `projectList.{pathPlaceholder,pathHint,chooseDirDialogTitle}` /
/// `usageStats.{byTool,byShell,pricingLocalHint}`）。
///
/// 735 → 741：R 批(设置面板 10 分页)补 6 条 GPUI 专属文案 ——
/// 快捷键页那三条 GPUI 独有动作的描述
/// （`settings.shortcuts.{toggleSessions,toggleUsage,jumpAttention}`）、
/// 两条「底层暂未实现」说明（`settings.appearance.skinUnavailable` /
/// `settings.font.ligaturesUnavailable`），以及自定义提示音只认 .wav 的提示
/// （`settings.aiNotification.wavOnly`）。
///
/// 741 → 743：pane 拖拽批（对齐原版 v0.14.0 / PR #49）补最大化按钮的两条 tooltip
/// （`paneGroup.{maximizePane,restorePane}`），文案与原版 `paneGroup.ts` 一字不差。
///
/// 743 → 744：剪贴板图片粘贴补回（GPUI 迁移期整块缺失）时新增
/// `terminal.pasteImageNoRemote` —— 远程 pane 断链时图片既没有原文可退、
/// `Alt+V` 也对远端无效，只能提示，故要一条专属文案。
/// 754 → 758：diff 弹窗补「上一处/下一处改动」跳转按钮的 tooltip
/// （`diffModal.{prevChange,nextChange}` 与 `commitDiff.{prevChange,nextChange}`，
/// 两个弹窗各用各的命名空间，与既有的 `sideBySide`/`inline` 同一口径）。
///
/// 758 → 760：HTML 预览补回（原先只有源码态）时新增
/// `fileViewer.{openInBrowser,htmlPreviewNote}` —— 内嵌的是富文本简版渲染
/// （无 CSS / 无 JS），得有一句说明与一条去浏览器看真效果的出口。
///
/// 760 → 761：AI 任务标记补「还没定位」态时新增 `markerList.pendingAnchor` ——
/// AI 忙时追加的那句是排进队列的，属于它的消息还没上屏就没有锚点可定，
/// 条目先挂着（灰的、点不动），得有一句说明它为什么跳不了。
///
/// 761 → 762：最大化改成「其余组折成标题条码在底部」时新增
/// `paneGroup.collapsedHint` —— 折叠条整条都是热区，得有一句说明点它会发生什么
/// （原先其余组整个不画，压根没有这个交互）。
///
/// 762 → 767：项目级终端面板（一个项目多个独立终端工作面 + 右缘图标竖条）
/// 新增 `app.activityBar.terminals`（边条开关的 tooltip）与
/// `terminalArea.{panelN,newPanel,renamePanel,closePanel}`（序号名/新建/右键两项）。
///
/// 767 → 769：设置页新增「启用动画」总开关（终端区换场动画），落在终端页
/// 行为组：`settings.terminal.{animationsTitle,animationsDesc}`。
///
/// 769 → 771：会话正文预览改用可选中的富文本渲染后，选区跨不了单条消息，
/// 补两条兜底动作的文案：`sessionViewer.{copyMessage,copyAll}`。
///
/// 771 → 776：项目类型从 12 种扩到 51 种后，「手动指定类型」的菜单改成按类别的
/// 二级子菜单，补五个分组标题：`projectList.menu.kindCategory.*`。
///
/// 776 → 771：外观页的「皮肤」单选段整段移除（GPUI 侧从来没有内置皮肤色表，
/// 那一栏只有「无」能点、blueprint / fluent2 长期置灰），随之删掉
/// `settings.appearance.{skin,skinNone,skinBlueprint,skinDesc,skinUnavailable}`。
/// 皮肤只剩默认（主题段）与外置（`settings.themes.*`）两档。
///
/// 771 → 824：远程文件管理补齐复制/粘贴、上传/下载、冲突选择、操作状态，
/// 新增远程目录选择器、递归粘贴保护，并在系统设置加入下载目录偏好。
/// 824 → 825：冲突弹窗列出具体名称，长列表补 `fileTree.conflict.remaining`。
/// 825 → 831：文件工作区新增终端页签名及 7 条远程查看/保存文案；同时删除旧的
/// 2 条“不支持远程预览”，净增 6 条。
/// 831 → 835：关窗确认补未保存文件、“未保存文件 + 运行中 AI”两种风险提示，
/// 并为长列表增加剩余项计数。
/// 835 → 836：项目/worktree 移除遇到未保存页签时补明确的阻止提示。
/// 836 → 839：PR #56 审核整改补远程图片点击加载、远程搜索不支持与下载上下文
/// 失效三条可见反馈。
/// 839 → 840：远程文档刷新失败但保留已加载内容时补非阻断警告。
/// 840 → 842：新建终端菜单接入 AI 启动器段（分组标题 + 「管理启动器…」入口）。
/// 842 → 850：文件树补移动：右键「移动到 ▸」多级面板 3 条、拖拽落点确认框 3 条、
/// 菜单项与操作状态各 1 条。
/// 850 → 852：SSH 连接表单密码框补「显示 / 隐藏」切换按钮。
/// 852 → 854：SSH 密码加密保存：解密失败 / 加密失败两条提示。
/// 854 → 859：文档页签右键菜单（关闭 / 关闭其他 / 关闭右边 / 关闭左边）四条，
/// 外加批量关闭时的未保存确认正文。
/// 859 → 860：Markdown 预览链接指向的本地文件不存在时的提示（`fileViewer.linkTargetMissing`）。
/// 860 → 863：Markdown 预览渲染 ```mermaid 图表（issue #80）：渲染中占位、
/// 失败退回代码块的说明、空图 / 不支持语法的原因三条（`fileViewer.mermaid*`）。
/// 863 → 869：Mermaid 图表点开放大浮层（滚轮缩放 / 拖动平移）：图表上的
/// 「点击放大」提示、浮层工具栏四个按钮的 tooltip、底部操作提示一行
/// （`fileViewer.lightbox*`）。
/// 869 → 871：页签标题跟随 shell 通过 OSC 0/2 报上来的窗口标题，
/// 设置页终端行为组加一个开关：`settings.terminal.tabTitleFollowsShell{Title,Desc}`。
/// 871 → 905（32 → 33 个命名空间）：命令库（issue #81）新增 `commandLibrary` 命名空间
/// 33 条（浮层 17 条 + 编辑弹窗 13 条 + 分组弹窗 3 条），外加快捷键页的
/// `settings.shortcuts.commandLibrary` 一条。
/// 905 → 912：持久化与中转密钥两处静默失败补可见反馈 —— 启动只读弹窗的标题与
/// 布局库降级正文（`app.{storageIssueTitle,layoutLoadFailed}`）、后台写盘失败 toast
/// （`app.configSaveFailed.{title,message}`），中转面板的密钥解不开 / 封存失败 /
/// 明文 ws:// 三条就地提示（`mobileRelay.{keyUnreadable,keySealFailed,urlInsecure}`）。
/// 912 → 916：Git 面板与外部程序两处静默失败补可见反馈 —— 提交失败就地提示、
/// 取变更失败占位、暂存/丢弃失败 toast（`gitChanges.{commitFailed,loadFailed,operationFailed}`），
/// 调外部程序失败 toast 的通用标题（`fileTree.dialog.openExternalFailedTitle`）；
/// 同批启用 Tauri 版留下的孤儿键 `fileTree.dialog.{openEditorFailedTitle,noEditorTitle,noEditorMessage}`，
/// `noEditorMessage` 的设置路径改成 GPUI 设置页的实际层级（系统 → 外部编辑器）。
/// 916 → 921：设置页系统页新增「性能」组，终端重绘的前台 / 后台帧率可调：
/// `settings.system.{performanceGroup,fpsForeground{Title,Desc},fpsBackground{Title,Desc}}`。
/// 921 → 927：SSH 连接「复制」按钮与确认框（`sshModal.{duplicate,duplicateConfirmTitle,
/// duplicateConfirmMessage}`），「关联 SSH」整组关联的三条说明
/// （`sshAssoc.{groupLinkedHint,coveredByGroup,scopeWithGroups}`）。
/// 927 → 928：PDF 页签走系统 WebView 内置阅读器，WebView 建不起来 / Linux 上的
/// 回落提示（`fileViewer.pdfPreviewUnavailable`）。
/// 928 → 929：Markdown 预览左侧目录栏的标题与工具栏开关（`fileViewer.outline`）。
/// 929 → 930：「关联 SSH」在开发实例（数据目录不是 sidecar 读取的那个）里只存配置、
/// 不碰 SKILL.md 时的说明（`sshAssoc.devInstanceNote`）。
/// 930 → 934（issue #83）：「添加远程项目」里直达新建连接的按钮
/// （`remoteProject.addConnection`），项目列表底部三颗按钮写明动作后补的悬停说明
/// （`projectList.{addProjectTip,addRemoteProjectTip,newGroupTip}`）。
/// 934 → 939：设置页新增「环境变量」页（全局终端环境变量），侧栏项
/// `settings.menu.envVars` 与页内四条（`settings.envVars.{section,addVar,hint,hasErrors}`）；
/// 表格本身复用项目环境变量弹窗的 `envVars.*`。
/// 939 → 1334（33 → 37 个命名空间）：Git 对标 IDEA 新增四个命名空间 ——
/// `gitCommit` 73 条（diff 弹窗的按块暂存 / 取消暂存 / 丢弃与前后换文件，更改列表的
/// 冲突分组 / 多选批量操作 / 只丢未暂存的丢弃，提交区的 Amend / 消息历史 / 提交并推送 /
/// 消息软提示）、`gitBranch` 157 条（分支弹窗的搜索 / 分组 / 动作菜单、新建与重命名
/// 弹窗的就地校验、推送对话框、Fetch / 拉取方式 / 推送的 tooltip 与结果摘要、
/// 进行中操作横幅、各类确认框与失败详情框）、`gitLog` 146 条（提交历史的右键操作 /
/// 过滤栏 / 提交详情 / 标签 / 单文件历史）与 `gitGutter` 19 条（文件查看器的变更标记
/// 小窗与注解列）。
/// 1334 → 1408（37 → 38 个命名空间）：`gitStash` 74 条 —— 贮藏列表弹窗（应用 / 弹出 /
/// 删除 / 全部清除 / 从贮藏新建分支 / 查看内容）、新建贮藏弹窗与「贮藏后检出」确认框。
/// 1408 → 1409：贮藏接入 Git 面板 —— 仓库栏贮藏按钮带数量的 tooltip（`gitStash.countTip`）；
/// 改动文件的分组标题改用共用的数量胶囊，`gitStash.files.header`（带 `{count}`）换成
/// 不带数字的 `gitStash.files.title`，一删一增。
/// 1409 → 1419：Git 集成一批修复补的可见说明 —— 推送目标与上游不同时的一行
/// （`gitBranch.pushOtherThanUpstream`）、拉取「跟随配置」的显示与菜单项及「变基（保留合并）」
/// （`gitBranch.{modeFollowConfig,modeFollowConfigItem,modeRebaseMerges}`）、变基中冲突
/// 「采用 ours / theirs」写清方向的四条（`gitCommit.take{Ours,Theirs}Rebase{,Deleted}`）、
/// 贮藏已生成但有文件清不掉的两条（`gitStash.{save.savedWithWarnings,checkout.cancelled}`）。
/// 1419 → 1417：Git 集成评审整改 —— 新增跨区写操作闸被占的提示（`gitBranch.gateBusy`）、
/// 重置会改写已推送历史的警告（`gitLog.reset.pushedWarn`）、历史过滤框的语法说明
/// （`gitLog.filter.syntaxTip`，路径过滤 `path:`）、「提交并推送」改为先开推送对话框的说明
/// （`gitCommit.commitAndPushDetail`）；更改区失败改走详情框，`gitChanges.operationFailed`
/// （带原文）换成标题 `gitChanges.operationFailedTitle`；随之下线不再使用的
/// `gitCommit.{pushing,pushedToast,pushFailedAfterCommit}`、`gitLog.toast.failed`、
/// `gitGutter.openCommitFailed`、`gitLog.action.viewChanges`。净减两条。
/// 1417 → 1419:diff 弹窗还没跳过改动时,跳转组只报总数(`gitCommit.changeTotal`),
/// 不再显示成「–/N」;推送进行中对话框左键不再叫「取消」（推送撤不回，点它只是收框），
/// 换成「在后台继续」（`gitBranch.pushInBackground`）。
/// 1420 → 1421：文件页签回落页（二进制 / 过大 / 解不出）在「使用默认工具打开」旁加
/// 「打开文件所在文件夹」（`fileViewer.openContainingFolder`）。
/// 1421 → 1428：终端控制条查找 / 左右分屏 / 上下分屏 / 关整组四颗按钮补悬停提示
/// （`paneGroup.{searchTooltip,splitRightTooltip,splitDownTooltip,closePaneTooltip}`）；
/// 删 worktree 前识别占用：停在里面的终端先关的说明（`worktree.removeBusyTerminals`）、
/// 被占用未动手与删到一半目录残留两种失败的原因与下一步（`worktree.{removeInUse,removeLeftover}`）。
/// 1428 → 1431：第四轮 E2E 整改 —— 游离 HEAD 提示拆成前后两截排（`gitBranch.detachedNoteTail`，
/// 免得末字单独成行）、分支弹窗「新建分支…」的常规提示（`gitBranch.newBranchTip`，置灰时换成
/// 「另一项 Git 操作正在进行」）、强推因期望值过期被拒时的指引（`gitBranch.rejectedStaleHint`，
/// 不再劝「确认风险后强制推送」）。
/// 1431 → 1444（issue #84）：历史区多选提交合并查看 —— 详情区多选态的标题 / 列表余数 /
/// 合并上限 / 加载 / 失败 / 打开入口 / 合并口径说明（`gitLog.multi.*` 10 条）、合并 diff
/// 弹窗标题（`commitDiff.combinedTitle`）、改动文件目录树的目录行文件数
/// （`gitChanges.{dirFiles,dirFilesOne}`）。
/// 1444 → 1446：diff 弹窗正文支持拖选复制，右键菜单的两项
/// （`gitCommit.{copySelection,selectAll}`，三个 diff 弹窗共用）。
/// 1446 → 1454：终端右键「SSH 连接」换成悬停展开的快速连接面板 —— 搜索框占位 /
/// 无匹配 / 空态两行 / 新建与管理两颗按钮 / 认证小签两枚 / 底栏键位提示
/// （`terminal.ssh{SearchPlaceholder,NoMatch,Empty,EmptyHint,NewConnection,Manage,
/// AuthKey,AuthPassword,FooterHint}`）；空态改成可点的卡片，置灰占位
/// `terminal.sshConnectEmpty` 随之下线。
/// 1450 → 1456：提交详情从历史区底部挪成 Git 抽屉左侧单独一栏 —— 关闭按钮
/// （`gitLog.detail.close`）、提交时间 / 所在分支四条 / 二进制文件 / 行数说明
/// （`gitLog.detail.{commitDate,branches,branchesLoading,branchesNone,branchesFailed,binary,statsTip}`）；
/// 不再能收起，`gitLog.detail.{collapse,expand}` 随之下线。
/// 1456 → 1457（issue #86）：终端内置 Nerd Font 图标回退，设置页字体区多一行说明
/// （`settings.font.nerdIconsBuiltin`）。
/// 1457 → 1509（issue #87）：远程通知 —— 设置页新分页（`settings.menu.remoteNotify`）与页内
/// 开关 / 渠道多选 / 测试发送 / 手机端链接说明（`settings.remoteNotify.*` 15 条）、三个渠道的
/// 表单文案（`.bark.*` 6 / `.telegram.*` 8 / `.webhook.*` 6）、推送正文（`.msg.*` 9）与
/// 错误提示（`.err.*` 7）。
/// 1509 → 1511：提交历史自动续页加软上限，到上限之后列表末尾换成「已加载 N 个提交」+
/// 「加载更多」按钮（`gitLog.{autoLoadPaused,loadMore}`）。
/// 1511 → 1513：终端中文字体（issue #91，`settings.font.{terminalCjkFont,terminalCjkFontHint}`）。
/// 1513 → 1536（issue #89）：AI 历史面板右键「删除会话」的菜单项、确认框与错误提示
/// （`sessionList.deleteSession.*`）。
/// 1536 → 1540（issue #90）：关闭终端的确认框加「不再询问」与改回去的指路
/// （`paneGroup.{closeDontAskAgain,closeDontAskHint}`），设置页加对应开关
/// （`settings.terminal.{confirmCloseTitle,confirmCloseDesc}`）。
/// 1540 → 1545：文件树目录右键「在此目录搜索内容」（`fileTree.menu.searchInDirectory`）
/// 与搜索弹窗的范围徽标（`search.{scopeLabel,scopeClear,scopeMissing,scopeOutside}`）。
/// 1545 → 1547（issue #94）：「移动端」面板复制配对链接（`mobileRelay.modal.{copyLink,linkCopied}`）。
/// 1547 → 1548：工作区「终端」页签右键「关闭所有」（`fileViewer.closeAll`）。
/// 1548 → 1549：分支弹窗行右键「复制分支名」（`gitBranch.menuCopyName`）。
/// 1549 → 1564：非 UTF-8 文件的编码识别 —— 文件页编码徽标 / 只读 / 不可映射字符拒绝保存
/// （`fileViewer.{encodingTip,lossyBadge,lossyReadOnly,unencodable}`）、diff 弹窗里非 UTF-8
/// 文件禁用按块操作的说明（`gitCommit.{hunkNonUtf8,hunkUnknownEncoding}`）；外部改动提示条的
/// 「对比 / 保留我的」与对比弹窗（`fileViewer.{compareDisk,keepMine,keepMineTip,compareTitle,
/// compareSideDisk,compareSideUnsaved,compareIdentical,compareUnavailable,compareFailed}`）。
/// 1564 → 1566：「全部暂存并提交」遇到部分暂存的文件先确认
/// （`gitCommit.{stageAllPartialConfirm,stageAllPartialOk}`）。
/// 1566 → 1582：快速打开文件（Ctrl+Shift+O）—— 面板的占位 / 索引中 / 刷新中 / 无匹配 / 空项目 /
/// 无项目 / 远程不支持 / 文件数与匹配数 / 两种「结果不完整」/ 最近打开标签 / 三条跳行提示
/// （`search.quickOpen.*` 15 条），设置页快捷键表的描述（`settings.shortcuts.quickOpen`）。
/// 1582 → 1633：冲突文件逐段解决 —— 右键菜单项、弹窗的标题 / 进度 / 两侧与 base 的方向文案
/// （变基时另一套）/ 四种选择 / 底部按钮 / 结果与失败提示，以及不能逐段解决的七种原因
/// （`gitCommit.segments.*` 51 条）。
/// 1633 → 1644：单文件 diff 按行暂存 —— 块头 / 工具栏「暂存 / 取消暂存 / 丢弃所选 N 行」、
/// 按行丢弃的确认框、清除勾选按钮与提示（`gitCommit.{stageLines,unstageLines,discardLines,
/// discardLinesTitle,discardLinesConfirm,clearPicks,clearPicksTip}`）；diff 正文折叠上下文的
/// 分隔行与三颗展开按钮（`gitCommit.{foldedLines,expandDown,expandUp,expandAll}`）。
/// 1644 → 1652：diff 从弹窗改成工作区页签 —— 五种 diff 页签的标题：单文件 diff 的
/// 「文件名（侧别）」与三种侧别（`diffModal.{tabTitle,tabStaged,tabUnstaged,tabWorking}`）、
/// 提交 / 合并变更（`commitDiff.{tabTitle,combinedTabTitle}`）、单文件历史
/// （`gitLog.fileHistory.tabTitle`）、磁盘对比（`fileViewer.compareTabTitle`）。
/// 1652 → 1659：并排 diff 改成两栏连续排行 + 中间连接带 —— 中间栏每处改动上「»」「«」与
/// 勾选框的悬停说明、整处丢弃的确认框（`gitCommit.{stageChangeTip,unstageChangeTip,
/// discardChangeTip,discardChangeTitle,discardChangeConfirm,toggleChangeTip}`），一侧为空时
/// 那一栏的「空文件」（`gitCommit.emptySide`）。
/// 1659 → 1768：合入远端 Git 项目授权与第三轮恢复出口、操作摘要及草稿历史文案。
/// 1768 → 1769：共享仓库写入阻挡错误展示来源项目名。
/// 1769 → 1782：终端区交互改进 —— 本地 shell 退出后的底部条（非 0 退出码、重新启动 /
/// Enter 提示 / 关闭：`paneGroup.{shellExitedCode,restart,restartHint,close}`）、回看时的
/// 「回到底部」浮钮（`terminal.scrollToBottom`）、设置页快捷键表新增「回看与缩放」组
/// （`settings.shortcuts.{scrollbackZoom,scrollPageUp,scrollPageDown,scrollTop,scrollBottom,
/// zoomIn,zoomOut,zoomReset}`）；`settings.shortcuts.footer` 改了措辞，条数不变。
/// 1782 → 1785：长文本转存新增「只在 AI 会话里」子开关
/// （`settings.clipboard.{longPasteAiOnlyTitle,longPasteAiOnlyDesc}`，`longPasteDesc` 改了措辞）、
/// 远程项目里右键 SSH 连接没法开新终端时的提示（`terminal.sshNewTerminalRemote`）；
/// `terminal.sshFooterHint` 补了 Ctrl+↵ 一截，条数不变。
/// 1785 → 1802：终端右键菜单补项 —— 链接的打开 / 复制（`terminal.{openLink,copyLink,
/// openFileLink,copyFilePath}`）、全选 / 查找 / 清除缓冲 / 保存缓冲与失败提示
/// （`terminal.{selectAll,find,clearBuffer,saveBuffer,saveBufferFailed}`）、不按修饰键悬停
/// 链接的提示（`terminal.linkHoverHint`）；页签右键菜单补项 —— 复制此终端 / 最大化 / 还原 /
/// 关闭其他 / 关闭右侧与它们的汇总确认文案（`paneGroup.{duplicate,maximize,restore,
/// closeOthers,closeToRight,closeSomeMessage,closeSomeAiMessage}`）。
/// 1802 → 1814：页签与分屏的键盘路径 —— 设置页快捷键表新增「标签与分屏」组与九条动作描述
/// （`settings.shortcuts.{tabsSplits,closeTab,toggleMaximize,reopenClosed,moveTabLeft,
/// moveTabRight,resizeLeft,resizeRight,resizeUp,resizeDown}`）、重新打开已关闭终端的菜单项与
/// 说明行（`paneGroup.{reopenClosed,reopenClosedDetail}`）；`settings.shortcuts.{nextPane,
/// prevPane}` 补了单页签时切分屏的说明、`paneGroup.{maximizePane,restorePane}` 加了快捷键
/// 占位符，条数不变。
/// 1814 → 1822：工作区交互一批 —— 未保存关闭的三选一（`fileViewer.{saveAndClose,
/// saveAllAndClose,dontSave}`）、移除项目确认框的终端说明
/// （`projectList.removeConfirm.{endsTerminals,endsTerminalsWithAi}`）、添加项目的两种
/// 路径错误（`projectList.{pathRequired,pathNotDirectory}`）、Ctrl+` 的快捷键描述
/// （`settings.shortcuts.toggleWorkbenchPage`）。
/// 1822 → 1826：文件树交互一批 —— 头部「全部折叠」按钮的 tooltip（`fileTree.header.collapseAll`）、
/// 文件页签右键「在文件树中定位」（`fileViewer.revealInFileTree`）与它定位不到时的两种就地提示
/// （`fileTree.reveal.{outsideRoot,notFound}`）。
/// 1826 → 1840：文件区一批 —— 本地删除进回收站的确认框与「无法移到回收站，是否永久删除」
/// （`fileTree.dialog.{trashFileTitle,trashFolderTitle,trashConfirmFile,trashConfirmFolder,trashOk,
/// permanentDeleteTitle,permanentDeleteUnsupported,permanentDeleteFailed,permanentDeleteOk}`、
/// `fileTree.operation.trashing`）；重新打开已关闭的页签与全都不在时的就地提示
/// （`fileViewer.{reopenClosedTab,reopenAllMissing}`）；页签跟随文件树删除 / 覆盖时的提示条
/// （`fileViewer.{deletedOnDisk,replacedOnDisk}`）。
/// 1840 → 1847：面板与引导一批 —— AI 历史面板的过滤框占位、无结果空态与行 tooltip 的右键提示
/// （`sessionList.{filterPlaceholder,filterEmpty,rowMenuHint}`）；首屏引导的拖放提示与「开启 AI
/// 状态精确感知」入口（`app.firstRun.{dropHint,enableHook}`）；注册 Hook 的一次性提示
/// （`app.hookHint.{title,message}`）。
/// 1847 → 1877：SSH 表单与更新提示一批 —— 连接表单的必填 / 端口就地提示
/// （`sshModal.{nameRequired,hostRequired,userRequired,portInvalid}`）与「测试连接」的按钮、
/// 成功 / 各类失败 / 过期说明（`sshModal.test.*` 17 条）；「发现新版本」弹窗
/// （`app.update.{dialogTitle,noNotes,download,ignore,later,ignoreHint}`）；「关于」页的更新说明
/// 与「不再忽略」（`settings.about.{releaseNotes,ignoredVersion,unignore}`）。
/// 1877 → 1899：快捷键自定义 —— 设置页「快捷键」的录制 / 解绑 / 恢复默认 / 冲突与合法性
/// 提示（`settings.shortcuts.{unbound,modified,resetOne,resetAll,resetAllConfirm,resetAllOk,
/// clickToChange,recording,recordingHint,readOnly,readOnlyTerminal,readOnlyDigits,
/// invalidNeedsModifier,invalidSystemKey,invalidReserved,invalidTypesChar,takenReadOnly,
/// takenInternal,conflict,conflictReplace,terminalWarning}`）与 mac 上终端占用的 ⌘← / ⌘→
/// （`settings.shortcuts.lineStartEnd`）；`settings.shortcuts.footer` 按实际让位行为改写，
/// `paneGroup.markerTooltip` / `search.shortcutHint` / `fileTree.header.searchTitle` 的
/// `{mod}+Shift+…` 改成从键位表取的占位符，条数不变。
/// 1899 → 1920（38 → 39 个命名空间）：SSH 交互浮层新增 `sshActivity` 命名空间 21 条 ——
/// pane 右上角按钮的 tooltip、悬浮框标题栏（标题 / 复制全部 / 清空 / 关闭）、记录头
/// （复制命令 / 复制输出 / 已复制 / 上传与下载两行 / cwd / 超时上限）与结尾状态行
/// （运行中 / 退出码 / 已结束 / 超时 / 连接阶段超时 / 错误 / 已中断 / 传输完成 / 截断说明）。
/// 1921 → 1926（issue #106）：单中转接入多台桌面端 —— 移动端面板新增「本机设备名称」
/// 输入项与说明（`mobileRelay.{desktopNameLabel,desktopNamePlaceholder,desktopNameHint}`），
/// 连接状态补两条配置/上限拒绝文案（`mobileRelay.status.{invalidDesktopId,roomLimitReached}`）。
/// 1926 → 1928：右键「SSH 连接」已连接状态灯的悬停提示文案
/// （`panels.statusDot.{ssh-connected,sshConnectedWith}`）。
/// 1928 → 1929：顶栏项目胶囊纳入右键 SSH 已连接项目（新增 `app.titleBar.sshConnected`，
/// 同步调整 `app.titleBar.noAiProjects` 空态描述）。
/// 1929 → 1931：终端 SSH 改走内置 russh，连接表单加「终端使用系统 OpenSSH 客户端」
/// 勾选项与说明（`sshModal.{useSystemSshLabel,useSystemSshHint}`）。
/// 1931 → 1937：右键「SSH 连接」改成接管终端（内置 russh）—— 接管中的右键「断开 SSH」、
/// 已在接管中 / 终端接不了两条提示、建连失败 / 取消 / 断线三条 toast
/// （`terminal.{sshDisconnect,sshAlreadyConnected,sshTakeoverUnavailable,sshConnectFailed,
/// sshConnectCancelled,sshConnectionLost}`）。
/// 1937 → 1958：用量统计下半区改 Tab（默认「请求日志」+「排行概览」），新增页签、列显隐、
/// 表格列名 / 速度估算说明、请求明细空态 / 截断提示 / hover 提示
/// （`usageStats.{tabs.*,columns.*,requestLogs.*}` 共 21 条）。
/// 1958 → 1961：请求日志新增「缓存命中率」列 —— 列名、表头口径说明、单元格分子分母提示
/// （`usageStats.{columns.cacheHitRate,columns.cacheHitRateTip,requestLogs.hitRateTip}`）。
/// 1961 → 1969：趋势图点柱下钻到当天 / 聚焦小时 —— 两条操作提示、三条柱子悬停提示、
/// 面包屑返回、底部「仅某小时」标签与取消（`usageStats.drill.*` 共 8 条）。
/// 1969 → 1971：项目列表 worktree 簇折叠切换胶囊的两条悬停提示
/// （`projectList.{worktreeToggleCollapse,worktreeToggleExpand}`）。
/// 1971 → 1970：worktree 自动识别添加为项目，worktree 管理弹窗下线「设为项目」/「已是项目」/
/// 「切换到项目」（改为整行点击切换），新增「当前」标与路径分支占位符，更新开终端图标提示
/// （移除 `worktree.{isProject,addAsProject,switchToProject}`，换入 `worktree.{current,branchDirPlaceholder,switchAfterCreate}`）。
/// 1970 → 1971：文件树头部「定位当前文件」钮的悬停提示（`fileTree.header.locateActive`）。
/// 1971 → 1989：项目块 UI 与交互升级 —— 栏头工具按钮提示（`projectList.header.*` 4 条）、
/// 行内筛选条（`projectList.filter.*` 6 条）、空列表引导卡（`projectList.empty.*` 2 条）、
/// 分组占位与操作提示（`projectList.group.*` 4 条）、行尾更多按钮与底部拖放区（`projectList.{row.moreTip,dropToRootEnd}` 2 条）。
/// 1991 → 1996：设置页复制粘贴新增终端剪贴板 (OSC 52) 读写权限分组
/// （`settings.clipboard.{osc52Section,osc52WriteTitle,osc52WriteDesc,osc52ReadTitle,osc52ReadDesc}`）。
/// 1996 → 2055：按需扩展（阶段 A，远程 Git helper 不再随包）—— 设置页新分页
/// （`settings.menu.extensions`）与页内说明 / 清单三态 / 四个服务器平台名 / 三类扩展的名称与用途 /
/// 体积 / 七种状态 / 按钮 / 离线包导入结果 / 下载源 / 十一种失败原因 / 下载提示 toast
/// （`settings.extensions.*` 56 条），托管 Git 部署缺 helper 的两条指路
/// （`gitHistory.{helperMissing,helperMissingNoReason}`）；`gitHistory.{deploymentFailed,
/// protocolMismatch,enableHelperPathHint}` 把「随包资源」改成本机扩展，条数不变。
/// 2055 → 2057：按需扩展阶段 B（SSH 工具 sidecar 不再随包）—— 「关联 SSH」时 ssh-tools 扩展
/// 下载失败的两条说明（`sshAssoc.{cliMissingError,cliMissingSavedNote}`）。
/// 2057 → 2061：按需扩展阶段 C（语法包）—— 文件预览的语法包下载提示条
/// （`fileViewer.{syntaxPackHint,syntaxPackDownload,syntaxPackDownloading,syntaxPackDismiss}`）。
/// 2061 → 2062：Git 面板发现仓库失败（没有仓库栏、也就没有 ↻）时的重试按钮
/// （`gitHistory.retryDiscovery`）。
/// 2062 → 2060：移除项目行 / worktree 子项行 / 分组行尾冗余的悬浮「···」更多操作按钮，
/// 收回不再使用的提示文案（`projectList.{group.moreTip,row.moreTip}`）。
/// 2060 → 2061：设置页删除自定义 Shell 改为就地二次确认，确认按钮的文案
/// （`settings.common.confirmDelete`）。
/// 2061 → 2063：Markdown 预览 / 会话正文代码块右上角的复制按钮
/// （`fileViewer.{copyCode,codeCopied}`）。
/// 2063 → 2070：设置页新分页「会话记录」（按 AI CLI 停用会话扫描）——
/// `settings.menu.aiSessions` + `settings.aiSessions.*` 6 条。
/// 2070 → 2073：扩展页四个平台的远程 Git helper 合成一张带平台下拉的卡片 ——
/// `settings.extensions.{gitHelperGroupName,gitHelperInstalled,statusFailedShort}`
/// （`gitHelperDesc` 同时去掉 `{platform}` 占位，改成不随平台变的说明）。
/// 2073 → 2075：看图页签默认原始尺寸、可缩放平移 —— 工具栏「原始大小」按钮与百分比上的
/// 操作提示（`fileViewer.{imageActualSize,imageViewHint}`；放大 / 缩小 / 适应窗口复用
/// `fileViewer.lightbox*`）。
/// 2075 → 2081：HTML / Markdown 文件页的大小上限做成设置项 —— 设置「外部编辑器」页的
/// `settings.editor.{previewGroup,previewMaxSizeTitle,previewMaxSizeDesc}` 与「文件过大」页
/// 的 `fileViewer.{tooLargeAdjustHint,tooLargeAdjust,tooLargeReload}`（`fileViewer.tooLarge`、
/// `diffModal.tooLarge`、`commitDiff.tooLarge` 改为带 `{limit}` 占位，条数不变）。
/// 2081 → 2083：Office 文档走系统预览处理器做只读预览，没有处理器 / 加载失败时的回落提示
/// （`fileViewer.{officePreviewUnavailable,officePreviewFailed}`）。
/// 2083 → 2084：快捷键表新增「开合 Git 变更面板」（Ctrl+Shift+G）的描述
/// （`settings.shortcuts.toggleGit`）。
/// 2084 → 2086：Git 抽屉最左边的 diff 吸附栏，标题栏两颗按钮的提示
/// （`diffModal.{dockOpenInTab,dockClose}`）。
/// 2086 → 2116（issue #113）：应用内在线更新 —— 边条下载/就绪提示、下载与校验进度、取消 / 后台 /
/// 重试、按平台分流的安装动作与提示、错误原因与后台完成/失败 toast（`app.update.*` 新增 30 条）；
/// `settings.extensions.sourceDesc` 同步写明下载源由扩展与在线更新共用，条数不变。
/// 2116 → 2121：AI 状态下终端右键新增「选择 SSH 连接」粘贴当前项目已关联连接名 —— 入口、空态、
/// 直达「关联 SSH」与底栏操作提示（`terminal.{sshSelect,sshSelectEmpty,sshSelectEmptyHint,
/// sshAssociate,sshSelectFooterHint}` 共 5 条）。
/// 2121 → 2185（39 → 40 个命名空间）：非终端 GUI Agent 会话页签 —— 新增 `agentSession`
/// 命名空间 60 条，项目右键「新建 AI 会话 (GUI)」1 条，历史面板「在 GUI 页签中续接 / Fork」2 条，
/// 快捷键表「新建 AI 会话（GUI 页签）」1 条。
/// 2185 → 2194：`agentSession` 对标 T3 Code 重构 Work Log 与复制/待办微件，新增 9 条文案。
/// 2194 → 2198：`agentSession` 接入 Antigravity (`agy acp`) 与推理强度选择器，新增 4 条文案（`defaultEffort` / `effortTip` / `modelTip` / `modeTip`）。
/// 2198 → 2210：`agentSession` 参考 T3 Code 完善 `/` 与 `$` 技能补全菜单、来源徽章与空态提示，新增 12 条文案。
/// 2210 → 2211：`agentSession` M0 迁入 `MessageScroller` 补 `jumpToLatest` 1 条文案。
/// 2211 → 2243：M1 视觉与消息外观设置（聊天面板 ⚙ 菜单与全局设置页双入口）、用户气泡折叠、消息操作行、回合状态条与代码块换行共补 32 条文案。
/// 2243 → 2288：M2/M3 工具运行组与内联 diff、交互卡与通知卡、计划批准与回滚文案。
/// 2288 → 2336：M4 完整 Composer（占位符、补全分组、排队卡管理、粘贴/拖放/图片预览、上下文窗口环、模型·effort 合并弹窗、权限模式说明、运行中 Enter 语义）共补 48 条文案。
/// 2336 → 2357：M5 第二档能力（历史分页加载、NEW 分隔线、引用与右键菜单、「回到此处」弹窗、会话内查找条与右侧消息导航 rail）共补 21 条文案。
/// 2357 → 2358：M6 收尾补齐新建会话 Worktree 创建失败报错的国际化文案（`agentSession.worktreeCreateFailed`）。
///
/// 2358 → 2359：「回到此处」后驱动无法从截断点续接上下文时的提示（`agentSession.rewindHereDoneContextReset`）。
///
/// 2359 → 2364：B0 功能缺陷修复，照 orca 文案补排队编辑冲突回填（`agentSession.queuedEdit{Changed,Gone}`）
/// 与草稿缺图提示（`agentSession.{imageNotBroughtBack,pastedImageNotBroughtBack,removeImageToSend,
/// removeImagesToSend}`），旧的 `agentSession.missingImageAttachment` 由 `imageNotBroughtBack` 取代（+6 −1）。
///
/// 2364 → 2395：B1 面板骨架与视觉 token 对齐 orca —— `agentSession` 补 ⚙ 下拉菜单（聊天设置 / 文字大小 /
/// 增减字号）、空态 / 加载中 / 加载失败态、pane 右键菜单（复制上下文 / 复制会话 ID / 关闭标签页）共 17 条，⚙ 自绘卡片
/// 下线删去 `appearanceSettings` / `fontSizeLabel` / `runningEnter{,Queue,Steer}Label` / `sessionClosed` 6 条；
/// 设置页聊天外观补字体、代码字号、行高、对比度、整体重置与两项行为开关共 20 条（+37 −6）。
///
/// 2395 → 2520：与 B1 并行开发的 B3（工具行 / 子代理行 / 交互卡对齐 orca）合入，两边增删的键互不重叠，按键三方
/// 合并后原样叠加。B3 自身：`agentSession` 工具运行句式、行动词、任务清单变化、子代理组与中断后继续 +102、
/// 旧 Work Log / PlanCard / 子代理卡文案 −13；交互卡 `prompt*` +42、旧审批 / 提问卡文案 −13；回合 diff 行与汇总卡
/// +6 −1，设置页「显示回合改动汇总」`settings.appearance.chatShowTurnDiffs{,Desc}` +2（净 +125）。
///
/// 2520 → 2523：B3 隐藏桌面 E2E 修复，审批记录里 Codex / agy 的内部工具名换成说人话的名字
/// （`agentSession.promptRecordTool{Command,FileChanges,Action}`，+3）。
///
/// 2523 → 2550：B2 消息与正文渲染对齐 orca —— `agentSession` 补代码块换行提示、压缩 / 清空分隔行与压缩前后
/// token 数、限流重试活动行 6 种句式、消息时间分档、发送失败、粘贴文本附件名、推理块进行中、操作行「滚到开头」、
/// 「回退对话和文件」与「会话空闲时可用」、发送中活动行（+27）；`rewindHereDesc` / `rewindHereOk` /
/// `rewindRestoreFilesLabel` / `statusWorking` 改文案不改键。两边增删的键互不重叠，原样叠加。
///
/// 2550 → 2558：B4 输入框对齐 orca —— 主圆钮改形与快捷键提示（`alternate{Steer,Queue,Interrupt}Hint`、
/// `previewSteerQueued`、`interruptAndSend`、`stopAgent`）、`+` 附件「Attach file」、占位文案
/// （`composerPlaceholder{QueueAfterStop,Edit}`）、权限四档按 agent 区分的名称与说明（`modeFullAccess` /
/// `mode*Desc*` 共 6 条新键）、Plan 芯片「Exit plan mode」、effort「Default」+17；运行中 / 连接中 / 停止中
/// 三种旧占位与插话占位 −4，下线的「切换权限模式 / 模型与推理强度」提示、「下一条消息生效」两条、
/// 旧 effort 标题 −5（`sentNotConfirmed` 本批加了又撤回，不计）；`modeManual` / `modeAcceptEdits` /
/// `modeAuto` / `modePlan` / `moreControlsTip` / `noMatchingModels` / `effortUnavailableHint` 等改文案不改键（+8）。
///
/// 2558 → 2570：B4 排队卡对齐 orca —— 卡头状态词（`queueStatus{Queued,Paused}`、`queuePausedCount`）、
/// Send all 与四种发不了的原因、「立即发送」三态 tooltip、删除、原地编辑「Editing message」与命令不能保存、
/// 「+N more / Show less」、拖动重排提示（+17）；主输入框编辑横幅、上移 / 下移、文字版「立即发送」、
/// 暂停横幅提示（−5）；`queuedCount` 改文案不改键（+12）。
///
/// 2570 → 2571：B4 新建会话对话框的首条消息输入框（`agentSession.newSessionFirstMessage`，+1）。
/// 2571 → 2583：B4 补全菜单、宿主斜杠命令、提示条与回复条对齐 orca —— 新增空结果
/// `noMatchingCommandOrSkill`、技能来源 `skillSource{Plugin,BuiltIn}`、宿主命令说明
/// `slash{Effort,Plan,Default}Desc` 与报错 `host{ModelUnsupported,ModelAmbiguous,ModelNotFound,
/// EffortUnsupported,EffortNotFound}`、提示条 `dismissNotice` / `pasteImageFailed` /
/// `hiddenCharsRemoved` / `hiddenKind{ZeroWidth,Bidi,Tag}`、回复条 `replyingTo` / `replyTargetYou` /
/// `replyJumpTip` / `replyMessageUnavailable` / `cancelReply`（+22）；删掉补全菜单标题行与 `@` 分组
/// （`mentionFiles` / `commandsAndSkills` / `skillMenuTitle` / `completionGroup{Recent,Files}`）、
/// 归并后不用的来源 `skillSource{App,Repo,System,Other}` 与旧 toast `attachImage`（−10）。
/// 2583 → 2591：B4 草稿与附件对齐 orca —— 长粘贴 pill `pastedTextPill` / `pasteNotSaved` /
/// `pasteNotSavedTip`、附件筛选 `attach{TooMany,Unreadable,TooLarge}`、拖放遮罩副标题
/// `dropFilesOverlayHint`、粘贴图片名 `pastedImageName`（+8；`dropFilesOverlay` 改文案）。
const EXPECTED_NAMESPACES: usize = 41;
/// 合入 B4 E2E 修复（`modeFullAccessNotLaunched`，+1）与 B5（+23）：2591 → 2615；B6（+39）→ 2654；
/// B5 E2E 修复（`modeFullAccessWithdrawn`、`hostEffortNoLevels`，+2）→ 2656；
/// B7（Goal、异步提问、侧聊、提示建议、数学公式，+33）→ 2689；
/// B6b（只读历史窗口、链接动作菜单、缺图 / 流式图片、旧模型折叠、草稿未保存，+19）→ 2708；
/// B8 文案收口（+16）→ 2724：回合 Diff 标题 `turnDiffTitle`、重启收尾提示 `noticeInterruptedOnRestart`、
/// 服务层原先写死中文的时间线提示 `notice{ConnectFailed,ForkContextDelivered,SendFailed,ReplyFailed,
/// StopTaskFailed,SetPermissionFailed,SetModelFailed,SetEffortFailed,ForkFallbackPortable,
/// RewindFallbackFresh,CodexLoginUrl,CodexLoginStarted,CodexLoginFailed}` 与 `rewindBlockedByRunning`。
/// 合入 main：2121 → 2124：终端里项目外的绝对路径 / 文件夹可 Ctrl+单击「打开所在位置」—— 右键菜单与悬停提示
/// （`terminal.{revealFileLink,copyPath,linkHoverHintReveal}` 共 3 条）。
/// （以上 main 侧 +3）→ 2727。
/// 预览版发版前 E2E 修复：缺图查看器里的「正在加载图片…」占位 `agentSession.imageLoading`（+1）→ 2728。
/// B9 技能加载状态（R1#24）：补全菜单的 `agentSession.skills{Loading,Checking,LoadFailed,Retry}`（+4）
/// → 2732；`noMatchingCommand` / `noMatchingSkill` 照 orca 改文案不改键。
/// B9 输入框图片 chip（R1#18）：`agentSession.{imageChipLabel,imageChipRemoved}`（+2）→ 2734。
/// GUI AI 入口合并进 `+` 胶囊分组菜单并下线多余的新建弹窗：新增 `terminalArea.{guiSessions,manageShort}`、
/// `paneGroup.{reopenClosedCompact,reopenClosedNote}`、`agentSession.noAvailableGuiDriver`（+5），
/// 回收下线弹窗与页签星芒钮专用键 `agentSession.{branchRequired,createButton,newSessionFirstMessage,
/// newSessionTip,newSessionTitle,selectDriver,targetProject,useWorktree,worktreeBranchHint,
/// worktreeCreateFailed}`（−10）→ 2729。
/// 设置 →「关于」支持预览版升级开关与预览版徽标：`settings.about.{prereleaseBadge,prereleaseTitle,prereleaseDesc}`（+3）→ 2732。
/// GUI 会话输入框下方订阅额度条：`agentSession.quota*`（+11）→ 2743。
/// GUI 会话上下文窗口环与浮卡对齐 orca：`agentSession.{contextDeferredNote,contextEstimatedNote}`（+2），
/// `contextUsageTitle` 改文案，回收不再使用的累计用量键 `context{CacheLabel,CostLabel,InputLabel,OutputLabel,UsedOf}`（−5）→ 2740。
/// 文件块标题栏支持点击折叠/展开文件块：`fileTree.header.{collapsePanel,expandPanel}`（+2）→ 2742。
/// GUI 会话接入 pi（`pi --mode rpc`）：续接时找不到会话文件的提示 `agentSession.noticePiSessionMissing`（+1）→ 2743。
/// 项目外的文件在文件页只读打开（GUI 会话工具行 / 链接点开 `~/.claude` 等）：`fileViewer.externalReadOnly`（+1）→ 2744。
/// 移除设置 → 外观「AI 聊天界面」板块并将「运行中按 Enter」迁入设置 → 快捷键：回收
/// `settings.appearance.chat*`（−36），新增 `settings.shortcuts.{aiChat,chatRunningEnter,
/// chatRunningEnterDesc,chatEnterQueue,chatEnterSteer}`（+5）→ 2713。
/// GUI 会话输入框去掉提示建议的 Tab 键帽（Tab / → 接受照旧）：回收 `agentSession.promptSuggestionAccept`（−1）→ 2712。
/// 会话跟着 agent 进 git worktree：输入框底部工作目录 chip `agentSession.workspace*`（+11）、
/// worktree 项目里的「关联」页签组 `terminalArea.{linkedGroupLabel,linkedGroupTip,linkedTabTip,showInOwner}`（+4）、
/// 会话面板合并 worktree 子项目的会话 `sessionList.worktreeBadgeTitle`（+1）→ 2728。
/// 对标 T3 Code 完善 GUI 会话输入框贴图逻辑：异步图片准备 / 取消 / 格式与压缩错误 / 数量与总量上限 /
/// 等待图片就绪后自动发送横幅（`agentSession.{imagePreparing,cancelPreparingImage,imageUnreadable,
/// imageUnsupportedFormat,imageTooLargeAfterCompress,imageCountLimit,imageTotalSizeLimit,
/// heldSendPreparingOne,heldSendPreparingMany,heldSendCancelHint,removeImagesTotalTooLarge}`，+11）→ 2739。
/// 移除项目右键「新建 AI 会话 (GUI)」子菜单（入口已有 `+` 胶囊与快捷键）：回收
/// `projectList.menu.newAgentSession`（−1）→ 2738。
/// GUI 会话分支芯片点击改为弹出 Worktree 管理（切换 / 新建 worktree 作用在会话工作目录）：
/// 新增 `worktree.switchSessionAfterCreate` 与芯片右键菜单 `agentSession.workspaceCopyBranch`（+2），
/// 回收不再使用的 `agentSession.workspaceBranchTip`（−1），`workspace{PickerHeader,SwitchTip,LockedTip}`
/// 改文案不改键 → 2739。
/// worktree「关联」页签组补上「+」新建（归本 worktree 项目）：`terminalArea.linkedNewTip`（+1）→ 2740。
/// 关联页签并进 worktree 自己的第一个分组、「关联」改成页签内徽标：回收组标签的提示
/// `terminalArea.linkedGroupTip`（−1，说明并进 `linkedTabTip`，改文案不改键）→ 2739。
/// 移除 GUI 会话右上角的「在终端打开」图标钮：回收 `agentSession.openInTerminal`（−1）→ 2738。
/// 项目块新增「隐藏非工作的项目」开关、项目固定（Pin）图标与无工作项目轻空态：
/// 新增 `projectList.header.{hideNonWorkingTip,showAllProjectsTip}`、`projectList.pin.{pinTip,unpinTip}`
/// 与 `projectList.workingEmpty.{title,hint,showAll}`（+7）→ 2745。
/// 文件页保存前核对磁盘，被外部改过就不写：提示条的 `fileViewer.saveBlockedByChange`（+1）→ 2746。
/// 同一个数据目录只许一个实例：叫不出已开窗口时的系统提示框 `app.instanceUnreachable`（+1）→ 2747。
/// 终端右侧的 SSH 文件面板（40 → 41 个命名空间）：新增 `sshFiles` 命名空间 28 条，
/// 上传 / 下载 / 同名冲突复用 `fileTree` 的（+28）→ 2775。
/// worktree 项目里的子代理页签（只读地看它自己的记录）：页签徽标与提示
/// `terminalArea.{subagentTabLabel,subagentTabTip}`，底部那一行与两种空态
/// `agentSession.subagent{ReadOnly,WaitsInMain,ToMain,WaitingTitle,WaitingSubtitle,MissingTitle,MissingSubtitle}`
/// （+9）→ 2784。
const EXPECTED_ENTRIES_PER_LANG: usize = 2784;
/// TS 侧 `locales/index.ts` 收编的全部命名空间，手抄一份放这里做交叉验证 ——
/// 只信生成器的话，「某个 ns 文件整体没被读到」这种错会一起漏过去。
const TS_NAMESPACES: &[&str] = &[
    "agentSession",
    "app",
    "commandLibrary",
    "commitDiff",
    "diffModal",
    "envVars",
    "externalLink",
    "fileTree",
    "fileViewer",
    "gitBranch",
    "gitChanges",
    "gitCommit",
    "gitGutter",
    "gitHistory",
    "gitHistoryContent",
    "gitLog",
    "gitStash",
    "markerList",
    "mobileRelay",
    "paneGroup",
    "panels",
    "projectList",
    "projectSwitcher",
    "prompt",
    "remoteProject",
    "search",
    "sessionList",
    "sessionViewer",
    "settings",
    "sshActivity",
    "sshFiles",
    "sshAssoc",
    "sshModal",
    "terminal",
    "terminalArea",
    "terminalSearch",
    "time",
    "toast",
    "updateChecker",
    "usageStats",
    "worktree",
];

fn keys(ns: &Namespace, locale: Locale) -> BTreeSet<&'static str> {
    ns.entries(locale).iter().map(|(k, _)| *k).collect()
}

/// 取 `{name}` 占位符集合，正则等价于 TS 侧 store.ts 的 `/\{(\w+)\}/g`
fn placeholders(s: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{'
            && let Some(rel) = s[i + 1..].find('}')
        {
            let name = &s[i + 1..i + 1 + rel];
            if !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                out.insert(name.to_string());
                i += rel + 2;
                continue;
            }
        }
        i += s[i..].chars().next().map(char::len_utf8).unwrap_or(1);
    }
    out
}

// ---------------------------------------------------------------------------
// 1. 规模对账
// ---------------------------------------------------------------------------

#[test]
fn namespace_and_entry_counts_match_ts_side() {
    assert_eq!(
        namespaces().len(),
        EXPECTED_NAMESPACES,
        "命名空间数量与 TS 侧对不上：改了字典就重跑 tools/gen_from_ts.mjs 并更新本常量"
    );
    assert_eq!(dict::NAMESPACE_COUNT, EXPECTED_NAMESPACES);
    assert_eq!(dict::ZH_ENTRY_COUNT, EXPECTED_ENTRIES_PER_LANG);
    assert_eq!(dict::EN_ENTRY_COUNT, EXPECTED_ENTRIES_PER_LANG);

    let zh: usize = namespaces().iter().map(|n| n.zh.len()).sum();
    let en: usize = namespaces().iter().map(|n| n.en.len()).sum();
    assert_eq!(zh, EXPECTED_ENTRIES_PER_LANG, "中文条目总数漂移");
    assert_eq!(en, EXPECTED_ENTRIES_PER_LANG, "英文条目总数漂移");
}

#[test]
fn namespace_names_match_ts_index() {
    let actual: BTreeSet<&str> = namespaces().iter().map(|n| n.name).collect();
    let expected: BTreeSet<&str> = TS_NAMESPACES.iter().copied().collect();
    let missing: Vec<_> = expected.difference(&actual).collect();
    let extra: Vec<_> = actual.difference(&expected).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "命名空间与 TS 侧 locales/index.ts 对不上 —— 缺失 {missing:?}，多出 {extra:?}"
    );
}

// ---------------------------------------------------------------------------
// 2. 两语言一致性
// ---------------------------------------------------------------------------

#[test]
fn zh_and_en_have_identical_key_sets() {
    let mut gaps: Vec<String> = Vec::new();
    for ns in namespaces() {
        let zh = keys(ns, Locale::Zh);
        let en = keys(ns, Locale::En);
        for k in zh.difference(&en) {
            gaps.push(format!("{}.{k}  en 缺失", ns.name));
        }
        for k in en.difference(&zh) {
            gaps.push(format!("{}.{k}  zh 缺失", ns.name));
        }
    }
    assert!(
        gaps.is_empty(),
        "两语言 key 集合不一致（{} 处）：\n{}",
        gaps.len(),
        gaps.join("\n")
    );
}

#[test]
fn placeholders_agree_across_languages() {
    let mut bad: Vec<String> = Vec::new();
    for ns in namespaces() {
        let en: BTreeMap<&str, &str> = ns.en.iter().copied().collect();
        for (k, zh_text) in ns.zh {
            let Some(en_text) = en.get(k) else { continue };
            let a = placeholders(zh_text);
            let b = placeholders(en_text);
            if a != b {
                bad.push(format!("{}.{k}  zh={a:?} en={b:?}", ns.name));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "占位符两语言不一致（{} 处）：\n{}",
        bad.len(),
        bad.join("\n")
    );
}

#[test]
fn no_empty_messages() {
    let mut empty: Vec<String> = Vec::new();
    for ns in namespaces() {
        for locale in Locale::ALL {
            for (k, v) in ns.entries(locale) {
                if v.trim().is_empty() {
                    empty.push(format!("{} {}.{k}", locale.code(), ns.name));
                }
            }
        }
    }
    assert!(empty.is_empty(), "存在空文案：\n{}", empty.join("\n"));
}

/// 占位符名必须是 `\w+`，否则 [`mt_i18n::interpolate`] 认不出来会原样显示。
/// 顺带确认字典里没有 `{}`、`{ name }` 这类写不进插值的形态。
#[test]
fn every_brace_in_dictionary_is_a_valid_placeholder() {
    let mut bad: Vec<String> = Vec::new();
    for ns in namespaces() {
        for locale in Locale::ALL {
            for (k, v) in ns.entries(locale) {
                let braces = v.matches('{').count();
                if braces != placeholders(v).len() && braces > 0 {
                    // 允许同名占位符重复出现，只有「花括号数 > 去重后占位符数」
                    // 且确实存在解析不出来的花括号时才算问题
                    let mut recovered = 0usize;
                    for name in placeholders(v) {
                        recovered += v.matches(&format!("{{{name}}}")).count();
                    }
                    if recovered != braces {
                        bad.push(format!("{} {}.{k}: {v:?}", locale.code(), ns.name));
                    }
                }
            }
        }
    }
    assert!(
        bad.is_empty(),
        "字典里有解析不出的花括号：\n{}",
        bad.join("\n")
    );
}

// ---------------------------------------------------------------------------
// 3. 数据布局（t() 的二分查找依赖它）
// ---------------------------------------------------------------------------

#[test]
fn tables_are_sorted_for_binary_search() {
    assert!(
        namespaces().windows(2).all(|w| w[0].name < w[1].name),
        "命名空间未按 name 升序，namespace() 的二分会查不到"
    );
    for ns in namespaces() {
        for locale in Locale::ALL {
            let table = ns.entries(locale);
            assert!(
                table.windows(2).all(|w| w[0].0 < w[1].0),
                "{} / {} 的 key 未升序或有重复，Namespace::get 的二分会查不到",
                ns.name,
                locale.code()
            );
        }
    }
}

/// 逐条走一遍公共 API，确认每个 key 在两种语言下都真能查出来 ——
/// 排序断言是间接证明，这个是直接证明。
#[test]
fn every_key_is_reachable_through_public_api() {
    for ns in namespaces() {
        for locale in Locale::ALL {
            for (k, v) in ns.entries(locale) {
                assert_eq!(
                    lookup(locale, ns.name, k),
                    Some(*v),
                    "{}.{k} 查不到",
                    ns.name
                );
                assert_eq!(t_in(locale, ns.name, k), *v);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 4. 抽样验收：几条有代表性的真实文案
// ---------------------------------------------------------------------------

#[test]
fn sampled_messages_survived_the_conversion() {
    // 普通条目
    assert_eq!(t_in(Locale::Zh, "app", "menu.settings"), "设置");
    assert_eq!(t_in(Locale::En, "app", "menu.settings"), "Settings");
    // 三层嵌套 key
    assert_eq!(
        t_in(Locale::En, "app", "titleBar.status.idle"),
        "No AI sessions running"
    );
    // 含换行与多占位符的长文案（TS 里写的是 \n 转义，转换后必须仍是真换行）
    let zh = t_in(Locale::Zh, "app", "closeConfirm.messageWithSessions");
    assert!(zh.contains('\n'), "换行没保住：{zh:?}");
    assert!(zh.contains("{count}") && zh.contains("{names}"));
    // 含反引号与半角引号的条目（Rust 字面量转义正确性）
    assert!(t_in(Locale::Zh, "envVars", "error.reservedWslenv").starts_with('`'));
    assert!(t_in(Locale::Zh, "fileTree", "dialog.deleteConfirmFile").contains('"'));
}

#[test]
fn interpolation_end_to_end() {
    assert_eq!(
        t_args_in(Locale::Zh, "time", "minutesAgo", &[("n", "5")]),
        "5 分钟前"
    );
    assert_eq!(
        t_args_in(Locale::En, "time", "minutesAgo", &[("n", "5")]),
        "5 min ago"
    );
    let s = t_args_in(
        Locale::Zh,
        "app",
        "closeConfirm.messageWithSessions",
        &[("count", "2"), ("names", "claude\ncodex")],
    );
    assert!(s.contains("还有 2 个 AI 会话"));
    assert!(s.contains("claude\ncodex"));
    assert!(!s.contains('{'), "占位符没换干净：{s:?}");
}

#[test]
fn path_form_matches_two_arg_form() {
    // t_path 走全局语言，这里显式对齐：只断言两种写法结果相同即可，
    // 不假设当前全局语言是什么（避免与其它并行用例互踩）。
    assert_eq!(
        t_path("app.menu.settings"),
        t_in(mt_i18n::locale(), "app", "menu.settings")
    );
    assert_eq!(namespace("app").map(|n| n.name), Some("app"));
    assert!(namespace("nope").is_none());
}

/// 回落链：英文缺条目回落中文（release 语义），未知 key 原样返回。
/// 这两条在 debug 下会触发 `debug_assert`，所以只在 release 测试里跑。
#[test]
#[cfg(not(debug_assertions))]
fn fallback_chain_in_release() {
    assert_eq!(t_in(Locale::En, "app", "no_such_key"), "no_such_key");
    assert_eq!(t_in(Locale::Zh, "no_such_ns", "k"), "k");
}

/// 插值不改动不含占位符的文案，逐条验证（防止插值实现把某些字符吃掉）
#[test]
fn interpolate_is_identity_without_args() {
    for ns in namespaces() {
        for locale in Locale::ALL {
            for (_, v) in ns.entries(locale) {
                assert_eq!(&interpolate(v, &[]), v);
                // 给一个不匹配任何占位符的参数，文案也必须原样输出
                assert_eq!(&interpolate(v, &[("__nope__", "x")]), v);
            }
        }
    }
}
