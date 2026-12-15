// 移动端 PWA 的纯逻辑单测(零依赖):直接 import `mobile/src` 下零运行时依赖的 .ts 模块,
// 靠 Node 自带的 type stripping(Node ≥ 22.18 / 23.6 默认开启)跑,不引入测试框架与构建步骤。
//
// 覆盖:
// - relay/mirrorMerge.ts   重订阅快照按 seq 合并 / 追加去重 / 分页前插
// - relay/commandSlot.ts   指令单槽状态机(回执、超时 / 断线 / 桌面掉线 → 结果未知、迟到回执升级、重连复位)
// - navStack.ts            History API 同步规划(含一个模拟浏览器历史栈的端到端推演)
// - pullGesture.ts         下拉刷新判顶 / 横滑放弃 / 阻尼
// - relay/requestId.ts     请求 id:非安全上下文(http:// 中转,无 randomUUID)回落 getRandomValues
// - relay/uploadPlan.ts    附件上传:分块规划 / base64 / 压缩判定 / 大文件提醒 / 发送条件 / 回执清理 / 状态机
// - mirrorRows.ts          镜像行切分 / 可作答问答判定 / 待确认无问答时的终端引导判定
// - appLink.ts             「在 App 中打开」深链 / intent 链接 / 平台判定 / 横幅 7 天关闭期;
//                          深链期望值直接读 mobile-app/rust/src/pairing.rs 的 PWA_OPEN_IN_APP_CASES
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const { pathToFileURL } = require('node:url');

const skip =
  process.features && process.features.typescript
    ? false
    : '当前 Node 不支持 type stripping(需要 Node ≥ 22.18 / 23.6),跳过移动端纯逻辑单测';

const srcRoot = path.resolve(__dirname, '..', 'mobile', 'src');
const load = (rel) => import(pathToFileURL(path.join(srcRoot, rel)).href);

function msg(seq, extra = {}) {
  return { seq, source: 'assistant', content: `m${seq}`, timestamp: `t${seq}`, ...extra };
}
const range = (from, to, extra) => {
  const out = [];
  for (let s = from; s <= to; s += 1) out.push(msg(s, extra));
  return out;
};
const seqs = (messages) => messages.map((m) => m.seq);

// ---------------------------------------------------------------------------
// mirrorMerge
// ---------------------------------------------------------------------------

test('镜像合并:首个快照 / 空快照 / 快照覆盖全部已有 → 按快照替换', { skip }, async () => {
  const { mergeMirrorSnapshot } = await load('relay/mirrorMerge.ts');
  const snap = range(10, 19);
  assert.deepEqual(mergeMirrorSnapshot([], false, snap, true), {
    messages: snap,
    hasMore: true,
    merged: false,
  });
  assert.deepEqual(mergeMirrorSnapshot(range(0, 9), false, [], false), {
    messages: [],
    hasMore: false,
    merged: false,
  });
  const covered = mergeMirrorSnapshot(range(15, 19), true, range(10, 19), true);
  assert.equal(covered.merged, false);
  assert.deepEqual(seqs(covered.messages), seqs(range(10, 19)));
  assert.equal(covered.hasMore, true, '没保留更早部分时 hasMore 取快照的');
});

test('镜像合并:同一会话重订阅保留已加载的更早历史,快照覆盖它所含的区间', { skip }, async () => {
  const { mergeMirrorSnapshot } = await load('relay/mirrorMerge.ts');
  // 已「加载更早」到 seq 20,断线期间又来了 10 条;重订阅快照是最近一页 50..79
  const prev = range(20, 69);
  const snap = range(50, 79);
  const out = mergeMirrorSnapshot(prev, true, snap, true);
  assert.equal(out.merged, true);
  assert.deepEqual(seqs(out.messages), seqs(range(20, 79)), '有序、无重复、无缺口');
  assert.equal(out.hasMore, true, '保留了更早部分:沿用旧 hasMore');
  assert.equal(out.messages[0], prev[0], '更早部分沿用旧对象');
  assert.equal(out.messages[30], prev[30], '重叠区逐字段相同的也沿用旧对象(seq 50)');
  assert.equal(out.messages[59], snap[29], '新增部分用快照对象');

  // 已经加载到第一条(旧 hasMore=false):合并后也不该再出「加载更早」
  const toStart = mergeMirrorSnapshot(range(0, 69), false, range(50, 79), true);
  assert.equal(toStart.merged, true);
  assert.equal(toStart.hasMore, false);
});

test('镜像合并:重订阅时来源被重新改标,仍算同一条消息并以快照为准', { skip }, async () => {
  const { mergeMirrorSnapshot } = await load('relay/mirrorMerge.ts');
  const prev = range(0, 9);
  const snap = range(5, 12).map((m) => (m.seq === 6 ? { ...m, source: 'mobile' } : m));
  const out = mergeMirrorSnapshot(prev, false, snap, true);
  assert.equal(out.merged, true);
  assert.deepEqual(seqs(out.messages), seqs(range(0, 12)));
  assert.equal(out.messages[6].source, 'mobile', '快照覆盖它所含的区间');
  assert.equal(out.messages[6], snap[1]);
});

test('镜像合并:判不准是同一条时间线时整体替换(换绑 / 变短 / 缺口 / 恰好首尾相接)', { skip }, async () => {
  const { mergeMirrorSnapshot } = await load('relay/mirrorMerge.ts');
  // 换绑:seq 重新从 0 编号,同 seq 内容不同
  const rebound = range(0, 5).map((m) => ({ ...m, content: `new-${m.seq}` }));
  const r1 = mergeMirrorSnapshot(range(0, 30), false, rebound, false);
  assert.equal(r1.merged, false);
  assert.deepEqual(r1.messages, rebound);
  // 旧列表里有比快照最新一条还新的消息
  const r2 = mergeMirrorSnapshot(range(0, 30), false, range(10, 20), true);
  assert.equal(r2.merged, false);
  assert.deepEqual(seqs(r2.messages), seqs(range(10, 20)));
  // 断线期间新增超过一页:中间有缺口
  const r3 = mergeMirrorSnapshot(range(0, 30), false, range(60, 90), true);
  assert.equal(r3.merged, false);
  assert.equal(r3.hasMore, true);
  // 恰好首尾相接:没有重叠可核对,宁可丢已加载的历史也不拼接
  const r4 = mergeMirrorSnapshot(range(0, 30), false, range(31, 60), true);
  assert.equal(r4.merged, false);
  // 时间戳不同也算不同消息(两段会话首条恰好同文)
  const r5 = mergeMirrorSnapshot(
    range(0, 10),
    false,
    range(0, 3).map((m) => ({ ...m, timestamp: 'other' })),
    false,
  );
  assert.equal(r5.merged, false);
});

test('镜像合并:乱序 / 重复 seq 的快照先规整再合并', { skip }, async () => {
  const { mergeMirrorSnapshot } = await load('relay/mirrorMerge.ts');
  const snap = [msg(12), msg(10), msg(11), msg(12)];
  const out = mergeMirrorSnapshot(range(0, 11), false, snap, true);
  assert.equal(out.merged, true);
  assert.deepEqual(seqs(out.messages), seqs(range(0, 12)));
});

test('镜像合并:实时追加去重、分页前插只收更早的', { skip }, async () => {
  const { appendMirrorMessages, prependOlderMirrorMessages } = await load('relay/mirrorMerge.ts');
  const existing = range(10, 14);
  const appended = appendMirrorMessages(existing, [msg(13), msg(15), msg(16)]);
  assert.deepEqual(seqs(appended), [10, 11, 12, 13, 14, 15, 16]);
  assert.equal(appendMirrorMessages(existing, [msg(14)]), existing, '没有新消息:引用不变');
  assert.deepEqual(seqs(appendMirrorMessages([], [msg(0), msg(1)])), [0, 1]);

  const prepended = prependOlderMirrorMessages(existing, [msg(9), msg(7), msg(8), msg(10)]);
  assert.deepEqual(seqs(prepended), [7, 8, 9, 10, 11, 12, 13, 14]);
  assert.equal(prependOlderMirrorMessages(existing, [msg(12)]), existing);
});

// ---------------------------------------------------------------------------
// commandSlot
// ---------------------------------------------------------------------------

test('指令单槽:回执落定 ok / failed,点选作答成功推进作答进度', { skip }, async () => {
  const slot = await load('relay/commandSlot.ts');
  const sending = slot.beginCommand(slot.EMPTY_COMMAND_SLOT, 'c1');
  assert.equal(sending.pendingCommandId, 'c1');
  assert.equal(sending.receipt, null);

  const ok = slot.settleCommandReceipt(sending, { commandId: 'c1', ok: true });
  assert.equal(ok.pendingCommandId, null);
  assert.deepEqual(ok.receipt, { commandId: 'c1', status: 'ok' });

  const failed = slot.settleCommandReceipt(sending, {
    commandId: 'c1',
    ok: false,
    reason: 'paneNotFound',
  });
  assert.deepEqual(failed.receipt, { commandId: 'c1', status: 'failed', reason: 'paneNotFound' });

  const answering = slot.beginCommand(slot.EMPTY_COMMAND_SLOT, 'a1', 7);
  assert.deepEqual(answering.pendingAnswer, { commandId: 'a1', seq: 7 });
  const answered = slot.settleCommandReceipt(answering, { commandId: 'a1', ok: true });
  assert.deepEqual(answered.answeredProgress, { 7: 1 });
  assert.equal(answered.pendingAnswer, null);
  const rejected = slot.settleCommandReceipt(answering, {
    commandId: 'a1',
    ok: false,
    reason: 'questionNotPending',
  });
  assert.deepEqual(rejected.answeredProgress, {}, '失败不推进');

  assert.equal(slot.settleCommandReceipt(sending, { commandId: 'other', ok: true }), null);
  assert.equal(slot.settleCommandReceipt(slot.EMPTY_COMMAND_SLOT, { commandId: 'c1', ok: true }), null);
});

test('指令单槽:超时 / 断线 / 桌面掉线 → 结果未知并腾出单槽(不自动重发)', { skip }, async () => {
  const slot = await load('relay/commandSlot.ts');
  const sending = slot.beginCommand(slot.EMPTY_COMMAND_SLOT, 'c1');
  for (const cause of ['timeout', 'disconnected', 'desktopOffline']) {
    const out = slot.expireCommand(sending, cause);
    assert.equal(out.pendingCommandId, null, `${cause}: 单槽腾出`);
    assert.deepEqual(out.receipt, { commandId: 'c1', status: 'unknown', cause });
    assert.deepEqual(out.unsettled, { commandId: 'c1', answerSeq: null });
  }
  assert.equal(slot.expireCommand(sending, 'timeout', 'stale-id'), null, '超时只过期自己那条');
  assert.equal(slot.expireCommand(slot.EMPTY_COMMAND_SLOT, 'disconnected'), null, '没有在途指令');
});

test('指令单槽:结果未知后迟到的回执升级结果;发下一条后旧回执不再认', { skip }, async () => {
  const slot = await load('relay/commandSlot.ts');
  const unknown = slot.expireCommand(slot.beginCommand(slot.EMPTY_COMMAND_SLOT, 'a1', 3), 'timeout');
  assert.deepEqual(unknown.unsettled, { commandId: 'a1', answerSeq: 3 });
  const late = slot.settleCommandReceipt(unknown, { commandId: 'a1', ok: true });
  assert.deepEqual(late.receipt, { commandId: 'a1', status: 'ok' });
  assert.equal(late.unsettled, null);
  assert.deepEqual(late.answeredProgress, { 3: 1 }, '迟到的作答成功同样推进进度');

  const next = slot.beginCommand(unknown, 'c2');
  assert.equal(next.unsettled, null);
  assert.equal(slot.settleCommandReceipt(next, { commandId: 'a1', ok: true }), null);
});

test('指令单槽:换新连接时在途的按断线过期、迟到认领作废', { skip }, async () => {
  const slot = await load('relay/commandSlot.ts');
  const sending = slot.beginCommand(slot.EMPTY_COMMAND_SLOT, 'c1');
  const reset = slot.resetCommandSlotForNewLink(sending);
  assert.equal(reset.pendingCommandId, null);
  assert.equal(reset.unsettled, null);
  assert.deepEqual(reset.receipt, { commandId: 'c1', status: 'unknown', cause: 'disconnected' });

  const unknown = slot.expireCommand(sending, 'disconnected');
  const cleared = slot.resetCommandSlotForNewLink(unknown);
  assert.equal(cleared.unsettled, null);
  assert.deepEqual(cleared.receipt, unknown.receipt, '已展示的「结果未知」提示保留');
  assert.equal(slot.resetCommandSlotForNewLink(slot.EMPTY_COMMAND_SLOT), null);
});

test('指令草稿:只有确定写入成功且用户没改过才清空', { skip }, async () => {
  const { draftAfterReceipt } = await load('relay/commandSlot.ts');
  assert.equal(draftAfterReceipt('ls -la', 'ls -la', 'ok'), '');
  assert.equal(draftAfterReceipt('ls -la && pwd', 'ls -la', 'ok'), 'ls -la && pwd');
  assert.equal(draftAfterReceipt('ls -la', 'ls -la', 'failed'), 'ls -la');
  assert.equal(draftAfterReceipt('ls -la', 'ls -la', 'unknown'), 'ls -la');
});

// ---------------------------------------------------------------------------
// navStack
// ---------------------------------------------------------------------------

test('返回栈:state 标记读写', { skip }, async () => {
  const nav = await load('navStack.ts');
  assert.equal(nav.readNavDepth(null), null);
  assert.equal(nav.readNavDepth({ foo: 1 }), null);
  assert.equal(nav.readNavDepth({ __mtNav: 1, depth: -1 }), null);
  assert.equal(nav.readNavDepth({ __mtNav: 1, depth: 1.5 }), null);
  assert.equal(nav.readNavDepth(nav.makeNavState(3)), 3);
});

test('返回栈:同步规划(push / go / 等自己的 go 落地)', { skip }, async () => {
  const { planSync } = await load('navStack.ts');
  assert.deepEqual(
    planSync({ logicalDepth: 2, browserDepth: 0, pendingGo: 0, currentEntryDepth: null }),
    { kind: 'push', markCurrent: 0, depths: [1, 2] },
    '当前记录没标记:先标成当前深度再 push',
  );
  assert.deepEqual(
    planSync({ logicalDepth: 1, browserDepth: 0, pendingGo: 0, currentEntryDepth: 0 }),
    { kind: 'push', markCurrent: null, depths: [1] },
  );
  assert.deepEqual(
    planSync({ logicalDepth: 0, browserDepth: 3, pendingGo: 0, currentEntryDepth: 3 }),
    { kind: 'go', delta: -3 },
  );
  assert.deepEqual(
    planSync({ logicalDepth: 0, browserDepth: 3, pendingGo: 1, currentEntryDepth: 3 }),
    { kind: 'none' },
  );
  assert.deepEqual(
    planSync({ logicalDepth: 2, browserDepth: 2, pendingGo: 0, currentEntryDepth: 2 }),
    { kind: 'none' },
  );
});

test('返回栈:popstate 规划(用户返回关层 / 片段跳转不算导航 / 自己的 go / 前进纠正)', { skip }, async () => {
  const { planPop } = await load('navStack.ts');
  assert.deepEqual(planPop({ stateDepth: 1, logicalDepth: 3, pendingGo: 0, goTarget: 0 }), {
    browserDepth: 1,
    mark: null,
    close: 2,
    go: 0,
    ours: false,
  });
  assert.deepEqual(planPop({ stateDepth: null, logicalDepth: 2, pendingGo: 0, goTarget: 0 }), {
    browserDepth: 2,
    mark: 2,
    close: 0,
    go: 0,
    ours: false,
  });
  assert.deepEqual(planPop({ stateDepth: 1, logicalDepth: 1, pendingGo: 1, goTarget: 1 }), {
    browserDepth: 1,
    mark: null,
    close: 0,
    go: 0,
    ours: true,
  });
  assert.deepEqual(planPop({ stateDepth: null, logicalDepth: 0, pendingGo: 1, goTarget: 1 }), {
    browserDepth: 1,
    mark: 1,
    close: 0,
    go: 0,
    ours: true,
  });
  assert.deepEqual(planPop({ stateDepth: 2, logicalDepth: 0, pendingGo: 0, goTarget: 0 }), {
    browserDepth: 2,
    mark: null,
    close: 0,
    go: -2,
    ours: false,
  });
});

/**
 * 模拟浏览器历史栈 + navigation.ts 的驱动逻辑(只用纯规划函数),端到端推演典型操作序列。
 * `logical` 是应用的视图层数;userBack / fragmentJump 等模拟用户动作。
 */
function makeBrowserSim(nav) {
  const sim = {
    entries: [{ state: nav.makeNavState(0) }],
    index: 0,
    browserDepth: 0,
    pendingGo: 0,
    goTarget: 0,
    logical: 0,
    exited: false,
    queue: [],
  };
  const current = () => sim.entries[sim.index];
  function goBy(delta) {
    sim.pendingGo += 1;
    sim.goTarget = sim.browserDepth + delta;
    sim.queue.push(() => {
      sim.index += delta;
      onPop(current().state);
    });
  }
  function sync() {
    const plan = nav.planSync({
      logicalDepth: sim.logical,
      browserDepth: sim.browserDepth,
      pendingGo: sim.pendingGo,
      currentEntryDepth: nav.readNavDepth(current().state),
    });
    if (plan.kind === 'push') {
      if (plan.markCurrent !== null) current().state = nav.makeNavState(plan.markCurrent);
      sim.entries.splice(sim.index + 1);
      for (const d of plan.depths) {
        sim.entries.push({ state: nav.makeNavState(d) });
        sim.index += 1;
        sim.browserDepth = d;
      }
    } else if (plan.kind === 'go') {
      goBy(plan.delta);
    }
  }
  function onPop(state) {
    const plan = nav.planPop({
      stateDepth: nav.readNavDepth(state),
      logicalDepth: sim.logical,
      pendingGo: sim.pendingGo,
      goTarget: sim.goTarget,
    });
    if (plan.ours) sim.pendingGo -= 1;
    sim.browserDepth = plan.browserDepth;
    if (plan.mark !== null) current().state = nav.makeNavState(plan.mark);
    sim.logical = Math.max(0, sim.logical - plan.close);
    if (plan.go !== 0) goBy(plan.go);
    sync();
  }
  function flush() {
    while (sim.queue.length) sim.queue.shift()();
  }
  return Object.assign(sim, {
    /** 应用内打开 / 关闭视图(含页内「‹ 返回」),随后同步 */
    setLogical(depth) {
      sim.logical = depth;
      sync();
      flush();
    },
    userBack() {
      if (sim.index === 0) {
        sim.exited = true;
        return;
      }
      sim.index -= 1;
      onPop(current().state);
      flush();
    },
    userForward() {
      if (sim.index >= sim.entries.length - 1) return;
      sim.index += 1;
      onPop(current().state);
      flush();
    },
    /** 点 Markdown 脚注锚点:浏览器新建一条 state=null 的记录并触发 popstate */
    fragmentJump() {
      sim.entries.splice(sim.index + 1);
      sim.entries.push({ state: null });
      sim.index += 1;
      onPop(null);
      flush();
    },
  });
}

test('返回栈推演:逐级返回,根视图再返回才离开', { skip }, async () => {
  const nav = await load('navStack.ts');
  const sim = makeBrowserSim(nav);
  sim.setLogical(1); // 进镜像
  sim.setLogical(2); // 切终端视图
  assert.equal(sim.entries.length, 3);
  sim.userBack();
  assert.equal(sim.logical, 1, '终端 → 对话');
  sim.userBack();
  assert.equal(sim.logical, 0, '镜像 → 列表');
  assert.equal(sim.exited, false);
  sim.userBack();
  assert.equal(sim.exited, true, '根视图按返回才离开');
});

test('返回栈推演:页内返回按钮会退掉对应的历史记录,不留「空返回」', { skip }, async () => {
  const nav = await load('navStack.ts');
  const sim = makeBrowserSim(nav);
  sim.setLogical(1);
  sim.setLogical(2);
  sim.setLogical(1); // 页内切回对话
  assert.equal(sim.index, 1);
  assert.equal(sim.pendingGo, 0);
  sim.setLogical(0); // 页内「‹ 返回」
  assert.equal(sim.index, 0);
  sim.userBack();
  assert.equal(sim.exited, true, '没有残留的空记录');
  // 一次清空多层(切换桌面端)
  const sim2 = makeBrowserSim(nav);
  sim2.setLogical(3);
  sim2.setLogical(0);
  assert.equal(sim2.index, 0);
  assert.equal(sim2.logical, 0);
});

test('返回栈推演:脚注锚点跳转不关视图,从脚注返回仍停在同一层,再返回才退层', { skip }, async () => {
  const nav = await load('navStack.ts');
  const sim = makeBrowserSim(nav);
  sim.setLogical(1); // 镜像
  sim.fragmentJump();
  assert.equal(sim.logical, 1, '跳脚注不算导航');
  assert.equal(nav.readNavDepth(sim.entries[sim.index].state), 1, '脚注记录被标成当前层');
  sim.userBack();
  assert.equal(sim.logical, 1, '从脚注返回:还在镜像');
  sim.userBack();
  assert.equal(sim.logical, 0, '再返回才回列表');

  // 停在脚注记录上又开了下一级:返回只退那一级
  const sim2 = makeBrowserSim(nav);
  sim2.setLogical(1);
  sim2.fragmentJump();
  sim2.setLogical(2);
  sim2.userBack();
  assert.equal(sim2.logical, 1);
  // 停在脚注记录上点页内返回:连同脚注那条记录一起退回到根记录
  sim2.setLogical(0);
  assert.equal(sim2.logical, 0);
  assert.equal(sim2.pendingGo, 0);
  assert.equal(nav.readNavDepth(sim2.entries[sim2.index].state), 0);
});

test('返回栈推演:前进到已关掉的视图会被退回,不复活视图', { skip }, async () => {
  const nav = await load('navStack.ts');
  const sim = makeBrowserSim(nav);
  sim.setLogical(2);
  sim.userBack();
  sim.userBack();
  assert.equal(sim.logical, 0);
  sim.userForward();
  assert.equal(sim.logical, 0);
  assert.equal(sim.index, 0, '自动退回到逻辑深度对应的记录');
});

// ---------------------------------------------------------------------------
// pullGesture
// ---------------------------------------------------------------------------

test('下拉刷新:判顶(含 iOS 回弹负值)', { skip }, async () => {
  const { isAtScrollTop } = await load('pullGesture.ts');
  assert.equal(isAtScrollTop(0), true);
  assert.equal(isAtScrollTop(-12), true, 'iOS 回弹时 scrollTop 为负');
  assert.equal(isAtScrollTop(0.5), true, '亚像素');
  assert.equal(isAtScrollTop(1), false);
  assert.equal(isAtScrollTop(480), false, '列表中段');
});

test('下拉刷新:方向判定(横滑 / 上滑放弃,纵向向下才接管)', { skip }, async () => {
  const { classifyPullGesture, AXIS_LOCK_SLOP } = await load('pullGesture.ts');
  assert.equal(classifyPullGesture(3, 4), 'pending', '位移太小先不判');
  assert.equal(classifyPullGesture(0, AXIS_LOCK_SLOP), 'pull');
  assert.equal(classifyPullGesture(4, 30), 'pull');
  assert.equal(classifyPullGesture(10, 10), 'pull', '45° 不算横向占优');
  assert.equal(classifyPullGesture(30, 10), 'abandon', '横滑');
  assert.equal(classifyPullGesture(-30, 12), 'abandon', '反向横滑');
  assert.equal(classifyPullGesture(2, -20), 'abandon', '往上滚列表');
});

test('下拉刷新:阻尼与上限', { skip }, async () => {
  const { pullDistance, PULL_MAX, PULL_TRIGGER } = await load('pullGesture.ts');
  assert.equal(pullDistance(-10), 0);
  assert.equal(pullDistance(0), 0);
  assert.equal(pullDistance(100), 50);
  assert.equal(pullDistance(10_000), PULL_MAX);
  assert.ok(pullDistance(PULL_TRIGGER * 2) >= PULL_TRIGGER, '拉到两倍触发距离即可触发');
});

// ---------------------------------------------------------------------------
// requestId
// ---------------------------------------------------------------------------

const UUID_V4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

test('请求 id:安全上下文直接用 randomUUID', { skip }, async () => {
  const { newRequestId } = await load('relay/requestId.ts');
  const fake = {
    randomUUID: () => 'from-random-uuid',
    getRandomValues: () => {
      throw new Error('有 randomUUID 时不该走回落');
    },
  };
  assert.equal(newRequestId(fake), 'from-random-uuid');
  assert.match(newRequestId(), UUID_V4, '默认取全局 crypto');
});

test('请求 id:非安全上下文(没有 randomUUID)回落 getRandomValues,仍是 v4 形状且不重复', { skip }, async () => {
  const { newRequestId } = await load('relay/requestId.ts');
  // http:// 打开的页面:crypto 只剩 getRandomValues(issue #109)
  const insecure = { getRandomValues: (buf) => globalThis.crypto.getRandomValues(buf) };
  const ids = new Set();
  for (let i = 0; i < 1000; i += 1) {
    const id = newRequestId(insecure);
    assert.match(id, UUID_V4);
    ids.add(id);
  }
  assert.equal(ids.size, 1000);

  // 全 0xff / 全 0x00 字节:版本位与变体位照样落对
  const fill = (v) => ({ getRandomValues: (buf) => buf.fill(v) });
  assert.equal(newRequestId(fill(0xff)), 'ffffffff-ffff-4fff-bfff-ffffffffffff');
  assert.equal(newRequestId(fill(0x00)), '00000000-0000-4000-8000-000000000000');
});

// ---------------------------------------------------------------------------
// uploadPlan(输入框附件上传,issue #111)
// ---------------------------------------------------------------------------

const KiB = 1024;
const MiB = 1024 * 1024;

test('附件分块:0 字节 / 恰好整块 / 多一字节 / 多块边界', { skip }, async () => {
  const plan = await load('relay/uploadPlan.ts');
  const { UPLOAD_CHUNK_BYTES } = await load('protocol.ts');
  const C = UPLOAD_CHUNK_BYTES;
  assert.equal(C, 256 * KiB, '与协议常量同值');

  assert.equal(plan.chunkCount(0), 0, '空文件 0 块:begin 确认后桌面端直接回 uploadResult');
  assert.deepEqual(plan.planChunks(0), []);
  assert.equal(plan.chunkRange(0, 0), null);

  assert.equal(plan.chunkCount(1), 1);
  assert.deepEqual(plan.planChunks(1), [{ seq: 0, offset: 0, length: 1 }]);

  assert.equal(plan.chunkCount(C), 1, '恰好一整块');
  assert.deepEqual(plan.planChunks(C), [{ seq: 0, offset: 0, length: C }]);

  assert.equal(plan.chunkCount(C + 1), 2, '多一字节就多一块');
  assert.deepEqual(plan.planChunks(C + 1), [
    { seq: 0, offset: 0, length: C },
    { seq: 1, offset: C, length: 1 },
  ]);

  assert.equal(plan.chunkCount(3 * C), 3);
  assert.deepEqual(
    plan.planChunks(3 * C).map((r) => [r.offset, r.length]),
    [
      [0, C],
      [C, C],
      [2 * C, C],
    ],
  );

  // 各块首尾相接、总长等于文件大小
  const size = 5 * C + 12345;
  const chunks = plan.planChunks(size);
  assert.equal(chunks.length, 6);
  let cursor = 0;
  for (const [i, r] of chunks.entries()) {
    assert.equal(r.seq, i);
    assert.equal(r.offset, cursor);
    assert.ok(r.length > 0 && r.length <= C);
    assert.deepEqual(plan.chunkRange(i, size), r, 'chunkRange 与分块表一致');
    cursor += r.length;
  }
  assert.equal(cursor, size);
  assert.equal(plan.chunkRange(6, size), null, '越界');
  assert.equal(plan.chunkRange(-1, size), null);
  assert.equal(plan.chunkRange(1.5, size), null);

  // 自定义块大小
  assert.deepEqual(
    plan.planChunks(10, 4).map((r) => r.length),
    [4, 4, 2],
  );
});

test('附件分块:确认字节数随 nextSeq 推进,封顶为文件大小', { skip }, async () => {
  const plan = await load('relay/uploadPlan.ts');
  const C = 256 * KiB;
  const size = 2 * C + 100;
  assert.equal(plan.ackedBytes(0, size), 0, 'begin 的确认 nextSeq=0');
  assert.equal(plan.ackedBytes(1, size), C);
  assert.equal(plan.ackedBytes(2, size), 2 * C);
  assert.equal(plan.ackedBytes(3, size), size, '最后一块不足整块');
  assert.equal(plan.ackedBytes(9, size), size);
  assert.equal(plan.ackedBytes(0, 0), 0);
});

test('附件 base64:与 Buffer 对拍(含跨段边界与大于 64 KiB 的输入)', { skip }, async () => {
  const { bytesToBase64 } = await load('relay/uploadPlan.ts');
  const lengths = [
    0, 1, 2, 3, 4, 5, 24575, 24576, 24577, 65535, 65536, 65537, 100_000, 256 * KiB, 256 * KiB + 1,
  ];
  for (const n of lengths) {
    const bytes = new Uint8Array(n);
    globalThis.crypto.getRandomValues(bytes.subarray(0, Math.min(n, 65536)));
    for (let i = 65536; i < n; i += 1) bytes[i] = (i * 31 + 7) & 0xff;
    assert.equal(bytesToBase64(bytes), Buffer.from(bytes).toString('base64'), `长度 ${n}`);
  }
  // 全 0x00 / 全 0xff 与 subarray 视图(带 byteOffset)
  assert.equal(bytesToBase64(new Uint8Array(70_000)), Buffer.alloc(70_000).toString('base64'));
  const ff = new Uint8Array(70_001).fill(0xff);
  assert.equal(bytesToBase64(ff), Buffer.from(ff).toString('base64'));
  const backing = new Uint8Array(1000).map((_, i) => i & 0xff);
  const view = backing.subarray(17, 917);
  assert.equal(bytesToBase64(view), Buffer.from(view).toString('base64'));
});

test('附件图片压缩判定:只压 jpeg / png / webp,长边 > 2048 或体积 > 2 MB', { skip }, async () => {
  const plan = await load('relay/uploadPlan.ts');
  assert.equal(plan.isCompressibleMime('image/jpeg'), true);
  assert.equal(plan.isCompressibleMime('IMAGE/PNG'), true, '大小写不敏感');
  assert.equal(plan.isCompressibleMime('image/webp'), true);
  assert.equal(plan.isCompressibleMime('image/gif'), false, 'GIF 可能是动图,不动');
  assert.equal(plan.isCompressibleMime('image/heic'), false);
  assert.equal(plan.isCompressibleMime(''), false);
  assert.equal(plan.isCompressibleMime('application/pdf'), false);

  assert.equal(plan.shouldCompress('image/jpeg', 3 * MiB, 4032, 3024), true, '手机原图');
  assert.equal(plan.shouldCompress('image/jpeg', 500 * KiB, 4032, 3024), true, '尺寸超了');
  assert.equal(plan.shouldCompress('image/png', 3 * MiB, 1000, 800), true, '体积超了');
  assert.equal(plan.shouldCompress('image/webp', 100 * KiB, 10, 2049), true, '竖长图长边超了');
  assert.equal(plan.shouldCompress('image/jpeg', 1 * MiB, 1600, 1200), false, '都不超');
  assert.equal(plan.shouldCompress('image/jpeg', 2 * MiB, 2048, 2048), false, '恰好在线上不压');
  assert.equal(plan.shouldCompress('image/jpeg', 2 * MiB + 1, 100, 100), true);
  assert.equal(plan.shouldCompress('image/gif', 50 * MiB, 8000, 8000), false, 'GIF 再大也不压');
  assert.equal(plan.shouldCompress('image/heic', 5 * MiB, 4032, 3024), false);
});

test('附件图片压缩:目标尺寸、结果取舍与文件名', { skip }, async () => {
  const plan = await load('relay/uploadPlan.ts');
  assert.deepEqual(plan.fitLongEdge(4032, 3024), { width: 2048, height: 1536 });
  assert.deepEqual(plan.fitLongEdge(3024, 4032), { width: 1536, height: 2048 });
  assert.deepEqual(plan.fitLongEdge(1000, 500), { width: 1000, height: 500 }, '只缩不放');
  assert.deepEqual(plan.fitLongEdge(2048, 10), { width: 2048, height: 10 });
  assert.deepEqual(plan.fitLongEdge(100_000, 10), { width: 2048, height: 1 }, '极端宽高比:至少 1 像素');
  const big = plan.fitLongEdge(5000, 5000, 5000, 1_000_000);
  assert.ok(big.width * big.height <= 1_000_000, '面积上限(iOS canvas)');
  assert.deepEqual(big, { width: 1000, height: 1000 });
  const def = plan.fitLongEdge(40_000, 30_000);
  assert.ok(def.width <= plan.COMPRESS_MAX_EDGE && def.height <= plan.COMPRESS_MAX_EDGE);
  assert.ok(def.width * def.height <= plan.CANVAS_MAX_AREA);

  assert.equal(plan.acceptCompressedResult(5 * MiB, null), false, 'toBlob 失败');
  assert.equal(plan.acceptCompressedResult(5 * MiB, 0), false, '空 blob');
  assert.equal(plan.acceptCompressedResult(5 * MiB, 6 * MiB), false, '压完更大');
  assert.equal(plan.acceptCompressedResult(5 * MiB, 5 * MiB), false, '没变小');
  assert.equal(plan.acceptCompressedResult(5 * MiB, 800 * KiB), true);

  assert.equal(plan.compressedFileName('IMG_0001.PNG'), 'IMG_0001.jpg');
  assert.equal(plan.compressedFileName('a.b.webp'), 'a.b.jpg');
  assert.equal(plan.compressedFileName('photo'), 'photo.jpg');
  assert.equal(plan.compressedFileName('.hidden'), '.hidden.jpg');
  assert.equal(plan.compressedFileName(''), 'image.jpg');
});

test('附件大文件提醒与展示:> 20 MiB 才提醒;大小格式与扩展名徽标', { skip }, async () => {
  const plan = await load('relay/uploadPlan.ts');
  assert.equal(plan.LARGE_FILE_BYTES, 20 * MiB);
  assert.equal(plan.isLargeFile(20 * MiB), false);
  assert.equal(plan.isLargeFile(20 * MiB + 1), true);
  assert.equal(plan.isLargeFile(0), false);
  assert.equal(plan.newAttachment('a', 'u', 'x.mov', 35 * MiB, 'video/quicktime').large, true);
  assert.equal(plan.newAttachment('a', 'u', 'x.txt', 10, 'text/plain').large, false);
  // 图片压缩前不按原图大小提醒:压完按实际要上传的大小重算
  const photo = plan.newAttachment('p', 'up', 'IMG.PNG', 60 * MiB, 'image/png');
  assert.equal(photo.large, false);
  const compressed = plan.reduceAttachment(photo, {
    type: 'prepared',
    name: 'IMG.jpg',
    size: 1.4 * MiB,
    mime: 'image/jpeg',
  });
  assert.equal(compressed.large, false);
  const gif = plan.reduceAttachment(plan.newAttachment('g', 'ug', 'a.gif', 30 * MiB, 'image/gif'), {
    type: 'prepared',
    name: 'a.gif',
    size: 30 * MiB,
    mime: 'image/gif',
  });
  assert.equal(gif.large, true, 'GIF 不压缩:处理完照原大小提醒');

  assert.equal(plan.formatBytes(0), '0 B');
  assert.equal(plan.formatBytes(1023), '1023 B');
  assert.equal(plan.formatBytes(1024), '1 KB');
  assert.equal(plan.formatBytes(1536), '1.5 KB');
  assert.equal(plan.formatBytes(2 * MiB), '2 MB');
  assert.equal(plan.formatBytes(35 * MiB), '35 MB');
  assert.equal(plan.formatBytes(3 * 1024 * MiB), '3 GB');

  assert.equal(plan.extensionBadge('report.pdf'), 'PDF');
  assert.equal(plan.extensionBadge('archive.tar.gz'), 'GZ');
  assert.equal(plan.extensionBadge('Makefile'), 'FILE');
  assert.equal(plan.extensionBadge('.env'), 'FILE');
  assert.equal(plan.extensionBadge('trailing.'), 'FILE');
  assert.equal(plan.extensionBadge('weird.ext-with-dash'), 'FILE');
});

function att(plan, id, state, extra = {}) {
  const base = plan.newAttachment(id, `up-${id}`, `${id}.png`, 1000, 'image/png');
  return { ...base, state, ...extra };
}

test('附件发送条件:全部就绪才可发,有就绪附件时正文可空', { skip }, async () => {
  const plan = await load('relay/uploadPlan.ts');
  const gate = plan.attachmentSendGate;
  assert.equal(gate('', []), 'empty');
  assert.equal(gate('   \n', []), 'empty');
  assert.equal(gate('ls', []), 'ok');
  assert.equal(gate('', [att(plan, 'a', 'ready')]), 'ok', '只有附件也能发');
  assert.equal(gate('看图', [att(plan, 'a', 'ready'), att(plan, 'b', 'ready')]), 'ok');
  for (const state of ['preparing', 'queued', 'uploading', 'finalizing']) {
    assert.equal(gate('hi', [att(plan, 'a', 'ready'), att(plan, 'b', state)]), 'pending', state);
  }
  assert.equal(
    gate('hi', [att(plan, 'a', 'uploading'), att(plan, 'b', 'failed')]),
    'failed',
    '有失败的优先提示失败',
  );
});

test('附件回执清理:ok 清掉本次发出的;attachmentNotReady 标失效;其它失败 / 结果未知原样保留', { skip }, async () => {
  const plan = await load('relay/uploadPlan.ts');
  const a = att(plan, 'a', 'ready');
  const b = att(plan, 'b', 'ready');
  const c = att(plan, 'c', 'uploading'); // 发送之后才加的
  const list = [a, b, c];
  const sent = [a.uploadId, b.uploadId];

  const ok = plan.attachmentsAfterReceipt(list, sent, { status: 'ok' });
  assert.deepEqual(
    ok.map((x) => x.id),
    ['c'],
    '只清本次发出的,期间新加的不动',
  );

  for (const receipt of [
    { status: 'failed', reason: 'paneNotFound' },
    { status: 'failed', reason: 'writeFailed' },
    { status: 'failed' },
    { status: 'unknown' },
  ]) {
    assert.equal(plan.attachmentsAfterReceipt(list, sent, receipt), list, JSON.stringify(receipt));
  }

  const expired = plan.attachmentsAfterReceipt(list, sent, {
    status: 'failed',
    reason: 'attachmentNotReady',
  });
  assert.equal(expired.length, 3);
  assert.equal(expired[0].state, 'failed');
  assert.equal(expired[0].reason, 'expired');
  assert.equal(expired[1].reason, 'expired');
  assert.equal(expired[2], c, '没发出去的不动');

  assert.equal(plan.attachmentsAfterReceipt(list, [], { status: 'ok' }), list, '没带附件');
  assert.equal(plan.attachmentsAfterReceipt(list, ['other'], { status: 'ok' }), list, '对不上不动');
  // 重传换了 uploadId:旧 id 的回执不再认它
  const retried = plan.reduceAttachment(
    plan.reduceAttachment(a, { type: 'fail', reason: 'timeout' }),
    { type: 'retry', uploadId: 'up-new' },
  );
  assert.equal(plan.attachmentsAfterReceipt([retried], [a.uploadId], { status: 'ok' })[0], retried);
});

test('附件状态机:preparing → queued → uploading(进度)→ finalizing → ready', { skip }, async () => {
  const plan = await load('relay/uploadPlan.ts');
  const a0 = plan.newAttachment('id1', 'up1', 'IMG.PNG', 9 * MiB, 'image/png');
  assert.equal(a0.state, 'preparing');
  assert.equal(a0.isImage, true);
  assert.equal(a0.sentBytes, 0);

  const a1 = plan.reduceAttachment(a0, {
    type: 'prepared',
    name: 'IMG.jpg',
    size: 800 * KiB,
    mime: 'image/jpeg',
    previewUrl: 'blob:x',
  });
  assert.equal(a1.state, 'queued');
  assert.equal(a1.name, 'IMG.jpg');
  assert.equal(a1.size, 800 * KiB);
  assert.equal(a1.mime, 'image/jpeg');
  assert.equal(a1.previewUrl, 'blob:x');
  assert.equal(a1.id, 'id1', '本地身份不变');

  const a2 = plan.reduceAttachment(a1, { type: 'start' });
  assert.equal(a2.state, 'uploading');
  assert.equal(plan.isUploadInFlight(a2.state), true);

  const a3 = plan.reduceAttachment(a2, { type: 'progress', sentBytes: 256 * KiB });
  assert.equal(a3.sentBytes, 256 * KiB);
  assert.equal(plan.uploadPercent(a3), 32);
  assert.equal(plan.reduceAttachment(a3, { type: 'progress', sentBytes: 100 }), a3, '进度不倒退');
  assert.equal(
    plan.reduceAttachment(a3, { type: 'progress', sentBytes: 10 * MiB }).sentBytes,
    800 * KiB,
    '封顶为文件大小',
  );

  const a4 = plan.reduceAttachment(a3, { type: 'allSent' });
  assert.equal(a4.state, 'finalizing');
  assert.equal(a4.sentBytes, a4.size);
  assert.equal(plan.isUploadInFlight(a4.state), true);

  const a5 = plan.reduceAttachment(a4, { type: 'ready' });
  assert.equal(a5.state, 'ready');
  assert.equal(plan.isUploadInFlight(a5.state), false);
  assert.equal(plan.uploadPercent(a5), 100);

  // 空文件:begin 确认后直接 uploadResult,从 uploading 直接就绪
  let empty = plan.newAttachment('e', 'ue', 'empty.txt', 0, 'text/plain');
  empty = plan.reduceAttachment(empty, { type: 'prepared', name: 'empty.txt', size: 0, mime: 'text/plain' });
  empty = plan.reduceAttachment(empty, { type: 'start' });
  empty = plan.reduceAttachment(empty, { type: 'ready' });
  assert.equal(empty.state, 'ready');
  assert.equal(plan.uploadPercent(empty), 0);
});

test('附件状态机:失败、重试换新 uploadId,不匹配的事件原样返回', { skip }, async () => {
  const plan = await load('relay/uploadPlan.ts');
  const uploading = att(plan, 'a', 'uploading', { sentBytes: 500 });

  const failed = plan.reduceAttachment(uploading, {
    type: 'fail',
    reason: 'remoteFailed',
    detail: 'sftp: permission denied',
  });
  assert.equal(failed.state, 'failed');
  assert.equal(failed.reason, 'remoteFailed');
  assert.equal(failed.detail, 'sftp: permission denied');
  assert.equal(
    plan.reduceAttachment(failed, { type: 'fail', reason: 'timeout' }),
    failed,
    '已失败的保留第一个原因',
  );

  const retried = plan.reduceAttachment(failed, { type: 'retry', uploadId: 'up-fresh' });
  assert.equal(retried.state, 'queued');
  assert.equal(retried.uploadId, 'up-fresh', '整份重传换新 uploadId');
  assert.equal(retried.id, 'a');
  assert.equal(retried.sentBytes, 0);
  assert.equal(retried.reason, undefined);
  assert.equal(retried.detail, undefined);

  // 就绪的附件被桌面端判不可用 → 失效
  const expired = plan.reduceAttachment(att(plan, 'b', 'ready'), { type: 'fail', reason: 'expired' });
  assert.equal(expired.state, 'failed');
  assert.equal(expired.reason, 'expired');

  // 与当前状态不匹配的事件:同一个对象
  const preparing = att(plan, 'c', 'preparing');
  const queued = att(plan, 'd', 'queued');
  const ready = att(plan, 'e', 'ready');
  assert.equal(plan.reduceAttachment(preparing, { type: 'start' }), preparing);
  assert.equal(plan.reduceAttachment(queued, { type: 'ready' }), queued);
  assert.equal(plan.reduceAttachment(queued, { type: 'progress', sentBytes: 10 }), queued);
  assert.equal(plan.reduceAttachment(queued, { type: 'allSent' }), queued);
  assert.equal(plan.reduceAttachment(ready, { type: 'retry', uploadId: 'x' }), ready);
  assert.equal(
    plan.reduceAttachment(queued, { type: 'prepared', name: 'n', size: 1, mime: 'm' }),
    queued,
  );
  assert.equal(plan.isUploadInFlight('queued'), false, '排队的不算在途:断线时不判失败');
  assert.equal(plan.isUploadInFlight('preparing'), false);
});

test('附件状态机:断线自动重排最多 3 次,第 4 次判失败;手动重试清零计数', { skip }, async () => {
  const plan = await load('relay/uploadPlan.ts');
  assert.equal(plan.MAX_AUTO_REQUEUES, 3);
  const cut = (a, id) =>
    plan.reduceAttachment(a, { type: 'interrupted', uploadId: id, reason: 'disconnected' });
  const start = (a) => plan.reduceAttachment(a, { type: 'start' });

  let a = att(plan, 'a', 'uploading', { sentBytes: 600 });
  assert.equal(a.autoRequeues, 0);
  for (let n = 1; n <= 3; n += 1) {
    a = cut(a, `up-${n}`);
    assert.equal(a.state, 'queued', `第 ${n} 次断线:回队列`);
    assert.equal(a.uploadId, `up-${n}`, '换新 uploadId');
    assert.equal(a.autoRequeues, n);
    assert.equal(a.sentBytes, 0, '整份重传,进度清零');
    assert.equal(a.reason, undefined);
    a = start(a);
  }
  const before = a.uploadId;
  a = cut(a, 'up-4');
  assert.equal(a.state, 'failed', '第 4 次再断:判失败');
  assert.equal(a.reason, 'disconnected');
  assert.equal(a.uploadId, before, '判失败不换 id(旧 id 由 store 补发 cancel)');
  assert.equal(a.autoRequeues, 3);

  const retried = plan.reduceAttachment(a, { type: 'retry', uploadId: 'up-manual' });
  assert.equal(retried.state, 'queued');
  assert.equal(retried.autoRequeues, 0, '手动重试清零');
  assert.equal(cut(start(retried), 'up-again').state, 'queued', '清零后又能自动重排');

  // 落盘中(字节都传完了)断线同样重排
  const requeued = cut(att(plan, 'f', 'finalizing', { sentBytes: 1000 }), 'up-f2');
  assert.equal(requeued.state, 'queued');
  assert.equal(requeued.sentBytes, 0);

  // 不在途的不受影响:排队 / 就绪 / 准备中 / 已失败
  for (const state of ['queued', 'ready', 'preparing', 'failed']) {
    const x = att(plan, 'x', state);
    assert.equal(cut(x, 'up-x'), x, state);
  }
  // 超时之类的非断线失败照常判失败,自动重排计数不动
  const timedOut = plan.reduceAttachment(
    { ...att(plan, 't', 'uploading'), autoRequeues: 2 },
    { type: 'fail', reason: 'timeout' },
  );
  assert.equal(timedOut.state, 'failed');
  assert.equal(timedOut.autoRequeues, 2);
});

// ---------------------------------------------------------------------------
// mirrorRows: 可作答提问卡片与终端引导判定
// ---------------------------------------------------------------------------

function questionMsg(seq, overrides = {}) {
  return {
    seq,
    source: 'assistant',
    content: 'Choose one',
    timestamp: `t${seq}`,
    kind: 'question',
    questionId: `q-${seq}`,
    questions: [
      {
        header: 'Confirm',
        question: 'Proceed?',
        multiSelect: false,
        options: [
          { label: 'Yes', description: '' },
          { label: 'No', description: '' },
        ],
      },
    ],
    ...overrides,
  };
}

test('对话引导判定:hasAnswerableQuestion 区分可作答问答与不可映射提问', { skip }, async () => {
  const { buildMirrorRows, hasAnswerableQuestion } = await load('mirrorRows.ts');

  // 无消息 / 仅普通消息 / 仅工具调用 → false
  assert.equal(hasAnswerableQuestion([], true), false);
  assert.equal(hasAnswerableQuestion(buildMirrorRows([msg(0)], []), true), false);
  assert.equal(
    hasAnswerableQuestion(buildMirrorRows([msg(0, { kind: 'tool', toolName: 'Bash' })], []), true),
    false,
  );

  // 正常活跃单选提问（后面紧跟并行工具调用仍有效）→ true
  const activeWithTools = buildMirrorRows(
    [questionMsg(1), msg(2, { kind: 'tool', toolName: 'Read' })],
    [],
  );
  assert.equal(hasAnswerableQuestion(activeWithTools, true), true);
  assert.equal(hasAnswerableQuestion(activeWithTools, false), true);

  // 已作答（questionAnswered 标记回流）→ false
  const answered = buildMirrorRows(
    [questionMsg(1), msg(2, { kind: 'questionAnswered', refSeq: 1, labels: ['Yes'] })],
    [],
  );
  assert.equal(hasAnswerableQuestion(answered, true), false);

  // 已过期（后续出现新的非工具消息）→ false
  const stale = buildMirrorRows([questionMsg(1), msg(2)], []);
  assert.equal(hasAnswerableQuestion(stale, true), false);

  // 残缺卡片：缺 questionId / 空题目 / 某题无选项 → false
  const noId = buildMirrorRows([questionMsg(1, { questionId: '  ' })], []);
  assert.equal(hasAnswerableQuestion(noId, true), false);
  const emptyQs = buildMirrorRows([questionMsg(1, { questions: [] })], []);
  assert.equal(hasAnswerableQuestion(emptyQs, true), false);
  const emptyOpts = buildMirrorRows(
    [
      questionMsg(1, {
        questions: [{ header: '', question: 'Free text?', multiSelect: false, options: [] }],
      }),
    ],
    [],
  );
  assert.equal(hasAnswerableQuestion(emptyOpts, true), false);

  // 多选题：支持 batch 时可在对话作答；旧桌面降级模式下不可作答，需引导去终端
  const multi = buildMirrorRows(
    [
      questionMsg(1, {
        questions: [
          {
            header: 'Scope',
            question: 'Pick targets',
            multiSelect: true,
            options: [
              { label: 'A', description: '' },
              { label: 'B', description: '' },
            ],
          },
        ],
      }),
    ],
    [],
  );
  assert.equal(hasAnswerableQuestion(multi, true), true);
  assert.equal(hasAnswerableQuestion(multi, false), false);
});

test('对话引导判定:resolveMirrorActivity 在待确认且无可用问答时进入 terminalGuide', { skip }, async () => {
  const { resolveMirrorActivity } = await load('mirrorRows.ts');
  const base = {
    loaded: true,
    closed: false,
    desktopOffline: false,
    paneStatus: 'ai-idle',
    needsAttention: false,
    hasAnswerableQuestion: false,
  };

  // 未加载 / 已关闭 / 桌面离线 / error 终态：一律不展示引导
  assert.equal(resolveMirrorActivity({ ...base, loaded: false, needsAttention: true }), null);
  assert.equal(resolveMirrorActivity({ ...base, closed: true, needsAttention: true }), null);
  assert.equal(resolveMirrorActivity({ ...base, desktopOffline: true, needsAttention: true }), null);
  assert.equal(
    resolveMirrorActivity({ ...base, paneStatus: 'error', needsAttention: true }),
    null,
  );

  // 待确认/授权且没法映射到问答（无论 ai-idle 还是 ai-working）→ terminalGuide
  assert.equal(resolveMirrorActivity({ ...base, needsAttention: true }), 'terminalGuide');
  assert.equal(
    resolveMirrorActivity({ ...base, paneStatus: 'ai-working', needsAttention: true }),
    'terminalGuide',
  );

  // 已有可作答的问答卡片 → answer（优先于 terminalGuide 与 working）
  assert.equal(
    resolveMirrorActivity({ ...base, needsAttention: true, hasAnswerableQuestion: true }),
    'answer',
  );
  assert.equal(
    resolveMirrorActivity({ ...base, needsAttention: false, hasAnswerableQuestion: true }),
    'answer',
  );

  // 正常工作中 / 空闲
  assert.equal(resolveMirrorActivity({ ...base, paneStatus: 'ai-working' }), 'working');
  assert.equal(resolveMirrorActivity(base), null);
});

test('GUI 会话:upsertMirrorMessages 原地更新/升序插入并保持未变项引用', { skip }, async () => {
  const { upsertMirrorMessages } = await load('relay/mirrorMerge.ts');
  const m1 = msg(10000, { content: 'hi' });
  const m2 = msg(10001, { content: 'hel', toolStatus: 'running' });
  const list = [m1, m2];

  // 完全相同不产生新数组
  assert.equal(upsertMirrorMessages(list, [{ ...m2 }]), list);

  // 原地流式更新 m2 且尾部追加 m3：m1 保持原引用
  const m2Next = msg(10001, { content: 'hello', toolStatus: 'completed' });
  const m3 = msg(10002, { content: 'done' });
  const updated = upsertMirrorMessages(list, [m2Next, m3]);
  assert.equal(updated.length, 3);
  assert.equal(updated[0], m1, '未变条目保留原引用');
  assert.equal(updated[1].content, 'hello');
  assert.equal(updated[1].toolStatus, 'completed');
  assert.equal(updated[2].seq, 10002);
});

test('GUI 会话:审批卡片、纯填空题与绝不进入 terminalGuide', { skip }, async () => {
  const { buildMirrorRows, hasActiveApproval, hasAnswerableQuestion, resolveMirrorActivity } =
    await load('mirrorRows.ts');

  const approvalMsg = msg(20001, {
    kind: 'approval',
    approval: {
      requestId: 'req-1',
      approvalKind: 'tool',
      toolName: 'Bash',
      title: 'Run tests',
      detail: 'cargo test',
      suggestions: [],
      availableDecisions: ['allowOnce', 'deny'],
    },
  });
  const rows = buildMirrorRows(
    [
      msg(10000, { kind: 'thinking', content: 'step 1' }),
      msg(10001, { kind: 'plan', content: '- [ ] do it' }),
      approvalMsg,
    ],
    [],
  );
  assert.equal(rows.map((r) => r.kind).join(','), 'thinking,plan,approval');
  assert.equal(hasActiveApproval(rows), true);

  const freeTextQ = buildMirrorRows(
    [
      questionMsg(30001, {
        questions: [
          {
            header: 'Token',
            question: 'Paste token',
            multiSelect: false,
            allowOther: true,
            options: [],
          },
        ],
      }),
    ],
    [],
  );
  assert.equal(hasAnswerableQuestion(freeTextQ, true), true);
  assert.equal(hasAnswerableQuestion(freeTextQ, false), false);

  // GUI 会话即使 needsAttention 为 true 且没有卡片，也绝不返回 terminalGuide
  assert.equal(
    resolveMirrorActivity({
      loaded: true,
      closed: false,
      desktopOffline: false,
      paneStatus: 'ai-idle',
      needsAttention: true,
      hasAnswerableQuestion: false,
      hasActiveApproval: false,
      isAgentSession: true,
    }),
    null,
  );
  // 有挂起审批卡时优先返回 approval
  assert.equal(
    resolveMirrorActivity({
      loaded: true,
      closed: false,
      desktopOffline: false,
      paneStatus: 'ai-working',
      needsAttention: true,
      hasAnswerableQuestion: false,
      hasActiveApproval: true,
      isAgentSession: true,
    }),
    'approval',
  );
});

// ---------------------------------------------------------------------------
// appLink:「在 App 中打开」引导
//
// 深链的期望值不在这里另写一份:直接读 mobile-app/rust/src/pairing.rs 测试模块的
// PWA_OPEN_IN_APP_CASES(App 侧断言那些字面量解析到与二维码同一台已保存桌面),再断言
// appLink.ts 对同一页面地址的输出就是那些字面量。任一侧改了规则,另一侧的测试都会失败。
// ---------------------------------------------------------------------------

const PAIRING_RS = path.resolve(__dirname, '..', 'mobile-app', 'rust', 'src', 'pairing.rs');

/** pairing.rs 的 PWA_OPEN_IN_APP_CASES:(PWA 链接, 同一页面的配对二维码, 端点, 桌面 id, pane) */
function readPairingCases() {
  const src = fs.readFileSync(PAIRING_RS, 'utf8');
  const start = src.indexOf('const PWA_OPEN_IN_APP_CASES');
  assert.ok(start >= 0, 'pairing.rs 里找不到 PWA_OPEN_IN_APP_CASES');
  const end = src.indexOf('\n    ];', start);
  assert.ok(end > start, 'PWA_OPEN_IN_APP_CASES 没有收尾的 `];`');
  const block = src.slice(start, end);
  const tuple =
    /\(\s*"([^"\\]*)",\s*"([^"\\]*)",\s*"([^"\\]*)",\s*"([^"\\]*)",\s*(?:None|Some\("([^"\\]*)"\)),?\s*\)/g;
  const cases = [...block.matchAll(tuple)].map((m) => ({
    link: m[1],
    qr: m[2],
    endpoint: m[3],
    desktop: m[4],
    pane: m[5] ?? null,
  }));
  // 表里每个元组独占一行 `(` 开头:条数对不上说明表的写法变了、正则漏认
  const tupleCount = (block.match(/^\s*\(\s*$/gm) || []).length;
  assert.equal(cases.length, tupleCount, 'PWA_OPEN_IN_APP_CASES 有元组没被解析出来,检查表的写法');
  assert.ok(cases.length >= 10, `只读到 ${cases.length} 条用例`);
  return cases;
}

/** pairing.rs 里 Android intent 测试用的 `intent://…` 字面量 */
function readPairingIntentLinks() {
  const src = fs.readFileSync(PAIRING_RS, 'utf8');
  return [...src.matchAll(/"(intent:\/\/[^"\\]+)"/g)].map((m) => m[1]);
}

test('App 深链:与 pairing.rs 的 PWA_OPEN_IN_APP_CASES 逐条一致(二维码地址当页面 location)', { skip }, async () => {
  const { buildAppDeepLink, relayEndpointFromLocation } = await load('appLink.ts');
  const cases = readPairingCases();
  for (const c of cases) {
    // WHATWG URL 与浏览器的 location 同一套规整:主机小写 / punycode、IPv6 方括号、省默认端口
    const loc = new URL(c.qr);
    assert.equal(relayEndpointFromLocation(loc), c.endpoint, c.qr);
    assert.equal(buildAppDeepLink(loc, c.desktop, c.pane), c.link, c.qr);
  }
  const withPane = cases.filter((c) => c.pane !== null).length;
  assert.ok(withPane > 0 && withPane < cases.length, '表里要同时有带 pane 与不带 pane 的用例');
  assert.ok(cases.some((c) => c.qr.startsWith('http://')) && cases.some((c) => c.qr.startsWith('https://')));
});

test('App 深链:端点规范化(scheme / 端口 / 子路径 / index.html / ws 后缀 / IPv6 / IDN)', { skip }, async () => {
  const { buildAppDeepLink, relayEndpointFromLocation } = await load('appLink.ts');
  const ep = (href) => relayEndpointFromLocation(new URL(href));
  // scheme 与端口:默认端口(443 / 80)省略,其余保留;http↔ws、https↔wss 默认端口相同
  assert.equal(ep('https://relay.example.com/'), 'wss://relay.example.com/ws/mobile');
  assert.equal(ep('http://192.168.1.5:8080/'), 'ws://192.168.1.5:8080/ws/mobile');
  assert.equal(ep('https://relay.example.com:443/'), 'wss://relay.example.com/ws/mobile');
  assert.equal(ep('http://192.168.1.5:80/lan/'), 'ws://192.168.1.5/lan/ws/mobile');
  assert.equal(ep('https://relay.example.com:80/'), 'wss://relay.example.com:80/ws/mobile');
  assert.equal(ep('http://relay.example.com:443/'), 'ws://relay.example.com:443/ws/mobile');
  assert.equal(ep('HTTPS://Relay.Example.COM/'), 'wss://relay.example.com/ws/mobile', '主机转小写');
  // 子路径:去末尾斜杠(一个或多个,或没有)
  assert.equal(ep('https://relay.example.com:8443/mt/'), 'wss://relay.example.com:8443/mt/ws/mobile');
  assert.equal(ep('https://relay.example.com/mt'), 'wss://relay.example.com/mt/ws/mobile');
  assert.equal(ep('https://relay.example.com/mt///'), 'wss://relay.example.com/mt/ws/mobile');
  assert.equal(ep('https://relay.example.com/a/b/'), 'wss://relay.example.com/a/b/ws/mobile');
  assert.equal(ep('https://relay.example.com:8443/m%20t/'), 'wss://relay.example.com:8443/m%20t/ws/mobile');
  // index.html:只剥整段
  assert.equal(ep('https://relay.example.com/index.html'), 'wss://relay.example.com/ws/mobile');
  assert.equal(ep('https://example.com/a/b/index.html?desktop=mac'), 'wss://example.com/a/b/ws/mobile');
  assert.equal(ep('https://example.com/a/my-index.html'), 'wss://example.com/a/my-index.html/ws/mobile');
  // 已带 /ws/mobile 或 /ws/desktop 后缀:剥掉再拼,不重复
  assert.equal(ep('https://relay.example.com/mt/ws/mobile'), 'wss://relay.example.com/mt/ws/mobile');
  assert.equal(ep('https://relay.example.com/mt/ws/mobile/'), 'wss://relay.example.com/mt/ws/mobile');
  assert.equal(ep('http://relay.example.com/ws/desktop'), 'ws://relay.example.com/ws/mobile');
  // IPv6 / 国际化域名
  assert.equal(ep('http://[FD00:0::5]:8080/'), 'ws://[fd00::5]:8080/ws/mobile');
  assert.equal(ep('https://[::1]/'), 'wss://[::1]/ws/mobile');
  assert.equal(ep('https://例子.测试/mt/'), 'wss://xn--fsqu00a.xn--0zwm56d/mt/ws/mobile');
  // 拼不出来
  assert.equal(ep('file:///C:/mobile/index.html'), null);
  assert.equal(relayEndpointFromLocation({ protocol: 'https:', host: '', pathname: '/' }), null);

  // `/a/b/index.html` 页面的深链与 pairing.rs 表里同一目录那条字面量一致
  const row = readPairingCases().find((c) => c.endpoint === 'wss://example.com/a/b/ws/mobile');
  assert.ok(row, 'pairing.rs 表里应有 /a/b/ 子路径那条');
  assert.equal(
    buildAppDeepLink(new URL('https://example.com/a/b/index.html?desktop=mac'), row.desktop, row.pane),
    row.link,
  );
});

test('App 深链:带与不带 pane,非法 id 省略', { skip }, async () => {
  const { buildAppDeepLink, buildAppInnerLink } = await load('appLink.ts');
  const E = 'wss://relay.example.com/ws/mobile';
  assert.equal(buildAppInnerLink(E, 'desk-1', 'pane-7'), `${E}?desktop=desk-1#pane=pane-7`);
  assert.equal(buildAppInnerLink(E, 'desk-1'), `${E}?desktop=desk-1`);
  assert.equal(buildAppInnerLink(E, 'desk-1', null), `${E}?desktop=desk-1`);
  assert.equal(buildAppInnerLink(E, 'desk_1', ''), `${E}?desktop=desk_1`);
  // 桌面 id:与 pairing.rs::is_valid_desktop_id 同口径(^[A-Za-z0-9_-]{1,64}$),不合法就省略 ?desktop=
  assert.equal(buildAppInnerLink(E, 'a'.repeat(64)), `${E}?desktop=${'a'.repeat(64)}`);
  for (const bad of ['', 'desk 1', 'desk.1', 'desk/1', 'desk&x=1', 'a'.repeat(65), null, undefined]) {
    assert.equal(buildAppInnerLink(E, bad, 'pane-7'), `${E}#pane=pane-7`, String(bad));
  }
  // pane id:与 is_valid_pane_id 同口径(^[A-Za-z0-9_:-]{1,128}$),不合法就省略 #pane=
  assert.equal(buildAppInnerLink(E, 'desk-1', 'p'.repeat(128)), `${E}?desktop=desk-1#pane=${'p'.repeat(128)}`);
  for (const bad of ['pane 7', 'pane#7', 'pane&pair=AB12', '../x', 'p'.repeat(129)]) {
    assert.equal(buildAppInnerLink(E, 'desk-1', bad), `${E}?desktop=desk-1`, bad);
  }
  // 首页横幅(不带 pane)与终端提示(带 pane)只差末尾编码后的 #pane= 一截
  const loc = new URL('https://relay.example.com/?desktop=desk-1');
  const home = buildAppDeepLink(loc, 'desk-1');
  assert.equal(buildAppDeepLink(loc, 'desk-1', 'pane-7'), `${home}%23pane%3Dpane-7`);
  assert.equal(buildAppDeepLink(loc, 'desk-1', 'bad pane'), home);
  assert.equal(buildAppDeepLink({ protocol: 'file:', host: '', pathname: '/' }, 'desk-1'), null);
});

test('通知深链 #pane=:终端 pane 与 GUI 会话(agent:<uuid>)都整段读出', { skip }, async () => {
  const { readPaneLink } = await load('relay/auth.ts');
  const prev = globalThis.window;
  const read = (hash) => {
    globalThis.window = { location: { hash } };
    return readPaneLink();
  };
  try {
    const gui = 'agent:0b9f6c1e-5d2a-4c7e-9a51-3f0e8d7c6b5a';
    assert.equal(read('#pane=pane-7'), 'pane-7');
    assert.equal(read(`#pane=${gui}`), gui);
    assert.equal(read(`#desktop=desk-1&pane=${gui}&pair=AB12`), gui);
    assert.equal(read('#pair=AB12'), null);
    assert.equal(read(''), null);
  } finally {
    if (prev === undefined) delete globalThis.window;
    else globalThis.window = prev;
  }
});

test('App 深链:+ 与 # 的编码(App 按 form-urlencoded 解码 url 参数)', { skip }, async () => {
  const { buildAppDeepLink } = await load('appLink.ts');
  // 页面路径里的 + 原样留在 pathname;页面自己的 #hash 不进端点
  const link = buildAppDeepLink(new URL('https://relay.example.com/a+b/c/#pair=AB12'), 'desk-1', 'pane-7');
  assert.equal(
    link,
    'miniterm://open?url=wss%3A%2F%2Frelay.example.com%2Fa%2Bb%2Fc%2Fws%2Fmobile%3Fdesktop%3Ddesk-1%23pane%3Dpane-7',
  );
  assert.ok(!link.includes('#'), '外层不能有未编码的 #,否则 pane 会落到外层片段里');
  assert.ok(!link.includes('+'), '外层不能有 +,form-urlencoded 会把它解成空格');
  // URLSearchParams 与 App 的 form_urlencoded 同一解码规则:还原出的内层原样
  assert.equal(
    new URL(link).searchParams.get('url'),
    'wss://relay.example.com/a+b/c/ws/mobile?desktop=desk-1#pane=pane-7',
  );
  // 所有契约用例同样还原得回各自的内层
  for (const c of readPairingCases()) {
    const inner = new URL(c.link).searchParams.get('url');
    assert.equal(inner, `${c.endpoint}?desktop=${c.desktop}${c.pane ? `#pane=${c.pane}` : ''}`);
  }
});

test('App 深链:Android intent 链接与 browser_fallback_url', { skip }, async () => {
  const m = await load('appLink.ts');
  assert.equal(
    m.APP_DOWNLOAD_URL,
    'https://github.com/dreamlonglll/mini-term/releases?q=mobile-v&expanded=true',
  );
  assert.equal(m.ANDROID_APP_PACKAGE, 'com.miniterm.mini_term_mobile');

  const deep = 'miniterm://open?url=wss%3A%2F%2Frelay.example.com%2Fws%2Fmobile%3Fdesktop%3Ddesk-1';
  const intent = m.toAndroidIntentLink(deep);
  assert.equal(
    intent,
    'intent://open?url=wss%3A%2F%2Frelay.example.com%2Fws%2Fmobile%3Fdesktop%3Ddesk-1' +
      '#Intent;scheme=miniterm;package=com.miniterm.mini_term_mobile;' +
      'S.browser_fallback_url=https%3A%2F%2Fgithub.com%2Fdreamlonglll%2Fmini-term%2Freleases%3Fq%3Dmobile-v%26expanded%3Dtrue;end',
  );
  // 按 Chrome 的规则拆回去:#Intent; 之前换成 scheme 就是原深链;字段值里没有未编码的分隔符
  const [data, extras] = intent.split('#Intent;');
  assert.equal(`miniterm://${data.slice('intent://'.length)}`, deep);
  assert.ok(extras.endsWith(';end'));
  const fields = Object.fromEntries(
    extras
      .slice(0, -';end'.length)
      .split(';')
      .map((f) => [f.slice(0, f.indexOf('=')), f.slice(f.indexOf('=') + 1)]),
  );
  assert.deepEqual(Object.keys(fields), ['scheme', 'package', 'S.browser_fallback_url']);
  assert.equal(fields.scheme, 'miniterm');
  assert.equal(fields.package, m.ANDROID_APP_PACKAGE);
  assert.ok(!/[;#?&=]/.test(fields['S.browser_fallback_url']));
  assert.equal(decodeURIComponent(fields['S.browser_fallback_url']), m.APP_DOWNLOAD_URL);
  assert.ok(
    m.toAndroidIntentLink(deep, 'https://x.test/a;b#c').endsWith('S.browser_fallback_url=https%3A%2F%2Fx.test%2Fa%3Bb%23c;end'),
    '自定义回落地址同样整体编码',
  );

  // pairing.rs 里 intent 测试的字面量:就是对表里对应深链调 toAndroidIntentLink 的结果
  const links = new Set(readPairingCases().map((c) => c.link));
  const intents = readPairingIntentLinks();
  assert.ok(intents.length >= 2, 'pairing.rs 里应有 intent 用例');
  for (const lit of intents) {
    const pairDeep = `miniterm://${lit.split('#Intent;')[0].slice('intent://'.length)}`;
    assert.ok(links.has(pairDeep), `${lit} 对应的深链不在 PWA_OPEN_IN_APP_CASES 里`);
    assert.equal(m.toAndroidIntentLink(pairDeep), lit);
  }

  // 按平台选跳转地址
  assert.equal(m.appOpenHref(deep, { os: 'android', useIntent: true }), intent);
  assert.equal(m.appOpenHref(deep, { os: 'android', useIntent: false }), deep);
  assert.equal(m.appOpenHref(deep, { os: 'ios', useIntent: false }), deep);
  assert.equal(m.APP_OPEN_CHECK_MS, 1500);
});

test('App 引导:平台判定(Android Chrome 系 / WebView 与内置浏览器 / iOS / iPadOS / 电脑)', { skip }, async () => {
  const { detectAppPlatform } = await load('appLink.ts');
  const chrome =
    'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36';
  const android = (ua) => assert.deepEqual(detectAppPlatform(ua), { os: 'android', useIntent: true }, ua);
  const androidNoIntent = (ua) =>
    assert.deepEqual(detectAppPlatform(ua), { os: 'android', useIntent: false }, ua);

  // Chrome 系:Chrome / 三星 / Edge
  android(chrome);
  android(
    'Mozilla/5.0 (Linux; Android 14; SM-S918B) AppleWebKit/537.36 (KHTML, like Gecko) SamsungBrowser/25.0 Chrome/121.0.0.0 Mobile Safari/537.36',
  );
  android(`${chrome} EdgA/131.0.0.0`);
  // 非 Chrome 内核 / WebView / 各家内置浏览器:不走 intent
  androidNoIntent('Mozilla/5.0 (Android 14; Mobile; rv:132.0) Gecko/132.0 Firefox/132.0');
  androidNoIntent(
    'Mozilla/5.0 (Linux; Android 14; Pixel 8; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/131.0.0.0 Mobile Safari/537.36',
  );
  for (const token of [
    'MicroMessenger/8.0.47',
    'QQ/9.0.0.14110',
    'MQQBrowser/15.0',
    'Weibo (Xiaomi-23127PN0CC__weibo__14.1.0__android__android14)',
    'AliApp(DingTalk/7.6.0)',
    'AlipayClient/10.5.80',
  ]) {
    androidNoIntent(`${chrome} ${token}`);
  }

  // iOS:iPhone / 老 iPad UA / iOS 上的 Chrome(仍是 WebKit,不认 intent)
  const ios = { os: 'ios', useIntent: false };
  assert.deepEqual(
    detectAppPlatform(
      'Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1',
    ),
    ios,
  );
  assert.deepEqual(
    detectAppPlatform(
      'Mozilla/5.0 (iPad; CPU OS 12_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/12.1 Mobile/15E148 Safari/604.1',
    ),
    ios,
  );
  assert.deepEqual(
    detectAppPlatform(
      'Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/131.0.6778.73 Mobile/15E148 Safari/604.1',
    ),
    ios,
  );
  // iPadOS 13+ 报桌面 Safari UA:靠触点数认;真 Mac(没有触点)算电脑
  const macUa =
    'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15';
  assert.deepEqual(detectAppPlatform(macUa, 5), ios);
  assert.deepEqual(detectAppPlatform(macUa, 0), { os: 'other', useIntent: false });
  assert.deepEqual(detectAppPlatform(macUa), { os: 'other', useIntent: false });
  assert.deepEqual(detectAppPlatform(macUa, 1), { os: 'other', useIntent: false }, '单触点(触控板等)不算');

  // 电脑浏览器(含带触屏的 Windows 笔记本)
  const winChrome =
    'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36';
  assert.deepEqual(detectAppPlatform(winChrome), { os: 'other', useIntent: false });
  assert.deepEqual(detectAppPlatform(winChrome, 10), { os: 'other', useIntent: false });
  assert.deepEqual(
    detectAppPlatform('Mozilla/5.0 (X11; Linux x86_64; rv:132.0) Gecko/20100101 Firefox/132.0'),
    { os: 'other', useIntent: false },
  );
  assert.deepEqual(detectAppPlatform(''), { os: 'other', useIntent: false });
});

test('App 引导:首页横幅关闭 7 天内不再出现,未来时间戳按失效处理', { skip }, async () => {
  const { APP_BANNER_SNOOZE_MS, isAppBannerSnoozed, parseDismissedAt } = await load('appLink.ts');
  const DAY = 24 * 60 * 60 * 1000;
  assert.equal(APP_BANNER_SNOOZE_MS, 7 * DAY);
  const now = Date.UTC(2026, 11, 13, 8, 0, 0);
  assert.equal(isAppBannerSnoozed(null, now), false, '没关过');
  assert.equal(isAppBannerSnoozed(now, now), true, '刚关');
  assert.equal(isAppBannerSnoozed(now - 3 * DAY, now), true);
  assert.equal(isAppBannerSnoozed(now - 7 * DAY + 1, now), true, '差 1ms 满 7 天');
  assert.equal(isAppBannerSnoozed(now - 7 * DAY, now), false, '满 7 天再出现');
  assert.equal(isAppBannerSnoozed(now - 30 * DAY, now), false);
  assert.equal(isAppBannerSnoozed(now + 1, now), false, '未来时间戳(改过系统时间)按失效处理');
  assert.equal(isAppBannerSnoozed(now + 365 * DAY, now), false);

  // localStorage 里的值:读不懂一律当没关过
  for (const raw of [null, undefined, '', 'abc', '0', '-5', 'NaN', 'Infinity']) {
    assert.equal(parseDismissedAt(raw), null, String(raw));
  }
  assert.equal(parseDismissedAt(String(now)), now);
  assert.equal(isAppBannerSnoozed(parseDismissedAt(String(now - DAY)), now), true);
  assert.equal(isAppBannerSnoozed(parseDismissedAt('garbage'), now), false);
});
