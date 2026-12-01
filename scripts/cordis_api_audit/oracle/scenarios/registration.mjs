import { Context } from '@deepseek-ai/cordis';
export async function registrationScenarios() {
  const root = new Context(), order = [], names = [];
  const guard = root.plugin(scope => {
    scope.on('internal/listener', (name, callback, options) => {
      if (!name.startsWith('checked.registration.')) return;
      names.push(name);
      if (name.endsWith('.rejected')) throw new Error('fixture registration rejected');
      options.prepend = true;
    }, {global:true});
  });
  await guard;
  let rejected = false;
  const target = root.plugin(scope => {
    scope.on('checked.registration.notice', () => order.push(1));
    scope.on('checked.registration.notice', () => order.push(2));
    try { scope.on('checked.registration.rejected', () => {}); }
    catch { rejected = true; }
  });
  await target;
  root.emit('checked.registration.notice');
  const absent = root.events.dispatch('emit', ['checked.registration.rejected']).length === 0;
  await target.dispose(); await guard.dispose();
  return {
    registration_checked_order: order,
    registration_checked_names: names,
    registration_rejected: rejected,
    registration_rejected_absent: absent,
  };
}
