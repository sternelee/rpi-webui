# rpi-webui relay

Makes a local `rpi --web` workspace reachable from anywhere without a port
forward, a VPN or a public address.

```
rpi-webui ──outbound WSS /agent──▶  this relay  ◀──HTTPS/WSS── browser
                                   (one Durable Object
                                    per desktop)
```

The desktop dials **out** and keeps that socket open. The relay forwards
browser requests through it and streams the answers back: HTTP, SSE and
WebSockets all ride the same socket. It stores nothing on disk, never sees a
request body beyond the frames in flight, and only knows each desktop as
`sha256(token)`.

## Deploy

```bash
cd relay
npm install
npx wrangler deploy      # prints https://rpi-webui-relay.<you>.workers.dev
```

This runs on the Workers **Free plan**: SQLite-backed Durable Objects with
WebSocket hibernation, so an idle tunnel costs next to nothing. TLS and the
`*.workers.dev` hostname come with it. For your own domain, uncomment `routes`
in `wrangler.jsonc`:

```jsonc
"routes": [{ "pattern": "webui.example.com", "custom_domain": true }]
```

Wrangler creates the DNS record and certificate on deploy. Once a route is set
the `*.workers.dev` hostname is disabled unless you also set
`"workers_dev": true`; keep both only if you need the fallback.

Nothing else has to be configured — there is no relay key. Access is gated by
the per-desktop token alone, so anyone who has a desktop's link can use that
desktop, exactly like a password.

To stop strangers from opening tunnels on your relay at all, set a registration
key on the Worker and on every desktop:

```bash
npx wrangler secret put RELAY_REGISTRATION_KEY
RPI_WEB_RELAY_KEY=<same key> rpi --web --relay=webui.example.com
```

A desktop without the key is refused (`4003`); browsers are unaffected.

If `*.workers.dev` does not resolve on your network — some proxies answer it
with an unroutable fake IP — use the custom domain above. It is the more
reliable path anyway, and the only one that keeps working when a corporate or
campus resolver blocks the shared `workers.dev` zone.

## Connect a desktop

```bash
rpi --web --relay=webui.example.com
# or: rpi-webui --relay https://webui.example.com
```

The startup banner prints the link to open:

```
  Remote      https://webui.example.com/?k=4f2c…
  Relay       webui.example.com
  Relay token /Users/you/.rpi-webui/relay-token
```

Open that link once. The Worker trades `?k=` for an HttpOnly cookie and
redirects to `/`, so the token leaves the address bar (and every `Referer`)
immediately; after that the workspace behaves exactly like the local one, at
the relay's root path.

The token is minted on first use and kept in `~/.rpi-webui/relay-token`
(mode `0600`). **It is the password for this desktop** — anyone with it reaches
your machine. Delete the file to mint a new one and cut off every old link, or
set `--relay-token` / `RPI_WEB_RELAY_TOKEN` to pin one. `RPI_WEB_RELAY` and
`webui.json` (`{"relay": "webui.example.com"}`) also work.

Keep the terminal open, as with any other `rpi --web` run. A dropped
connection reconnects with backoff (1 s → 30 s); nothing else needs restarting.

## Protocol

One JSON text frame per line, all bodies base64. `relay/worker.mjs` and
`src/relay.rs` are the two halves and change together.

| Direction | Frame | Meaning |
| --- | --- | --- |
| desktop → relay | `{t:'register', tokenHash, name?, ver?, proto?}` | first frame on `/agent` |
| relay → desktop | `{t:'registered', proto}` / `{t:'error', message}` | accepted, or refused |
| relay → desktop | `{t:'hreq', id, method, path, host, headers, b?}` | a browser request |
| desktop → relay | `{t:'hres', id, status, headers}` | response head |
| desktop → relay | `{t:'hchunk', id, b}` | response body chunk |
| desktop → relay | `{t:'hend', id}` / `{t:'herr', id, message}` | done, or failed |
| relay → desktop | `{t:'hcancel', id}` | the browser went away |
| relay → desktop | `{t:'wopen', id, path, host, headers}` | a browser opened a socket |
| desktop → relay | `{t:'wopened', id}` / `{t:'werr', id, message}` | the local socket is up, or not |
| both | `{t:'wmsg', id, s}` / `{t:'wmsg', id, b}` | text / binary message |
| both | `{t:'wclose', id, code?, reason?}` | close one bridged socket |

`headers` maps a name to a string, or to an array when the header repeats
(`set-cookie`). The relay forwards the browser's own `Host` and `Origin`, so the
desktop's Host/Origin policy keeps checking what the browser actually sent; the
relay host is added to that allowlist when `--relay` is set.

The desktop replays each `hreq` into its own loopback listener, so the router,
security layer and session code are untouched.

## Endpoints and limits

| Endpoint | Purpose |
| --- | --- |
| `GET /healthz` | `{ok, edition, version, protocol}` |
| `GET /agent` (WebSocket) | desktops register; `?th=<sha256(token)>` |
| `GET /?k=<token>` | trade the access key for a cookie, then redirect |
| anything else | tunneled to the desktop behind the cookie |

| | Value |
| --- | --- |
| Request body | 23 MB (base64 of that plus the frame header stays inside the 32 MiB Durable Object frame limit) |
| Response body | streamed in 32 KB frames, no limit |
| Waiting for a response head | 90 s, then `504` |
| Concurrent requests / sockets per desktop | 64 / 64, then `503` |
| Browser bytes before `wopened` | 4 MB per socket, then close `1009` |
| Desktops | one Durable Object each, keyed by token hash |

## Security

- The tunnel is **not** end-to-end encrypted: the Worker sees plaintext
  requests and responses, exactly like a reverse proxy. Serve it over HTTPS.
- The token is the only credential for a browser. Treat the printed link like a password, and
  keep `rpi --web --password` enabled on a machine you do not fully trust — the
  local login, its session cookie and its auth lease all work through the relay
  unchanged.
- A cookie-less visitor gets a key form, never a list of what is online.
- `webui.json`'s `allowedHosts` keeps working: the relay host is appended, not
  substituted.

## Development

```bash
cd relay
npx wrangler dev            # http://127.0.0.1:8787
rpi-webui --relay http://127.0.0.1:8787 --port 3155
```

`curl http://127.0.0.1:8787/healthz` should answer. The desktop side has
integration tests for both directions (`cargo test --lib relay`).
