import { Context, isBailed } from '@deepseek-ai/cordis';
import { execFileSync } from 'node:child_process';
import { isDeepStrictEqual } from 'node:util';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { fileURLToPath } from 'node:url';
import { dirname, join, parse } from 'node:path';
import { serviceScenarios } from './scenarios/services.mjs';
import { dispatchScenarios } from './scenarios/dispatch.mjs';
import { registrationScenarios } from './scenarios/registration.mjs';
import { environmentScenarios } from './scenarios/environment.mjs';
import { validationScenarios } from './scenarios/validation.mjs';
import { stagingScenarios } from './scenarios/staging.mjs';
import { lifecycleScenarios } from './scenarios/lifecycle.mjs';
import { asyncScenarios } from './scenarios/async.mjs';
import { controlScenarios } from './scenarios/controls.mjs';
import { primitiveScenarios } from './scenarios/primitives.mjs';
const root = fileURLToPath(new URL('../../../', import.meta.url));
function sourceSnapshot() {
  const native = readdirSync(new URL('../../../crates/cordis/cordis-rs/src', import.meta.url), {recursive:true})
    .filter(path=>path.endsWith('.rs')).map(path=>'crates/cordis/cordis-rs/src/'+path.replaceAll('\\','/'));
  const examples = ['control_primitives', 'async_primitives', 'ts_primitives', 'compat_v4', 'compat_v4_services', 'compat_v4_dispatch', 'compat_v4_registration', 'compat_v4_environment', 'compat_v4_validation', 'compat_v4_staging', 'compat_v4_lifecycle'].map(name=>'crates/cordis/cordis-rs/examples/'+name+'.rs');
  const scenarios = ['async', 'services', 'dispatch', 'registration', 'environment', 'validation', 'staging', 'lifecycle', 'primitives', 'controls'].map(name=>'scripts/cordis_api_audit/oracle/scenarios/'+name+'.mjs');
  const modules = readdirSync(new URL('./node_modules/', import.meta.url), {recursive:true})
    .filter(path=>/\.(?:[cm]?js|json)$/.test(path)).map(path=>'scripts/cordis_api_audit/oracle/node_modules/'+path.replaceAll('\\','/'));
  const toolchain = existsSync(new URL('../../../rust-toolchain.toml', import.meta.url)) ? ['rust-toolchain.toml'] : [];
  const files = [...native, ...examples, ...scenarios, ...modules, ...toolchain,
    'Cargo.toml', 'Cargo.lock', 'crates/cordis/cordis-rs/Cargo.toml',
    'crates/cordis/cordis-rs/tests/fixtures/environment_cases.json', 'crates/cordis/cordis-rs/tests/fixtures/config_cases.json',
    'scripts/cordis_api_audit/oracle/verify.mjs', 'scripts/cordis_api_audit/oracle/package-lock.json'];
  // Match Git checkouts with either LF or CRLF; retain every other input byte.
  return files.sort().map(path=>({path, sha256:createHash('sha256').update(
    readFileSync(new URL('../../../'+path, import.meta.url)).toString('latin1').replace(/\r\n?/g, '\n'), 'latin1'
  ).digest('hex')}));
}
function installedVersion(name, expected) {
  let directory=dirname(fileURLToPath(import.meta.resolve(name)));
  for (;;) {
    const file=join(directory,'package.json');
    if (existsSync(file)) {
      const actual=JSON.parse(readFileSync(file,'utf8'));
      if (actual.name===name) {
        const lock=JSON.parse(readFileSync(new URL('./package-lock.json',import.meta.url),'utf8'));
        const pinned=lock.packages['node_modules/'+name];
        if(actual.version!==expected || pinned?.version!==expected || !pinned.integrity)
          throw new Error(`Expected ${name}@${expected}; installed=${actual.version}, lock=${pinned?.version}`);
        return `${name}@${actual.version}`;
      }
    }
    if(directory===parse(directory).root)throw new Error(`Cannot locate ${name} package metadata`);
    directory=dirname(directory);
  }
}
const baseline=installedVersion('@deepseek-ai/cordis','4.0.5');
const before = sourceSnapshot();
const rustc = execFileSync('rustc', ['--version', '--verbose'], {encoding:'utf8'}).trim();
const ctx = new Context();
const order = [];
ctx.on('oracle.notice', () => { order.push(1); });
ctx.on('oracle.notice', () => { order.push(2); }, { prepend: true });
ctx.once('oracle.notice', () => { order.push(3); });
ctx.on('oracle.bool', () => false);
ctx.on('oracle.bool', () => true);
ctx.on('oracle.number', () => 0);
ctx.on('oracle.number', () => 1);
ctx.emit('oracle.notice');
const first = [...order]; order.length = 0;
ctx.emit('oracle.notice');
const ts = {
  false_continues: !isBailed(false), null_continues: !isBailed(null),
  zero_bails: isBailed(0), empty_bails: isBailed(''), nan_bails: isBailed(NaN),
  prepend_once_first: first, prepend_once_second: [...order],
  serial_bool: await ctx.serial('oracle.bool'), serial_zero: await ctx.serial('oracle.number'),
  sync_bail_zero: ctx.bail('oracle.number'),
};

const rust = JSON.parse(execFileSync('cargo', ['run', '--quiet', '--locked', '-p', 'cordis-rs', '--example', 'compat_v4'], { cwd: root, encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'] }));
const services = await serviceScenarios();
const rustServices = JSON.parse(execFileSync('cargo', ['run', '--quiet', '--locked', '-p', 'cordis-rs', '--example', 'compat_v4_services'], { cwd: root, encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'] }));
const dispatch = await dispatchScenarios();
const rustDispatch = JSON.parse(execFileSync('cargo', ['run', '--quiet', '--locked', '-p', 'cordis-rs', '--example', 'compat_v4_dispatch'], { cwd: root, encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'] }));
const registration = await registrationScenarios();
const rustRegistration = JSON.parse(execFileSync('cargo', ['run', '--quiet', '--locked', '-p', 'cordis-rs', '--example', 'compat_v4_registration'], { cwd: root, encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'] }));
const environment = environmentScenarios();
const rustEnvironment = JSON.parse(execFileSync('cargo', ['run', '--quiet', '--locked', '-p', 'cordis-rs', '--features', 'environment', '--example', 'compat_v4_environment'], { cwd: root, encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'] }));
const validation = validationScenarios();
const rustValidation = JSON.parse(execFileSync('cargo', ['run', '--quiet', '--locked', '-p', 'cordis-rs', '--example', 'compat_v4_validation'], { cwd: root, encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'] }));
const staging = await stagingScenarios();
const rustStaging = JSON.parse(execFileSync('cargo', ['run', '--quiet', '--locked', '-p', 'cordis-rs', '--example', 'compat_v4_staging'], { cwd: root, encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'] }));
const lifecycle = await lifecycleScenarios();
const rustLifecycle = JSON.parse(execFileSync('cargo', ['run', '--quiet', '--locked', '-p', 'cordis-rs', '--example', 'compat_v4_lifecycle'], { cwd: root, encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'] }));
const primitives = await primitiveScenarios();
const rustPrimitives = JSON.parse(execFileSync('cargo', ['run', '--quiet', '--locked', '-p', 'cordis-rs', '--example', 'ts_primitives'], { cwd: root, encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'] }));
const asynchronous = await asyncScenarios();
const rustAsync = JSON.parse(execFileSync('cargo', ['run', '--quiet', '--locked', '-p', 'cordis-rs', '--example', 'async_primitives'], { cwd: root, encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'] }));
const controls = await controlScenarios();
const rustControls = JSON.parse(execFileSync('cargo', ['run', '--quiet', '--locked', '-p', 'cordis-rs', '--example', 'control_primitives'], { cwd: root, encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'] }));
const reference = {...ts, ...services, ...dispatch, ...registration, ...environment, ...validation, ...staging, ...lifecycle, ...primitives, ...asynchronous, ...controls};
const actual = {...rust, ...rustServices, ...rustDispatch, ...rustRegistration, ...rustEnvironment, ...rustValidation, ...rustStaging, ...rustLifecycle, ...rustPrimitives, ...rustAsync, ...rustControls};
if (!isDeepStrictEqual(Object.keys(reference).sort(), Object.keys(actual).sort())) throw new Error('TS and Rust scenario names differ');
const cases = Object.keys(reference).map(name => ({ name, ts: reference[name], rust: actual[name], passed: isDeepStrictEqual(reference[name], actual[name]) }));
const sources = sourceSnapshot();
if (!isDeepStrictEqual(before, sources)) throw new Error('Sources or dependencies changed during verification; discard these results');
console.log(JSON.stringify({ baseline, node:process.version, rustc,
  extensions: { env: { reference: '@cordisjs/env@1.0.2', dotenv: '17.4.2', dotenv_expand: '13.0.0', scope: 'Parser and expansion fixtures; not an end-to-end env plugin test' } },
  validation_scope:'10 synchronous transformation and issue-display cases; not a third-party schema-library or full plugin integration test',
  lifecycle_scope:'8 lifecycle and registry outcome cases, including owned cleanup, failure cleanup, dependency restoration, config restart and definition/member counts. Startup error delivery, cleanup error reporting and live JS Map iteration are different interfaces; only the named observable outcomes are compared.',
  scope: `${cases.length} fixed behavior scenarios, not full API parity`, sources, passed: cases.filter(x => x.passed).length, total: cases.length, cases }, null, 2));
if (cases.some(x => !x.passed)) process.exitCode = 1;
