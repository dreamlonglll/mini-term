#!/usr/bin/env node
// mt-app 拆 crate 的模块分层检查(配套文档:../2026-12-13-mt-app-crate-split.md)。
//
// 做什么:扫 `crates/mt-app/src` 里所有 `crate::<顶层模块>` 引用,按下面的目标分层
// 统计「低层 → 高层」与「同级特性互引」的违规边。拆 crate 之前这些边必须清零 ——
// crate 之间不允许循环依赖。
//
// 用法(在仓库根目录):
//   node docs/plans/mt-app-crate-split/app_layers.cjs            # 摘要
//   node docs/plans/mt-app-crate-split/app_layers.cjs --full     # 列全部符号与所在文件
//   node docs/plans/mt-app-crate-split/app_layers.cjs --max 157  # 生产代码违规超过 157 处时退出码 1
//
// 口径与局限:
// - 只认 `crate::…` 路径(含 `use crate::{a, b::c}` 这类 use 树);`super::` 链不展开,
//   顶层模块之间实际上没人这么写。
// - 生产 / 测试的切分是近似的:文件名是 `tests.rs` / `*_tests.rs` 的整份算测试,其余文件里
//   第一个 `#[cfg(test)] mod xxx {` 之后的算测试。
// - 引用落点三类:顶层模块名 → 该模块;小写且带子路径、又不是顶层模块 → main.rs 从下层 crate
//   再导出的模块(记作 `@名字`,不算违规);其余 → crate 根条目(记作 `main`,即 main.rs 里
//   定义的 action / 函数)。`use crate::persist;` 这种不带子路径的再导出引用会被误记成 `main`,
//   基线 157 处里有 3 处是这样(store → main 的 persist×2 / project_tree×1)。
const fs = require('fs');
const path = require('path');

const ROOT = 'crates/mt-app/src';

// 目标分层:模块 → 将来所在的 crate。没列出的顶层模块都留在壳(shell,即 bin crate mt-app)。
const LAYERS = {
  kit: 'ui i18n overlay menu dnd spin_dot date_picker motion motion_kit fold_motion height_reveal segment_slider tab_expansion frost dialog_host native_view overlay_motion popover_reveal prompt',
  state: 'store notify toast pane pane_actions redraw secrets extensions theme clipboard terminal_links ssh_quick_connect ssh_activity branch_family fs_ops hotkeys mobile_relay',
  viewer: 'file_viewer image_lightbox syntax_pack syntax_languages mermaid_compat',
  git: 'git',
  agent: 'agent_session',
};
// 数字小 = 更底层,只许依赖数字更小的层。git 与 agent 同级,互不依赖。
const RANK = { kit: 0, state: 1, viewer: 2, git: 3, agent: 3, shell: 4 };

const layerOfModule = {};
for (const [layer, mods] of Object.entries(LAYERS)) {
  for (const m of mods.split(' ')) layerOfModule[m] = layer;
}

const files = [];
(function walk(dir) {
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    const p = path.join(dir, e.name);
    if (e.isDirectory()) walk(p);
    else if (e.name.endsWith('.rs')) files.push(p);
  }
})(ROOT);
const topModules = new Set(
  files.map((f) => path.relative(ROOT, f).split(path.sep)[0].replace(/\.rs$/, '')),
);

function stripComments(src) {
  return src
    .replace(/\/\*[\s\S]*?\*\//g, '')
    .split('\n')
    .map((line) => {
      const i = line.indexOf('//');
      return i >= 0 ? line.slice(0, i) : line;
    })
    .join('\n');
}

/** 展开 use 树:`a::{b, c::{d}}` → `a::b`、`a::c::d`。 */
function expandUseTree(prefix, body, out) {
  let depth = 0;
  let cur = '';
  const items = [];
  for (const ch of body) {
    if (ch === '{') depth++;
    if (ch === '}') depth--;
    if (ch === ',' && depth === 0) {
      items.push(cur);
      cur = '';
    } else {
      cur += ch;
    }
  }
  items.push(cur);
  for (let item of items) {
    item = item.trim().replace(/\s+as\s+\w+$/, '');
    if (!item) continue;
    const brace = item.indexOf('{');
    if (brace >= 0) {
      const head = item.slice(0, brace).replace(/::\s*$/, '').trim();
      const next = prefix.concat(head ? head.split('::').map((s) => s.trim()) : []);
      expandUseTree(next, item.slice(brace + 1, item.lastIndexOf('}')), out);
    } else {
      out.push(prefix.concat(item.split('::').map((s) => s.trim())).join('::'));
    }
  }
}

/** 源码里全部 `crate::…` 路径(去掉开头的 `crate::`)。 */
function crateRefs(src) {
  const out = [];
  const re = /\bcrate::/g;
  const closing = (from) => {
    let depth = 1;
    let j = from;
    while (j < src.length && depth > 0) {
      if (src[j] === '{') depth++;
      else if (src[j] === '}') depth--;
      j++;
    }
    return j;
  };
  let m;
  while ((m = re.exec(src))) {
    const i = re.lastIndex;
    if (src[i] === '{') {
      const j = closing(i + 1);
      expandUseTree([], src.slice(i + 1, j - 1), out);
      re.lastIndex = j;
      continue;
    }
    const head = /^[A-Za-z_][A-Za-z0-9_]*(::[A-Za-z_][A-Za-z0-9_]*)*(::\{)?/.exec(src.slice(i));
    if (!head) continue;
    if (head[2]) {
      const start = i + head[0].length;
      const j = closing(start);
      expandUseTree(head[0].slice(0, -3).split('::'), src.slice(start, j - 1), out);
      re.lastIndex = j;
    } else {
      out.push(head[0]);
    }
  }
  return out;
}

const layerOf = (m) => (m.startsWith('@') ? 'lower' : layerOfModule[m] || 'shell');
const allowed = (from, to) => to === 'lower' || from === to || from === 'shell' || RANK[to] < RANK[from];

const violations = {};
for (const file of files) {
  const rel = path.relative(ROOT, file).replace(/\\/g, '/');
  const top = rel.split('/')[0].replace(/\.rs$/, '');
  const src = stripComments(fs.readFileSync(file, 'utf8'));
  let prod = src;
  let test = '';
  if (/(^|_)tests\.rs$/.test(path.basename(file))) {
    prod = '';
    test = src;
  } else {
    const at = src.search(/#\[cfg\(test\)\]\s*(pub(\([a-z]+\))?\s+)?mod\s+\w+\s*\{/);
    if (at >= 0) {
      prod = src.slice(0, at);
      test = src.slice(at);
    }
  }
  for (const [text, isTest] of [[prod, false], [test, true]]) {
    for (const ref of crateRefs(text)) {
      const seg = ref.split('::');
      let target;
      if (topModules.has(seg[0])) target = seg[0];
      else if (/^[a-z_0-9]+$/.test(seg[0]) && seg.length > 1) target = `@${seg[0]}`;
      else target = 'main';
      if (target === top) continue;
      const from = layerOf(top);
      const to = layerOf(target);
      if (allowed(from, to)) continue;
      const group = (violations[`${from} → ${to}`] ||= {});
      const edge = (group[`${top} → ${target}`] ||= { prod: 0, test: 0, syms: new Set(), files: new Set() });
      if (isTest) {
        edge.test++;
      } else {
        edge.prod++;
        edge.syms.add(seg.slice(1, 3).join('::') || seg[0]);
        edge.files.add(rel);
      }
    }
  }
}

const args = process.argv.slice(2);
const full = args.includes('--full');
const maxAt = args.indexOf('--max');
const max = maxAt >= 0 ? Number(args[maxAt + 1]) : null;

let totalProd = 0;
let totalTest = 0;
for (const [groupName, group] of Object.entries(violations).sort()) {
  const edges = Object.entries(group).sort((a, b) => b[1].prod - a[1].prod);
  const prod = edges.reduce((sum, [, e]) => sum + e.prod, 0);
  const test = edges.reduce((sum, [, e]) => sum + e.test, 0);
  totalProd += prod;
  totalTest += test;
  console.log(`\n## ${groupName}  (生产 ${prod} / 测试 ${test})`);
  for (const [name, e] of edges) {
    const syms = [...e.syms];
    const shown = full ? syms : syms.slice(0, 6);
    const more = !full && syms.length > 6 ? ' …' : '';
    console.log(
      `  ${name.padEnd(36)} prod=${String(e.prod).padStart(3)} test=${String(e.test).padStart(3)}  ${shown.join(', ')}${more}`,
    );
    if (full && e.files.size) console.log(`      文件: ${[...e.files].join(', ')}`);
  }
}
console.log(`\n违规引用合计: 生产 ${totalProd} / 测试 ${totalTest}`);

if (max !== null && totalProd > max) {
  console.error(`生产代码违规 ${totalProd} 处,超过上限 ${max}`);
  process.exit(1);
}
