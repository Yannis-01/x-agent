import { resolveConfig } from '@deepseek-ai/cordis';
import { readFileSync } from 'node:fs';

export function validationScenarios() {
  const fixtures = JSON.parse(readFileSync(new URL('../../../../crates/cordis/cordis-rs/tests/fixtures/config_cases.json', import.meta.url), 'utf8'));
  const output = {};
  for (const fixture of fixtures) {
    const runtime = fixture.kind === 'identity' ? {} : { Config: { '~standard': {
      version: 1, vendor: 'cordis-oracle', validate(input) {
        if (fixture.kind === 'reject') return { issues: fixture.issues };
        const text = typeof input === 'string' ? input.trim() : '';
        if (!/^[0-9]+$/.test(text)) return { issues: [{message: 'port must be a decimal integer', path: ['port']}] };
        const value = Number(text);
        if (value < 1 || value > 65535) return { issues: [{message: 'port must be between 1 and 65535', path: ['port']}] };
        return { value };
      },
    } } };
    try { output[fixture.name] = { ok: true, value: resolveConfig(runtime, fixture.input) }; }
    catch (error) { output[fixture.name] = { ok: false, message: error.message }; }
  }
  return output;
}
