import { existsSync, writeFileSync } from 'node:fs';
import { setTimeout as delay } from 'node:timers/promises';

interface FixtureInput {
  settings: { failMarker?: string };
  client: { sdk: { promptAsync(args: { sessionID: string; prompt: string }): Promise<string> } };
}

export default function apply({ client, settings }: FixtureInput) {
  if (settings.failMarker && existsSync(settings.failMarker)) throw new Error('模拟重载失败');
  const call = (prompt: string) => client.sdk.promptAsync({ sessionID: 's-1', prompt });
  return {
    'chat.message': async (_input: unknown, output: { message: { content: string } }) => {
      output.message = { content: await call('hook') };
    },
    event() {},
    tool: {
      probe: {
        description: '验证回调与 Worker 生命周期',
        parameters: { type: 'object' },
        async execute({ gate, result, block }: { gate?: string; result?: string; block?: string }) {
          if (block) {
            writeFileSync(block, '');
            Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0);
          }
          const output = await call('tool');
          if (gate && result) {
            while (!existsSync(gate)) await delay(5);
            try {
              writeFileSync(result, await call('stale'));
            } catch (error) {
              const { code, rpcCode } = error as { code: string; rpcCode: number };
              writeFileSync(result, `${code} ${rpcCode}`);
            }
          }
          return { output };
        },
      },
    },
  };
}
