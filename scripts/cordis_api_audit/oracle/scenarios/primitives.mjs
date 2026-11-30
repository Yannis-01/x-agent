import { Context } from '@deepseek-ai/cordis';

export async function primitiveScenarios() {
  const ctx = new Context(), hits = [];
  ctx.on('number', n => { hits.push(n); return n * 2; });
  ctx.emit('number', 1);
  await ctx.parallel('number', 2);
  const serial = await ctx.serial('number', 3), bail = ctx.bail('number', 4);
  const waterfall = ctx.waterfall('number', 5, () => 999);
  ctx.on('number', (n, next) => next() + 10, { prepend: true });
  const wrapped = ctx.waterfall('number', 1, () => 999);

  ctx.on('flag', () => false); ctx.on('flag', () => true);
  ctx.on('zero', () => 0); ctx.on('zero', () => 1);
  ctx.on('text', () => '');

  const snapshots = new Context(), captured = [];
  let disposeLate;
  snapshots.on('notice', n => { captured.push(['early', n]); disposeLate(); });
  disposeLate = snapshots.once('notice', n => { captured.push(['late', n]); });
  const args1 = ['notice', 0], args2 = ['notice', 1];
  const first = snapshots.events.dispatch('emit', args1);
  const second = snapshots.events.dispatch('emit', args2);
  first.forEach(cb => cb(...args1)); second.forEach(cb => cb(...args2));
  snapshots.emit('notice', 2);

  const effects = new Context(), order = [], delivered = [];
  const stop = effects.effect(() => {
    const stopListener = effects.on('effect-notice', n => { delivered.push(n); });
    const stopNested = effects.effect(() => () => { order.push('nested'); });
    order.push('setup');
    return async () => { order.push('returned'); stopListener(); await stopNested(); };
  });
  effects.emit('effect-notice', 1); await stop(); effects.emit('effect-notice', 2);
  let rejected = false;
  try { await effects.plugin(() => { throw new Error('startup'); }); }
  catch { rejected = true; }
  const eager = new Context(), starts = [];
  eager.on('eager', () => { starts.push(1); return false; });
  eager.on('eager', () => { starts.push(2); return false; });
  const serialCall = eager.serial('eager'); starts.push(0); await serialCall;
  const parallelCall = eager.parallel('eager'); starts.push(0); await parallelCall;
  const waterfallCall = eager.waterfall('eager', () => { starts.push(3); return 4; });
  starts.push(0); await waterfallCall;
  return {
    primitives_eager_calls: starts,
    primitives_same_listener: [hits, serial, bail, waterfall, wrapped],
    primitives_bail_values: [ctx.bail('flag'), await ctx.serial('flag'), ctx.bail('zero'), await ctx.serial('text')],
    primitives_bound_callbacks: captured,
    primitives_nested_effect: [order, delivered],
    primitives_startup_rejected: rejected,
  };
}
