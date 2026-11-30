import { Context, Service } from '@deepseek-ai/cordis';

async function ownedCleanup() {
  const root = new Context();
  let parentCleaned = 0, childCleaned = 0, calls = 0, child;
  const parent = root.plugin(scope => {
    scope.effect(() => () => { parentCleaned++; });
    child = scope.plugin(inner => {
      inner.effect(() => () => { childCleaned++; });
      inner.on('oracle.lifecycle.owned', () => { calls++; });
    });
    return child.await().then(() => undefined);
  });
  await parent;
  root.emit('oracle.lifecycle.owned');
  await parent.dispose();
  root.emit('oracle.lifecycle.owned');
  return [parentCleaned, childCleaned, calls, child.state === 4];
}

async function failedApply() {
  const root = new Context();
  let cleaned = 0, calls = 0, rejected = false;
  const fiber = root.plugin(scope => {
    scope.effect(() => () => { cleaned++; });
    scope.on('oracle.lifecycle.failed', () => { calls++; });
    throw new Error('expected startup failure');
  });
  try { await fiber; } catch { rejected = true; }
  root.emit('oracle.lifecycle.failed');
  if (!rejected) throw new Error('startup unexpectedly succeeded');
  const output = [fiber.state === 3, cleaned, calls];
  await fiber.dispose();
  return output;
}

async function cleanupFailure() {
  const root = new Context(), calls = [0, 0, 0];
  const fiber = root.plugin(scope => {
    for (let i = 0; i < calls.length; i++) {
      scope.effect(() => () => {
        calls[i]++;
        if (i === 1) throw new Error('expected cleanup failure');
      });
    }
  });
  await fiber;
  await fiber.dispose();
  // This case compares completion/counts, not error delivery: TS logs the
  // failure, whereas native Rust returns it in the disposal report.
  return calls;
}

async function repeatedDispose() {
  const root = new Context();
  let cleaned = 0;
  const fiber = root.plugin(scope => {
    scope.effect(() => () => { cleaned++; });
  });
  await fiber;
  await fiber.dispose();
  await fiber.dispose();
  return [cleaned, fiber.state === 4];
}

async function asyncCleanup() {
  const root = new Context();
  let enter, release, cleaned = 0, settled = false;
  const entered = new Promise(resolve => { enter = resolve; });
  const gate = new Promise(resolve => { release = resolve; });
  const fiber = root.plugin(scope => {
    scope.effect(() => async () => { enter(); await gate; cleaned++; });
  });
  await fiber;
  const disposal = fiber.dispose().then(() => { settled = true; });
  await entered;
  const before = [cleaned, settled];
  release();
  await disposal;
  return [...before, cleaned];
}

async function dependencyResume() {
  const root = new Context(), values = [];
  let cleaned = 0;
  class Store extends Service {
    constructor(scope, value) { super(scope, 'oracleLifecycleStore'); this.value = value; }
  }
  const consumer = root.plugin({
    inject: ['oracleLifecycleStore'],
    apply(scope) {
      values.push(scope.oracleLifecycleStore.value);
      scope.effect(() => () => { cleaned++; });
    },
  });
  await consumer;
  const pending = consumer.state === 0;
  const first = root.plugin(scope => { new Store(scope, 1); });
  await first; await consumer;
  await first.dispose(); await consumer;
  const paused = consumer.state === 0;
  const second = root.plugin(scope => { new Store(scope, 2); });
  await second; await consumer;
  const output = { pending, paused, values: [...values], cleanedBeforeDispose: cleaned };
  await consumer.dispose(); await second.dispose();
  output.cleanedAfterDispose = cleaned;
  return output;
}

async function configRestart() {
  const root = new Context(), started = [], cleaned = [];
  const fiber = await root.plugin((scope, config) => {
    const value = config.value;
    started.push(value);
    scope.effect(() => () => { cleaned.push(value); });
  }, { value: 1 });
  const identity = fiber.uid;
  fiber.update({ value: 2 });
  await fiber.await();
  await fiber.restart();
  const sameIdentity = fiber.uid === identity;
  await fiber.dispose();
  return { started, cleaned, sameIdentity };
}

async function registryGroups() {
  const root = new Context();
  const first = () => {}, second = () => {};
  const a = await root.plugin(first), b = await root.plugin(second), c = await root.plugin(first);
  const sizes = () => [...root.registry.values()].map(runtime => runtime.fibers.length).sort((a,b) => a-b);
  const output = { definitions: root.registry.size, instances: 3, sizes: sizes() };
  await a.dispose();
  output.afterOne = sizes();
  await b.dispose(); await c.dispose();
  output.afterAll = root.registry.size;
  return output;
}

export async function lifecycleScenarios() {
  const cases = {
    lifecycle_owned_cleanup: ownedCleanup,
    lifecycle_failed_apply_cleanup: failedApply,
    lifecycle_cleanup_failure_runs_all: cleanupFailure,
    lifecycle_dispose_is_single_shot: repeatedDispose,
    lifecycle_dispose_waits_async_cleanup: asyncCleanup,
    lifecycle_dependency_pause_resume: dependencyResume,
    lifecycle_update_and_restart: configRestart,
    lifecycle_registry_groups: registryGroups,
  };
  const output = {};
  for (const [name, run] of Object.entries(cases)) {
    let timer;
    try {
      output[name] = await Promise.race([
        run(), new Promise((_, reject) => { timer = setTimeout(() => reject(new Error(name+' timed out')), 5000); }),
      ]);
    } finally { clearTimeout(timer); }
  }
  return output;
}
