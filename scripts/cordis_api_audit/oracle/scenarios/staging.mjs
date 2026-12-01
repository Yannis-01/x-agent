import { Context } from '@deepseek-ai/cordis';

export async function stagingScenarios() {
  const context = new Context();
  let calls = 0, dispatch = 0, registration = 0, once = 0, during;
  const fiber = context.plugin(scope => {
    scope.on('internal/dispatch', (mode, name) => { if (name === 'oracle.startup') dispatch++; }, {global:true});
    scope.on('internal/listener', name => { if (name === 'oracle.startup') registration++; }, {global:true});
    scope.on('oracle.startup', () => { calls++; });
    scope.once('oracle.startup.once', () => { once++; });
    scope.emit('oracle.startup');
    scope.emit('oracle.startup.once');
    scope.emit('oracle.startup.once');
    during = [calls, dispatch, registration, once];
  });
  await fiber;
  context.emit('oracle.startup');
  context.emit('oracle.startup.once');
  const output = {
    startup_own_listener: [during[0], calls],
    startup_own_dispatch_check: [during[1], dispatch],
    startup_own_registration_check: [during[2], registration],
    startup_once_not_repeated: [during[3], once],
  };
  await fiber.dispose();
  return output;
}
