import { appendFileSync, existsSync } from 'node:fs';
import { setTimeout } from 'node:timers/promises';

export default function queuedHook({ settings }: { settings: { logPath: string; releasePath: string } }) {
  return {
    'tool.execute.before': async (_input: unknown, output: { args: { command: string } }) => {
      const command = output.args.command;
      appendFileSync(settings.logPath, `${command}\n`);
      if (command === 'slow') {
        while (!existsSync(settings.releasePath)) await setTimeout(10);
      }
    },
  };
}
