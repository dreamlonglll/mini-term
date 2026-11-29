// miniterm-hook — mini-term 的 opencode 状态上报插件(opencode 2.x 的 TUI 部件)
// miniterm-hook — mini-term status bridge for opencode 2.x (TUI plugin part)
//
// 本文件由 mini-term 生成并维护(设置 → AI Hook 事件 → 注入目标 OpenCode)。mini-term 每次
// 启动都会把它刷成当前版本,手改会被覆盖;要停用请在 mini-term 里卸载,或直接删掉所在的
// miniterm 目录。
// Generated and kept up to date by mini-term; edits are overwritten on its next launch.
// Uninstall from mini-term's settings, or simply delete the enclosing miniterm directory.
//
// 为什么是 TUI 部件而不是 server 部件:opencode 2.x 默认所有终端共用一个后台服务,会话与
// 插件的 server 部件都跑在那里,环境变量是「第一个拉起它的终端」那一份,分不清事件属于哪个
// pane。TUI 部件跑在这个终端自己的 opencode 进程里,MINITERM_PTY_ID 就是本 pane 的。
//
// 工作方式:订阅服务端事件(ctx.data.listen),**只报当前看着的那个会话**(路由
// ctx.ui.router.current();子代理会话归到它的根会话),翻译成 mini-term hook 服务器认识的
// 事件名(与 Claude Code 的 hook 事件同名)POST 到 127.0.0.1 上的本地端口。端口取 mini-term
// 注入给终端的 MINITERM_HOOK_PORT,缺失时读数据目录里的 hook-server.json。不在 mini-term 的
// 终端里(没有 MINITERM_PTY_ID)时整个插件是空操作,不影响 opencode 本身。
//
// 几条实测得来的约束(opencode 2.4.2):
// - 后台标签里的会话照常在跑,它们的事件这里也收得到 —— 一律不报,灯只跟当前会话;切标签 /
//   回首页时按换进来的会话此刻的状态补报一次;
// - 子代理总在后台跑:父会话派出子代理后,自己的 execution 立刻 succeeded,子代理收尾时父会话
//   被 background-result 自动拉起再跑一轮。所以父会话的 succeeded 碰上还有子代理在跑时不算
//   完成,等子代理全部收尾、父会话也停下来才报 Stop;
// - Esc 打断是 execution.interrupted(reason=user),按 Stop + reason=aborted 上报,不算完成;
// - 退出时 opencode 会 await 插件的清理函数,SessionEnd 就在那里发。

import { readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

const AGENT = "opencode";
const APP_ID = "com.mini-term.app";
/** 单次 POST 的上限:hook 服务器在本机回环上,正常几毫秒;超时只丢这一条,不拖慢 opencode */
const POST_TIMEOUT_MS = 800;
/** 路由轮询间隔:切标签、回首页、进出子代理视图都不发事件,只能看路由 */
const ROUTE_POLL_MS = 300;
/** 子代理全部收尾后再等这么久:父会话通常立刻被 background-result 拉起,真没拉起才补记完成 */
const SETTLE_GRACE_MS = 1500;
/** 换会话后这段时间里继续核对待批请求:恢复出来的会话,opencode 的缓存要过一两秒才同步到 */
const REPLAY_RECHECK_MS = 5000;

// opencode 的类型包不绑(包名与形状都还在变),字段按需取
// eslint-disable-next-line @typescript-eslint/no-explicit-any
type Any = any;
type Timer = ReturnType<typeof setTimeout>;

function ptyId(): number | undefined {
	const raw = process.env.MINITERM_PTY_ID;
	return raw && /^\d+$/.test(raw) ? Number(raw) : undefined;
}

/**
 * hook-server.json 的位置,与 miniterm-hook sidecar 的口径逐字一致。
 * (不写成 switch:本文件里的 case 分支只留给订阅的事件,mini-term 按它们数「已注册 N/M」)
 */
function portFilePath(): string | undefined {
	const platform = process.platform;
	if (platform === "win32") {
		const appdata = process.env.APPDATA;
		return appdata ? join(appdata, APP_ID, "hook-server.json") : undefined;
	}
	if (platform === "darwin") return join(homedir(), "Library", "Application Support", APP_ID, "hook-server.json");
	if (platform === "linux") {
		const data = process.env.XDG_DATA_HOME || join(homedir(), ".local", "share");
		return join(data, APP_ID, "hook-server.json");
	}
	return undefined;
}

function resolvePort(): number | undefined {
	const env = process.env.MINITERM_HOOK_PORT;
	if (env && /^\d+$/.test(env)) return Number(env);
	const file = portFilePath();
	if (!file) return undefined;
	try {
		const port = JSON.parse(readFileSync(file, "utf8"))?.port;
		return typeof port === "number" && port > 0 ? port : undefined;
	} catch {
		return undefined;
	}
}

async function postBody(body: string): Promise<void> {
	const port = resolvePort();
	if (port === undefined) return;
	try {
		await fetch(`http://127.0.0.1:${port}/hook`, {
			method: "POST",
			headers: { "content-type": "application/json" },
			body,
			signal: AbortSignal.timeout(POST_TIMEOUT_MS),
		});
	} catch {
		// mini-term 没开 / 端口失效:静默丢弃,状态上报绝不能影响 opencode 本身
	}
}

const str = (v: unknown): string | undefined => (typeof v === "string" && v ? v : undefined);

export default {
	id: "miniterm.hook",
	setup(ctx: Any) {
		const pty = ptyId();
		if (pty === undefined) return;
		const data = ctx?.data;
		if (typeof data?.listen !== "function") return;
		const api = data.session;

		/** 子代理会话 → 派出它的会话(session.created 的 parentID) */
		const parentOf = new Map<string, string>();
		/** 根会话:正在跑的 execution */
		const running = new Set<string>();
		/** 子代理会话:已创建 / 在跑、还没收尾的 */
		const children = new Set<string>();
		/** 根会话的 succeeded 撞上还有子代理在跑:完成延后(值是收尾后的补记定时器) */
		const deferred = new Map<string, Timer | undefined>();
		/** 待批的权限请求 / 待答的表单:请求 id → 所属会话 */
		const permissions = new Map<string, string>();
		const forms = new Map<string, string>();
		/** 已经报给 mini-term 的当前根会话;undefined = 首页(没有会话);null = 还没报过 */
		let shown: string | undefined | null = null;
		/** 给当前根会话报的最后一个事件,与补报的核对截止时刻 */
		let lastSent: string | undefined;
		let recheckUntil = 0;

		const rootOf = (id: string): string => {
			let cur = id;
			for (let i = 0; i < 16; i++) {
				const parent = parentOf.get(cur);
				if (!parent) break;
				cur = parent;
			}
			if (cur !== id) return cur;
			try {
				return str(api?.root?.(id)) ?? id;
			} catch {
				return id;
			}
		};

		const currentRoot = (): string | undefined => {
			try {
				const route = ctx.ui?.router?.current?.();
				const id = route?.type === "session" ? str(route.sessionID) : undefined;
				return id ? rootOf(id) : undefined;
			} catch {
				return undefined;
			}
		};

		const cwdOf = (session: string | undefined): string => {
			try {
				const dir = session ? str(api?.get?.(session)?.location?.directory) : undefined;
				return dir ?? str(ctx.location?.directory) ?? process.cwd();
			} catch {
				return process.cwd();
			}
		};

		// 上报串成一条链:hook 服务器按到达顺序认状态,并发 fetch 不保证先后
		let chain: Promise<void> = Promise.resolve();
		const send = (event: string, session: string | undefined, fields: Record<string, unknown> = {}) => {
			if (session === shown) lastSent = event;
			const body = JSON.stringify({
				pty_id: pty,
				event,
				agent: AGENT,
				session_id: session,
				cwd: cwdOf(session),
				...fields,
			});
			chain = chain.then(() => postBody(body));
			return chain;
		};
		/** 只有当前根会话的事件才报 */
		const report = (root: string, event: string, fields?: Record<string, unknown>) => {
			if (root === shown) send(event, root, fields);
		};

		const busyChildren = (root: string): boolean => {
			for (const id of children) if (rootOf(id) === root) return true;
			return false;
		};
		const pendingLocal = (root: string): boolean => {
			for (const id of permissions.values()) if (rootOf(id) === root) return true;
			for (const id of forms.values()) if (rootOf(id) === root) return true;
			return false;
		};
		/** 插件启动前就挂着的请求(恢复出来的标签)本地没见过,问一下 opencode 的缓存 */
		const pendingRemote = (root: string, kind: "permission" | "form"): boolean => {
			try {
				const family = api?.family?.(root);
				const ids: unknown[] = Array.isArray(family) && family.length ? family : [root];
				return ids.some((id) => {
					const list = api?.[kind]?.list?.(id);
					return Array.isArray(list) && list.length > 0;
				});
			} catch {
				return false;
			}
		};
		const isBusy = (root: string): boolean => {
			if (running.has(root) || deferred.has(root) || busyChildren(root)) return true;
			try {
				return api?.status?.(root) === "running";
			} catch {
				return false;
			}
		};

		const cancelDeferred = (root: string) => {
			const timer = deferred.get(root);
			if (timer) clearTimeout(timer);
			deferred.delete(root);
		};

		// 换进来的会话可能正跑着 / 正等你:按它此刻的状态补报一次,否则灯停在 SessionStart 的空闲
		const replay = (root: string) => {
			for (const [, id] of permissions) if (rootOf(id) === root) return void send("PermissionRequest", root);
			for (const [, id] of forms) if (rootOf(id) === root) return void send("Elicitation", root);
			if (pendingRemote(root, "permission")) return void send("PermissionRequest", root);
			if (pendingRemote(root, "form")) return void send("Elicitation", root);
			if (isBusy(root)) send("UserPromptSubmit", root);
		};

		/** 当前会话变了(首次 / 切标签 / 新建 / 回首页):旧的打 clear 墓碑,新的 SessionStart */
		const syncRoute = () => {
			const root = currentRoot();
			if (root === shown) return;
			const prev = shown;
			shown = root;
			if (prev) send("SessionEnd", prev, { reason: "clear" });
			send("SessionStart", root, { reason: prev === null ? "startup" : "resume" });
			if (root) {
				replay(root);
				recheckUntil = Date.now() + REPLAY_RECHECK_MS;
			}
		};

		/** 补报之后的一小段时间里:opencode 的缓存这才同步出待批请求的,把黄灯补上 */
		const recheck = () => {
			if (!shown || Date.now() > recheckUntil) return;
			if (lastSent === "PermissionRequest" || lastSent === "Elicitation") return;
			if (pendingRemote(shown, "permission")) send("PermissionRequest", shown);
			else if (pendingRemote(shown, "form")) send("Elicitation", shown);
			else return;
			recheckUntil = 0;
		};

		const childSettled = (child: string) => {
			children.delete(child);
			const root = rootOf(child);
			if (!deferred.has(root) || busyChildren(root) || running.has(root)) return;
			cancelDeferred(root);
			deferred.set(
				root,
				setTimeout(() => {
					if (!deferred.has(root) || busyChildren(root) || running.has(root)) return;
					deferred.delete(root);
					syncRoute();
					report(root, "Stop");
				}, SETTLE_GRACE_MS),
			);
		};

		const onStarted = (id: string) => {
			const root = rootOf(id);
			if (id !== root) {
				// 子代理开跑:父会话要么还在工作,要么在等它,状态不变
				children.add(id);
				return;
			}
			running.add(root);
			cancelDeferred(root);
			report(root, "UserPromptSubmit");
		};

		const onSettled = (id: string, outcome: "succeeded" | "failed" | "interrupted", error?: Any, reason?: string) => {
			const root = rootOf(id);
			if (id !== root) return childSettled(id);
			running.delete(root);
			// 新消息顶掉了这一轮,紧跟着会再 started
			if (outcome === "interrupted" && reason === "superseded") return;
			if (outcome === "succeeded" && busyChildren(root)) {
				cancelDeferred(root);
				deferred.set(root, undefined);
				return;
			}
			cancelDeferred(root);
			if (outcome === "succeeded") report(root, "Stop");
			else if (outcome === "failed") report(root, "StopFailure", { error_type: str(error?.type) ?? "error" });
			else if (reason === "inactivity") report(root, "StopFailure", { error_type: "inactivity" });
			else report(root, "Stop", { reason: "aborted" });
		};

		const onEvent = (ev: Any) => {
			try {
				const details = ev?.details ?? ev;
				const type = str(details?.type);
				// 流式增量每个 token 一条,与状态无关;路由变化另有轮询兜着
				if (!type || type.endsWith(".delta")) return;
				const d = details?.data ?? {};
				syncRoute();
				switch (type) {
					case "session.created": {
						const id = str(d.sessionID);
						const parent = str(d.parentID);
						if (id && parent) {
							parentOf.set(id, parent);
							children.add(id);
						}
						return;
					}
					case "session.execution.started": {
						const id = str(d.sessionID);
						if (id) onStarted(id);
						return;
					}
					case "session.execution.succeeded":
					case "session.execution.failed":
					case "session.execution.interrupted": {
						const id = str(d.sessionID);
						if (!id) return;
						const outcome = type.slice("session.execution.".length) as "succeeded" | "failed" | "interrupted";
						onSettled(id, outcome, d.error, str(d.reason));
						return;
					}
					case "permission.asked": {
						const id = str(d.sessionID);
						if (!id) return;
						const request = str(d.id);
						if (request) permissions.set(request, id);
						report(rootOf(id), "PermissionRequest", { tool_name: str(d.action) });
						return;
					}
					case "permission.replied": {
						const request = str(d.requestID);
						if (request) permissions.delete(request);
						const id = str(d.sessionID);
						if (!id) return;
						const root = rootOf(id);
						if (pendingLocal(root)) return;
						// 批了 → 工具接着跑;拒了 → AI 拿到拒绝结果接着处理。两者都回到工作中、熄黄灯
						report(root, d.reply === "reject" ? "PermissionDenied" : "PreToolUse");
						return;
					}
					case "form.created": {
						const form = d.form ?? {};
						const id = str(form.sessionID);
						if (!id) return;
						const fid = str(form.id);
						if (fid) forms.set(fid, id);
						report(rootOf(id), "Elicitation");
						return;
					}
					case "form.replied":
					case "form.cancelled": {
						const fid = str(d.id);
						if (fid) forms.delete(fid);
						const id = str(d.sessionID);
						if (!id) return;
						const root = rootOf(id);
						if (pendingLocal(root)) return;
						report(root, "ElicitationResult");
						return;
					}
					case "session.deleted": {
						const id = str(d.sessionID);
						if (!id) return;
						running.delete(id);
						children.delete(id);
						cancelDeferred(id);
						return;
					}
				}
			} catch {
				// 插件里抛出去会惊动 opencode 的事件分发,任何意外都在这里吞掉
			}
		};

		let stop: unknown;
		try {
			stop = data.listen(onEvent);
		} catch {
			return;
		}
		try {
			syncRoute();
		} catch {}
		const timer = setInterval(() => {
			try {
				syncRoute();
				recheck();
			} catch {}
		}, ROUTE_POLL_MS);
		(timer as Any)?.unref?.();

		return () => {
			clearInterval(timer);
			for (const t of deferred.values()) if (t) clearTimeout(t);
			try {
				if (typeof stop === "function") stop();
			} catch {}
			// opencode 退出时会等清理函数的 Promise:SessionEnd 在这里发得出去
			return send("SessionEnd", shown ?? undefined, { reason: "exit" });
		};
	},
};
