import { createHash } from 'node:crypto';
import { open } from 'node:fs/promises';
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

export async function incompleteIndex(host, path, check, truth, timeout) {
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
}
