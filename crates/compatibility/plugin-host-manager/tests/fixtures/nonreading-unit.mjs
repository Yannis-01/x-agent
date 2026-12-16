import { writeFileSync } from 'node:fs';
import { Socket, connect } from 'node:net';

const pipe = process.env.CODEAGENT_UNIT_CHANNEL;
const channel = pipe ? connect(pipe) : new Socket({ fd: 3, readable: true, writable: true });
let input = '';
channel.on('data', (chunk) => {
  input += chunk.toString();
  if (!input.includes('\n')) return;
  channel.pause();
  const { id, params } = JSON.parse(input.slice(0, input.indexOf('\n')));
  writeFileSync(process.env.TEST_UNIT_PID_FILE, String(process.pid));
  channel.write(`${JSON.stringify({
    jsonrpc: '2.0',
    id,
    result: {
      protocolVersion: params.protocolVersions[0],
      adapters: [{ ecosystem: 'codeagent', status: 'ok' }],
      methods: JSON.parse(process.env.TEST_UNIT_METHODS),
      isolation: { envFiltered: true, channel: 'application-port' },
    },
  })}\n`);
});
setInterval(() => {}, 1_000);
