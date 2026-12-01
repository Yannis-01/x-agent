import { Context } from '@deepseek-ai/cordis';

export async function asyncScenarios() {
  const bail = new Context(), hits = [];
  bail.on('flag', () => false);
  bail.once('flag', async () => { hits.push('async'); return false; });
  bail.on('flag', () => { hits.push('last'); return true; });
  const result = bail.bail('flag'), prefix = [...hits];
  const resolved = await result, last = bail.bail('flag');
  const reject = new Context(), errors = [];
  reject.on('flag', async () => { throw new Error('expected'); });
  reject.on('flag', () => { errors.push('last'); return true; });
  const rejected = reject.bail('flag');
  try { await rejected; } catch (error) { errors.push(error.message); }

  const savedContext = new Context(); let saved, tails = 0;
  savedContext.on('chain', (n, next) => { saved = next; return 7; });
  savedContext.once('chain', n => n + 1);
  const initial = savedContext.waterfall('chain', 1, () => { tails++; return 10; });
  const cursor = [initial, await saved(), await saved(), await saved(), tails];

  const detached = new Context(), trace = []; let release, tail;
  const gate = new Promise(resolve => { release = resolve; });
  detached.on('chain', (n, next) => { tail = next(); trace.push('outer'); return 7; });
  detached.on('chain', async n => { trace.push('prefix'); await gate; trace.push('tail'); return n; });
  const short = detached.waterfall('chain', 2, () => 0), front = [...trace];
  release(); await tail;

  const fifo = new Context(), order = [];
  for (const suffix of ['1', '2']) fifo.on('step', n => { order.push(n + suffix); });
  const a = fifo.serial('step', 'a'), b = fifo.serial('step', 'b'); order.push('caller');
  await a; order.push('a done'); const c = fifo.serial('step', 'c');
  await b; order.push('b done'); await c; order.push('c done');

  const mixed = new Context(), mixedOrder = [];
  for (const suffix of ['1', '2']) mixed.on('step', n => { mixedOrder.push(n + suffix); });
  const pa = mixed.parallel('step', 'a'), sb = mixed.serial('step', 'b'); mixedOrder.push('caller');
  await sb; mixedOrder.push('b done'); const sc = mixed.serial('step', 'c');
  await pa; mixedOrder.push('a done'); await sc; mixedOrder.push('c done');

  const valueContext = new Context(), valueOrder = [];
  valueContext.on('flag', () => false);
  for (const suffix of ['1', '2']) valueContext.on('step', n => { valueOrder.push(n + suffix); });
  const serial = valueContext.serial('step', 's'), value = valueContext.bail('flag'); valueOrder.push('caller');
  await value; valueOrder.push('bail done'); await serial; valueOrder.push('serial done');

  const ready = new Context(), readyOrder = []; let readyDone;
  const completed = new Promise(resolve => { readyDone = resolve; });
  ready.on('notice', async () => { readyOrder.push('before'); await Promise.resolve(); readyOrder.push('after'); readyDone(); });
  ready.emit('notice'); readyOrder.push('caller'); await completed;
  const readyFifo = new Context(), readyFifoOrder = []; let finishNotice;
  const noticeDone = new Promise(resolve => { finishNotice = resolve; });
  readyFifo.on('notice', async () => { readyFifoOrder.push('before'); await Promise.resolve(); readyFifoOrder.push('after'); finishNotice(); });
  for (const suffix of ['1', '2']) readyFifo.on('step', n => { readyFifoOrder.push(n + suffix); });
  readyFifo.emit('notice'); const serialReady = readyFifo.serial('step', 's'); readyFifoOrder.push('caller');
  await serialReady; readyFifoOrder.push('serial done'); await noticeDone;
  return {
    ready_await_interleaving: readyFifoOrder,
    async_bail_promise: [result instanceof Promise, prefix, resolved, last, hits],
    async_bail_rejection: [rejected instanceof Promise, errors],
    owned_next_saved_cursor: cursor,
    owned_next_unawaited: [short, front, trace],
    framework_microtask_fifo: order,
    framework_parallel_microtask_fifo: mixedOrder,
    bail_value_await_fifo: valueOrder,
    ready_await_workaround: readyOrder,
  };
}
