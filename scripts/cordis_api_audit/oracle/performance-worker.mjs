import { Context } from '@deepseek-ai/cordis';
import { createInterface } from 'node:readline';

const [kind, countText, batchesText, sizeText, warmupText, singlesText] = process.argv.slice(2);
const [count, batches, size, warmupMs, singles] = [countText, batchesText, sizeText, warmupText, singlesText].map(Number);
if (![count, batches, size, warmupMs, singles].every(Number.isSafeInteger)) throw new Error('invalid benchmark arguments');
const input = createInterface({ input: process.stdin });
const commands = input[Symbol.asyncIterator]();
async function gate() { if ((await commands.next()).value !== 'go') throw new Error('benchmark driver disconnected'); }
function report(data) { process.stdout.write(JSON.stringify(data) + '\n'); }
function collect() { if (typeof globalThis.gc !== 'function') throw new Error('--expose-gc required'); globalThis.gc(); }
const context = new Context();
collect();
report({ phase: 'baseline', implementation: 'ts', gc: 'explicit_only_at_memory_checkpoints', node: process.version,
  node_executable:process.execPath, arch:process.arch });
await gate();
let callbacks = 0;
let checks = 0;
let registrationScope;
let owningScope;
let cleanups = 0;
const fibers = [];
const start = process.hrtime.bigint();
function emptyPlugin(scope) { scope.effect(() => () => { cleanups++; }); }
if (['memory_plugins', 'plugin_owned_cycle'].includes(kind)) {
  const parent = context.plugin(scope => { owningScope = scope; }); await parent;
  if (kind === 'memory_plugins') for (let index = 0; index < count; index++) { const fiber = owningScope.plugin(emptyPlugin); await fiber; fibers.push(fiber); }
  fibers.push(parent);
} else if (kind.startsWith('service_')) {
  const fiber = context.plugin(scope => { scope.provide('comparisonStore', { value: 7, call(input) { return this.value + input; } }); });
  await fiber; fibers.push(fiber);
} else if (!['clock_only', 'plugin_cycle'].includes(kind)) {
  const fiber = context.plugin(scope => {
    if (kind === 'event_checked') scope.on('internal/dispatch', (mode, name) => { if (name === 'comparison.ping') checks++; }, {global: true});
    if (kind === 'registration_checked') {
      registrationScope = scope;
      scope.on('internal/listener', name => { if (name === 'comparison.ping') checks++; }, {global: true});
    }
    for (let index = 0; index < count; index++) {
      if (['event_sync', 'event_checked'].includes(kind)) scope.on('comparison.ping', value => { callbacks += value; });
      else if (kind === 'event_async') scope.on('comparison.ping', async value => { callbacks += value; });
      else if (kind === 'query_last') scope.on('comparison.ping', value => { callbacks += value; return index + 1 === count ? 7 : undefined; });
      else if (kind === 'waterfall') scope.on('comparison.ping', async (value, next) => { callbacks += value; return await next() + 1; });
      else throw new Error('unknown case ' + kind);
    }
  });
  await fiber; fibers.push(fiber);
}
const setupNs = Number(process.hrtime.bigint() - start);
collect();
report({ phase: 'loaded', setup_ns: setupNs, plugins: fibers.length });
await gate();
const sync = ['clock_only', 'service_read', 'service_call', 'event_sync', 'event_checked'].includes(kind);
function syncCall() {
  if (kind === 'clock_only') return 1;
  if (kind === 'service_read') return context.get('comparisonStore', true).value;
  if (kind === 'service_call') return context.get('comparisonStore', true).call(2);
  context.emit('comparison.ping', 1); return 1;
}
async function asyncCall() {
  if (kind === 'registration_checked') { const remove = registrationScope.on('comparison.ping', () => {}); await remove(); return 1; }
  if (kind === 'event_async') { await context.parallel('comparison.ping', 1); return 1; }
  if (kind === 'query_last') return await context.serial('comparison.ping', 1);
  if (kind === 'waterfall') return await context.waterfall('comparison.ping', 1, () => 1);
  if (kind === 'plugin_cycle') { const fiber = context.plugin(emptyPlugin); await fiber; await fiber.dispose(); return 1; }
  if (kind === 'plugin_owned_cycle') { const fiber = owningScope.plugin(emptyPlugin); await fiber; await fiber.dispose(); return 1; }
  throw new Error('unknown case ' + kind);
}
const warmed = performance.now();
let warmupCalls = 0;
if (kind !== 'memory_plugins') {
  while (performance.now() - warmed < warmupMs) {
    if (sync) syncCall(); else await asyncCall();
    warmupCalls++;
  }
}
callbacks = 0; cleanups = 0; checks = 0;
report({ phase: 'warmed', warmup_calls: warmupCalls });
await gate();
const samples = [], singleSamples = [];
let checksum = 0;
if (kind !== 'memory_plugins') {
  for (let batch = 0; batch < batches; batch++) {
    const started = process.hrtime.bigint();
    if (sync) { for (let item = 0; item < size; item++) checksum += syncCall(); }
    else { for (let item = 0; item < size; item++) checksum += await asyncCall(); }
    samples.push(Number(process.hrtime.bigint() - started) / size);
  }
  for (let item = 0; item < singles; item++) {
    const started = process.hrtime.bigint();
    const value = sync ? syncCall() : await asyncCall();
    singleSamples.push(Number(process.hrtime.bigint() - started));
    checksum += value;
  }
}
const operations = kind === 'memory_plugins' ? 0 : batches * size + singles;
const expectedValue = ['service_read', 'query_last'].includes(kind) ? 7 : kind === 'service_call' ? 9 : kind === 'waterfall' ? count + 1 : 1;
if (checksum !== operations * expectedValue) throw new Error(`checksum ${checksum} != ${operations * expectedValue}`);
if (['event_sync', 'event_async', 'event_checked', 'query_last', 'waterfall'].includes(kind) && callbacks !== operations * count) throw new Error('callback count mismatch');
if (checks !== (['event_checked', 'registration_checked'].includes(kind) ? operations : 0)) throw new Error('check count mismatch');
if (['plugin_cycle', 'plugin_owned_cycle'].includes(kind) && cleanups !== operations) throw new Error('resource cleanup count mismatch');
report({ phase: 'result', samples_ns_per_op: samples, single_call_ns: singleSamples,
  operations, checksum, callbacks, checks, expected_value: expectedValue, warmup_calls: warmupCalls });
await gate();
const cleaning = process.hrtime.bigint();
for (const fiber of fibers) await fiber.dispose();
fibers.length = 0;
const cleanupNs = Number(process.hrtime.bigint() - cleaning);
collect();
const remaining = [...context.registry.values()].reduce((sum, runtime) => sum + runtime.fibers.length, 0);
if (remaining !== 0) throw new Error('plugin cleanup left running fibers');
report({ phase: 'cleaned', cleanup_ns: cleanupNs, plugins: remaining, resource_cleanups: cleanups });
await gate();
input.close();
