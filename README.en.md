<p align="center">
  <img src="docs/icon.png" width="128" height="128" alt="Mini-Term Logo">
</p>

<h1 align="center">Mini-Term</h1>

<p align="center">
  <strong>A desktop terminal manager built for the AI era</strong><br>
  Multi-project · Tabs · Recursive splits · AI status awareness · SSH remote · Git worktrees · Watch your AI from your phone
</p>

<p align="center">
  <a href="README.md">简体中文</a> · <strong>English</strong>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/version-1.14.15-blue" alt="version">
  <img src="https://img.shields.io/badge/platform-Windows-0078D4" alt="platform">
  <img src="https://img.shields.io/badge/macOS%20%7C%20Linux-experimental-lightgrey" alt="platform-experimental">
  <img src="https://img.shields.io/badge/GPUI-native-8A2BE2" alt="gpui">
  <img src="https://img.shields.io/badge/Rust-1.95%2B-dea584" alt="rust">
  <img src="https://img.shields.io/badge/license-MIT-green" alt="license">
</p>

<p align="center">
  <a href="https://github.com/dreamlonglll/mini-term/releases">Download</a> ·
  <a href="docs/features.md">Full feature list</a> ·
  <a href="docs/deploy-relay.md">Relay deployment</a>
</p>

https://github.com/user-attachments/assets/8a9c1dca-7289-4ab6-af1f-5158df7368a4

<p align="center">
  <sub>▶ Click to play — pause, resume or seek any time (it has music; unmute in the player) · <a href="docs/promo/mini-term-promo.mp4">Download the 1080p file</a> · Captured from the real app by an <a href="tools/promo/">e2e script</a> with the bundled <a href="theme/">Blue Hour / Morning Mist</a> skins (demo projects and AI sessions are scripted)</sub>
</p>


**GPUI-native implementation**: Rust-native rendering, single process; the UI does not depend on WebView2 (only the HTML / PDF previews use the system WebView on demand, falling back to a simplified renderer or an open-with notice when it is missing).

> The earlier Tauri + React implementation was removed from the repository and discontinued after v1.0.0-beta (old installers remain downloadable on past Releases; the source lives in git history).

---

## Who it's for

- People juggling multiple projects
- Fans of the VS Code-style layout
- Terminal enthusiasts

![Main UI](docs/screenshots/main.png)

---

## A pile of details tuned for working alongside AI

| Feature | Description |
|:--|---|
| **AI event notifications** | Plugs directly into the **official Claude Code / Codex / Grok Build / oh-my-pi / pi / Antigravity CLI / OpenCode Hook APIs** (oh-my-pi, pi and OpenCode through their in-process extension / plugin mechanisms; OpenCode 2.x only), with polling kept as a fallback.<br />Note: on Windows, Grok Build requires this app to be installed in a path **without spaces** for hooks to work properly<br />On Windows, uninstalling Mini-Term automatically strips the hook entries it wrote into each AI tool's config (upgrades leave them alone) |
| **External theme packs** | Dream Skin-compatible skins: import from a folder or a zip, sha256-verified against the manifest, hot-reloaded when you edit a file. A pack can ship its own background image, in which case the terminal goes translucent over that ambient layer. External references all pass the same gate (no `@import`; anything pointing outside the pack is rejected). Hit "More skins" to jump straight to the [`theme/`](theme/) gallery in this repo (currently ten: five dark ones such as Blue Hour, and five light ones such as Morning Mist) — pick one, download it, import it; to roll your own, the field reference lives in [`docs/theme-pack-example/`](docs/theme-pack-example/) |
| **Mobile support** | Follow desktop AI sessions live from your phone: GFM tables and one-tap code copy, consecutive tool calls folded into a "N tool calls" bar (which files were read or edited, which commands ran), an "AI working / needs you" status line, and injected system noise filtered out; send the AI commands and answer its questions with a tap, with `@` project-file and `/` skill completion in the input, plus a paperclip for sending photos, camera shots and any other files along with a command; switch to the read-only live terminal view to watch the desktop screen, with a quick-key bar (Esc / Tab / arrows / Ctrl+C, etc.) for emergencies and a "Quick confirm" bar that pops up for one-tap approval when the AI is waiting on you; the home screen's History tab browses local past sessions per project, and "Continue conversation" has the desktop resume it in a new background terminal (a session that is already running opens straight into its live mirror). One relay can host **multiple desktops** (each computer gets a customizable device name and pairs independently to one phone without interfering with others); switch paired desktops from the top bar on your phone, or bookmark `/?desktop=<id>` and keep separate tabs open side by side. The Android back gesture steps out one view at a time (terminal view → conversation → list), and a reconnect keeps you on the same page without dropping older messages you already loaded. Alongside the relay-hosted PWA, this repo also ships a native Flutter + `flutter_rust_bridge` mobile app ([`mobile-app/`](mobile-app/README.md)) with QR pairing, `miniterm://` deep links, instant reconnect on network changes, and multi-relay / multi-desktop switching.<br />**Prerequisite**: the relay runs on **your own** server (1 vCPU / 1 GB is plenty, one Docker command to start, plus a domain pointed at it for TLS). See the [deployment guide](docs/deploy-relay.md). |
| **Remote notifications** | Away from the desk? Get a push on your phone when an AI task finishes, or when the AI stops to ask for permission, needs a form filled in, or ends a turn on an API error. Pick any channels under "Settings → AI → Remote notifications": **Bark** (just paste the push URL from the app), a **Telegram** bot, or a **generic Webhook** (JSON template — ntfy / ServerChan / WeCom / Feishu / DingTalk / Gotify / Discord all work), each with a one-click test send. With the mobile relay configured, notifications carry a mobile link that opens the session's conversation mirror directly; pushes contain only the project, AI and terminal names, and credentials are stored encrypted |
| **Cost statistics** | The "Stats" panel in the top bar aggregates Claude Code / Codex / Grok / Antigravity CLI **cost, calls, and sessions** across every dimension: daily / hourly trend charts, model and project rankings, top sessions, with ranges and scopes one click away; custom ranges go down to the second, and a range within a single day charts by the hour; **the trend chart is clickable**: click a day in a multi-day view to drill into it by the hour, then click an hour to focus the details below on it, with a breadcrumb to step back; below the chart, "Request logs" lists every call with its time, app, provider, model, cost, input / output / cache tokens, cache hit rate and estimated speed, with toggleable columns, and clicking a row opens its session.<br />Cost computation follows the approach of the ccusage project — [ccusage/ccusage: npx ccusage](https://github.com/ccusage/ccusage) |
| **Session history** | The session panel reads Claude / Codex / Grok / pi / oh-my-pi / Antigravity CLI history; right-click to resume or copy the resume command. "Delete session" removes the original records from disk (not available for oh-my-pi and Antigravity CLI): the confirmation lists every path, and a session known to be running is refused. Claude / Codex / Antigravity CLI cover local, WSL and SSH remote; Grok / pi / oh-my-pi cover local only; in the flat list a single click opens a session, and you can filter by title and agent. Settings → AI → Session records lets you stop scanning individual AI CLIs: the ones you don't use are no longer read from disk, and history, usage stats and the mobile history list only cover the ones you keep (status lights, hooks and resume are unaffected) |
| **SSH support** | **SSH remote projects** — add a directory on a server as a project directly ("Add Remote Project" at the bottom of the project list; no SSH connection yet? create one right in that dialog): the file tree lazy-loads over SFTP, the terminal connects through the built-in SSH client and lands straight in the project directory, a one-click overlay reconnects after a drop, and the remote machine's Claude / Codex / Antigravity CLI history is readable with full content. Remote cache keys mix in the connection id, so identical paths on two servers never cross-contaminate; the connection manager groups connections, lets you drag them to reorder / regroup or duplicate them in one click, and stores passwords encrypted; the form validates in place, and "Test Connection" tries the values you entered and reports the result for each authentication method; right-clicking a terminal → "SSH Connect" opens a searchable **quick-connect panel** (each row shows `user@host:port` and the auth method, groups collapse, ↑↓ to pick, ↵ to connect; hidden once the terminal enters an AI session), and picking one lets **the built-in SSH client take over the current terminal**: the local shell is suspended and its screen comes back on disconnect, the first-seen host key, passwords, OTPs and key passphrases are all asked right in the terminal, and the right-click menu offers "Disconnect SSH" during a takeover; connections that need `~/.ssh/config`, `ProxyJump` or default keys can tick "Use the system OpenSSH client in terminals" to go back to ssh.exe; the built-in SSH client tries the connection's own key, then ssh-agent, then the saved password, falling back to the password when a key cannot be loaded; in `~/.ssh` it reads and writes only `known_hosts` — it never reads `~/.ssh/config` or your default keys <br /><br />**WSL support** — `\\wsl$\<distro>\<path>` works as a project root, launching switches to `wsl.exe --cd` automatically so `pwd` really lands inside WSL instead of `C:\Windows`; Windows can also read Claude / Codex / Antigravity CLI session history from inside WSL distros directly<br /><br />**Callable by agents** — a built-in Skill lets the AI run commands on your servers over SSH. Right-click a project → "Link SSH" and tick the connections to enable it per project, or link a whole group (connections added to it later apply automatically). Once the AI uses it, an **SSH button** appears left of the search icon in the terminal group's title bar; click it for a popover that shows, live, the exact commands the AI sent and the server's raw output and exit codes (uploads / downloads show paths and byte counts) |
| **Markdown preview** | Open a `.md` from the file tree and it renders block-virtualized (long documents scroll without re-laying out the whole page): ```` ```mermaid ```` fences become diagrams through a pure-Rust pipeline (no browser or Node, follows light / dark theme, falls back to the code block on errors; click one to open a full-window lightbox with wheel zoom and drag-to-pan), local and remote images, GFM tables, links dispatched by kind (external links confirm first, anchors scroll to the heading, local files open as a new tab), and inline code in the theme accent (orange on an elevated background); once a document has two or more top-level headings an **outline sidebar** appears on the left — click to jump to a section, the current section highlights as you scroll, and the toolbar "Outline" toggle is shared by every tab and remembered across launches; code blocks get a one-click copy button, and leading YAML / TOML frontmatter renders as a code block instead of a rule plus a heading |
| **HTML preview** | Local `.html` files render in the system WebView (WebView2 on Windows) — CSS and scripts run, so it looks exactly like the browser; relative stylesheets / scripts / images load from the project, and unsaved edits show up when you switch back to preview. External links ask before opening in the browser, links to local files open as a new tab, and page scripts cannot read other files in the project. Falls back to the simplified renderer when the WebView is unavailable or on Linux |
| **PDF preview** | Open a local `.pdf` from the file tree and it shows right in a tab through the system WebView's own reader (on Windows, the Edge reader built into WebView2), so bookmarks, page jumps, search and zoom work out of the box; the file reloads automatically when it is rewritten on disk, and the toolbar has a one-click "Open with default app"; the page can reach nothing but the document itself. When the WebView is unavailable, on Linux, or for remote PDFs, you get an open / download notice instead |
| **Office preview** | On Windows, open a local Word / Excel / PowerPoint / Visio document (`docx`, `xlsx`, `pptx` and friends) from the file tree and it shows as a read-only preview right in a tab, through the preview handler the system has registered for that type — the same one File Explorer's Preview pane uses, so with Microsoft Office installed it is Office's own rendering; the handler runs in Office's own process, never inside mini-term, the preview reloads when the file is rewritten on disk, and the toolbar has a one-click "Open with default app" for editing. Without Office, for macro-enabled formats, for remote documents, or on other platforms, you get an open / download notice instead |
| **Image viewer** | Images open centered at their original size; zoom with the wheel or a pinch, drag to pan, and double-click to switch between original size and fit-to-window. Past 300% they render pixel by pixel, so icons and pixel art stay crisp |
| **Terminal tabs** | Each tab leads with an icon for its shell (pwsh / Windows PowerShell / cmd / bash / zsh / fish / nu / WSL) and **follows the window title the shell reports**: oh-my-posh's current directory lands right after the shell name, so several `pwsh` tabs are told apart at a glance; the shell's own default title is hidden, a running AI session leaves only the brand icon, and it can be switched off under Terminal settings. When **the AI is waiting on you** (a permission prompt, a form, or a turn that ended on an API error) the status light turns into an orange exclamation mark, distinct from the green check of "done" and the spinner of "working" — project rows, hover previews and the sidebar badge use the same light; a tab whose AI finished while you weren't looking keeps a green dot where its close button sits until you click into it. Workbench tabs and terminal tabs read as two distinct layers: only the page level keeps the accent top line, terminal tabs are rounded chips whose close button appears on hover; with several splits, the active tab of the group holding keyboard focus gets a thin accent underline, so you can see where your typing will go |
| **Nerd Font icons** | Symbols Nerd Font ships inside the terminal: icons missing from your terminal font are filled in automatically, so starship / oh-my-posh / AI CLI status lines no longer show empty boxes and no patched Nerd Font is needed; powerline triangles and half-circle caps are drawn to the cell, filling the full row height and meeting the colored segments seamlessly. Nothing changes when your terminal font already is a Nerd Font |
| **Terminal CJK font** | The Terminal settings can name a separate font for Chinese (e.g. `JetBrains Mono` as the terminal font with `Sarasa Fixed SC` for Chinese): Latin letters, digits and column width still come from the terminal font, and leaving it empty keeps the default fallback |
| **Git integration** | A Git panel modeled on JetBrains IDEA, with changes and commit history stacked in one view: a **branches popup** (search, recent, local / remote groups; checkout / new / merge / rebase / rename / delete, plus "stash and checkout" when local changes would conflict); Fetch, pull modes (follow git config / merge / rebase / fast-forward only), and pushes that list the outgoing commits before you confirm; diffs open as **editor tabs** (a single file picked in the Changes list or commit details **docks to the left of the Git drawer** instead — F7 / Alt+←/→ step through changes and files, one click turns it into a tab), where the side-by-side view keeps both columns continuous with a **connecting ribbon** between matching changes; **stage / unstage / discard by hunk or by ticked lines**, expand folded context, and drag-select to copy; take ours / theirs for conflicted files or **resolve them segment by segment** (current / incoming / both for each segment), and a banner to continue or abort an in-progress merge / rebase; commit history with a topology graph and a context menu for cherry-pick / revert / reset / undo commit / reword / tag, filterable by text, author or `path:`, where **several commits can be selected to see their combined changed files** (like IDEA's Log); clicking a commit opens a resizable **commit details column** on the left of the Git drawer (committer, parents, containing branches and per-file added / removed lines) — clicking a commit only shows its details, clicking a file in them shows the diff; changed files grouped into a directory tree (single-child chains compacted, file counts on directories); per-file history, a stash list, change markers and a blame annotation column in the editor gutter; external git operations refresh automatically, and `Ctrl+Shift+G` toggles the Git drawer. Also **worktree management** (right-click a project → Manage Worktrees); repositories with 100k+ commits, thousands of branches or 20k changed files stay smooth. **SSH remote projects** get the same panel once you authorize them per project (see [Remote Git helper](#remote-git-helper) below) |
| **File encodings** | Non-UTF-8 files — GBK / GB18030, Big5, Shift_JIS, UTF-16 with a BOM and more — are detected automatically, edited and written back in their original encoding (if a character can't be saved in that encoding, saving is refused and the line is named); Git diffs, gutter change markers and blame decode them the same way, and a file that can't be decoded losslessly opens read-only. When a file changes on disk, the notice bar can "Compare" the disk version with your unsaved edits, or "Keep mine" and carry on editing |
| **On-demand extensions** | Remote Git helpers, the SSH tools (`mt-ssh-cli` / `mt-ssh-mcp`) and 16 large syntax highlighting grammars no longer ship in the main installer and are downloaded on demand when needed (keeping the installer much smaller; missing syntax grammars fall back to plain text and hot-load immediately after install without restarting). Manage downloads, configure a mirror download URL, or import the offline bundle (`Mini-Term_*_<platform>-extensions.zip`) under "Settings → Extensions"; every file is verified for byte size and SHA-256 against the bundled `extensions.json` manifest — see [On-demand extensions](docs/features.md#on-demand-extensions) |
| **In-app updates** | When a new version is out, download the installer for your platform right from the update dialog or the About page (in the background, cancellable at any time, sharing the mirror download URL with on-demand extensions); it can be installed only after its SHA-256 and size match the official GitHub checksums, so the mirror does not need to be trusted. On Windows installed builds, "Restart and update" runs the same active-AI-session / unsaved-file confirmation as closing the window, then installs silently and relaunches into the new version; on macOS / Linux the verified package or its folder opens directly |
| **Terminal clipboard (OSC 52)** | Copies made inside SSH, tmux, screen and full-screen TUIs land in the local clipboard via OSC 52; clipboard reads are off by default and can be enabled separately in "Settings → Terminal" |
| **Long-text paste** | Clipboard text ≥10 lines or ≥2000 chars is spilled to a temp `.txt` and pasted as a quoted path — your AI tool never has to swallow a wall of text; by default this only happens inside AI sessions, so a plain shell gets the original text |
| **Image paste** | Screenshots in the clipboard are detected, saved as a temp PNG, and pasted as a path; handles non-standard formats like PinPix |
| **Remote-aware landing** | Both of the above remap in remote terminals: SSH projects upload over SFTP and paste the **remote** path; WSL projects rewrite `C:\...` into `/mnt/c/...` |
| **File drag & drop** | Drag from the file tree or Explorer onto the terminal to insert a quoted absolute path, landing in the exact split pane |
| **Command library** | The "Commands" button on the terminal control bar (or `Ctrl+Shift+K`) opens a global command library: save frequently used commands by group, click one to type it into the focused terminal and press Enter, `Ctrl+Enter` / `Ctrl+click` pastes without Enter so you can tweak arguments first; search, add, edit, delete and group right inside the popover. It is independent of projects and SSH connections — the same list on every machine |
| **Global search** | `Ctrl+Shift+F` for filename or content search (a `/` in the query matches against the path), substring or regex, streamed from the backend and cancellable anytime; content search reads files in parallel, skips files over 4 MB and binaries, and stops once 1,000 hits are collected (the status bar shows "1000+"); right-click a folder in the file tree and choose "Search in This Folder" to search only there (local and WSL projects); pick results with ↑↓ and open with Enter, or `Ctrl+↵` to keep the overlay open |
| **Quick open** | `Ctrl+Shift+O` fuzzy-finds files in the current project by name; add `:line` (e.g. `main.rs:42`) to jump to that line once it opens, or type just `:line` to jump within the current file. Recently opened files come first, so opening the panel and pressing Enter switches back to the previous file. Results update as you type and stay fast on large projects (not available for SSH remote projects yet) |
| **Project switcher** | `Ctrl+Shift+P` searches project names and groups; once you type, every open terminal is listed too, with its project, panel, agent and status light, and Enter jumps back to that terminal across projects without opening a new one; an empty query sorts projects by most recent use, so opening it and pressing Enter takes you back to the previous project |
| **Environment variables** | A global set under "Settings → Environment variables" plus a per-project set from the project's right-click menu (the project wins on a name clash), injected into the PTY child process of every new local terminal; strict POSIX validation and a second defensive filter on the Rust side; passes through to WSL via WSLENV |
| **Smart Ctrl+C/V** | On by default: copy when there's a selection, interrupt the program when there isn't, and `Ctrl+V` pastes directly; large Windows pastes are chunked so ConPTY doesn't drop lines |
| **Dwell-to-copy selection** | Hold the mouse still after drag-selecting and the selection is copied with a "Copied" tip; dwell time configurable (0 = off) |
| **Alt+click to place the cursor** | Hold Alt (⌥ on macOS) and click anywhere on the command line to move the cursor there — arrow keys are synthesized from the column delta, same line only; cross-line clicks are ignored so the line editor's history recall never fires. Cell-accurate at shell prompts; Ink-style TUIs such as Claude CLI are best-effort |
| **Terminal links** | Hold Ctrl (⌘ on macOS) and hover a file path in AI output to underline it; click to open it in a file tab and jump to the line (`:20`, `(30,5)` and similar suffixes are understood). Relative paths resolve against the AI session directory, then the pane directory, then the project root; WSL `/mnt/d/…` and Git Bash `/d/…` map back to Windows paths, and long paths broken by soft wraps or a TUI's hard wraps are stitched back together. Only files inside the project root are linked. Web links (plain http / https text and OSC 8 hyperlinks) use the same gesture and open in the default browser; hovering an OSC 8 link shows its real target |
| **Terminal handling** | "Restart" right in place after a terminal exits (Enter works too); `Ctrl+Shift+Z` reopens the terminal or file tab you just closed; `Shift+PageUp/PageDown` scrolls back from the keyboard, `Ctrl+=` / `Ctrl+-` / `Ctrl+0` and `Ctrl+wheel` zoom the font; `Shift+click` extends a selection and `Alt+drag` makes a block selection; closing, maximizing and moving tabs and resizing splits all have shortcuts; the context menus gain Copy link, Clear buffer, Save buffer to file, Duplicate terminal and Close others / Close terminals to the right |
| **File tree** | Keyboard-driven (`F2` renames, `Delete` deletes, arrow keys move), and just typing (IME included) speed-searches the visible rows, highlighting matches with ↑↓ to jump between them; a single click previews the file and keeps focus in the tree, while a double click or Enter moves focus into the file tab; local deletes go to the Recycle Bin; open tabs follow renames, moves and deletes without losing unsaved edits; the current file is highlighted, a header button reveals it, and Collapse All folds everything; opening a file in an external editor from the context menu passes the line number; only rows near the viewport are rendered, so expanding or collapsing a tree with thousands of rows stays smooth |
| **Custom shortcuts** | Under Settings → Shortcuts, click a keycap to record a new combination, unbind it or reset it to the default; conflicts are flagged and can be replaced, and changes apply immediately; key labels in menus and hints follow the actual bindings. On macOS, app-level actions now default to `⌘` |
| **Zero network requests at startup** | Native rendering, no web assets — startup makes no network request at all (the price table refreshes daily and falls back to its cache); the config is read only once at startup and its backup moved to the background, so the first frame arrives sooner |
| **Flood-proof UI** | PTY bytes feed the VT state machine on a background thread while the UI samples the grid per frame — single process, zero IPC, no intermediate buffer to pile up, so `cat`-ing a huge file can't drag the interface down; terminal output repaints only the terminal itself, idle split panes reuse their previous frame, and a minimized window stops rendering entirely; the terminal redraw rate is adjustable under System → Performance (focused 10–240, default 30; unfocused 1–60, default 5) — raise it for smoother output on high-refresh displays or lower it to save battery, effective immediately |
| **Newer ConPTY** | On Windows the package ships Windows Terminal 1.24's `conpty.dll` + `OpenConsole.exe` and preloads them at startup, sidestepping known bugs in older system conhost builds (wide-character widths, line wrapping, lines lost on resize); if you suspect a display issue comes from it, set the environment variable `MT_DISABLE_PORTABLE_CONPTY=1` to fall back to the system ConPTY |
| **Project list filter** | A header toolbar with filter, collapse / expand all and new (adding a project, group or remote project now lives in the header `+` menu and the blank-area context menu); `/` opens an inline filter bar with All / AI active / Remote chips and multi-field search with highlighted matches, temporarily expanding collapsed groups that hold a match; a collapsed group summarizes its members' status, and hovering a dragged project over a group briefly expands it |
| **Adding a project opens it** | Every entry point — the dialog, a group's right-click menu, dropping a folder onto the list, SSH remote, creating a worktree — switches to the new project and opens its first terminal, instead of leaving you on an empty state to click "New terminal" once more |
| **Worktree sub-projects** | Worktrees of a local repository are mounted beneath the main project automatically: one created with `git worktree add` in a terminal or by an AI shows up in the list on its own, one removed externally disappears, and one you removed by hand is not added back. The main project and its worktrees share one bordered cluster with tree connectors, and children are labeled by branch name; a count badge on the main project row folds the whole cluster, and while folded the children's AI status is summarized on the main project row so nothing slips by |
| **Hover preview for project rows** | Hover for 250ms to pop up a preview of the project's running AI session terminal area |
| **Grouped settings panel** | A two-level sidebar: Terminal, Appearance, AI, System — every page fits on one screen instead of scrolling half a page to find a toggle |
| **Interface motion** | Every animation is a directional slide or a clip-window reveal, never a fade-in flash: every centered dialog (Usage stats / Settings / SSH / Mobile, confirmations, search, Git dialogs and the rest) slides smoothly down from the top edge and retracts back up, the middle sidebar pushes and pulls inline in sync with the workspace (no blank flash, no per-frame terminal reflow), and menus, popovers and hover cards grow out of the control that opened them and retract the same way; tabs push left / right, panels up / down, maximize grows from the original cell and restores along the same path, and closing a tab or split pushes / grows the neighbour into place with a single resize; project groups, worktree clusters and file-tree folders expand and collapse by height, turning around from their current progress when reversed mid-way; segmented controls and toggles transition too. One switch — Settings → Terminal → Enable animations — governs every animation, and transitions keep playing when the system turns window animations off |

---

## Tech stack

The whole application is **native Rust**:

| Layer | Implementation |
|---|---|
| Shell / rendering | GPUI (gpui-fast 0.1.17 + gpui-kit 0.10.0 — retained-mode GPU-native rendering, single process; only the HTML / PDF previews embed the system WebView on demand) |
| UI | Pure Rust: gpui-component + hand-drawn widgets |
| Terminal | alacritty_terminal (in-process VT parsing — zero IPC, zero serialization) · portable-pty · bundled ConPTY on Windows (Windows Terminal 1.24) |
| State / layout | Single store · recursive SplitNode tree |
| Config / layout persistence | rusqlite (`config.db` for settings · `layout.db` for the UI layout) |
| Git / files | git2 (libgit2) · notify + ignore |
| Usage stats | rusqlite local ledger · hand-drawn trend charts |
| Mobile relay | axum + tokio WebSocket (`relay-server/`) · React + Vite PWA (`mobile/`) · Flutter + `flutter_rust_bridge` native app (`mobile-app/`) |
| Tests | **4,401 Rust tests** (54 test targets) |

---

## Getting started

### Download

Grab the latest build from [Releases](https://github.com/dreamlonglll/mini-term/releases) — three platforms:

- **Windows x64 (primary platform)** — `Mini-Term_*_x64-setup.exe` installer (NSIS, per-user install without admin rights; upgrades in the same directory, and **uninstalls the old build first** instead of overwriting files; the desktop shortcut is an opt-in checkbox on the components page, and upgrades keep your previous choice)
- **macOS arm64 (Apple Silicon)** — `Mini-Term_*_aarch64.dmg`
- **macOS x64 (Intel)** — `Mini-Term_*_x64.dmg`
- **Linux x64** — `Mini-Term_*_amd64.deb` or `Mini-Term_*_amd64.tar.gz`

> **Platform support**
> - **Windows** — the primary platform with guaranteed usability; all daily development and testing happens here
> - **macOS / Linux** — supported at the code level but **not well polished**; Issue reports are welcome

If macOS says "is damaged and can't be opened" on first launch, the file isn't actually corrupt — the Release artifact just isn't signed with an Apple Developer ID, so Gatekeeper rejects it. Drag the `.app` into `/Applications` and run this once:

```bash
xattr -cr /Applications/Mini-Term.app
```

### Build from source

Requires Rust >= 1.95 (the repo-root `rust-toolchain.toml` pins 1.98.1, which rustup switches to automatically); the sidecar staging script needs Node.js >= 20 (standard library only, no npm dependencies).

```bash
git clone https://github.com/dreamlonglll/mini-term.git
cd mini-term

node scripts/stage-sidecars.mjs      # build the three sidecars, the syntax-pack library, and stage them (plus portable ConPTY) into target/debug/
cargo run -p mt-app                  # dev
cargo build --release -p mt-app      # output: target/release/mini-term(.exe)
```

> Release bundles ship `miniterm-hook`, the portable ConPTY runtime (Windows), and the `extensions.json` manifest next to the exe (remote Git helpers, SSH tools and the large syntax pack are downloaded as [on-demand extensions](docs/features.md#on-demand-extensions)). Source builds ship no manifest and load sidecars, the dev syntax-pack library and portable ConPTY next to the exe — run `stage-sidecars.mjs` once first (use `--release` for release builds, which stages into `target/release/`).

### Remote Git helper

SSH projects can use the existing Git panel for changes, diffs, commit history, branches, stash and worktrees. **Remote Git starts unauthorized for each SSH project.** Opening Git for the first time asks for confirmation; use that project's context menu to enable or revoke permission, not a global Settings toggle. Only after consent does Mini-Term upload and start the helper matched to the server platform (helpers no longer ship in the installer: a missing one is first downloaded as an [on-demand extension](docs/features.md#on-demand-extensions), or imported from the offline bundle in Settings → Extensions). It uploads over SFTP to the SSH user's `~/.cache/mini-term/git-helper/<sha256>/mt-git-helper`, verifies the content, and runs it over the existing SSH connection. After cancellation, enable it again from the project's context menu without repeated automatic prompts. Permission is bound to that project's SSH endpoint and remote root; changing either requires confirmation again, and newly created worktree projects do not inherit permission.

The server needs Git and permission to execute programs in its user cache; no Rust, root access or new listening port is required. Linux helpers use static musl builds to avoid depending on the server's glibc version. Target platforms are Linux x86_64/aarch64 and macOS x86_64/arm64; **this does not mean every platform or server environment has been verified on real machines**. Missing matching assets or unsupported platforms produce an explicit error, never a fallback to local Git.

**Use trusted servers and repositories only.** Git hooks, filters, signing, commit identity and push/pull credentials follow server configuration; there is no new interactive credential UI. The project root and repository discovery scope are **not an operating-system sandbox**. Disconnected or timed-out writes are never replayed automatically. An unknown outcome blocks further writes, but status reads and recovery inspection remain available. Inspect the remote snapshot and explicitly acknowledge that you have checked it before resuming writes. If the original channel is lost, inspection uses a new channel; acknowledgement does not prove the old process has ended or replay the original operation.

If the server is unreachable, the Git panel offers explicit risk-confirmed abandonment. This only removes the local guard; remote work may continue. It does not stop processes, replay requests or restore project permission. Recovery remains available after revocation; online inspection asks for one-time read-only verification consent (which may upload and start the helper), not ordinary Git permission.

When projects share a remote repository, an unknown operation blocks further writes to that repository. Errors identify the source projects, and the Git panel can navigate to the owner for verification. Related nested-repository records remain visible after revocation; another project never gains the owner's recovery authority.

Revoking a project's permission stops new remote Git operations for that project; **it does not cancel writes already started**, and Git or related child processes may continue. To clean up the cache, first stop remote Git operations and revoke permission for every project using it. Confirm that all Git operations and related child processes have finished, and only then delete the server's `~/.cache/mini-term/git-helper/` cache. Do not delete project directories. See the [full feature list](docs/features.md#building-the-remote-git-helper-from-source) for source-build and staging instructions.

---

## More

- 📖 **[Full feature list](docs/features.md)** — every feature in detail, plus architecture overview and known limitations
- 📱 **[Relay deployment guide](docs/deploy-relay.md)** — the self-hosted relay behind the mobile features
- 🐛 **[Issues / PRs](https://github.com/dreamlonglll/mini-term/issues)** — external contributions are merged after functional verification and a security review

## License

Released under the [MIT License](LICENSE).

Learn AI, join the L site — [LinuxDO](https://linux.do/)
