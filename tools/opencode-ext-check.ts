// 离线验证 opencode 插件模板 `crates/mt-ai/assets/miniterm-opencode.ts`(opencode 2.x 的 TUI 部件):
// 伪造 TUI 插件的 ctx(ctx.data.listen / ctx.data.session / ctx.ui.router),起一个本地 HTTP
// 收集器,逐步断言 POST 出去的 body。opencode 本身不必安装;用 Bun 跑(opencode 2.x 自己就是 Bun)。
//
//   bun run tools/opencode-ext-check.ts [path-to-miniterm-opencode.ts]
//
// 事件序列照 opencode 2.4.2 真机实测抄的(真 TUI + 本机 mock 模型跑出来的 `ctx.data.listen`
// 事件流);Rust 侧另有单测钉住 `case "…":` 事件集与上报事件名的对账(hook_registry/tests.rs)。
import path from "node:path";

const PLUGIN = process.argv[2] ?? path.join(import.meta.dir, "..", "crates", "mt-ai", "assets", "miniterm-opencode.ts");

type Body = Record<string, unknown>;
const received: Body[] = [];
const server = Bun.serve({
	port: 0,
	hostname: "127.0.0.1",
	async fetch(req) {
		if (req.method === "POST" && new URL(req.url).pathname === "/hook") {
			received.push((await req.json()) as Body);
			return new Response("OK");
		}
		return new Response("nf", { status: 404 });
	},
});

let failures = 0;
function check(cond: boolean, msg: string) {
	if (cond) console.log("  ok   " + msg);
	else {
		failures++;
		console.log("  FAIL " + msg);
	}
}
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
/** 上报是串成链异步发的:等收集器安静下来再取 */
async function takeAll(quietMs = 60): Promise<Body[]> {
	let last = -1;
	while (last !== received.length) {
		last = received.length;
		await sleep(quietMs);
	}
	return received.splice(0, received.length);
}
const events = (got: Body[]) => got.map((b) => b.event).join(",");

// ── 伪造的 TUI ctx ──
type Listener = (ev: unknown) => void;
let listeners: Listener[] = [];
let route: Record<string, unknown> = { type: "home" };
const roots = new Map<string, string>();
const statuses = new Map<string, string>();
const pendingPerms = new Map<string, unknown[]>();
const sessionApi = {
	root: (id: string) => roots.get(id) ?? id,
	get: (id: string) => ({ id, location: { directory: `D:/proj/${id}` } }),
	status: (id: string) => statuses.get(id) ?? "idle",
	family: (id: string) => [id, ...[...roots].filter(([, r]) => r === id).map(([c]) => c)],
	permission: { list: (id: string) => pendingPerms.get(id) ?? [] },
	form: { list: () => [] },
};
const ctx = {
	location: { directory: "D:/proj" },
	data: {
		listen(h: Listener) {
			listeners.push(h);
			return () => {
				listeners = listeners.filter((x) => x !== h);
			};
		},
		session: sessionApi,
	},
	ui: { router: { current: () => route } },
};
const fire = (type: string, data: Record<string, unknown>) => {
	for (const h of listeners) h({ name: "event", details: { id: "evt", type, data } });
};
const goto = (sessionID?: string) => {
	route = sessionID ? { type: "session", sessionID } : { type: "home" };
};

const mod = await import(path.resolve(PLUGIN));
const plugin = mod.default as { id: string; setup: (ctx: unknown) => unknown };
check(typeof plugin?.id === "string" && typeof plugin?.setup === "function", "default export is { id, setup } (2.x plugin shape)");

// ── 1. 没有 MINITERM_PTY_ID:空操作 ──
delete process.env.MINITERM_PTY_ID;
process.env.MINITERM_HOOK_PORT = String(server.port);
check(plugin.setup(ctx) === undefined && listeners.length === 0, "no MINITERM_PTY_ID → no listener, no cleanup");
check((await takeAll()).length === 0, "no MINITERM_PTY_ID → nothing posted");

// ── 2. 启动在首页 ──
process.env.MINITERM_PTY_ID = "7";
let cleanup = plugin.setup(ctx) as () => Promise<void>;
let got = await takeAll();
check(got.length === 1 && got[0].event === "SessionStart" && got[0].session_id === undefined && got[0].reason === "startup", "startup on home → SessionStart(no session, startup)");
check(got[0]?.pty_id === 7 && got[0]?.agent === "opencode", "payload carries pty_id / agent=opencode");

// ── 3. 首页发第一条消息:新会话 + 一个普通回合(2.4.2 实测序列) ──
goto("s1");
fire("session.created", { sessionID: "s1", agent: "build" });
fire("session.inbox.enqueued", { sessionID: "s1", item: { type: "user" } });
fire("session.execution.started", { sessionID: "s1" });
fire("session.text.delta", { sessionID: "s1", delta: "hi" });
fire("session.step.ended", { sessionID: "s1", finish: "stop" });
fire("session.execution.succeeded", { sessionID: "s1" });
got = await takeAll();
check(events(got) === "SessionStart,UserPromptSubmit,Stop", `new session turn → SessionStart,UserPromptSubmit,Stop (got ${events(got)})`);
check(got[0]?.session_id === "s1" && got[0]?.reason === "resume", "route switch → SessionStart(s1)");
check(got.every((b) => b.cwd === "D:/proj/s1"), "cwd is the session's directory");

// ── 4. 权限:批准 / 拒绝 / 两个同时挂着 ──
fire("session.execution.started", { sessionID: "s1" });
fire("permission.asked", { id: "per1", sessionID: "s1", action: "shell", resources: ["echo"] });
got = await takeAll();
check(events(got) === "UserPromptSubmit,PermissionRequest" && got[1]?.tool_name === "shell", "permission.asked → PermissionRequest(tool_name=shell)");
fire("permission.replied", { sessionID: "s1", requestID: "per1", reply: "once" });
check(events(await takeAll()) === "PreToolUse", "permission.replied(once) → PreToolUse (back to working)");
fire("permission.asked", { id: "per2", sessionID: "s1", action: "shell" });
fire("permission.asked", { id: "per3", sessionID: "s1", action: "edit" });
await takeAll();
fire("permission.replied", { sessionID: "s1", requestID: "per2", reply: "always" });
check((await takeAll()).length === 0, "one of two pending permissions answered → stay yellow");
fire("permission.replied", { sessionID: "s1", requestID: "per3", reply: "reject" });
check(events(await takeAll()) === "PermissionDenied", "last pending rejected → PermissionDenied");
fire("session.execution.interrupted", { sessionID: "s1", reason: "user" });
got = await takeAll();
check(got.length === 1 && got[0].event === "Stop" && got[0].reason === "aborted", "interrupted(user) → Stop reason=aborted");

// ── 5. 提问工具(Form) ──
fire("session.execution.started", { sessionID: "s1" });
fire("form.created", { form: { id: "frm1", sessionID: "s1", metadata: { kind: "question" } } });
check(events(await takeAll()) === "UserPromptSubmit,Elicitation", "form.created → Elicitation");
fire("form.replied", { id: "frm1", sessionID: "s1", answer: { q0: "A" } });
check(events(await takeAll()) === "ElicitationResult", "form.replied → ElicitationResult");
fire("form.created", { form: { id: "frm2", sessionID: "s1" } });
await takeAll();
fire("form.cancelled", { id: "frm2", sessionID: "s1" });
check(events(await takeAll()) === "ElicitationResult", "form.cancelled → ElicitationResult");

// ── 6. 其余收场方式 ──
fire("session.execution.interrupted", { sessionID: "s1", reason: "superseded" });
check((await takeAll()).length === 0, "interrupted(superseded) → nothing (a new run follows)");
fire("session.execution.started", { sessionID: "s1" });
fire("session.execution.failed", { sessionID: "s1", error: { type: "provider.invalid-request", message: "bad" } });
got = await takeAll();
check(events(got) === "UserPromptSubmit,StopFailure" && got[1]?.error_type === "provider.invalid-request", "failed → StopFailure(error_type)");
fire("session.execution.started", { sessionID: "s1" });
fire("session.execution.interrupted", { sessionID: "s1", reason: "inactivity" });
got = await takeAll();
check(got[1]?.event === "StopFailure" && got[1]?.error_type === "inactivity", "interrupted(inactivity) → StopFailure");

// ── 7. 子代理:父会话的 succeeded 延后到子代理收尾、父会话被 background-result 拉起之后 ──
fire("session.execution.started", { sessionID: "s1" });
fire("session.tool.called", { sessionID: "s1", input: { agent: "general" } });
fire("session.created", { sessionID: "c1", parentID: "s1" });
roots.set("c1", "s1");
fire("session.execution.started", { sessionID: "c1" });
fire("session.execution.succeeded", { sessionID: "s1" });
got = await takeAll();
check(events(got) === "UserPromptSubmit", "parent succeeded while child runs → no Stop yet");
fire("permission.asked", { id: "per9", sessionID: "c1", action: "shell" });
got = await takeAll();
check(got[0]?.event === "PermissionRequest" && got[0]?.session_id === "s1", "child's permission → PermissionRequest on the root session");
fire("permission.replied", { sessionID: "c1", requestID: "per9", reply: "once" });
await takeAll();
fire("session.execution.succeeded", { sessionID: "c1" });
fire("session.inbox.enqueued", { sessionID: "s1", item: { type: "synthetic" } });
fire("session.execution.started", { sessionID: "s1" });
fire("session.execution.succeeded", { sessionID: "s1" });
got = await takeAll();
check(events(got) === "UserPromptSubmit,Stop", `child settles, parent re-runs → UserPromptSubmit,Stop (got ${events(got)})`);

// 父会话没被拉起:宽限期过后补记完成
fire("session.execution.started", { sessionID: "s1" });
fire("session.created", { sessionID: "c2", parentID: "s1" });
fire("session.execution.started", { sessionID: "c2" });
fire("session.execution.succeeded", { sessionID: "s1" });
fire("session.execution.succeeded", { sessionID: "c2" });
got = await takeAll();
check(events(got) === "UserPromptSubmit", "parent not restarted yet → still nothing");
await sleep(1700);
got = await takeAll();
check(events(got) === "Stop", "after the settle grace → deferred Stop");

// ── 8. 后台标签里的会话:一律不报 ──
fire("session.execution.started", { sessionID: "bg" });
fire("permission.asked", { id: "perbg", sessionID: "bg" });
fire("session.execution.succeeded", { sessionID: "bg" });
check((await takeAll()).length === 0, "events of a background tab → nothing");

// ── 9. 切标签:旧的 clear 墓碑,新的 SessionStart + 按它此刻的状态补报 ──
statuses.set("s2", "running");
goto("s2");
await sleep(400); // 路由靠轮询发现
got = await takeAll();
check(events(got) === "SessionEnd,SessionStart,UserPromptSubmit", `switch to a running tab → SessionEnd,SessionStart,UserPromptSubmit (got ${events(got)})`);
check(got[0]?.session_id === "s1" && got[0]?.reason === "clear" && got[1]?.session_id === "s2", "SessionEnd(clear, s1) then SessionStart(s2)");
pendingPerms.set("s3", [{ id: "perX", sessionID: "s3" }]);
statuses.set("s3", "running");
goto("s3");
await sleep(400);
got = await takeAll();
check(events(got) === "SessionEnd,SessionStart,PermissionRequest", "switch to a tab waiting on a permission → PermissionRequest");
// 进子代理视图:归到它的根会话,不算换会话
roots.set("c3", "s3");
goto("c3");
await sleep(400);
check((await takeAll()).length === 0, "viewing a child session → same root, nothing");

// 恢复出来的会话:待批请求过一会儿才同步出来,补报窗口里把黄灯补上
statuses.set("s4", "running");
goto("s4");
await sleep(400);
got = await takeAll();
check(events(got) === "SessionEnd,SessionStart,UserPromptSubmit", "restored running session → working first");
pendingPerms.set("s4", [{ id: "perY", sessionID: "s4" }]);
await sleep(400);
got = await takeAll();
check(events(got) === "PermissionRequest", "permission synced a moment later → PermissionRequest backfilled");

// 回首页
goto();
await sleep(400);
got = await takeAll();
check(events(got) === "SessionEnd,SessionStart" && got[1]?.session_id === undefined, "back to home → SessionEnd(clear) + SessionStart(no session)");

// ── 10. 退出:清理函数返回的 Promise 在 SessionEnd 送达后才结束 ──
goto("s1");
await sleep(400);
await takeAll();
await cleanup();
got = received.splice(0, received.length);
check(got.length === 1 && got[0].event === "SessionEnd" && got[0].reason === "exit" && got[0].session_id === "s1", "cleanup → SessionEnd(exit, s1), delivered before the promise resolves");
check(listeners.length === 0, "cleanup unsubscribes");

// ── 11. 服务器不在:不能抛 ──
process.env.MINITERM_HOOK_PORT = "1";
cleanup = plugin.setup(ctx) as () => Promise<void>;
let threw = false;
try {
	fire("session.execution.started", { sessionID: "s1" });
	fire("session.execution.succeeded", { sessionID: "s1" });
	fire("weird.event", {});
	for (const h of listeners) h(undefined);
	await cleanup();
} catch {
	threw = true;
}
check(!threw, "dead port / malformed events → swallowed, no throw");

server.stop(true);
console.log(failures === 0 ? "\nALL PASSED" : `\n${failures} FAILED`);
process.exit(failures === 0 ? 0 : 1);
