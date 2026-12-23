/**
 * rpi-webui relay — Cloudflare Workers edition.
 *
 * Lets `rpi --web --relay=<this host>` be reached from anywhere. The desktop
 * dials *out* and keeps that socket open; this Worker forwards browser
 * requests through it and streams the answers back:
 *
 *   rpi-webui ──outbound WSS /agent──▶  this Worker  ◀──HTTPS/WSS── browser
 *                                       (Durable Object per desktop)
 *
 * The protocol, the cookie scheme and the limits are documented in
 * `README.md` next to this file. `src/relay.rs` is the desktop half and must
 * be changed with this file.
 */

const VERSION = '1.0.0';
const PROTOCOL = 1;

/** HttpOnly cookie holding `sha256(token)`; the token itself is never stored. */
const COOKIE = 'rpi_relay';
/** Query parameter that trades the URL secret for that cookie, once. */
const KEY_PARAM = 'k';
const COOKIE_MAX_AGE = 365 * 24 * 60 * 60;

const HEAD_TIMEOUT_MS = 90_000;
/**
 * Base64 of 24 MiB is 32 MiB before the JSON around it, which already exceeds
 * the largest message a Durable Object socket takes. 23 MiB leaves room for
 * the frame header; this also matches the desktop's own cap.
 */
const MAX_BODY = 23 * 1024 * 1024;
const MAX_REQUESTS = 64;
const MAX_SOCKETS = 64;
/** Bytes a browser may send before the desktop answers `wopened`. */
const OPEN_QUEUE_MAX = 4 * 1024 * 1024;

const OFFLINE_HEADER = 'x-rpi-relay-offline';

const BASE64_URL_HASH = /^[a-f0-9]{64}$/;
const TOKEN = /^[A-Za-z0-9_-]{16,128}$/;

const JSON_HEADERS = { 'content-type': 'application/json; charset=utf-8' };
const json = (status, body, headers = {}) =>
  new Response(JSON.stringify(body), { status, headers: { ...JSON_HEADERS, ...headers } });

const offline = (message, request, status = 502) => {
  const wantsHtml =
    !request ||
    (!request.url.includes('/api/') &&
      (request.headers.get('accept') || '').includes('text/html'));
  if (!wantsHtml) return json(status, { error: message }, { [OFFLINE_HEADER]: '1' });
  // The most likely thing a browser sees is a laptop that went to sleep, so
  // answer with a page instead of a JSON body rendered as plain text.
  return new Response(
    `<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<meta name="robots" content="noindex">
<title>rpi Web · offline</title>
<style>
:root{color-scheme:light dark}
body{margin:0;min-height:100vh;display:grid;place-items:center;background:#0f0f11;color:#e7e7ea;
font:15px/1.6 -apple-system,BlinkMacSystemFont,"Segoe UI",system-ui,sans-serif}
main{width:min(420px,calc(100vw - 48px))}
h1{margin:0 0 8px;font-size:15px;font-weight:600}
p{margin:0;color:#9b9ba3;font-size:13px}
</style>
<main><h1>Desktop offline</h1><p>${escapeHtml(message)}. Start <code>rpi --web --relay</code> on that machine and reload this page.</p></main>`,
    {
      status,
      headers: {
        'content-type': 'text/html; charset=utf-8',
        'cache-control': 'no-store',
        [OFFLINE_HEADER]: '1',
      },
    },
  );
};

export default {
  async fetch(request, env, ctx) {
    const url = new URL(request.url);
    const { pathname, searchParams } = url;

    if (pathname === '/healthz') {
      return json(200, {
        ok: true,
        edition: 'cloudflare',
        version: VERSION,
        protocol: PROTOCOL,
      });
    }

    if (pathname === '/agent') {
      if ((request.headers.get('upgrade') || '').toLowerCase() !== 'websocket') {
        return json(426, { error: 'WebSocket upgrade required' });
      }
      const th = (searchParams.get('th') || '').toLowerCase();
      if (!BASE64_URL_HASH.test(th)) {
        return json(400, { error: 'Missing or invalid token hash (th)' });
      }
      const fwd = tunnelRequest(request, 'agent');
      // The DO verifies the register frame against this, so a desktop cannot
      // attach to a tunnel other than the one it addressed.
      fwd.headers.set('x-rpi-relay-hash', th);
      return tunnel(env, th).fetch(fwd);
    }

    if (pathname === '/favicon.ico' || pathname === '/robots.txt') {
      return new Response(null, { status: 204 });
    }

    // `?k=<token>` is the link the desktop prints. Trade it for a cookie and
    // redirect, so the secret leaves the address bar (and every Referer) at once.
    const key = searchParams.get(KEY_PARAM);
    if (key !== null) {
      if (!TOKEN.test(key)) return unauthorized('That access key is not valid.');
      const th = await sha256hex(key);
      const next = new URL(url);
      next.searchParams.delete(KEY_PARAM);
      const headers = new Headers({ location: next.pathname + next.search });
      headers.append('set-cookie', cookie(th, url.protocol === 'https:'));
      // A pairing link is a secret: never let a cache store the redirect.
      headers.set('cache-control', 'no-store');
      return new Response(null, { status: 302, headers });
    }

    const th = cookieHash(request);
    if (!th) return unauthorized(undefined, request);

    return tunnel(env, th).fetch(tunnelRequest(request, 'client'));
  },
};

function tunnel(env, th) {
  return env.TUNNEL.get(env.TUNNEL.idFromName(th));
}

function tunnelRequest(request, role) {
  const url = new URL(request.url);
  const fwd = new Request(`https://tunnel${url.pathname}${url.search}`, request);
  fwd.headers.set('x-rpi-relay-role', role);
  return fwd;
}

function cookie(hash, secure) {
  return [
    `${COOKIE}=${hash}`,
    'Path=/',
    'HttpOnly',
    'SameSite=Lax',
    `Max-Age=${COOKIE_MAX_AGE}`,
    secure ? 'Secure' : null,
  ]
    .filter(Boolean)
    .join('; ');
}

function cookieHash(request) {
  const header = request.headers.get('cookie');
  if (!header) return null;
  for (const part of header.split(';')) {
    const at = part.indexOf('=');
    if (at === -1) continue;
    if (part.slice(0, at).trim() !== COOKIE) continue;
    const value = part.slice(at + 1).trim().toLowerCase();
    return BASE64_URL_HASH.test(value) ? value : null;
  }
  return null;
}

async function sha256hex(text) {
  const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(text));
  return [...new Uint8Array(digest)]
    .map((byte) => byte.toString(16).padStart(2, '0'))
    .join('');
}

/**
 * No cookie: a browser gets a one-field page, an API client gets JSON. Neither
 * reveals whether a desktop is connected.
 */
function unauthorized(message, request) {
  const wantsHtml =
    !request ||
    !request.url.includes('/api/') &&
      (request.headers.get('accept') || '').includes('text/html');
  if (!wantsHtml) {
    return json(401, {
      error: message || 'This relay needs an access link: open the URL printed by rpi --web --relay',
    });
  }
  const note = message
    ? `<p class="note">${escapeHtml(message)}</p>`
    : '<p class="note">Open the access link printed by <code>rpi --web --relay</code>, or paste its key here.</p>';
  return new Response(
    `<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>rpi Web · access</title>
<style>
:root{color-scheme:light dark}
body{margin:0;min-height:100vh;display:grid;place-items:center;background:#0f0f11;color:#e7e7ea;
font:15px/1.5 -apple-system,BlinkMacSystemFont,"Segoe UI",system-ui,sans-serif}
main{width:min(360px,calc(100vw - 48px))}
h1{margin:0 0 6px;font-size:16px;font-weight:600}
.note{margin:0 0 18px;color:#9b9ba3;font-size:13px}
code{font-family:ui-monospace,SFMono-Regular,monospace;font-size:12px}
form{display:flex;gap:8px}
input{flex:1;min-width:0;padding:9px 11px;border-radius:8px;border:1px solid #2a2a31;background:#18181c;color:inherit;font:inherit}
input:focus{outline:2px solid #6366f1;outline-offset:1px}
button{padding:9px 14px;border-radius:8px;border:0;background:#e7e7ea;color:#0f0f11;font:inherit;font-weight:500;cursor:pointer}
</style>
<main><h1>rpi Web</h1>${note}
<form method="get"><input name="${KEY_PARAM}" placeholder="Access key" autofocus autocomplete="off" spellcheck="false"><button type="submit">Open</button></form>
</main>`,
    { status: 401, headers: { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-store' } },
  );
}

function escapeHtml(text) {
  return text.replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);
}

/** A cookie header without this relay's own tunnel cookie. */
function withoutRelayCookie(header) {
  if (!header) return header;
  return header
    .split(';')
    .map((part) => part.trim())
    .filter((part) => part && !part.startsWith(`${COOKIE}=`))
    .join('; ');
}

function newId(prefix) {
  const bytes = crypto.getRandomValues(new Uint8Array(6));
  return `${prefix}${[...bytes].map((byte) => byte.toString(16).padStart(2, '0')).join('')}`;
}

function base64(bytes) {
  let binary = '';
  const chunk = 0x8000;
  for (let at = 0; at < bytes.length; at += chunk) {
    binary += String.fromCharCode.apply(null, bytes.subarray(at, at + chunk));
  }
  return btoa(binary);
}

function unbase64(text) {
  const binary = atob(text);
  const bytes = new Uint8Array(binary.length);
  for (let at = 0; at < binary.length; at += 1) bytes[at] = binary.charCodeAt(at);
  return bytes;
}

/** Headers the relay consumes or that cannot cross a tunnel. */
function forwardable(name) {
  return (
    name !== 'host' &&
    name !== 'connection' &&
    name !== 'content-length' &&
    name !== 'keep-alive' &&
    name !== 'upgrade' &&
    name !== 'transfer-encoding' &&
    name !== 'accept-encoding' &&
    !name.startsWith('cf-') &&
    !name.startsWith('x-rpi-relay-')
  );
}

/**
 * One Durable Object per desktop, keyed by `sha256(token)`.
 *
 * It holds the desktop's socket and the browser requests in flight. Nothing is
 * written to storage; a request only keeps the object awake while it is open,
 * so an idle tunnel costs next to nothing.
 */
export class TunnelDO {
  constructor(ctx, env) {
    this.ctx = ctx;
    this.env = env;
    /** The registered desktop socket, cached for the hot path. */
    this.agent = null;
    /** id → { resolveHead, enqueue, close, fail, timer, sent } */
    this.pending = new Map();
    /** id → WebSocket of a bridged browser socket */
    this.clients = new Map();
    /** id → messages the browser sent before the desktop answered `wopened` */
    this.queues = new Map();
  }

  async fetch(request) {
    switch (request.headers.get('x-rpi-relay-role')) {
      case 'agent':
        return this.acceptAgent(request.headers.get('x-rpi-relay-hash') || '');
      case 'client':
        if ((request.headers.get('upgrade') || '').toLowerCase() === 'websocket') {
          return this.acceptClientSocket(request);
        }
        return this.tunnelHttp(request);
      default:
        return json(400, { error: 'Bad tunnel request' });
    }
  }

  /** The live, registered desktop socket, also after a hibernation wake-up. */
  agentSocket() {
    if (this.agent && this.agent.readyState === 1) return this.agent;
    for (const ws of this.ctx.getWebSockets('agent')) {
      const attachment = ws.deserializeAttachment() || {};
      if (attachment.registered) {
        this.agent = ws;
        return ws;
      }
    }
    return null;
  }

  acceptAgent(hash) {
    const pair = new WebSocketPair();
    const [client, server] = Object.values(pair);
    this.ctx.acceptWebSocket(server, ['agent']);
    server.serializeAttachment({ role: 'agent', registered: false, hash });
    // A desktop that never registers must not keep the slot.
    setTimeout(() => {
      try {
        const attachment = server.deserializeAttachment() || {};
        if (!attachment.registered) server.close(4001, 'Register first');
      } catch {
        /* already gone */
      }
    }, 10_000);
    return new Response(null, { status: 101, webSocket: client });
  }

  /**
   * Live browser sockets keyed by id. The map is cached in memory, but a
   * hibernated Durable Object wakes with it empty, so rebuild it on demand
   * from the sockets the runtime still holds.
   */
  rebuildClients() {
    const live = new Map();
    for (const ws of this.ctx.getWebSockets('client')) {
      const attachment = ws.deserializeAttachment() || {};
      if (attachment.id) live.set(String(attachment.id), ws);
    }
    this.clients = live;
  }

  clientSocket(id) {
    const cached = this.clients.get(id);
    if (cached) return cached;
    for (const ws of this.ctx.getWebSockets('client')) {
      const attachment = ws.deserializeAttachment() || {};
      if (String(attachment.id) === id) {
        this.clients.set(id, ws);
        return ws;
      }
    }
    return undefined;
  }

  acceptClientSocket(request) {
    const agent = this.agentSocket();
    if (!agent) return offline('This desktop is not connected to the relay', request);
    if (this.ctx.getWebSockets('client').length >= MAX_SOCKETS) {
      return json(503, { error: 'Too many WebSockets on this tunnel' });
    }
    const url = new URL(request.url);
    const id = newId('w');
    const pair = new WebSocketPair();
    const [client, server] = Object.values(pair);
    this.ctx.acceptWebSocket(server, ['client']);
    server.serializeAttachment({ role: 'client', id });
    this.clients.set(id, server);
    this.queues.set(id, { frames: [], bytes: 0 });
    this.keepAwake();
    const headers = {};
    for (const name of [
      'cookie',
      'origin',
      'authorization',
      'sec-websocket-protocol',
      'user-agent',
      'x-rpi-web',
    ]) {
      let value = request.headers.get(name);
      // The tunnel cookie is this relay's own credential; the desktop has no
      // use for it and should never see it.
      if (name === 'cookie') value = withoutRelayCookie(value) || null;
      if (value) headers[name] = value;
    }
    this.sendToAgent({
      t: 'wopen',
      id,
      path: url.pathname + url.search,
      host: request.headers.get('host') || url.host,
      headers,
    });
    return new Response(null, { status: 101, webSocket: client });
  }

  async tunnelHttp(request) {
    const agent = this.agentSocket();
    if (!agent) return offline('This desktop is not connected to the relay', request);
    if (this.pending.size >= MAX_REQUESTS) {
      return json(503, { error: 'Too many concurrent requests to this desktop' });
    }
    const url = new URL(request.url);
    let body = null;
    if (request.body) {
      let buffer;
      try {
        buffer = await request.arrayBuffer();
      } catch {
        return json(400, { error: 'Could not read the request body' });
      }
      if (buffer.byteLength > MAX_BODY) return json(413, { error: 'Request body too large' });
      if (buffer.byteLength > 0) body = base64(new Uint8Array(buffer));
    }
    const headers = {};
    for (const [name, value] of request.headers) {
      if (!forwardable(name)) continue;
      if (name === 'cookie') {
        const cleaned = withoutRelayCookie(value);
        if (cleaned) headers.cookie = cleaned;
        continue;
      }
      headers[name] = value;
    }

    const id = newId('h');
    const entry = { sent: 0 };
    const stream = new ReadableStream({
      start: (controller) => {
        entry.enqueue = (chunk) => {
          try {
            controller.enqueue(chunk);
            entry.sent += chunk.byteLength;
          } catch {
            /* the browser went away */
          }
        };
        entry.close = () => {
          try {
            controller.close();
          } catch {
            /* already closed */
          }
        };
        entry.fail = () => {
          try {
            controller.error(new Error('the desktop failed this response'));
          } catch {
            /* already closed */
          }
        };
      },
      cancel: () => {
        if (this.pending.delete(id)) this.sendToAgent({ t: 'hcancel', id });
      },
    });
    const head = new Promise((resolve) => {
      entry.resolveHead = resolve;
    });
    this.pending.set(id, entry);
    entry.timer = setTimeout(() => {
      if (this.pending.get(id) !== entry) return;
      this.pending.delete(id);
      this.sendToAgent({ t: 'hcancel', id });
      entry.resolveHead?.({ status: 504, body: { error: 'The desktop did not answer in time' } });
      entry.fail?.();
    }, HEAD_TIMEOUT_MS);

    this.sendToAgent({
      t: 'hreq',
      id,
      method: request.method,
      path: url.pathname + url.search,
      // The desktop allows this authority and forwards it, so its Host/Origin
      // policy keeps seeing what the browser actually sent.
      host: request.headers.get('host') || url.host,
      headers,
      ...(body ? { b: body } : {}),
    });

    const result = await head;
    if (result.body) return json(result.status, result.body);
    return new Response(stream, { status: result.status, headers: result.headers });
  }

  webSocketMessage(ws, message) {
    const attachment = ws.deserializeAttachment() || {};
    if (attachment.role === 'client') return this.onClientMessage(ws, attachment.id, message);
    return this.onAgentMessage(ws, message, attachment);
  }

  onClientMessage(ws, id, message) {
    const queue = this.queues.get(id);
    const size = typeof message === 'string' ? message.length : message.byteLength;
    if (queue) {
      queue.frames.push(message);
      queue.bytes += size;
      if (queue.bytes > OPEN_QUEUE_MAX) {
        this.queues.delete(id);
        try {
          ws.close(1009, 'Too much data before the desktop answered');
        } catch {
          /* already closed */
        }
      }
      return;
    }
    if (!this.agentSocket()) {
      try {
        ws.close(1012, 'The desktop is not connected');
      } catch {
        /* already closed */
      }
      return;
    }
    this.sendToAgent(
      typeof message === 'string'
        ? { t: 'wmsg', id, s: message }
        : { t: 'wmsg', id, b: base64(new Uint8Array(message)) },
    );
  }

  onAgentMessage(ws, message, attachment) {
    let frame;
    try {
      frame = JSON.parse(typeof message === 'string' ? message : new TextDecoder().decode(message));
    } catch {
      return;
    }
    if (frame.t === 'register') return this.register(ws, frame, attachment);
    // A replaced socket can still deliver frames that were already in flight.
    if (this.agentSocket() !== ws) return;
    switch (frame.t) {
      case 'hres':
        return this.head(frame);
      case 'hchunk': {
        const entry = this.pending.get(frame.id);
        if (!entry || typeof frame.b !== 'string') return;
        entry.enqueue?.(unbase64(frame.b));
        return;
      }
      case 'hend': {
        const entry = this.pending.get(frame.id);
        if (!entry) return;
        this.pending.delete(frame.id);
        clearTimeout(entry.timer);
        entry.resolveHead?.({ status: 200, headers: {} });
        entry.close?.();
        return;
      }
      case 'herr': {
        const entry = this.pending.get(frame.id);
        if (!entry) return;
        this.pending.delete(frame.id);
        clearTimeout(entry.timer);
        entry.resolveHead?.({
          status: 502,
          body: { error: String(frame.message || 'The desktop failed this request') },
        });
        entry.fail?.();
        return;
      }
      case 'wopened': {
        const id = String(frame.id);
        const queue = this.queues.get(id);
        this.queues.delete(id);
        if (!queue) return;
        for (const queued of queue.frames) {
          this.sendToAgent(
            typeof queued === 'string'
              ? { t: 'wmsg', id, s: queued }
              : { t: 'wmsg', id, b: base64(new Uint8Array(queued)) },
          );
        }
        return;
      }
      case 'werr': {
        const id = String(frame.id);
        this.queues.delete(id);
        this.closeClient(id, 1011, 'The desktop could not open the socket');
        return;
      }
      case 'wmsg': {
        const client = this.clientSocket(String(frame.id));
        if (!client) return;
        try {
          if (typeof frame.s === 'string') client.send(frame.s);
          else if (typeof frame.b === 'string') client.send(unbase64(frame.b));
        } catch {
          /* already closed */
        }
        return;
      }
      case 'wclose':
        return this.closeClient(
          String(frame.id),
          Number(frame.code) || 1000,
          String(frame.reason || ''),
        );
      default:
        return;
    }
  }

  head(frame) {
    const entry = this.pending.get(String(frame.id));
    if (!entry) {
      this.sendToAgent({ t: 'hcancel', id: frame.id });
      return;
    }
    clearTimeout(entry.timer);
    // Repeated headers (`set-cookie`) arrive as arrays; append each value so
    // they stay separate instead of being joined with commas.
    const headers = new Headers();
    for (const [name, value] of Object.entries(frame.headers || {})) {
      const key = name.toLowerCase();
      if (key === 'content-length' || key === 'transfer-encoding' || key === 'connection') continue;
      for (const item of Array.isArray(value) ? value : [value]) {
        if (item !== null && item !== undefined) headers.append(key, String(item));
      }
    }
    entry.resolveHead?.({ status: Number(frame.status) || 200, headers });
  }

  register(ws, frame, attachment) {
    const hash = String(frame.tokenHash || '').toLowerCase();
    if (!BASE64_URL_HASH.test(hash)) {
      this.refuseAgent(ws, 4002, 'Invalid token hash');
      return;
    }
    // The tunnel was selected by the hash in the URL; a desktop may only claim
    // the tunnel it actually addressed.
    if (attachment.hash && hash !== attachment.hash) {
      this.refuseAgent(ws, 4002, 'Token hash does not match this tunnel');
      return;
    }
    const key = this.env.RELAY_REGISTRATION_KEY;
    if (key && String(frame.key || '') !== String(key)) {
      this.refuseAgent(ws, 4003, 'A valid relay registration key is required');
      return;
    }
    const existing = this.agentSocket();
    if (existing && existing !== ws) {
      try {
        existing.serializeAttachment({ role: 'agent', registered: false, replaced: true });
      } catch {
        /* already closed */
      }
      try {
        existing.close(4000, 'Replaced by a newer connection');
      } catch {
        /* already closed */
      }
      this.dropInFlight();
    }
    ws.serializeAttachment({
      role: 'agent',
      registered: true,
      name: String(frame.name || ''),
      proto: Number(frame.proto) || 1,
      hash,
    });
    this.agent = ws;
    try {
      ws.send(JSON.stringify({ t: 'registered', proto: PROTOCOL }));
    } catch {
      /* already closed */
    }
    void attachment;
  }

  refuseAgent(ws, code, message) {
    try {
      ws.send(JSON.stringify({ t: 'error', message }));
    } catch {
      /* already closed */
    }
    try {
      ws.close(code, message);
    } catch {
      /* already closed */
    }
  }

  webSocketClose(ws, code, reason) {
    const attachment = ws.deserializeAttachment() || {};
    if (attachment.role === 'agent') {
      if (this.agent === ws) this.agent = null;
      this.dropInFlight();
      return;
    }
    const id = attachment.id;
    if (!id) return;
    // A hibernation wake-up leaves the map empty, so the socket carrying this
    // close is authoritative unless the map already names a newer one.
    const cached = this.clients.get(String(id));
    if (cached && cached !== ws) return;
    this.clients.delete(String(id));
    this.queues.delete(String(id));
    // Finish the browser's closing handshake right away; waiting for the
    // desktop's reply leaves the socket hanging until it times out.
    try {
      ws.close(code || 1000, reason || '');
    } catch {
      /* already closed */
    }
    this.sendToAgent({ t: 'wclose', id: String(id), code: code || 1000, reason: reason || '' });
  }

  webSocketError(ws) {
    this.webSocketClose(ws, 1011, 'socket error');
  }

  /** The desktop is gone: fail what it owed and redial every browser socket. */
  dropInFlight() {
    for (const [id, entry] of this.pending) {
      clearTimeout(entry.timer);
      entry.resolveHead?.({ status: 502, body: { error: 'The desktop disconnected' } });
      entry.fail?.();
      this.pending.delete(id);
    }
    this.rebuildClients();
    for (const id of [...this.clients.keys()]) {
      this.closeClient(id, 1012, 'The desktop disconnected');
    }
  }

  closeClient(id, code, reason) {
    const client = this.clientSocket(id);
    if (!client) return;
    this.clients.delete(id);
    this.queues.delete(id);
    try {
      client.close(code, reason);
    } catch {
      /* already closed */
    }
  }

  sendToAgent(frame) {
    const agent = this.agentSocket();
    if (!agent) return false;
    try {
      agent.send(JSON.stringify(frame));
      return true;
    } catch {
      return false;
    }
  }

  /**
   * A queued pre-open message lives only in this object's memory, so keep the
   * object awake until the desktop answers. Hibernation is otherwise free and
   * welcome: the desktop socket wakes it on the next frame.
   */
  keepAwake() {
    this.ctx.storage.setAlarm(Date.now() + 10_000).catch(() => {});
  }

  async alarm() {
    if (this.queues.size > 0 || this.pending.size > 0) this.keepAwake();
  }
}
