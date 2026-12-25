# rpi-webui

[简体中文](README.zh-CN.md) · [Changelog](CHANGELOG.md)

A standalone Web workspace for the native `rpi` Rust agent, forked from
`rpi-web` with one central change: **the native CLI session directory is the
source of truth.**

Open it and every project that has CLI sessions appears in the sidebar, with
all of its past CLI conversations listed — no "Add project" step, no manual
import, and no dependency on `~/.rpi-web/sessions.json`. There is no Android
client in this repository.

## How it differs from rpi-web

| | `rpi-web` | `rpi-webui` |
| --- | --- | --- |
| Session list | Only sessions registered in `~/.rpi-web/sessions.json` | Scans `~/.rpi/sessions` (or the configured `sessionDir`) directly |
| Projects | Added manually or created under `projectsRoot` | Discovered automatically from the recorded `cwd` of valid native transcripts |
| Opening a CLI session | Requires explicit import | Click the conversation; the existing saved-session admission restores it |
| Supplemental state | Registry holds titles, pin/archive/tags | Optional `~/.rpi-webui/sessions.json` holds only preferences for sessions you touched; it is never required to list sessions |
| Extras | Android client, `rpi-web` branding | Web + plugin only |

Default `rpi-web` behavior is unchanged: the `native_catalog` switch added to
`rpi-extcore` / `rpi-httpcore` is off unless enabled, and `rpi-webui` enables
it by default.

## Requirements

- `rpi` 1.0.1 or compatible (tested with `rpi-plugin-sdk =0.31.0`).
- Rust 1.88+, Node.js 20+.
- Vendored `rpi-httpcore` / `rpi-extcore` under `crates/` (see
  [Dependency note](#dependency-note)); no external monorepo checkout is needed.

## Build and run

```sh
# 1. Build the frontend (also runs tsc --noEmit)
cd frontend
npm ci
npm run build
cd ..

# 2. Build the Rust binary with the frontend embedded
cargo build --release --locked

# 3. Start the server
./target/release/rpi-webui --port 3031
```

Open `http://127.0.0.1:3031`. By default it binds to loopback without a
password; set a password or bind address the same way as `rpi-web`.

### As an rpi plugin

Requires `rpi` 1.0.1+, Rust 1.88+ and Node.js 20+. From a checkout of this
repository, build the frontend first so the extension embeds the web UI, then
install the crate from its root:

```sh
(cd frontend && npm ci && npm run build)
RUSTFLAGS="-C strip=none" rpi install --path . --force
```

On macOS the explicit `-C strip=none` matters: `rpi install` otherwise passes
its own symbol-stripping step, which can produce a misaligned `__LINKEDIT`
string pool (`dlopen: mis-aligned LINKEDIT string pool`) for a cdylib this
large. The flag is harmless elsewhere. Skip the `npm` step only for a
server-only build that never serves the browser UI.

Then run `rpi --webserver` (or `--web`). Note that `rpi --webserver` and the
standalone `rpi-webui` binary are the same server.

## Install as an app (PWA)

`rpi-webui` ships a web app manifest, icons, and a minimal service worker, so it
can be installed as a standalone app from a supported browser.

- **Desktop Chrome/Edge**: open the workspace over HTTPS (or `http://127.0.0.1`),
  then click **Install app** in the sidebar or use the browser's install control
  in the address bar.
- **Android Chrome**: open the workspace over HTTPS, then choose **Install app**.
  HTTP on a LAN address is not a secure context and cannot be installed.
- **iOS Safari**: open the workspace over HTTPS, tap **Share → Add to Home
  Screen**. The page includes the standalone web-app meta tags and a 512px
  opaque `apple-touch-icon` so it opens without browser chrome.

The service worker only caches the app shell (`/`, manifest, icons) as an
offline fallback. Navigations stay network-first so a rebuilt frontend is picked
up immediately, and `/api/` requests are never cached. If the browser's install
prompt is unavailable or rejected, the sidebar entry shows manual instructions.

## Configuration

`rpi-webui` reads:

1. `$RPI_CODING_AGENT_DIR/webui.json` (default `~/.rpi/agent/webui.json`)
2. `<startup-project>/.rpi/webui.json`

CLI flags override the files. The schema matches `rpi-web`, with two defaults
changed:

```json
{
  "bind": "127.0.0.1",
  "port": 3030,
  "nativeCatalog": true,
  "registry": "~/.rpi-webui/sessions.json"
}
```

Set `"nativeCatalog": false` to fall back to registry-only listing.

### Choosing `sessionDir`

Keep `sessionDir` in the **rpi global config directory** (`~/.rpi/agent/settings.json`)
so the CLI and every Web client read and write the exact same transcripts:

```json
{
  "sessionDir": "/Users/<you>/.rpi/sessions"
}
```

When `sessionDir` is omitted from `webui.json`, `rpi-webui` already resolves it
from `settings.json` under `$RPI_CODING_AGENT_DIR` (default `~/.rpi/agent`).
If neither specifies a directory, it falls back to `<project>/.rpi/sessions`;
pointing it at a global directory avoids scattering session files per project.

## Dependency note

`Cargo.toml` currently points at the vendored copy inside this repository:

```toml
rpi-httpcore = { path = "crates/rpi-httpcore", version = "0.1.36" }
```

The published `rpi-httpcore` 0.1.36 on crates.io does not include the opt-in
`native_catalog` support yet. This vendored copy (plus its path dependencies
under `crates/`, such as `rpi-extcore`) carries that patch: discovering
native projects/sessions without mutating the registry, together with the
matching `nativeCatalog` / `--native-catalog` plumbing. Once the change is
merged and published upstream, this can switch to the crates.io release.

## Prompt suggestions

After a run settles, the web UI asks the backend for a next-prompt suggestion.
The backend runs a headless `rpi -p` child with a configurable model, and the
result appears as dim ghost text in an empty composer.

![Ghost next-prompt suggestion in the empty composer](docs/screenshots/ghost-suggestion.png)

The suggestion is only shown while the composer is empty. Press **Tab** (or
tap the **Use** / **采用** button, which is shown on mobile where the soft
keyboard has no Tab key) to accept it into the draft; the caret moves to the
end. Typing hides it until the composer is cleared again, which shows the same
suggestion once more. Existing drafts are never overwritten.

![Suggestion accepted into the composer after pressing Tab](docs/screenshots/ghost-suggestion-accepted.png)

Suggestion requests are triggered only for successful, non-aborted,
non-compacted settlements. Submitting, starting a new run, or switching
sessions clears the ghost state and discards any in-flight result.

### Configuration

Configuration uses `prompt-suggest.json` (agent home `$RPI_CODING_AGENT_DIR`
or `~/.rpi/agent`, then the project `.rpi/`) and `RPI_PROMPT_SUGGEST*`
environment variables:

```json
{
  "enabled": true,
  "contextMessages": 8,
  "language": "auto",
  "model": {
    "provider": "anthropic",
    "model": "claude-haiku-4-5",
    "thinking": "low",
    "timeoutSeconds": 30
  }
}
```

- `model` may also be a string shorthand: `"model": "provider/model"`.
- Without a configured model it uses the current session provider/model;
  custom providers/models from `models.json` are supported.
- Project config may set `enabled`, `contextMessages`, `language`, and model
  `provider`/`model`/`thinking`/`timeoutSeconds`; executable paths (`rpiBin`),
  `baseUrl`, and `extraArgs` are honored only from the agent home config or
  environment.
- Environment variables: `RPI_PROMPT_SUGGEST=1|0`,
  `RPI_PROMPT_SUGGEST_MODEL=provider/model`, `RPI_PROMPT_SUGGEST_THINKING`,
  `RPI_PROMPT_SUGGEST_BASE_URL`, `RPI_PROMPT_SUGGEST_TIMEOUT`,
  `RPI_PROMPT_SUGGEST_CONTEXT`, `RPI_PROMPT_SUGGEST_LANGUAGE`,
  `RPI_PROMPT_SUGGEST_RPI_BIN`, `RPI_PROMPT_SUGGEST_EXTRA_ARGS`.

## Remote access through a relay

`rpi --web` binds loopback by default. To reach it from anywhere without a
port forward, a VPN or a public address, point it at the relay Worker in
[`relay/`](relay/README.md):

```sh
cd relay && npm install && npx wrangler deploy   # https://rpi-webui-relay.<you>.workers.dev
cd .. && rpi --web --relay=rpi-webui-relay.<you>.workers.dev
```

The banner prints a link such as
`https://rpi-webui-relay.<you>.workers.dev/?k=4f2c…`. Open it once: the Worker
stores the key as an HttpOnly cookie and redirects to `/`, so the workspace
runs at the relay's root path and every later request is ordinary. HTTP, SSE
and WebSockets all ride the one outbound socket the desktop keeps open, and a
dropped connection reconnects on its own.

The key is minted once and kept in `~/.rpi-webui/relay-token` (mode `0600`). It
is the password for this desktop — delete it to revoke every link, or pin one with
`--relay-token` / `RPI_WEB_RELAY_TOKEN`. `{"relay": "host"}` in `webui.json`
and `RPI_WEB_RELAY` work too. See [`relay/README.md`](relay/README.md) for the
wire protocol, limits and what the relay can see.

## Verification

- `rpi-extcore`: 571 unit tests pass, including a new test proving unregistered
  CLI sessions are listed and readable without creating a registry file, while
  default mode remains registry-only.
- `rpi-web`: 36 unit tests pass (no regression).
- `rpi-webui`: 50 unit tests pass (including relay integration tests);
  frontend `tsc --noEmit` and `vite build` pass.- Live check on macOS (`rpi 1.0.1`): 20 native projects and 104 CLI sessions
  listed from `~/.rpi/sessions` with no `~/.rpi-webui/` directory created.

## License

MIT — see [LICENSE](LICENSE).
