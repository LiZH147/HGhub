#!/usr/bin/env node
// Minimal WebDAV server for local sync testing. No dependencies, single user.
// Usage: node tests/webdav-fixture.mjs [port] [rootDir]
//   env WEBDAV_USER / WEBDAV_PASSWORD (default hghub / hghub-app-password)
import { createServer } from 'node:http';
import { mkdir, readFile, writeFile, readdir, stat, rm } from 'node:fs/promises';
import { join, resolve, normalize, posix } from 'node:path';

const port = Number(process.argv[2] || 8099);
const root = resolve(process.argv[3] || '.webdav-fixture');
const user = process.env.WEBDAV_USER || 'hghub';
const password = process.env.WEBDAV_PASSWORD || 'hghub-app-password';
const expected = 'Basic ' + Buffer.from(user + ':' + password).toString('base64');

const urlPath = url => decodeURIComponent(new URL(url, 'http://local').pathname).replace(/\/+/g, '/');
const localPath = p => {
  const clean = posix.normalize(p).replace(/^\/+/, '');
  const full = join(root, clean);
  if (!full.startsWith(root)) return null;
  return full;
};

const esc = s => s.replace(/[&<>]/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;' }[c]));
const entryXml = (href, isDir, mtime) =>
  '<d:response><d:href>' + esc(href) + '</d:href>' +
  '<d:getlastmodified>' + new Date(mtime).toUTCString() + '</d:getlastmodified>' +
  (isDir ? '<d:resourcetype><d:collection/></d:resourcetype>' : '<d:resourcetype/>') + '</d:response>';

const server = createServer(async (req, res) => {
  if (req.headers.authorization !== expected) {
    res.writeHead(401, { 'WWW-Authenticate': 'Basic realm="fixture"' });
    return res.end('unauthorized');
  }
  const p = urlPath(req.url || '/');
  const full = localPath(p);
  if (!full) { res.writeHead(400); return res.end('bad path'); }
  const method = (req.method || 'GET').toUpperCase();
  try {
    if (method === 'OPTIONS' || method === 'HEAD') {
      res.writeHead(200, { 'DAV': '1,2', 'Content-Length': '0' });
      return res.end();
    }
    if (method === 'GET') {
      let body;
      try { body = await readFile(full); }
      catch { res.writeHead(404, { 'Content-Length': '0' }); return res.end(); }
      res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': String(body.length) });
      return res.end(body);
    }
    if (method === 'PUT') {
      const chunks = [];
      for await (const chunk of req) chunks.push(chunk);
      const dir = full.replace(/[\\/][^\\/]*$/, '');
      await mkdir(dir, { recursive: true });
      await writeFile(full, Buffer.concat(chunks));
      res.writeHead(201, { 'Content-Length': '0' });
      return res.end();
    }
    if (method === 'MKCOL') {
      try { await stat(full); res.writeHead(405, { 'Content-Length': '0' }); return res.end(); }
      catch { await mkdir(full, { recursive: true }); res.writeHead(201, { 'Content-Length': '0' }); return res.end(); }
    }
    if (method === 'DELETE') {
      await rm(full, { recursive: true, force: true });
      res.writeHead(204, { 'Content-Length': '0' });
      return res.end();
    }
    if (method === 'PROPFIND') {
      const info = await stat(full).catch(() => null);
      if (!info) { res.writeHead(404, { 'Content-Length': '0' }); return res.end(); }
      const parts = [entryXml(p.endsWith('/') ? p : p + '/', info.isDirectory(), info.mtimeMs)];
      if ((req.headers.depth || '0') !== '0' && info.isDirectory()) {
        for (const name of await readdir(full)) {
          const child = await stat(join(full, name));
          parts.push(entryXml((p.endsWith('/') ? p : p + '/') + encodeURIComponent(name) + (child.isDirectory() ? '/' : ''), child.isDirectory(), child.mtimeMs));
        }
      }
      const body = '<?xml version="1.0" encoding="utf-8"?><d:multistatus xmlns:d="DAV:">' + parts.join('') + '</d:multistatus>';
      res.writeHead(207, { 'Content-Type': 'application/xml; charset=utf-8', 'Content-Length': String(Buffer.byteLength(body)) });
      return res.end(body);
    }
    res.writeHead(405, { 'Content-Length': '0' });
    res.end();
  } catch (error) {
    res.writeHead(500);
    res.end(String(error && error.message ? error.message : error));
  }
});

await mkdir(root, { recursive: true });
server.listen(port, '127.0.0.1', () => {
  console.log('webdav fixture on http://127.0.0.1:' + port + ' root=' + root + ' user=' + user);
});
