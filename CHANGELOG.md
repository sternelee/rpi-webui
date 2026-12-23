# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.2.0] - 2026-12-23

### Added

- Remote access through a self-hosted Cloudflare Worker relay: `rpi --web
  --relay=<host>` dials out and keeps a WebSocket open, so the workspace is
  reachable from anywhere with no port forward, VPN or public address. HTTP,
  SSE and WebSockets are bridged; the relay (in `relay/`) keys each desktop by
  `sha256(token)`, stores nothing and runs on the Workers Free plan.

## [0.1.0] - 2026-12-15

### Added

- Slash-palette support for extension commands (`get_commands` /
  `execute_command` passthrough) and native skills (`GET /sessions/{id}/skills`
  plus `/skill:<name>` prompt invocation).

- Initial standalone fork of `rpi-web` without the Android client.
- Native catalog mode enabled by default (`nativeCatalog: true`): projects and
  unregistered CLI sessions are discovered directly from the native session
  root (`sessionDir` in `settings.json`, `--session-dir`, or the default).
- Separate global/project configuration files (`webui.json`) and supplemental
  preference registry (`~/.rpi-webui/sessions.json`) so `rpi-webui` and
  `rpi-web` can run side by side without sharing or overwriting registry state.
