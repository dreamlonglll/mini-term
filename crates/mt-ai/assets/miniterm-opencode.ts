// miniterm-hook — mini-term status bridge for OpenCode (sst/opencode)
//
// 本文件由 mini-term 生成并维护（设置 → AI Hook 事件 → 注入目标 opencode）。
// 放在 ~/.config/opencode/plugins/ 下由 OpenCode 自动发现；卸载时删除本文件。
//
// 不在 mini-term 的终端里启动（没有 MINITERM_PTY_ID）时整个插件是空操作。
// 事件翻译成 mini-term hook 服务器认识的 PascalCase 名字 POST 到 127.0.0.1；
// 同时在 ~/.miniterm/opencode/sessions/<id>.jsonl 导出会话正文供移动端镜像尾随。
// 任何异常都吞掉，绝不影响 OpenCode 本身。

import { Plugin } from "@opencode/plugin"
import { mkdirSync, writeFileSync, readFileSync } from "node:fs"
import { homedir } from "node:os"
import { join } from "node:path"

const AGENT = "opencode"
const APP_ID = "com.mini-term.app"
const POST_TIMEOUT_MS = 800

type AnyEvent = any

function ptyId(): number | undefined {
	const raw = process.env.MINITERM_PTY_ID
	return raw && /^\d+$/.test(raw) ? Number(raw) : undefined
}

function portFilePath(): string | undefined {
	switch (process.platform) {
		case "win32": {
			const appdata = process.env.APPDATA
			return appdata ? join(appdata, APP_ID, "hook-server.json") : undefined
		}
		case "darwin":
			return join(homedir(), "Library", "Application Support", APP_ID, "hook-server.json")
		case "linux": {
			const data = process.env.XDG_DATA_HOME || join(homedir(), ".local", "share")
			return join(data, APP_ID, "hook-server.json")
		}
		default:
			return undefined
	}
}

function resolvePort(): number | undefined {
	const env = process.env.MINITERM_HOOK_PORT
	if (env && /^\d+$/.test(env)) return Number(env)
	const file = portFilePath()
	if (!file) return undefined
	try {
		const port = JSON.parse(readFileSync(file, "utf8"))?.port
		return typeof port === "number" && port > 0 ? port : undefined
	} catch {
		return undefined
	}
}

function sessionDir(): string {
	return join(homedir(), ".miniterm", "opencode", "sessions")
}

function sessionOf(event: AnyEvent): string | undefined {
	const props = event?.properties ?? event
	const id = props?.sessionID ?? props?.sessionId ?? props?.info?.id
	return typeof id === "string" && id ? id : undefined
}

async function exportSession(ctx: AnyEvent, sessionID: string): Promise<string | undefined> {
	try {
		const messages = await ctx.session.context({ sessionID })
		if (!Array.isArray(messages)) return undefined
		const lines: string[] = []
		for (const message of messages) {
			const role = message?.role
			if (role !== "user" && role !== "assistant") continue
			const parts = Array.isArray(message.parts) ? message.parts : []
			const text = parts
				.filter((part: AnyEvent) => part?.type === "text" || part?.type === "reasoning")
				.map((part: AnyEvent) => typeof part.text === "string" ? part.text.trim() : "")
				.filter((t: string) => t && !t.startsWith("<"))
				.join("\n\n")
			if (!text) continue
			const kind = role === "user" ? "input_text" : "output_text"
			const time = message?.time?.created ?? Date.now()
			lines.push(JSON.stringify({
				type: "message",
				role,
				content: [{ type: kind, text }],
				timestamp: time,
				sessionId: sessionID,
			}))
		}
		const dir = sessionDir()
		mkdirSync(dir, { recursive: true })
		const path = join(dir, `${sessionID}.jsonl`)
		writeFileSync(path, lines.join("\n") + (lines.length ? "\n" : ""), "utf8")
		return path
	} catch {
		return undefined
	}
}

async function post(
	ctx: AnyEvent,
	event: string,
	sessionID: string | undefined,
	fields: Record<string, unknown> = {},
): Promise<void> {
	const pty = ptyId()
	if (pty === undefined || !sessionID) return
	const port = resolvePort()
	if (port === undefined) return
	const transcript = await exportSession(ctx, sessionID)
	const cwd = (event?.properties?.cwd ?? process.cwd()) as string
	const body = JSON.stringify({
		pty_id: pty,
		event,
		agent: AGENT,
		session_id: sessionID,
		cwd,
		transcript_path: transcript ?? "",
		...fields,
	})
	try {
		await fetch(`http://127.0.0.1:${port}/hook`, {
			method: "POST",
			headers: { "content-type": "application/json" },
			body,
			signal: AbortSignal.timeout(POST_TIMEOUT_MS),
		})
	} catch {
		// 本机 hook 服务器没开 / 超时：丢掉这一条，不影响 OpenCode
	}
}

export default Plugin.define({
	id: "miniterm-hook",
	async setup(ctx: AnyEvent) {
		const registrations: Array<{ dispose(): unknown }> = []
		const safe = async (fn: () => Promise<void>) => {
			try { await fn() } catch { /* never break opencode */ }
		}

		registrations.push(await ctx.session.hook("prompt", async (event: AnyEvent) => {
			await safe(() => post(ctx, "UserPromptSubmit", event?.sessionID, {
				prompt: typeof event?.prompt?.text === "string" ? event.prompt.text : "",
			}))
		}))

		registrations.push(await ctx.tool.hook("execute.before", async (event: AnyEvent) => {
			await safe(() => post(ctx, "PreToolUse", event?.sessionID, {
				tool_name: event?.tool, tool_input: event?.input,
			}))
		}))

		registrations.push(await ctx.tool.hook("execute.after", async (event: AnyEvent) => {
			const name = event?.status === "error" ? "PostToolUseFailure" : "PostToolUse"
			await safe(() => post(ctx, name, event?.sessionID, { tool_name: event?.tool }))
		}))

		registrations.push(await ctx.permission.hook("evaluate", async (event: AnyEvent) => {
			// 只上报，不改 effect —— 权限决策仍由 OpenCode 自己完成
			await safe(() => post(ctx, "PermissionRequest", event?.sessionID, {
				tool_name: event?.action, message: event?.message,
			}))
		}))

		registrations.push(await ctx.session.hook("retry", async (event: AnyEvent) => {
			await safe(() => post(ctx, "StopFailure", event?.sessionID, {
				reason: event?.error?.message,
			}))
		}))

		const controller = new AbortController()
		void (async () => {
			try {
				for await (const event of ctx.event.subscribe({ signal: controller.signal })) {
					const type = (event as AnyEvent)?.type
					const id = sessionOf(event)
					if (!id) continue
					if (type === "session.created") {
						await safe(() => post(ctx, "SessionStart", id, { source: "startup" }))
					} else if (type === "session.idle") {
						await safe(() => post(ctx, "Stop", id))
					} else if (type === "session.deleted") {
						await safe(() => post(ctx, "SessionEnd", id, { reason: "other" }))
					}
				}
			} catch { /* aborted on cleanup */ }
		})()

		return () => {
			controller.abort()
			for (const r of registrations) {
				try { void r.dispose() } catch { /* ignore */ }
			}
		}
	},
})
