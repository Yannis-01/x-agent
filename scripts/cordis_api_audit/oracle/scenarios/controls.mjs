import { Context } from '@deepseek-ai/cordis';

export async function controlScenarios() {
  const root = new Context(), order = [];
  const effect = root.effect(function* () {
    for (let n = 1; n <= 3; n++) { order.push(n); yield () => { order.push(-n); }; }
  });
  await effect();
  const rollback = [];
  let failed = false;
  try { root.effect(function* () { yield () => rollback.push(1); throw new Error('iterator failed'); }); }
  catch { failed = true; }

  let begin, release;
  const entered = new Promise(resolve => { begin = resolve; });
  const gate = new Promise(resolve => { release = resolve; });
  const streaming = [];
  const stream = root.effect(() => ({
    async *[Symbol.asyncIterator]() {
      streaming.push('next'); begin(); await gate;
      yield () => streaming.push('cleanup');
      streaming.push('unexpected-next');
    },
  }));
  await entered; const closing = stream(); release(); await closing;

  const redirected = [];
  root.on('internal/listener', function (name) {
    if (name !== 'control.original') return;
    return this.on('control.routed', n => { redirected.push(n + 10); });
  }, {global: true});
  const stop = root.on('control.original', () => { redirected.push(-1); });
  root.emit('control.original', 1); root.emit('control.routed', 1);
  stop(); root.emit('control.routed', 2);

  const wrapped = new Context(); let count = 0;
  wrapped.on('internal/listener', function (name, callback, options) {
    if (name !== 'control.wrapped') return;
    const hooks = this.events._hooks[name] ||= [];
    return this.events.register('wrapped fixture', hooks, async (...args) => callback(...args), options);
  }, {global: true});
  wrapped.on('control.wrapped', n => { count++; return n + 1; });
  wrapped.on('control.wrapped', () => { count++; return 99; });
  const call = wrapped.bail('control.wrapped', 4), promise = typeof call?.then === 'function';
  const value = await call;

  const services = new Context(); let provider, consumer;
  const p = services.plugin(ctx => { provider = ctx; ctx.provide('counter', {n: 5}); }); await p;
  let savedGet;
  services.on('internal/get', (_ctx, name, _error, next) => {
    if (name === 'counter') savedGet = next;
    const value = next(); return name === 'counter' ? {n: value.n + 2} : value;
  });
  const plugin = Object.assign(ctx => { consumer = ctx; }, {inject: ['counter']});
  const c = services.plugin(plugin); await c;
  const read = consumer.counter.n;
  const savedBefore = savedGet().n;
  const commits = [];
  services.on('internal/set', (_ctx, name, value, _error, next) => {
    if (name === 'counter' && value.n === 0) return false;
    const done = next(); commits.push(services.counter.n); return done;
  });
  const set = Reflect.set(provider, 'counter', {n: 3}), veto = Reflect.set(provider, 'counter', {n: 0});
  const savedAfter = savedGet().n;
  await c.dispose();
  let inactive = false; try { savedGet(); } catch { inactive = true; }
  const result = {
    effect_iterator_reverse: order,
    effect_iterator_rollback: [failed, rollback],
    effect_stream_inflight_disposal: streaming,
    listener_registration_takeover: redirected,
    listener_unknown_async_wrapper: [promise, value, count],
    service_internal_get: read,
    service_internal_get_saved_next: [savedBefore, savedAfter, inactive],
    service_internal_set: [set, veto, services.counter.n, commits],
  };
  await c.dispose(); await p.dispose();
  return result;
}
