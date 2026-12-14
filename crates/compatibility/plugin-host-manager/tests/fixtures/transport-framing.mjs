#!/usr/bin/env node
// 以单元的方式打开通道：Unix 上是继承的 fd 3，Windows 上连接内核建好的命名管道。
import { Socket, connect } from 'node:net';
import { setTimeout as delay } from 'node:timers/promises';

const pipe = process.env.CODEAGENT_UNIT_CHANNEL;
const channel = pipe ? connect(pipe) : new Socket({ fd: 3, readable: true, writable: true });
const oversized = 'x'.repeat(16 * 1024 * 1024 + 1);
channel.write(`${oversized}\n`);
channel.write(`${JSON.stringify({ jsonrpc: '2.0', id: 1, result: { ready: true } })}\n`);
channel.write(`${JSON.stringify({ jsonrpc: '2.0', method: 'env/report', params: { names: Object.keys(process.env).sort() } })}\n`);
await delay(1000);
