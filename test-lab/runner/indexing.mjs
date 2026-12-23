import { createHash } from 'node:crypto';
import { open, writeFile } from 'node:fs/promises';
import { hashFile, pause } from './common.mjs';

// 固定 100 MiB、409600 段。每次只生成 1 MiB，同时独立计算插入后的预期全文摘要。
const MiB = 1024 * 1024;
const at = 8 * MiB + 256 + 6;
const limit = 30 * MiB;

async function fixture(path) {
  const file = await open(path, 'wx');
  const edited = createHash('sha256');
  const paragraph = text => text.padEnd(252, ' ') + '\r\n\r\n';
  const body = paragraph('alpha beta gamma').repeat(4095);
  try {
    for (let i = 0; i < 100; i++) {
      const page = paragraph('## Section ' + i) + body;
      if (i === 8) edited.update(page.slice(0, at % MiB)).update('Q').update(page.slice(at % MiB));
      else edited.update(page);
      await file.writeFile(page);
    }
  } finally { await file.close(); }
  return edited.digest('hex');
}

export async function pendingToc(host, path, check, truth, timeout) {
  const marker = '<!-- toc -->\r\n- Handwritten\r\n<!-- /toc -->';
  const start = '# Alpha\r\n\r\n' + marker + '\r\n\r\n';
  const paragraph = 'body text ' + 'sample '.repeat(32) + '\r\n\r\n';
  const body = paragraph.repeat(140000) + '## Tail\r\n';
  await writeFile(path, start + body, { flag: 'wx' });
  const hash = (title, toc, edit) => createHash('sha256').update('# ' + title + '\r\n\r\n' + toc + '\r\n\r\n')
    .update(body.slice(0, 6)).update(edit).update(body.slice(6)).digest('hex');
  await host.call('open', { path });
  await host.raw('indexPause', { throughByte: 8 * MiB });
  try {
    const until = Date.now() + timeout;
    let p;
    do {
      p = await host.raw('progress');
      if (p.state !== 'building' || p.indexedBytes >= 8 * MiB) break;
      await pause(50);
    } while (Date.now() < until);
    truth('后面的标题还未读到', p.state === 'building' && p.indexedBytes >= 8 * MiB && p.indexedBytes < 9 * MiB);
    const at = start.length + 6;
    await host.call('select', { fromByte: at });
    await host.call('insert', { text: 'Q' });
    await host.call('save', {}, 5000);
    check('保留手写目录并已落盘', await hashFile(path), hash('Alpha', marker, 'Q'));
    check('正文保存不依赖完整索引', (await host.raw('progress')).state, 'building');
    await host.call('select', { fromByte: 2, toByte: 7 });
    await host.call('insert', { text: 'Beta' });
    await host.raw('save');
    await pause(250);
    const current = await host.raw('diagnostics');
    truth('更新目录期间仍能编辑', current.ready.editable && current.document.dirty);
    check('未写出缺少尾部标题的目录', await hashFile(path), hash('Alpha', marker, 'Q'));
    await host.call('select', { fromByte: at });
    await host.call('insert', { text: 'M' });
    check('等待期间的输入已进入正文', (await host.raw('digest')).sha256, hash('Beta', marker, 'QM'));
  } finally {
    await host.raw('indexPause', { throughByte: null });
  }
  await host.wait('editable', timeout, s => !s.document.dirty && !s.saving);
  const updated = '<!-- toc -->\r\n- [Beta](#beta)\r\n  - [Tail](#tail)\r\n<!-- /toc -->';
  check('目录更新包含文末标题和等待时的输入', await hashFile(path), hash('Beta', updated, 'QM'));
}

export async function incompleteIndex(host, path, check, truth, timeout, limited = false) {
  const maxPages = 2560; // 10 MiB，低于普通逐段记录占用。
  if (limited) {
    await host.wait('indexed', timeout);
    const stats = await host.raw('indexBudget', { maxPages });
    check('已实际限制 SQLite 主库', stats.maxPages, maxPages);
  }
  const edited = await fixture(path);
  const original = await hashFile(path);
  await host.call('open', { path });
  await host.raw('indexPause', { throughByte: limit });
  const progress = () => host.raw('progress');
  const partial = async label => {
    const until = Date.now() + timeout;
    let p;
    do {
      p = await progress();
      if (p.state !== 'building' || p.indexedBytes >= limit) break;
      await pause(50);
    } while (Date.now() < until);
    check(label + ' 的索引仍在构建', p.state, 'building');
    truth(label + ' 的已发布范围保持在 30% 附近', p.indexedBytes >= limit && p.indexedBytes < limit + MiB);
    await pause(150);
    check(label + ' 的索引已停住', (await progress()).indexedBytes, p.indexedBytes);
  };
  try {
    await partial('首次打开');
    if (limited) {
      const stats = await host.raw('indexBudget');
      truth('写入前就已在回收段落详情', stats.packedBlocks > 0);
    }
    await host.call('select', { fromByte: at });
    // 跳转后上一个窗口会在空闲时补测高度。等相邻窗口就绪，再记录绝对滚动值和真实屏幕锚点。
    const before = await host.wait('stable', timeout, s => s.panes[0].views >= 3 && !s.panes[0].loading && !!s.reading);
    const scroll = before.panes[0].scrollTop;
    truth('光标位于首屏之外', scroll > 0);
    const key = async (input, revision, expected, label) => {
      await host.native(input);
      const state = await host.wait('editable', Math.min(5000, timeout), s => s.document.revision === revision);
      check(label + ' 的光标', state.selection.headByte, at + Number(expected === edited));
      check(label + ' 的选区', state.selection.anchorByte, state.selection.headByte);
      check(label + ' 的完整正文', (await host.raw('digest')).sha256, expected);
      await partial(label);
      const stable = await host.wait('stable', timeout);
      truth(`${label} 保持阅读位置 (${scroll} → ${stable.panes[0].scrollTop})`, Math.abs(stable.panes[0].scrollTop - scroll) <= 2);
      const shift = Number(expected === edited && before.reading.byte >= at);
      check(label + ' 保持同一行', stable.reading.byte, before.reading.byte + shift);
      truth(label + ' 所在行没有跳动', Math.abs(stable.reading.fraction - before.reading.fraction) * stable.panes[0].viewportHeight <= 2);
    };
    const save = async (label, expected) => {
      await host.native({ keys: 'CTRL+S' });
      await host.wait('editable', Math.min(5000, timeout), s => !s.document.dirty && !s.saving);
      check(label + ' 的磁盘字节', await hashFile(path), expected);
      await partial(label);
    };
    await key({ text: 'Q' }, 1, edited, '输入');
    await key({ keys: 'CTRL+Z' }, 2, original, '撤销');
    await key({ keys: 'CTRL+Y' }, 3, edited, '重做');
    await save('保存改动', edited);
    await key({ keys: 'BACKSPACE' }, 4, original, '删除');
    await key({ keys: 'CTRL+Z' }, 5, edited, '撤销删除');
    await key({ keys: 'CTRL+Z' }, 6, original, '再次撤销');
    await save('还原原稿', original);
  } finally {
    await host.raw('indexPause', { throughByte: null });
  }
  await host.wait('indexed', timeout);
  const outline = await host.raw('outline');
  check('恢复后标题和字节位置均完整', outline.items.map(h => [h.title, h.byte]),
    Array.from({ length: 100 }, (_, i) => ['Section ' + i, i * MiB]));
  check('索引完成后的正文保持原样', (await host.raw('digest')).sha256, original);
  if (limited) {
    const stats = await host.raw('indexBudget');
    check('没有放宽容量', stats.maxPages, maxPages);
    truth('索引占用未超限', stats.pages <= maxPages && stats.usedPages > 0);
    truth('可从按需恢复的页中取到段落', stats.packedBlocks > 100000 && stats.sampleByte > 0);
    const head = stats.sampleByte + 256 + 6;
    await host.call('select', { fromByte: head });
    await host.wait('stable', timeout);
    await host.native({ text: 'R' });
    await host.wait('editable', 5000, s => s.selection.headByte === head + 1 && s.document.revision === 7);
    await host.native({ keys: 'CTRL+Z' });
    const restored = await host.wait('editable', 5000, s => s.document.revision === 8);
    check('回收区域撤销光标', restored.selection.headByte, head);
    check('回收区域撤销正文', (await host.raw('digest')).sha256, original);
    await host.wait('indexed', timeout);
    check('回收区域编辑后大纲仍一致', (await host.raw('outline')).items.map(h => [h.title, h.byte]),
      outline.items.map(h => [h.title, h.byte]));
    check('回收区域编辑后磁盘没有误写', await hashFile(path), original);
  }
}
