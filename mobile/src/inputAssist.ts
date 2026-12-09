/**
 * 移动端输入辅助纯逻辑（参考 T3 Code）：
 * - `@` 文件引用、`/` 命令与技能、`$技能` 三态触发检测；
 * - 路径词排除（`/src/App.tsx`）与货币金额排除（`$5` / `$9.99` / `$10k`）；
 * - `/` 菜单按位置过滤（行首展示原生命令 + Skills，非行首隐藏命令、保留 Skills）；
 * - `/skill`、`/skill:<q>`、`/sk` 查询 + 精确/前缀/词边界/包含/描述/子序列多层级打分排序；
 * - 同名去重（含原生命令与 user-invocable skills 重名消除）及尾随空格吞并。
 */
import type { MobileSkillItem } from './protocol';

export type AssistTriggerKind = 'file' | 'slash' | 'skill';

export interface AssistTrigger {
  kind: AssistTriggerKind;
  start: number;
  end: number;
  query: string;
  atMessageStart: boolean;
}

export interface BuiltinSlashCommand {
  name: string;
  description: string;
}

export type SlashAssistEntry =
  | { kind: 'command'; name: string; description: string }
  | { kind: 'skill'; skill: MobileSkillItem };

const CURRENCY_SYMBOL_RE = /^[\p{Sc}]/u;
const CURRENCY_AMOUNT_RE = /^\.?[0-9][0-9,._]*(?:[kKmMbBtT]|[eE][0-9]+)?[.,;:!?)]*$/;
const IDENT_BOUNDARIES = ['-', '_', '/'] as const;
const DEFAULT_BOUNDARIES = [' ', '-', '_', '/'] as const;

/** 词内第二个 `/` 或 `\` 让整个词成为路径（如 `/src/App.tsx`），不触发 `/` 补全。 */
export function isPathWord(text: string, wordStart: number, caret: number): boolean {
  let wordEnd = caret;
  while (wordEnd < text.length && !/\s/.test(text[wordEnd])) {
    wordEnd += 1;
  }
  return /[/\\]/.test(text.slice(wordStart + 1, wordEnd));
}

/** `$5`、`€9.99`、`$10k`、`($5)` 等金额写法不触发 skill 补全。 */
export function isCurrencyAmountQuery(query: string): boolean {
  return query.length > 0 && CURRENCY_AMOUNT_RE.test(query);
}

/**
 * 解析输入框当前光标处是否处于 `@文件`、`/命令与技能` 或 `$技能` 补全上下文。
 * 触发符必须在字符串开头或空白字符之后，避免在邮箱 / URL / 路径 / 金额中间误弹。
 */
export function detectAssistTrigger(text: string, caret: number): AssistTrigger | null {
  const safeCaret = Math.max(0, Math.min(caret, text.length));
  let start = safeCaret;
  while (start > 0 && !/\s/.test(text[start - 1])) {
    start -= 1;
  }
  if (start >= safeCaret) return null;
  const token = text.slice(start, safeCaret);
  const head = token[0];
  if (head === '@') {
    return {
      kind: 'file',
      start,
      end: safeCaret,
      query: token.slice(1),
      atMessageStart: start === 0,
    };
  }
  if (head === '/') {
    if (isPathWord(text, start, safeCaret)) return null;
    return {
      kind: 'slash',
      start,
      end: safeCaret,
      query: token.slice(1),
      atMessageStart: start === 0,
    };
  }
  const currency = CURRENCY_SYMBOL_RE.exec(token);
  if (currency) {
    const query = token.slice(currency[0].length);
    if (isCurrencyAmountQuery(query)) return null;
    return {
      kind: 'skill',
      start,
      end: safeCaret,
      query,
      atMessageStart: start === 0,
    };
  }
  return null;
}

export function dedupeSkillsByName(skills: readonly MobileSkillItem[]): MobileSkillItem[] {
  const seen = new Set<string>();
  const out: MobileSkillItem[] = [];
  for (const skill of skills) {
    const key = skill.name.trim().toLowerCase();
    if (!key || seen.has(key)) continue;
    seen.add(key);
    out.push(skill);
  }
  return out;
}

function lengthPenalty(value: string, query: string): number {
  return Math.min(64, Math.max(0, value.length - query.length));
}

function findBoundaryMatchIndex(
  value: string,
  query: string,
  markers: readonly string[],
): number | null {
  let best: number | null = null;
  for (const marker of markers) {
    const idx = value.indexOf(`${marker}${query}`);
    if (idx === -1) continue;
    const matchIdx = idx + marker.length;
    if (best === null || matchIdx < best) best = matchIdx;
  }
  return best;
}

function scoreSubsequenceMatch(value: string, query: string): number | null {
  if (!query) return 0;
  let qi = 0;
  let firstIdx = -1;
  let prevIdx = -1;
  let gapPenalty = 0;
  for (let vi = 0; vi < value.length; vi += 1) {
    if (value[vi] !== query[qi]) continue;
    if (firstIdx === -1) firstIdx = vi;
    if (prevIdx !== -1) gapPenalty += vi - prevIdx - 1;
    prevIdx = vi;
    qi += 1;
    if (qi === query.length) {
      const spanPenalty = vi - firstIdx + 1 - query.length;
      return firstIdx * 2 + gapPenalty * 3 + spanPenalty + lengthPenalty(value, query);
    }
  }
  return null;
}

function scoreQueryMatch(input: {
  value: string;
  query: string;
  exactBase: number;
  prefixBase?: number;
  boundaryBase?: number;
  includesBase?: number;
  fuzzyBase?: number;
  boundaryMarkers?: readonly string[];
}): number | null {
  const { value, query } = input;
  if (!value || !query) return null;
  const penalty = lengthPenalty(value, query);
  if (value === query) return input.exactBase;
  if (input.prefixBase !== undefined && value.startsWith(query)) {
    return input.prefixBase + penalty;
  }
  if (input.boundaryBase !== undefined) {
    const bIdx = findBoundaryMatchIndex(value, query, input.boundaryMarkers ?? DEFAULT_BOUNDARIES);
    if (bIdx !== null) return input.boundaryBase + bIdx * 2 + penalty;
  }
  if (input.includesBase !== undefined) {
    const idx = value.indexOf(query);
    if (idx !== -1) return input.includesBase + idx * 2 + penalty;
  }
  if (input.fuzzyBase !== undefined) {
    const fuzzy = scoreSubsequenceMatch(value, query);
    if (fuzzy !== null) return input.fuzzyBase + fuzzy;
  }
  return null;
}

export function scoreSkill(skill: MobileSkillItem, queryLower: string): number | null {
  const name = skill.name.toLowerCase();
  const desc = (skill.description ?? '').toLowerCase();
  const source = (skill.source ?? '').toLowerCase();
  const scores = [
    scoreQueryMatch({
      value: name,
      query: queryLower,
      exactBase: 0,
      prefixBase: 2,
      boundaryBase: 4,
      includesBase: 6,
      fuzzyBase: 100,
      boundaryMarkers: IDENT_BOUNDARIES,
    }),
    scoreQueryMatch({
      value: desc,
      query: queryLower,
      exactBase: 20,
      prefixBase: 22,
      boundaryBase: 24,
      includesBase: 26,
    }),
    scoreQueryMatch({
      value: source,
      query: queryLower,
      exactBase: 40,
      prefixBase: 42,
      includesBase: 44,
    }),
  ].filter((s): s is number => s !== null);
  return scores.length > 0 ? Math.min(...scores) : null;
}

/** `$` 技能菜单过滤排序：去重 + 多层级打分。 */
export function filterSkills(skills: readonly MobileSkillItem[], query: string): MobileSkillItem[] {
  const unique = dedupeSkillsByName(skills);
  const q = query.trim().replace(/^\p{Sc}+/u, '').toLowerCase();
  if (!q) return unique;
  const scored: Array<{ score: number; item: MobileSkillItem }> = [];
  for (const item of unique) {
    const score = scoreSkill(item, q);
    if (score !== null) scored.push({ score, item });
  }
  scored.sort((a, b) => a.score - b.score || a.item.name.localeCompare(b.item.name));
  return scored.map((s) => s.item);
}

/**
 * `/` 菜单构建与搜索排序（对齐 t3code `composerSlashCommandSearch.ts` + `use-composer-command-menu.ts`）：
 * - 行首同时展示常用原生斜杠命令（按 skills 小写名剔除重复）与全部 Skills；
 * - 非行首隐藏原生命令，依然保留全部 Skills；
 * - 支持 `/skill` 置顶全部技能、`/skill:<q>` 按子串搜技能、`/sk` 兜底带出技能。
 */
export function buildSlashAssistItems(
  skills: readonly MobileSkillItem[],
  builtinCommands: readonly BuiltinSlashCommand[],
  query: string,
  atMessageStart: boolean,
): SlashAssistEntry[] {
  const uniqueSkills = dedupeSkillsByName(skills);
  const skillNameSet = new Set(uniqueSkills.map((s) => s.name.trim().toLowerCase()));

  const entries: SlashAssistEntry[] = [];
  if (atMessageStart) {
    for (const cmd of builtinCommands) {
      if (!skillNameSet.has(cmd.name.trim().toLowerCase())) {
        entries.push({ kind: 'command', name: cmd.name, description: cmd.description });
      }
    }
  }
  for (const skill of uniqueSkills) {
    entries.push({ kind: 'skill', skill });
  }

  const q = query.trim().replace(/^\/+/, '').toLowerCase();
  if (!q) return entries;

  const ranked: Array<{ score: number; rankGroup: number; name: string; entry: SlashAssistEntry }> =
    [];
  for (const entry of entries) {
    let score: number | null = null;
    if (entry.kind === 'skill') {
      if (q === 'skill') {
        score = 0;
      } else {
        const sq = q.startsWith('skill:') ? q.slice('skill:'.length) : q;
        if (!sq) {
          score = 0;
        } else {
          const hit = scoreSkill(entry.skill, sq);
          score = hit !== null ? hit : 'skill'.startsWith(q) ? Number.MAX_SAFE_INTEGER : null;
        }
      }
    } else {
      const cmdScores = [
        scoreQueryMatch({
          value: entry.name.toLowerCase(),
          query: q,
          exactBase: 0,
          prefixBase: 2,
          boundaryBase: 4,
          includesBase: 6,
          fuzzyBase: 100,
          boundaryMarkers: IDENT_BOUNDARIES,
        }),
        scoreQueryMatch({
          value: entry.description.toLowerCase(),
          query: q,
          exactBase: 20,
          prefixBase: 22,
          boundaryBase: 24,
          includesBase: 26,
        }),
      ].filter((s): s is number => s !== null);
      score = cmdScores.length > 0 ? Math.min(...cmdScores) : null;
    }

    if (score !== null) {
      ranked.push({
        score,
        rankGroup: entry.kind === 'command' ? 0 : 1,
        name: entry.kind === 'command' ? entry.name.toLowerCase() : entry.skill.name.toLowerCase(),
        entry,
      });
    }
  }

  ranked.sort((a, b) => a.score - b.score || a.rankGroup - b.rankGroup || a.name.localeCompare(b.name));
  return ranked.map((r) => r.entry);
}

/** 若替换串带尾随空格且目标区间紧接着已有空格，吞并该空格防双空格。 */
export function extendReplacementEndForTrailingSpace(
  text: string,
  end: number,
  inserted: string,
): number {
  return inserted.endsWith(' ') && text[end] === ' ' ? end + 1 : end;
}

export function formatSlashEntryInsertion(entry: SlashAssistEntry, skillPrefix: string): string {
  if (entry.kind === 'command') {
    return `/${entry.name} `;
  }
  const p = skillPrefix || '/';
  return `${p}${entry.skill.name} `;
}

export function isSkillReloadCommand(text: string): boolean {
  const normalized = text.trim().toLowerCase();
  return normalized === '/reload-skills' || normalized === '/reload-plugins';
}
