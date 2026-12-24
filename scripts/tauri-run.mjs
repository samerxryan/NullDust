// Runs Tauri CLI / Cargo with a target directory that has no spaces in its path.
// The GNU toolchain's windres cannot handle spaces in the project path,
// so on Windows we point CARGO_TARGET_DIR somewhere else (override with NULLDUST_TARGET_DIR).
import { spawn } from 'node:child_process';
import os from 'node:os';
import path from 'node:path';

const [cmd, ...args] = process.argv.slice(2);
if (!cmd) {
  console.error('usage: node scripts/tauri-run.mjs <tauri|cargo> [...args]');
  process.exit(2);
}

const env = { ...process.env };

if (process.platform === 'win32' && !env.CARGO_TARGET_DIR) {
  const base = env.NULLDUST_TARGET_DIR || path.join(env.LOCALAPPDATA || os.tmpdir(), 'nulldust-rs-target');
  env.CARGO_TARGET_DIR = base;
}

let bin;
let binArgs;
if (cmd === 'tauri') {
  bin = process.platform === 'win32' ? 'tauri.cmd' : 'tauri';
  binArgs = args;
} else if (cmd === 'cargo') {
  bin = 'cargo';
  binArgs = args;
} else {
  console.error(`unknown command: ${cmd}`);
  process.exit(2);
}

const child = spawn(bin, binArgs, { stdio: 'inherit', env, shell: process.platform === 'win32' });
child.on('error', (err) => {
  console.error(err.message);
  process.exit(1);
});
child.on('exit', (code, signal) => {
  if (signal) process.kill(process.pid, signal);
  else process.exit(code ?? 0);
});
