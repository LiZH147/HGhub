#!/usr/bin/env node
// Reference self-hosted sync service for plugin-sync-http.js. Node only, no deps.
// Usage: node tests/sync-http-fixture.mjs [port] [dataDir]
//   env SYNC_TOKEN (default hghub-token)
import { createServer } from 'node:http';
import { mkdir, readFile, writeFile, readdir, rm } from 'node:fs/promises';
import { join, resolve } from 'node:path';

const port = Number(process.argv[2] || 8098);
const dir = resolve(process.argv[3] || '.sync-http-data');
const recordsDir = join(dir, 'records');
const lockFile = join(dir, 'lock.json');
const token = process.env.SYNC_TOKEN || 'hghub-token';
const LOCK_TTL = 10 * 60 * 1000;

const readJson = async file => JSON.parse(await readFile(file, 'utf8'));
const body = req => new Promise((resolve, reject) => {
  const chunks = [];
  req.on('data', chunk => chunks.push(chunk));
  req.on('end', () => resolve(Buffer.concat(chunks)));
  req.on('error', reject);
});

await mkdir(recordsDir, { recursive: true });

const server = createServer(async (req, res) => {
  const send = (status, payload) => {
    const text = payload === undefined ? '' : JSON.stringify(payload);
    res.writeHead(status, { 'Content-Type': 'application/json', 'Content-Length': String(Buffer.byteLength(text)) });
    res.end(text);
  };
  if (req.headers.authorization !== 'Bearer ' + token) return send(401, { error: 'token' });
  const url = new URL(req.url || '/', 'http://local');
  const path = decodeURIComponent(url.pathname);
  try {
    if (path === '/v1/lock' && req.method === 'POST') {
      const holder = JSON.parse(String(await body(req)) || '{}').deviceId || '';
      try {
        const current = await readJson(lockFile);
        if (current.deviceId !== holder && Date.now() - current.at < LOCK_TTL) return send(409, { error: 'busy' });
      } catch { /* no lock */ }
      await writeFile(lockFile, JSON.stringify({ deviceId: holder, at: Date.now() }));
      return send(204);
    }
    if (path === '/v1/lock' && req.method === 'DELETE') {
      const device = url.searchParams.get('device') || '';
      try {
        const current = await readJson(lockFile);
        if (!device || current.deviceId === device) await rm(lockFile, { force: true });
      } catch { /* nothing to release */ }
      return send(204);
    }
    if (path === '/v1/records' && req.method === 'GET') {
      const since = Number(url.searchParams.get('since') || 0);
      const names = await readdir(recordsDir).catch(() => []);
      const items = [];
      for (const name of names) {
        if (!name.endsWith('.json')) continue;
        try {
          const record = await readJson(join(recordsDir, name));
          if (typeof record.updatedAt === 'number' && record.updatedAt > since && typeof record.key === 'string') {
            items.push({ key: record.key, updatedAt: record.updatedAt });
          }
        } catch { /* skip corrupt file */ }
      }
      return send(200, { items });
    }
    if (path.startsWith('/v1/records/')) {
      const key = path.slice('/v1/records/'.length);
      if (!key || key.includes('/')) return send(404, { error: 'key' });
      const file = join(recordsDir, Buffer.from(key).toString('base64url') + '.json');
      if (req.method === 'GET') {
        try { return send(200, await readJson(file)); } catch { return send(404, { error: 'missing' }); }
      }
      if (req.method === 'PUT') {
        const raw = String(await body(req));
        let record;
        try { record = JSON.parse(raw); } catch { return send(400, { error: 'json' }); }
        if (!record || record.key !== key) return send(400, { error: 'key' });
        await writeFile(file, raw);
        return send(204);
      }
    }
    send(404, { error: 'route' });
  } catch (error) {
    send(500, { error: String(error && error.message ? error.message : error) });
  }
});

server.listen(port, '127.0.0.1', () => {
  console.log('sync http fixture on http://127.0.0.1:' + port + ' data=' + dir);
});
