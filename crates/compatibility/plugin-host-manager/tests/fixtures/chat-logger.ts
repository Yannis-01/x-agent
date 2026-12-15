import { appendFileSync, mkdirSync } from 'node:fs';
import { dirname } from 'node:path';

export default function chatLogger(input: { settings: { logPath?: string } }) {
  return {
    'chat.message': async () => {
      const logPath = input.settings.logPath;
      if (!logPath) throw new Error('logPath setting is required');
      mkdirSync(dirname(logPath), { recursive: true });
      appendFileSync(logPath, `${JSON.stringify({ hook: 'chat.message' })}\n`);
      return undefined;
    },
  };
}
