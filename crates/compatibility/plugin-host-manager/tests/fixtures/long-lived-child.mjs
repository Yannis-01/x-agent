import { spawn } from 'node:child_process';
import { Socket } from 'node:net';

const channel = new Socket({ fd: 3, readable: true, writable: true });
const child = spawn(process.execPath, ['-e', `
  const { writeFileSync } = require('node:fs');
  process.on('SIGTERM', () => writeFileSync(process.env.CODEAGENT_TEST_TERM_MARKER, 'SIGTERM'));
  setInterval(() => {}, 1000);
  setTimeout(() => process.exit(0), 20000);
  process.send('ready');
`], {
  detached: process.env.CODEAGENT_TEST_DETACH_CHILD === '1',
  stdio: ['ignore', 'ignore', 'inherit', 'ipc'],
});
child.once('message', () => {
  channel.write(`${JSON.stringify({ unit: process.pid, child: child.pid })}\n`);
});
