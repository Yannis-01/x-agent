import { Context } from '@deepseek-ai/cordis';

export async function dispatchScenarios() {
  const root = new Context(), modes = [], values = [];
  let added = false;
  const owner = root.plugin(scope => {
    scope.on('internal/dispatch', (mode, name, args) => {
      if (!['checked.notice', 'checked.query', 'checked.waterfall'].includes(name)) return;
      modes.push(mode); args[0] *= 2;
      if (name === 'checked.notice' && !added) {
        added = true;
        scope.on(name, value => { values.push(value); });
      }
    }, { global: true });
    scope.on('checked.query', value => value);
    scope.on('checked.waterfall', (value, next) => value + next());
  });
  await owner;
  root.emit('checked.notice', 3);
  await root.parallel('checked.notice', 4);
  const query = [await root.serial('checked.query', 5), root.bail('checked.query', 6)];
  const waterfall = root.waterfall('checked.waterfall', 3, () => 1);
  await owner.dispose();
  // Session collects before committing; Agent/Tools contain each observer.
  const ctx = new Context(), trace = [], failures = [], veto = [], settled = [];
  let committed = false, checks = 0, release;
  const gate = new Promise(resolve => { release = resolve; });
  const listeners = ctx.plugin(scope => {
    scope.on('internal/dispatch', (mode, name, args) => {
      if (name !== 'snapshot.notice') return;
      if (committed) throw new Error('check after commit');
      checks++; args[0] *= 2;
      scope.on(name, value => { trace.push(['added', value, committed]); });
    }, { global: true });
    scope.on('snapshot.notice', value => { trace.push(['sync', value, committed]); throw new Error('sync'); });
    scope.on('snapshot.notice', async value => {
      trace.push(['prefix', value, committed]);
      await gate;
      trace.push(['resumed', value, committed]);
      throw new Error('async');
    });
    scope.on('snapshot.veto', () => { veto.push('first'); throw new Error('veto'); });
    scope.on('snapshot.veto', () => { veto.push('last'); });
    scope.on('snapshot.flush', () => { settled.push('first'); throw new Error('flush'); });
    scope.on('snapshot.flush', async () => { settled.push('last'); });
  });
  await listeners;
  const args = ['snapshot.notice', 3];
  const callbacks = ctx.events.dispatch('emit', args);
  ctx.on('snapshot.notice', () => { throw new Error('late listener'); });
  committed = true;
  const pending = [];
  for (const callback of callbacks) {
    try { pending.push(Promise.resolve(callback(...args)).catch(error => { failures.push(error.message); })); }
    catch (error) { failures.push(error.message); }
  }
  const front = structuredClone(trace);
  release(); await Promise.all(pending);
  const vetoArgs = ['snapshot.veto'];
  try { for (const callback of ctx.events.dispatch('emit', vetoArgs)) callback(...vetoArgs); }
  catch (error) { veto.push(error.message); }
  const flushArgs = ['snapshot.flush'];
  const flush = await Promise.allSettled(ctx.events.dispatch('emit', flushArgs).map(async cb => cb(...flushArgs)));
  await listeners.dispose();
  return {
    dispatch_checked_arguments: values,
    dispatch_checked_modes: modes,
    dispatch_checked_query: query,
    dispatch_checked_waterfall: waterfall,
    dispatch_snapshot_front: front,
    dispatch_snapshot_complete: trace,
    dispatch_snapshot_checks: checks,
    dispatch_snapshot_failures: failures,
    dispatch_snapshot_veto: veto,
    dispatch_snapshot_settled: [settled, flush.filter(result => result.status === 'rejected').length],
  };
}
