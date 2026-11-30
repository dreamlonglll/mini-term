<p align="center">
  <img src="docs/icon.png" width="128" height="128" alt="Mini-Term Logo">
</p>

<h1 align="center">Mini-Term</h1>

<p align="center">
  <strong>为 AI 时代打造的桌面终端管理器</strong><br>
  多项目 · 多标签 · 递归分屏 · AI 状态感知 · SSH 远程 · Git Worktree · 手机远程看 AI
</p>

<p align="center">
  <strong>简体中文</strong> · <a href="README.en.md">English</a>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/version-1.14.10-blue" alt="version">
  <img src="https://img.shields.io/badge/platform-Windows-0078D4" alt="platform">
  <img src="https://img.shields.io/badge/macOS%20%7C%20Linux-experimental-lightgrey" alt="platform-experimental">
  <img src="https://img.shields.io/badge/GPUI-native-8A2BE2" alt="gpui">
  <img src="https://img.shields.io/badge/Rust-1.95%2B-dea584" alt="rust">
  <img src="https://img.shields.io/badge/license-MIT-green" alt="license">
</p>

<p align="center">
  <a href="https://github.com/dreamlonglll/mini-term/releases">下载安装包</a> ·
  <a href="docs/features.zh-CN.md">完整功能清单</a> ·
  <a href="docs/deploy-relay.zh-CN.md">中转部署</a>
</p>

https://github.com/user-attachments/assets/8a9c1dca-7289-4ab6-af1f-5158df7368a4

<p align="center">
  <sub>▶ 点击播放，可随时暂停、继续、拖动进度（有配乐，可在播放器里打开声音）· <a href="docs/promo/mini-term-promo.mp4">下载 1080p 原文件</a> · 画面由 <a href="tools/promo/">e2e 脚本</a>驱动真实应用、用仓库自带皮肤 <a href="theme/">Blue Hour / Morning Mist</a> 实拍（演示项目与 AI 会话为脚本模拟）</sub>
</p>


**GPUI 原生实现**：Rust 原生渲染、单进程，界面不依赖 WebView2（只有 HTML / PDF 预览按需调用系统 WebView，缺失时回落简版渲染或打开提示）。

> 早期的 Tauri + React 实现已于 v1.0.0-beta 后从仓库移除并停止发布（历史版本安装包仍可在旧 Release 下载，源码看 git 历史）。

---

## 适用人群

- **多项目拥有者**
- **VsCode 风格爱好者**
- **终端爱好者**

![主界面](docs/screenshots/main.png)

---



## 一堆为「跟 AI 一起工作」调过的细节

| 功能                 | 描述                                                         |
|:--|---|
| **AI事件通知** | 直接接入 **Claude Code / Codex / Grok Build / oh-my-pi / pi / Antigravity CLI / OpenCode 官方 Hook API**（oh-my-pi、pi 与 OpenCode 走各自的进程内扩展 / 插件机制，OpenCode 只支持 2.x），使用轮询作为兜底。<br />注意：windows端的 GrokBuild 需要将本程序安装到`非空格`目录，才能保证hook功能正常<br />Windows 下卸载 Mini-Term 时会自动摘掉它写进各家 AI 工具配置里的 hook 条目（升级安装不动） |
| **外置主题包** | 兼容 Dream Skin 格式的皮肤：文件夹或 zip 导入、manifest 的 sha256 校验、改文件即热重载；皮肤可自带背景图，终端随之透明化压在氛围层上。外链一律走同一道闸（禁 `@import`，指向包外的引用全拒）。点「更多皮肤」直达仓库 [`theme/`](theme/) 皮肤库（现有 Blue Hour 蓝调时分、雨光、暮紫鎏金等五款深色，Morning Mist 晨雾、晨曦云庭、澄空清吟等五款浅色，共十款），挑一份下载后导入即用；想自己做一份，字段说明在 [`docs/theme-pack-example/`](docs/theme-pack-example/) |
| **手机端支持** | 手机上实时看桌面 AI 会话的对话镜像：GFM 表格与代码块一键复制，连续的工具调用折叠成「工具调用 N 次」（读写了哪些文件、跑了什么命令），底部显示「AI 工作中 / 等你处理」，系统注入噪声自动滤掉；可直接给 AI 发指令、点选作答它的提问，输入框支持 `@` 引用项目文件与 `/` 插入技能命令；可切到只读的实时终端视图看桌面画面，底部应急按键条（Esc / Tab / 方向键 / Ctrl+C 等）直接发到桌面终端；首页「历史」标签按项目浏览本机历史会话，点「继续对话」由桌面端在后台新开终端续接（已在运行的会话直接进入实时镜像）。同一中转支持接入**多台桌面端**（各台电脑可自定义设备名，独立绑定一部手机、互不干扰），手机端顶部可随时在多台已配对电脑间切换，也支持按 `/?desktop=<id>` 分别收藏书签或多标签并行打开。Android 返回手势逐级退出（终端视图 → 对话 → 列表），断线重连时停在原页面、已加载的更早消息不丢。<br />**前提**：中转要跑在**你自己的**服务器上（1C1G 足够，Docker 一条命令起，另需一个解析到它的域名做 TLS）。见[部署文档](docs/deploy-relay.zh-CN.md)。 |
| **远程通知** | 人不在电脑前也不漏：AI 任务完成、或停下来等你批权限 / 填表单 / 因 API 错误中断时，推送到手机。「设置 → AI → 远程通知」里多选渠道：**Bark**（直接粘贴 App 里的推送地址即可）、**Telegram** 机器人、**通用 Webhook**（JSON 模板，ntfy / Server酱 / 企业微信 / 飞书 / 钉钉 / Gotify / Discord 都能接），每个渠道可一键测试发送。配了移动端中转时通知附带手机端链接，点开直接进入该会话的对话镜像；推送只含项目名、AI 名与终端名，凭据加密保存 |
| **费用统计** | 顶栏「统计」打开使用统计面板：Claude Code / Codex / Grok / Antigravity CLI 的**成本、调用、会话数**多维聚合，按日 / 按小时趋势图，模型、项目排行与 Top 会话，范围和口径随手切；自定义范围可精确到时分秒，同一天内的范围按小时出图；**趋势图可点**：多日视图点某天下钻到当天按小时，再点某小时把下方明细聚焦到该小时，面包屑逐级返回；趋势图下方「请求日志」逐条列出每次调用的时间、应用、供应商、模型、成本、输入 / 输出 / 缓存 token、缓存命中率与估算速度，列可显隐，点行查看所属会话。<br />数据计算方式参考 ccusage 项目 [ccusage/ccusage: npx ccusage](https://github.com/ccusage/ccusage) |
| **历史会话** | 会话面板读取 Claude / Codex / Grok / pi / oh-my-pi / Antigravity CLI 的历史记录，右键续接或复制恢复命令；右键「删除会话」直接删除磁盘上的原始记录（oh-my-pi 与 Antigravity CLI 不支持删除），确认框列出每条路径，能确认正在运行的会话会被拦下。Claude / Codex / Antigravity CLI 覆盖本机、WSL 与 SSH 远程，Grok / pi / oh-my-pi 只覆盖本机；平铺列表单击即查看，可按标题与 agent 过滤。「设置 → AI → 会话记录」可按 AI CLI 停用扫描：没在用的那几家不再读它们的目录，历史、用量统计与手机端历史只查在用的几家（状态灯、Hook 与续接不受影响） |
| **SSH支持** | **SSH 远程项目** — 服务器上的目录直接添加成项目（项目列表底部「添加远程项目」，还没有 SSH 连接时在弹窗里就地新建）：文件树经 SFTP 懒加载，终端经内置 SSH 客户端直连并自动落到项目目录，断线后覆盖层一键重连，远程机器上的 Claude / Codex / Antigravity CLI 历史会话也能读出正文。远程缓存键掺入连接 id，两台服务器上的同名路径不会串数据；连接管理弹窗按分组归类，连接可拖拽排序 / 换组、一键复制，密码加密保存，表单就地校验，「测试连接」用当前填的值试连并逐种认证方式给出结果；终端右键「SSH 连接」弹出可搜索的**快速连接面板**（每行带 `user@host:port` 与认证方式，分组可折叠，↑↓ 选、↵ 直连；终端进入 AI 会话后不出这一项），选中后**内置 SSH 客户端接管当前终端**：本地 shell 挂起，断开后还原接管前的屏幕，首见主机密钥、密码、OTP 与私钥口令都在终端里问并等你输入，接管中右键「断开 SSH」；需要 `~/.ssh/config`、`ProxyJump` 或默认私钥的连接勾选「终端使用系统 OpenSSH 客户端」即回到 ssh.exe；内置 SSH 连接依次试连接里配的私钥、ssh-agent、已存密码，私钥读不了时回落到已存密码；`~/.ssh` 里只读写 `known_hosts`，不读 `~/.ssh/config`、不碰默认私钥 <br /><br />**WSL 支持** — `\\wsl$\<distro>\<path>` 直接当项目根，自动改用 `wsl.exe --cd` 启动，`pwd` 真的落在 WSL 里而不是 `C:\Windows`；Windows 下还能直接读 WSL 发行版内的 Claude / Codex / Antigravity CLI 会话历史<br /><br />**供Agent调用** 通过内置Skill，允许AI通过SSH远程执行服务器命令。 项目右键「关联 SSH」勾选连接即按项目启用，也可整组关联（组内后加的连接自动生效）；AI 调用后终端组标题栏「查找」左边出现 **SSH 按钮**，点开悬浮框实时查看 AI 发出的命令原文、服务器原样输出与退出码（上传 / 下载显示路径与字节数） |
| **Markdown 预览** | 文件树点开 `.md` 即按块虚拟化渲染（长文档滚动不重排整篇）：```` ```mermaid ```` 围栏纯 Rust 渲染成图表（不依赖浏览器 / Node，跟随亮暗主题，出错退回代码块；点击图表整窗放大，滚轮缩放、拖动平移）、本地与网络图片、GFM 表格、链接按四类处置（外链先确认、锚点滚到标题、本地文件开新页签），行内代码按主题强调色显示（橙字深底）；顶层标题两条以上时左侧出**目录栏**，点击跳到章节、当前章节随滚动高亮，工具栏「目录」开合所有页签共用、跨启动记住；代码块右上角一键复制，文首的 YAML / TOML frontmatter 显示成代码块，不再被当成分隔线和标题 |
| **HTML 预览** | 本地 `.html` 用系统 WebView（Windows 为 WebView2）真渲染，CSS 与脚本照跑、效果与浏览器一致，相对路径的样式 / 脚本 / 图片按项目目录加载，改完源码未保存也能切预览看效果；外链先确认再交浏览器，链到本地文件作为新页签打开，页面脚本读不到项目里的其它文件。WebView 不可用或 Linux 上回落简版渲染 |
| **PDF 预览** | 文件树点开本地 `.pdf` 直接在页签里看，用系统 WebView 自带的阅读器显示（Windows 为 WebView2 内置的 Edge 阅读器），书签目录、页码跳转、搜索、缩放现成可用；文件在盘上被改写后自动重载，工具栏一键「使用默认工具打开」；页面只拿得到这份文档本身。WebView 不可用、Linux 或远程 PDF 时给出打开 / 下载提示 |
| **Office 预览** | Windows 上文件树点开本地 Word / Excel / PowerPoint / Visio 文档（`docx`、`xlsx`、`pptx` 等）直接在页签里只读预览，交给系统为该类型注册的预览处理器 —— 与资源管理器「预览窗格」同一套，装了 Microsoft Office 就是 Office 自己的渲染；处理器在 Office 自己的进程里跑、不进 mini-term 进程，文件在盘上被改写后自动重载，工具栏一键「使用默认工具打开」去编辑。没装 Office、含宏的格式、远程文档或其它平台给出打开 / 下载提示 |
| **终端页签** | 页签最左按 shell 显示图标（pwsh / Windows PowerShell / cmd / bash / zsh / fish / nu / WSL 各一枚），**标题跟随 shell 报的窗口标题**：oh-my-posh 的当前目录直接缀在 shell 名后，几个同名 pwsh 一眼分清；shell 自己的默认标题不显示、AI 会话跑着时只留品牌图标，可在「终端」设置里关闭。**AI 停下来等你**（批权限、填表单、这一轮因 API 错误结束）时状态灯亮橙色叹号，与「做完了」的绿勾、「在跑」的转圈分得开，项目行、悬停预览、边条徽标同一口径；做完了还没看的页签在关闭钮的位置留一颗绿点，点进去才消。工作台页签与终端页签两层分明：只有页级保留强调色顶线，终端页签是圆角胶囊，关闭按钮悬停才现身；多分屏时键盘焦点所在那组的激活页签底部有一条强调色细线，一眼看出敲字会进哪个终端 |
| **Nerd Font 图标** | 终端内置 Symbols Nerd Font：终端字体缺图标时自动补上，starship / oh-my-posh / AI CLI 状态栏里的图标不再显示成方块，不必另装 Nerd Font 补丁版字体；powerline 三角、半圆端帽按格子直接绘制，撑满整行、与色段无缝衔接。终端字体本身就是 Nerd Font 时画面不变 |
| **终端中文字体** | 「终端」设置可单独指定中文字体（如终端字体 `JetBrains Mono` + 中文字体 `Sarasa Fixed SC`）：英文、数字与列宽仍由终端字体决定，留空沿用默认回退 |
| **Git集成** | 对标 JetBrains IDEA 的 Git 面板，更改与提交历史上下同屏：**分支弹窗**（搜索、最近、本地 / 远程分组，检出 / 新建 / 合并 / 变基 / 重命名 / 删除，本地改动与目标分支冲突时「贮藏后检出」）；Fetch、拉取方式（跟随 git 配置 / 合并 / 变基 / 仅快进），推送先列出待推送提交再确认；diff 在编辑区开**页签**，并排视图两栏各自连续、中间**连接带**标出对应改动，**按块或勾选行暂存 / 取消暂存 / 丢弃**，折叠的上下文可展开，正文可拖选复制；冲突文件一键采用我方 / 对方，或**逐段解决**（每段选当前 / 对方 / 两者都要），合并 / 变基进行中有状态条可继续或中止；提交历史带拓扑图，右键拣选 / 还原 / 重置 / 撤销提交 / 改消息 / 打标签，可按文本、作者、`path:` 过滤，**可多选提交合并查看改动文件**（对标 IDEA Log）；单击提交在 Git 抽屉左侧展开**提交详情栏**（可拖宽，含提交者、父提交、所在分支与逐文件增删行数）；改动文件按目录分组成树（单链目录压缩、目录带文件数）；单文件历史、贮藏列表、编辑器行号旁的变更标记与 blame 注解列；外部 git 操作自动刷新。另支持 **Worktree 管理**（对项目右键 → Worktree 管理）；十万级提交、上千分支、两万项改动的大仓库也流畅不卡。**SSH 远程项目**按项目授权后同样可用（见下文[远端 Git helper](#远端-git-helper)） |
| **文件编码** | GBK / GB18030、Big5、Shift_JIS、带 BOM 的 UTF-16 等非 UTF-8 文件自动识别编码，按原编码编辑和写回（某个字符没法用原编码保存时拒绝保存，并指出是第几行），Git diff、行号旁变更标记与 blame 同样按识别出的编码显示；无法无损解码的文件只读打开。文件被外部修改时，提示条可「对比」磁盘版本与未保存修改，或「保留我的」继续编辑 |
| **按需扩展** | 远端 Git helper、SSH 工具（`mt-ssh-cli` / `mt-ssh-mcp`）与 16 种大体积语法高亮包不再打进主安装包，用到时再按需下载（安装包明显瘦身；未装语法包时对应语言按纯文本显示，装好后当场热加载重着色、不用重启）。在「设置 → 扩展」逐个或一键下载、切换镜像下载源或导入离线扩展包（`Mini-Term_*_<平台>-extensions.zip`），任何来源下载的文件都按随包清单 `extensions.json` 校验大小与 SHA-256，详见[完整功能清单](docs/features.zh-CN.md#按需扩展) |
| **终端剪贴板（OSC 52）** | SSH、tmux、screen 与全屏 TUI 里的复制经 OSC 52 直接进本机剪贴板；读取剪贴板默认关闭，可在「设置 → 终端」单独开启 |
| **长文本粘贴** | 剪贴板 ≥10 行或 ≥2000 字符时自动转存临时 `.txt`，粘贴带引号的路径——AI 工具不必硬吞超长内容；默认只在 AI 会话里转存，普通 shell 里粘到的就是原文 |
| **图片粘贴** | 剪贴板里有截图自动检测，存成临时 PNG 并粘路径，兼容 PinPix 等非标准格式； |
| **远程自动落地** | 上面两种粘贴在 SSH 远程项目里会经 SFTP 传到远端再粘**远端**路径；WSL 项目自动把 `C:\...` 换算成 `/mnt/c/...` |
| **文件拖拽** | 从文件树或资源管理器拖文件到终端，插入带引号的绝对路径，精准落到目标分屏 |
| **命令库** | 终端控制条「命令」钮（或 `Ctrl+Shift+K`）弹出全局命令库：常用命令按分组保存，点一下写进当前终端并回车，`Ctrl+↵` / `Ctrl+点击` 只粘贴不回车方便先改参数；浮层内直接搜索、新增、编辑、删除、建组，与项目 / SSH 连接无关，哪台机器上都是同一份 |
| **全局搜索** | `Ctrl+Shift+F` 唤起，文件名 / 内容双模式（文件名含 `/` 即按路径匹配），子串或正则，后端流式推送随时可取消；内容搜索并行读文件，跳过 4MB 以上与二进制文件，命中收满 1000 条即停（状态条标「1000+」）；文件树目录右键「在此目录搜索内容」可只搜该目录（本地与 WSL 项目）；结果可用 ↑↓ 选、回车打开，`Ctrl+↵` 打开后浮层保留 |
| **快速打开** | `Ctrl+Shift+O` 按文件名模糊查找当前项目的文件，末尾加 `:行号`（如 `main.rs:42`）打开后直接跳到该行，只输 `:行号` 则在当前文件里跳；最近打开的文件排在最前，打开面板直接回车即切回上一个文件。边打字边出结果，大项目也不卡（SSH 远程项目暂不支持） |
| **项目切换器** | `Ctrl+Shift+P` 搜项目名或分组；输入关键词时同时列出所有已开终端，显示所在项目、面板、Agent 与状态灯，回车跨项目跳回原终端，不新建；空查询按最近使用排序，打开直接回车就回到上一个项目 |
| **环境变量** | 「设置 → 环境变量」配全局一份、项目右键「环境变量」配项目一份（同名项目优先），新建本地终端时注入 PTY 子进程；严格 POSIX 校验，Rust 端二次防御，WSL 下经 WSLENV 透传 |
| **智能 Ctrl+C/V** | 默认开启：有选区时复制、无选区时中断程序，`Ctrl+V` 直接粘贴；Windows 大段粘贴自动分块防 ConPTY 丢行 |
| **拖选停留自动复制** | 拖选后按住鼠标静止超过设定时长自动复制选区并弹「已复制」气泡，时长可调（0 = 关闭） |
| **Alt+单击定位光标** | 按住 Alt（macOS ⌥）单击命令行任意位置，光标直接挪过去——同一行内按列差合成方向键；跨行一律不动，免得触发行编辑器的历史召回。shell 提示符下逐格准确，Claude CLI 这类 Ink TUI 不保证 |
| **终端链接** | 按住 Ctrl（macOS ⌘）悬停终端里 AI 输出的文件路径即出下划线，单击在文件页打开并跳到对应行（认 `:20`、`(30,5)` 等行号写法）；相对路径依次按 AI 会话目录、pane 目录、项目根解析，WSL 的 `/mnt/d/…` 与 Git Bash 的 `/d/…` 自动换回 Windows 路径，软换行与 TUI 硬换行折开的长路径都能接上；只认项目根内的文件。网址（普通 http / https 文本和 OSC 8 超链接）用同样的手势交给默认浏览器，OSC 8 链接悬停时显示真实目标 |
| **终端操作** | 终端退出后就地「重新启动」（按 Enter 即可）；`Ctrl+Shift+Z` 重新打开刚关掉的终端或文件页签；`Shift+PageUp/PageDown` 键盘回看，`Ctrl+=` / `Ctrl+-` / `Ctrl+0` 与 `Ctrl+滚轮` 缩放字号；`Shift+单击` 扩选、`Alt+拖动` 块选；关闭、最大化、移动页签与调分屏比例都有快捷键；右键菜单补上复制链接、清除缓冲、将缓冲保存为文件、复制此终端、关闭其他 / 右侧终端 |
| **文件树** | 键盘直接操作（`F2` 重命名、`Delete` 删除、方向键移动），直接敲字（含中文输入法）就在可见行里速搜，命中高亮、↑↓ 跳转；单击只预览、焦点留在树上，双击或回车才进文件页；本地删除进回收站；重命名、移动、删除后已开的页签跟着走，未保存的内容不丢；高亮当前文件，标题栏一键定位到当前文件、一键全部折叠；右键用外部编辑器打开时带上行号；只渲染可视区附近的行，上千行的树展开、收起也不掉帧 |
| **自定义快捷键** | 「设置 → 快捷键」点键帽录制新组合、解绑、恢复默认，冲突时提示并可替换，改完即时生效；菜单与提示里显示的键位跟着实际绑定走。macOS 上应用级动作默认改用 `⌘` |
| **启动零网络请求** | 原生渲染无 Web 资源，启动不发任何网络请求（价格表按天拉取，拉不到用缓存）；启动时配置只读一次、备份挪到后台，首帧出得更快 |
| **刷屏不卡界面** | PTY 字节在后台线程直喂 VT 状态机、UI 按帧取格子渲染——单进程零 IPC，没有中间缓冲可堆积，`cat` 大文件也拖不垮界面；终端刷屏只重绘终端自己，闲置的分屏终端直接复用上一帧，窗口最小化时渲染整个停掉、一帧不画；终端重绘帧率可在「系统 → 性能」里调（前台 10~240、默认 30，失焦 1~60、默认 5），高刷屏想更顺就调高，笔记本想省电就调低，改完即时生效 |
| **新版 ConPTY** | Windows 下随包附带 Windows Terminal 1.24 的 `conpty.dll` + `OpenConsole.exe` 并在启动时预载，绕开老版本系统 conhost 的宽字符列宽、换行回绕、resize 丢行等已知缺陷；怀疑显示问题出在它身上时，设环境变量 `MT_DISABLE_PORTABLE_CONPTY=1` 即回落系统 ConPTY |
| **项目栏筛选** | 栏头工具组：筛选、一键全部折叠 / 展开、新建（添加项目 / 分组 / 远程项目收进栏头 `+` 菜单与空白处右键）；`/` 呼出行内筛选条，按「全部 / AI 活跃 / 远程」过滤、多字段搜索并高亮命中，命中项所在的折叠分组临时展开；折叠的分组汇总组内状态，拖项目在分组上悬停片刻即自动展开 |
| **添加项目即打开** | 弹窗、分组右键、拖目录进列表、SSH 远程、新建 Worktree——任何一条入口添加完直接切过去并开好第一个终端，不必再面对空态页点一次「新建终端」 |
| **Worktree 子项目** | 本地仓库的 worktree 自动挂到主项目下作子项目：终端里 `git worktree add` 或 AI 新建后自动出现在列表里，外部删除后自动移除，手动移除过的不会再被加回来。主项目与它的 worktree 收进同一个带树形连线的分组框，子项直接以分支名显示；主项目行上的计数徽标一键折叠整组，折叠后子项的 AI 状态汇总到主项目行上，不会漏看 |
| **项目行悬停预览** | 悬停 250ms 弹出该项目正在运行的 AI Session 终端区 |
| **设置面板分组** | 侧栏两级菜单：终端、外观、AI、系统，每页只剩一屏，不用滚半页找开关 |
| **界面动效** | 全部动画走方向性位移或裁剪窗展开，不做淡入闪烁：活动栏大面板（用量统计 / 设置 / SSH / 移动端）从窗口顶边整块向下滑入、关闭时向上收回，中栏开合与右侧工作区同步推拉（零白底空洞、零逐帧重排），其余弹窗、菜单、浮层、悬停卡从触发它的控件长出来并反向收回；切 tab 左右推、切面板上下推、最大化从原格子展开并原路收回，关 tab / 关分屏时邻居推入或扩张到位且只 resize 一次；项目分组、worktree 分组与文件树目录按高度展开收起，半路反向从当前进度掉头；分段控件、开关都有过渡。「设置 → 终端 → 启用动画」一个开关管全部动画，系统关掉窗口动画时转场照常保留 |

---

## 技术栈

整套应用为 **Rust 原生实现**：

| 层 | 实现 |
|---|---|
| 壳 / 渲染 | GPUI（gpui-fast 0.1.17 + gpui-kit 0.10.0；保留模式 GPU 原生渲染，单进程；仅 HTML / PDF 预览按需嵌入系统 WebView） |
| UI | 纯 Rust：gpui-component + 自绘组件 |
| 终端 | alacritty_terminal（进程内 VT 解析，零 IPC、零序列化）· portable-pty · Windows 随包 ConPTY（Windows Terminal 1.24） |
| 状态 / 布局 | 单一 Store · 递归 SplitNode 分屏树 |
| 配置 / 布局持久化 | rusqlite（`config.db` 配置本体 · `layout.db` 界面布局） |
| Git / 文件 | git2（libgit2）· notify + ignore |
| 用量统计 | rusqlite 本地账本 · 自绘趋势图 |
| 移动端中转 | axum + tokio WebSocket（`relay-server/`）· React + Vite PWA（`mobile/`） |
| 测试 | **4284 个 Rust 测试**（54 个测试目标） |

---

## 快速开始

### 下载安装

前往 [Releases](https://github.com/dreamlonglll/mini-term/releases) 下载，三平台产物：

- **Windows x64（主要支持平台）** — `Mini-Term_*_x64-setup.exe` 安装包（NSIS，用户级安装免管理员；装过旧版的默认原目录升级，且**先卸载旧版再装**而不是文件覆盖写；桌面快捷方式在组件页自行勾选，升级时沿用上一次的选择）
- **macOS arm64（Apple Silicon）** — `Mini-Term_*_aarch64.dmg`
- **macOS x64（Intel）** — `Mini-Term_*_x64.dmg`
- **Linux x64** — `Mini-Term_*_amd64.deb` 或 `Mini-Term_*_amd64.tar.gz`

> **平台支持**
> - **Windows** — 主要支持平台，保证可用性，日常开发与测试都在 Windows 上
> - **macOS / Linux** — 代码层面已支持，但**可用性欠佳**、未经充分打磨，欢迎提 Issue

macOS 首次打开若提示 "is damaged and can't be opened"，是因为 Release 产物没有 Apple Developer ID 签名被 Gatekeeper 拦下，不是文件真的坏了。拖进 `/Applications` 后执行一次即可：

```bash
xattr -cr /Applications/Mini-Term.app
```

### 从源码构建

需要 Rust >= 1.95（仓库根 `rust-toolchain.toml` 钉在 1.98.1，装了 rustup 会自动切过去）；构建 sidecar 就位脚本需要 Node.js >= 20（仅标准库，无 npm 依赖）。

```bash
git clone https://github.com/dreamlonglll/mini-term.git
cd mini-term

node scripts/stage-sidecars.mjs      # 构建三个 sidecar、语法包动态库并连同便携 ConPTY 就位到 target/debug/
cargo run -p mt-app                  # 开发
cargo build --release -p mt-app      # 产物 target/release/mini-term(.exe)
```

> 发布包内已随附 `miniterm-hook`、便携 ConPTY（Windows）与扩展清单 `extensions.json`（远端 Git helper、SSH 工具与大体积语法包改为[按需扩展](docs/features.zh-CN.md#按需扩展)下载）；源码构建不带扩展清单，按「与 exe 同目录」定位 sidecar、语法包与便携 ConPTY，要完整体验请先跑一次 `stage-sidecars.mjs`（release 构建对应 `--release`，就位到 `target/release/`）。

### 远端 Git helper

SSH 项目可在原有 Git 面板中查看更改、diff、提交历史，并管理分支、贮藏和 Worktree。**每个 SSH 项目的远端 Git 默认未授权**；首次打开 Git 时先请求确认，也可在项目右键菜单中启用或撤销授权，不设全局设置开关。只有同意后才会经 SFTP 上传并启动匹配服务器平台的 helper（helper 不再随安装包分发，本机还没有时先作为[按需扩展](docs/features.zh-CN.md#按需扩展)下载，也可在「设置 → 扩展」导入离线扩展包），放入 SSH 用户的 `~/.cache/mini-term/git-helper/<sha256>/mt-git-helper`，校验内容后通过现有 SSH 连接运行。取消后可从项目右键菜单再次启用，不反复自动弹窗。授权绑定该项目的 SSH 端点与远端根目录，任一变化都须重新确认；新建的 Worktree 项目不继承授权。

服务器只需安装 Git，并允许在用户缓存目录执行程序；无需 Rust、root 权限或新增监听端口。Linux helper 使用 musl 静态构建，避免依赖服务器的 glibc 版本；目标平台包括 Linux x86_64/aarch64 与 macOS x86_64/arm64，**不代表这些平台及所有服务器环境均已通过真机验证**。缺少匹配资源或平台不支持时会明确报错，不回落本机 Git。

**只连接可信服务器和仓库**：Git hooks、过滤器、签名、提交身份及拉推凭据沿用服务器配置，没有新增交互式凭据界面；项目根与仓库发现范围**不是操作系统沙箱**。写操作断线或超时不会自动重试；结果未知时暂停后续写入，但仍可读取状态并核对恢复。核对远端快照后，须明确确认「已核对」才恢复写入；旧通道丢失时仍可通过新通道核对，但确认不证明旧进程已结束，也不会自动重放原操作。

如果服务器已无法连接，可在 Git 面板阅读风险说明后「放弃核对」：这只移除本机保护记录，远端操作仍可能继续，不会终止进程、重放请求或恢复项目授权。撤销授权后恢复入口仍保留；联网核对需单独同意本次只读核对（可能上传并启动 helper），不重新启用普通 Git 权限。

多个项目使用同一远端仓库时，结果未知的操作会阻止该仓库继续写入；错误提示会列出来源项目，Git 面板可前往来源项目核对。撤权后仍会显示项目目录范围内嵌套仓库的相关记录，不会把恢复权限转交给其他项目。

远端冲突段状态一次批量查询，单个文件无法读取或越界时只禁用该文件的冲突操作。helper 的编码识别地区提示由桌面传入，不采用远端 locale；源码构建后须重新构建并打包 helper 资源才能生效，新二进制按 SHA-256 使用独立缓存路径。

Worktree 新建、删除和清理与同仓库其他写操作共用写操作闸，避免 Git 元数据并发修改；最长操作结束前其他写按钮不可用，但只读刷新不受影响。该闸不约束终端中自行运行的 Git。

撤销项目授权只停止该项目新的远端 Git 操作，**不等于取消已开始的写操作**，Git 或相关子进程仍可能继续执行。如需清理缓存，先停止所有使用它的项目的远端 Git 操作并撤销授权，确认所有 Git 操作及相关子进程都已结束，再删除服务器上的 `~/.cache/mini-term/git-helper/`；不要删除项目目录。源码构建与 helper 就位方法见[完整功能清单](docs/features.zh-CN.md#远端-git-helper源码构建)。

---

## 更多

- 📖 **[完整功能清单](docs/features.zh-CN.md)** — 每一项功能的详细说明、架构概览与边界条件
- 📱 **[中转服务部署文档](docs/deploy-relay.zh-CN.md)** — 手机远程功能所需的自托管中转
- 🐛 **[提 Issue / PR](https://github.com/dreamlonglll/mini-term/issues)** — 外部贡献会经过功能验证和安全审查后合并

## 许可证

本项目基于 [MIT 协议](LICENSE) 开源。

学 AI，上 L 站 — [LinuxDO](https://linux.do/)
