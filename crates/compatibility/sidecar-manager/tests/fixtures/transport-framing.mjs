#!/usr/bin/env node
import { setTimeout as delay } from 'node:timers/promises';

const oversized = 'x'.repeat(16 * 1024 * 1024 + 1);
process.stdout.write(`${oversized}\n`);
process.stdout.write(`${JSON.stringify({ jsonrpc: '2.0', id: 1, result: { ready: true } })}\n`);
await delay(1000);
