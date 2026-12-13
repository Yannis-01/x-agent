#!/usr/bin/env node
// Core 仍通过 stdin/stdout 访问本进程；本进程把标准协议转发到
// AgentPluginHost 单元。fd3 保留给请求和回复，fd4 是 Core 主动通知，
// fd5 是单元主动通知，三条方向分开后在 Windows 上不会再互相阻塞。

import { spawn } from 'node:child_process';
import { createInterface } from 'node:readline';
import { resolve } from 'node:path';

const MINIMUM_NODE_VERSION = [22, 18, 0];
const nodeVersion = process.versions.node.split('.').map(Number);
const meetsNodeVersion = MINIMUM_NODE_VERSION.every((part, index) => {
  if (nodeVersion[index] === undefined) return false;
  return nodeVersion[index] >= part || nodeVersion.slice(0, index).some((value, previous) => value > MINIMUM_NODE_VERSION[previous]);
});
if (!meetsNodeVersion) {
  process.stderr.write(`AgentPluginHost requires Node >= 22.18.0, found ${process.versions.node}\n`);
  process.exit(1);
}

const adapterDir = process.argv.find((arg) => arg.startsWith('--adapter-dir='))?.slice(14)
  ?? process.env.AGENT_PLUGIN_HOST_ADAPTER_DIR;
const hostEntry = process.argv.find((arg) => arg.startsWith('--entry='))?.slice(8);
if (!adapterDir) {
  process.stderr.write('AGENT_PLUGIN_HOST_ADAPTER_DIR is required\n');
  process.exit(1);
}

const resolvedHostEntry = hostEntry ?? resolve(adapterDir, '../core/src/main.ts');
const filteredEnv = {};
for (const name of [
  'PATH', 'TEMP', 'TMP', 'SYSTEMROOT', 'COMSPEC', 'PATHEXT',
  'HOME', 'USERPROFILE', 'LANG', 'LC_ALL',
]) {
  if (process.env[name]) filteredEnv[name] = process.env[name];
}
const unit = spawn(process.execPath, [resolvedHostEntry], {
  stdio: ['ignore', 'ignore', 'pipe', 'pipe', 'pipe', 'pipe'],
  env: { ...filteredEnv, AGENT_PLUGIN_HOST_ADAPTER_DIR: adapterDir },
});
const requestChannel = unit.stdio[3];
const coreNotificationChannel = unit.stdio[4];
const unitNotificationChannel = unit.stdio[5];

const CORE_NOTIFICATIONS = new Set(['event/notify', 'event/truncated', 'service/result', 'signal/abort']);

function readLines(stream, onLine) {
  createInterface({ input: stream, crlfDelay: Infinity }).on('line', onLine);
  stream.resume();
}

readLines(process.stdin, (line) => {
  if (!line) return;
  let frame;
  try {
    frame = JSON.parse(line);
  } catch {
    return;
  }
  const target = CORE_NOTIFICATIONS.has(frame.method) ? coreNotificationChannel : requestChannel;
  target.write(`${JSON.stringify(frame)}\n`);
});

readLines(requestChannel, (line) => process.stdout.write(`${line}\n`));
readLines(unitNotificationChannel, (line) => process.stdout.write(`${line}\n`));

unit.stderr.setEncoding('utf8');
unit.stderr.on('data', (chunk) => process.stderr.write(chunk));
unit.on('error', (error) => {
  process.stderr.write(`${String(error)}\n`);
  process.exit(1);
});
unit.on('exit', (code) => process.exit(code ?? 1));
process.stdin.on('end', () => {
  if (unit.exitCode === null && unit.signalCode === null) unit.kill();
});
