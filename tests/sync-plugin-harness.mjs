#!/usr/bin/env node
// Smoke test for the sync plugin examples against local reference servers.
//   node tests/sync-plugin-harness.mjs
// Covers: list/get/put round trip, missing keys, wrong credentials, and the optional lock hooks.
import { spawn } from 'node:child_process';
import { mkdir, mkdtemp, rm } from 'node:fs/promises';
import { join, resolve, dirname } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const work = join(root, '.tmp-test', 'sync-harness-' + process.pid);
const failures = [];
const check = (name, condition, detail) => {
  if (condition) return console.log('  ok   ' + name);
  failures.push(name);
  console.log('  FAIL ' + name + (detail === undefined ? '' : ' — ' + JSON.stringify(detail)));
};

class PluginError extends Error {
  constructor(code, message) { super(message || code); this.code = code; }
}
const makeHost = settings => ({
  settings: { get: key => settings[key], getAll: () => ({ ...settings }) },
  codec: { base64Encode: value => Buffer.from(value, 'utf8').toString('base64') },
  log: { debug() {}, info() {}, warn() {}, error() {} },
  PluginError,
  env: { protocol: '1.1.0' },
  http: {
    async fetch({ url, method = 'GET', headers = {}, body }) {
      const response = await fetch(url, { method, headers, body });
      const text = await response.text();
      return { status: response.status, ok: response.ok, url: response.url, headers: {}, setCookies: [], data: text, fromCache: false };
    },
  },
});

const waitFor = async url => {
  for (let attempt = 0; attempt < 60; attempt++) {
    try { await fetch(url); return true; } catch { await new Promise(done => setTimeout(done, 100)); }
  }
  throw new Error('server did not start: ' + url);
};

const startServer = async (script, port, dir, probe, env = {}) => {
  const child = spawn(process.execPath, [join(root, script), String(port), dir], {
    cwd: root, env: { ...process.env, ...env }, stdio: ['ignore', 'pipe', 'pipe'],
  });
  child.stderr.on('data', chunk => process.stderr.write('[server] ' + chunk));
  await waitFor(probe);
  return child;
};

const record = (key, updatedAt, deviceId = 'dev-a') => ({ key, updatedAt, deviceId, value: { v: 1, iv: 'AAAA', ct: 'BBBB' } });

const load = async relative => (await import(pathToFileURL(join(root, relative)).href)).default;

const runWebDav = async () => {
  console.log('WebDAV plugin');
  const dir = join(work, 'webdav');
  await mkdir(dir, { recursive: true });
  const server = await startServer('tests/webdav-fixture.mjs', 8097, dir, 'http://127.0.0.1:8097/');
  try {
    const settings = { endpoint: 'http://127.0.0.1:8097/', root: 'hghub-sync', user: 'hghub', password: 'hghub-app-password' };
    const api = (await load('examples/plugin-sync-webdav.js'))(makeHost(settings)).sync;
    check('empty list', (await api.list({})).items.length === 0);
    await api.put({ records: [record('a'.repeat(64), 1000), record('b'.repeat(64), 2000)] });
    const listed = await api.list({});
    check('list returns keys', listed.items.length === 2 && listed.items.every(item => typeof item.updatedAt === 'number'), listed.items.length);
    const got = await api.get({ keys: ['a'.repeat(64), 'c'.repeat(64)] });
    check('get hits', got.records.length === 1 && got.records[0].value.ct === 'BBBB', got.records.length);
    check('get reports missing', got.missing.length === 1);
    await api.put({ records: [record('meta.encryption', 3000)] });
    check('meta record round trip', (await api.get({ keys: ['meta.encryption'] })).records.length === 1);
    check('lock hooks exist', typeof api.begin === 'function' && typeof api.end === 'function');
    await api.begin({ deviceId: 'dev-a' });
    const busy = await api.begin({ deviceId: 'dev-b' }).then(() => null, error => error);
    check('second device blocked -> RATE_LIMITED', busy?.code === 'RATE_LIMITED', busy?.code);
    await api.end();
    await api.begin({ deviceId: 'dev-b' });
    await api.end();
    settings.password = 'wrong';
    const failure = await api.list({}).then(() => null, error => error);
    check('wrong password -> AUTH_INVALID', failure?.code === 'AUTH_INVALID', failure?.code);
  } finally { server.kill(); }
};

const runHttp = async () => {
  console.log('HTTP plugin');
  const dir = join(work, 'http');
  await mkdir(dir, { recursive: true });
  const server = await startServer('tests/sync-http-fixture.mjs', 8098, dir, 'http://127.0.0.1:8098/v1/records', { SYNC_TOKEN: 'hghub-token' });
  try {
    const settings = { endpoint: 'http://127.0.0.1:8098/', token: 'hghub-token' };
    const api = (await load('examples/plugin-sync-http.js'))(makeHost(settings)).sync;
    check('lock hooks exist', typeof api.begin === 'function' && typeof api.end === 'function');
    await api.begin({ deviceId: 'dev-a' });
    check('empty list', (await api.list({})).items.length === 0);
    await api.put({ records: [record('k1', 1000), record('k2', 2000)] });
    check('list returns both keys', (await api.list({})).items.length === 2);
    const got = await api.get({ keys: ['k1', 'nope'] });
    check('get hits and missing', got.records.length === 1 && got.missing.length === 1);
    const busy = await api.begin({ deviceId: 'dev-b' }).then(() => null, error => error);
    check('second device blocked -> RATE_LIMITED', busy?.code === 'RATE_LIMITED', busy?.code);
    await api.end();
    await api.begin({ deviceId: 'dev-b' });
    await api.end();
    settings.token = 'wrong';
    const failure = await api.list({}).then(() => null, error => error);
    check('wrong token -> AUTH_INVALID', failure?.code === 'AUTH_INVALID', failure?.code);
  } finally { server.kill(); }
};

await mkdir(work, { recursive: true });
try {
  await runWebDav();
  await runHttp();
} finally {
  await rm(work, { recursive: true, force: true });
  console.log(failures.length ? '\n' + failures.length + ' check(s) failed' : '\nall checks passed');
  process.exitCode = failures.length ? 1 : 0;
}
