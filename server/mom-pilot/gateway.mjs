import { createServer, request as httpRequest } from 'node:http';
import { randomBytes } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { readFile, stat, unlink } from 'node:fs/promises';
import { extname, resolve, sep } from 'node:path';

const { PILOT_ORIGIN, PILOT_TAILSCALE_LOGIN, PILOT_EMAIL, PILOT_HELPER, PILOT_API,
  PILOT_DATA, PILOT_LISTEN = '127.0.0.1' } = process.env;
const helper = new URL(PILOT_HELPER);
const api = new URL(PILOT_API);
const web = resolve(PILOT_DATA, 'web');
const helperToken = (await readFile(resolve(PILOT_DATA, 'helper-token'), 'utf8')).trim();
if (!PILOT_ORIGIN || !PILOT_TAILSCALE_LOGIN || !PILOT_EMAIL || !/^[a-f0-9]{48}$/.test(helperToken)) {
  throw new Error('Missing pilot configuration');
}
const ticketName = '__Secure-dad-mom-pilot';
const ticketLifetime = 45_000;
const tickets = new Map();
const media = { '.html': 'text/html; charset=utf-8', '.js': 'text/javascript', '.mjs': 'text/javascript', '.wasm': 'application/wasm',
  '.css': 'text/css', '.svg': 'image/svg+xml', '.png': 'image/png', '.ico': 'image/x-icon',
  '.json': 'application/json', '.ttf': 'font/ttf', '.woff2': 'font/woff2',
  '.webmanifest': 'application/manifest+json' };

function allowed(req) {
  return req.headers['tailscale-user-login'] === PILOT_TAILSCALE_LOGIN;
}

function reply(res, status, headers = {}, body = '') {
  res.writeHead(status, { 'Cache-Control': 'no-store', 'Referrer-Policy': 'no-referrer', ...headers });
  res.end(body);
}

function setupPage(res, status, message, showForm) {
  const form = showForm ? `<form method="post">
    <label>Choose a staging password <input name="password" type="password" autocomplete="new-password"
      required minlength="12" maxlength="128"></label>
    <button>Set password</button>
  </form>` : '';
  return reply(res, status, { 'Content-Type': 'text/html; charset=utf-8' }, `<!doctype html>
    <html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
    <title>D.A.D. staging pilot</title>
    <style>body{font:1rem system-ui;margin:3rem auto;padding:0 1rem;max-width:36rem}
    label,input{display:block}input,button{margin-block:.6rem;padding:.5rem;font:inherit}</style>
    <h1>D.A.D. staging pilot</h1><p>Account: <strong>mom-pilot@example.org</strong></p>
    <p>${message}</p>${form}<p><a href="/">Open D.A.D. staging</a></p></html>`);
}

async function setup(req, res) {
  const filename = resolve(PILOT_DATA, 'activation-token');
  const token = await readFile(filename, 'utf8').then(s => s.trim()).catch(() => '');
  if (!/^[A-Za-z0-9_-]{32,256}$/.test(token)) {
    return setupPage(res, 200, 'Sign in through Account using your staging password.', false);
  }
  if (req.method === 'GET') return setupPage(res, 200, 'Set up your private staging account.', true);
  if (req.method !== 'POST' || req.headers.origin !== PILOT_ORIGIN
      || !req.headers['content-type']?.startsWith('application/x-www-form-urlencoded')) return reply(res, 403);
  let form = '';
  for await (const chunk of req) {
    form += chunk.toString();
    if (form.length > 2048) return reply(res, 413);
  }
  const password = new URLSearchParams(form).get('password');
  if (!password || password.length < 12 || password.length > 128) {
    return setupPage(res, 400, 'Choose a password with 12 to 128 characters.', true);
  }
  const response = await fetch(new URL('/auth/verify', api), {
    method: 'POST',
    headers: { 'content-type': 'application/json', 'x-client': 'native', 'x-forwarded-for': '127.0.0.1' },
    body: JSON.stringify({ token, password, display_name: 'D.A.D. pilot',
      school: 'D.A.D. sandbox', staff_page: 'https://dad.lefthanddev.com/', adult_school_employee: true }),
    signal: AbortSignal.timeout(5000), redirect: 'error'
  });
  if (!response.ok || !(await response.json()).password_set) {
    return setupPage(res, 400, 'The password could not be set. Try again or ask for a fresh setup link.', true);
  }
  await unlink(filename);
  return setupPage(res, 200, 'Password set. Open staging, then sign in through Account.', false);
}

async function issueTicket(req, res) {
  if (req.method !== 'POST' || req.headers.origin !== PILOT_ORIGIN) return reply(res, 403);
  const authorization = req.headers.authorization;
  if (!authorization?.startsWith('Bearer ') || authorization.length > 4096) return reply(res, 401);
  const response = await fetch(new URL('/me', api), {
    headers: { authorization, origin: PILOT_ORIGIN }, signal: AbortSignal.timeout(5000), redirect: 'error'
  });
  if (response.status === 401) return reply(res, 401);
  if (!response.ok) return reply(res, 503);
  const user = await response.json();
  if (user.email !== PILOT_EMAIL || user.email_verified !== true) return reply(res, 403);
  const now = Date.now();
  for (const [key, expiry] of tickets) if (expiry <= now) tickets.delete(key);
  if (tickets.size >= 24) return reply(res, 429);
  const ticket = randomBytes(24).toString('hex');
  tickets.set(ticket, now + ticketLifetime);
  return reply(res, 204, { 'Set-Cookie': `${ticketName}=${ticket}; Max-Age=45; Path=/mom-pilot/browser; HttpOnly; Secure; SameSite=Strict` });
}

function proxyApi(req, res, pathname) {
  if (req.headers.origin && req.headers.origin !== PILOT_ORIGIN) return reply(res, 403);
  const url = new URL(api);
  url.pathname = pathname;
  url.search = new URL(req.url, PILOT_ORIGIN).search;
  const headers = { 'x-forwarded-for': '127.0.0.1' };
  for (const key of ['accept', 'authorization', 'content-type', 'content-length', 'cookie', 'origin', 'user-agent', 'x-client', 'x-device-token']) {
    if (req.headers[key]) headers[key] = req.headers[key];
  }
  const upstream = httpRequest(url, { method: req.method, headers, timeout: 120_000 }, response => {
    const forwarded = { 'Cache-Control': 'no-store' };
    for (const key of ['content-type', 'set-cookie', 'www-authenticate', 'retry-after']) {
      if (response.headers[key]) forwarded[key] = response.headers[key];
    }
    res.writeHead(response.statusCode, forwarded);
    response.pipe(res);
  });
  upstream.on('timeout', () => upstream.destroy());
  upstream.on('error', () => res.headersSent ? res.destroy() : reply(res, 502));
  req.on('aborted', () => upstream.destroy());
  req.pipe(upstream);
}

async function serve(req, res) {
  if (!allowed(req)) return reply(res, 403, {}, 'This pilot is private.');
  const pathname = new URL(req.url, PILOT_ORIGIN).pathname;
  if (pathname === '/mom-pilot/ticket') return issueTicket(req, res);
  if (pathname === '/mom-pilot/setup') return setup(req, res);
  if (pathname === '/me' || pathname === '/health' || pathname === '/account'
      || /^\/(auth|ai|billing|items|blobs|circles|admin|me)\//.test(pathname)) {
    return proxyApi(req, res, pathname);
  }
  if (!['GET', 'HEAD'].includes(req.method)) return reply(res, 405);
  const appRoute = pathname === '/' || /^\/account\/(verify|reset|enrol)$/.test(pathname);
  const file = appRoute ? resolve(web, 'index.html') : resolve(web, '.' + decodeURIComponent(pathname));
  if (!file.startsWith(web + sep)) return reply(res, 404);
  const info = await stat(file).catch(() => null);
  if (!info?.isFile()) return reply(res, 404);
  res.writeHead(200, {
    'Content-Type': media[extname(file)] || 'application/octet-stream',
    'Content-Length': info.size, 'Cache-Control': 'no-cache', 'Referrer-Policy': 'no-referrer',
    'X-Content-Type-Options': 'nosniff'
  });
  if (req.method === 'HEAD') return res.end();
  createReadStream(file).on('error', () => res.destroy()).pipe(res);
}

function closeUpgrade(socket, status) {
  socket.end(`HTTP/1.1 ${status}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n`);
}

const server = createServer((req, res) => {
  serve(req, res).catch(() => res.headersSent ? res.destroy() : reply(res, 503));
});
server.on('upgrade', (req, socket, head) => {
  const key = req.headers['sec-websocket-key'];
  if (!allowed(req) || req.url !== '/mom-pilot/browser' || req.headers.origin !== PILOT_ORIGIN
      || req.method !== 'GET' || req.headers.upgrade?.toLowerCase() !== 'websocket'
      || !/^[A-Za-z0-9+/]{22}==$/.test(key || '') || req.headers['sec-websocket-version'] !== '13') {
    return closeUpgrade(socket, '403 Forbidden');
  }
  const cookie = req.headers.cookie?.split(';').map(c => c.trim()).find(c => c.startsWith(ticketName + '='));
  const ticket = cookie?.slice(ticketName.length + 1);
  const expiry = tickets.get(ticket);
  tickets.delete(ticket);
  if (!(expiry > Date.now())) return closeUpgrade(socket, '401 Unauthorized');
  const url = new URL('/browser', helper);
  url.searchParams.set('token', helperToken);
  const upstream = httpRequest(url, { timeout: 5000, headers: {
    Connection: 'Upgrade', Upgrade: 'websocket',
    'Sec-WebSocket-Key': key,
    'Sec-WebSocket-Version': '13'
  }});
  socket.on('error', () => upstream.destroy());
  socket.on('close', () => upstream.destroy());
  upstream.on('timeout', () => upstream.destroy());
  upstream.on('error', () => closeUpgrade(socket, '502 Bad Gateway'));
  upstream.on('response', res => { res.resume(); closeUpgrade(socket, '502 Bad Gateway'); });
  upstream.on('upgrade', (res, remote, remoteHead) => {
    upstream.setTimeout(0);
    remote.setTimeout(0);
    const accept = res.headers['sec-websocket-accept'];
    socket.write('HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n'
      + 'Sec-WebSocket-Accept: ' + accept + '\r\n\r\n');
    if (remoteHead.length) socket.write(remoteHead);
    if (head.length) remote.write(head);
    remote.on('error', () => socket.destroy());
    remote.on('close', () => socket.destroy());
    socket.on('close', () => remote.destroy());
    socket.pipe(remote).pipe(socket);
  });
  upstream.end();
});
server.listen(18943, PILOT_LISTEN);
