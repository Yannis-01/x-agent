import {parse} from 'dotenv';
import {expand} from 'dotenv-expand';
import {readFileSync} from 'node:fs';
export function environmentScenarios() {
  const cases = JSON.parse(readFileSync(new URL('../../../../crates/cordis/cordis-rs/tests/fixtures/environment_cases.json', import.meta.url)));
  return Object.fromEntries(cases.map(({name, base, files}) => {
    const parsed = {};
    for (const source of files) Object.assign(parsed, parse(source));
    const env = {...base};
    expand({parsed, processEnv: env});
    Object.assign(env, base);
    return ['env_'+name, env];
  }));
}
