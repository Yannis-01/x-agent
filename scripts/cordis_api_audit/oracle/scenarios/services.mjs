import { Context, Service } from '@deepseek-ai/cordis';

export async function serviceScenarios() {
  const root = new Context();
  class Model extends Service {
    constructor(context, label) { super(context, 'oracleModel'); this.label = label; }
    settings(base, head) { return this[Service.resolveConfig](base, head); }
  }
  const provider = root.plugin(scope => { new Model(scope, 'global'); });
  await provider;
  const host = root.intercept('oracleModel', { prefix: 'parent', limit: 3 });
  const result = {};
  const first = host.plugin({
    inject: { oracleModel: { prefix: 'first', declared: true } },
    apply(scope) {
      result.config_declared_merge = scope.oracleModel.settings({ base: true, prefix: 'base', limit: 1 }, { limit: 9, head: true });
      result.config_local_override = scope.intercept('oracleModel', { prefix: 'local' }).oracleModel.settings();
    },
  });
  await first;
  const second = host.plugin({
    inject: { oracleModel: { prefix: 'second', limit: 5 } },
    apply(scope) { result.config_second_consumer = scope.oracleModel.settings(); },
  });
  await second;
  result.config_host_unchanged = host.oracleModel.settings();
  const realm = Symbol('oracle-isolated');
  const isolated = host.isolate('oracleModel', realm);
  const shared = host.isolate('oracleModel', realm);
  const isolatedProvider = isolated.plugin(scope => { new Model(scope, 'isolated'); });
  await isolatedProvider;
  result.service_isolated_values = [host.get('oracleModel').label, isolated.get('oracleModel').label];
  result.service_shared_realm = shared.get('oracleModel').label === isolated.get('oracleModel').label;
  await first.dispose(); await second.dispose();
  await isolatedProvider.dispose(); await provider.dispose();
  result.provider_removed = root.get('oracleModel') === undefined;
  let enabled = true;
  class Checked extends Service {
    constructor(context) { super(context, 'oracleChecked'); }
    [Service.check]() { return enabled && this[Service.resolveConfig]().allow === true; }
  }
  const checkedProvider = root.plugin(scope => { new Checked(scope); });
  await checkedProvider;
  const runs = [0, 0];
  const accepted = root.plugin({ inject: { oracleChecked: { allow: true } }, apply() { runs[0]++; } });
  const rejected = root.plugin({ inject: { oracleChecked: { allow: false } }, apply() { runs[1]++; } });
  await accepted; await rejected;
  result.check_per_consumer = [...runs];
  enabled = false;
  await Promise.all(root.reflect.notify(['oracleChecked']).map(fiber => fiber.await()));
  result.check_disabled = [accepted.state === 2, rejected.state === 2];
  enabled = true;
  await Promise.all(root.reflect.notify(['oracleChecked']).map(fiber => fiber.await()));
  result.check_restored = [...runs];
  await accepted.dispose(); await rejected.dispose(); await checkedProvider.dispose();
  return result;
}
