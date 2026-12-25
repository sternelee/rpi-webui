# rpi-webui

[English](README.md) · [更新日志](CHANGELOG.md)

从 `rpi-web` 分叉出的独立 Web 工作区，核心变化只有一个：**直接以原生 CLI 会话目录为事实来源。**

启动后，左侧会自动列出所有包含 CLI 会话的项目，点开即可看到该目录下的全部历史对话——无需手动"添加项目"，无需手动导入，也不依赖 `~/.rpi-web/sessions.json`。本仓库不包含 Android 客户端。

## 与 rpi-web 的区别

| | `rpi-web` | `rpi-webui` |
| --- | --- | --- |
| 会话列表 | 只显示 `~/.rpi-web/sessions.json` 登记过的会话 | 直接扫描 `~/.rpi/sessions`（或配置的 `sessionDir`） |
| 项目列表 | 手动添加，或在 `projectsRoot` 下新建 | 根据原生会话头里的 `cwd` 自动发现 |
| 打开 CLI 会话 | 需要先导入 | 直接点击，走已有的 saved-session 准入流程恢复 |
| 附加状态 | 注册表保存标题、置顶、归档、标签 | 可选的 `~/.rpi-webui/sessions.json` 只存你操作过的偏好；不创建也能列出全部会话 |
| 附带内容 | Android 客户端、`rpi-web` 品牌 | 仅 Web + 插件 |

原有 `rpi-web` 的默认行为完全不变：新增的 `native_catalog` 开关默认关闭，只有 `rpi-webui` 默认开启。

## 环境要求

- `rpi` 1.0.1 或兼容版本（已用 `rpi-plugin-sdk =0.31.0` 验证）。
- Rust 1.88+、Node.js 20+。
- 使用仓库内 `crates/` 下 vendored 的 `rpi-httpcore` / `rpi-extcore`（见下方"依赖说明"），无需外部 monorepo checkout。

## 构建与启动

```sh
cd frontend
npm ci
npm run build
cd ..

cargo build --release --locked
./target/release/rpi-webui --port 3031
```

浏览器打开 `http://127.0.0.1:3031`。默认只监听本地回环地址且不设置密码，配置方式与 `rpi-web` 一致。

也可以作为 rpi 插件安装。需要 `rpi` 1.0.1+、Rust 1.88+ 与 Node.js 20+。
在仓库检出目录中先构建前端，让扩展内嵌 Web UI，再从根目录安装：

```sh
(cd frontend && npm ci && npm run build)
RUSTFLAGS="-C strip=none" rpi install --path . --force
```

macOS 上显式指定 `-C strip=none` 很关键：否则 `rpi install` 自带的 strip 会破坏
这个较大动态库的对齐（`dlopen: mis-aligned LINKEDIT string pool`）；其他平台加上
也无害。只跑服务端、不提供浏览器界面时可跳过 `npm` 一步。

随后运行 `rpi --webserver`（或 `--web`）。

## 安装为桌面/手机应用（PWA）

`rpi-webui` 自带 Web App Manifest、图标和最小化的 Service Worker，可从支持的浏览器安装为独立应用。

- **桌面 Chrome/Edge**：通过 HTTPS（或 `http://127.0.0.1`）打开工作区，点击侧栏的**安装到桌面**或地址栏的安装按钮。
- **Android Chrome**：通过 HTTPS 打开工作区后选择**安装应用**；局域网 HTTP 地址不是安全上下文，无法安装。
- **iOS Safari**：通过 HTTPS 打开后点击**分享 → 添加到主屏幕**；页面包含独立模式 meta 标签和不透明的 512px `apple-touch-icon`，打开时不会显示浏览器工具栏。

Service Worker 只缓存应用壳（`/`、manifest、图标）作为离线兜底；页面导航保持网络优先，重建后的前端会立即生效，`/api/` 请求从不缓存。浏览器安装提示不可用或被拒绝时，侧栏入口会显示手动安装说明。

## 配置

依次读取 `$RPI_CODING_AGENT_DIR/webui.json`（默认 `~/.rpi/agent/webui.json`）和 `<启动项目>/.rpi/webui.json`，命令行参数覆盖配置文件。字段与 `rpi-web` 相同，仅默认值不同：

```json
{
  "bind": "127.0.0.1",
  "port": 3030,
  "nativeCatalog": true,
  "registry": "~/.rpi-webui/sessions.json"
}
```

设为 `"nativeCatalog": false` 可退回仅读注册表的模式。

### 关于 `sessionDir`

建议把会话目录统一配置在 **rpi 全局配置目录**（`~/.rpi/agent/settings.json`）中，确保 CLI 和所有 Web 客户端读写同一批会话文件：

```json
{
  "sessionDir": "/Users/<你>/.rpi/sessions"
}
```

如果 `webui.json` 里没写 `sessionDir`，`rpi-webui` 会自动读取 `$RPI_CODING_AGENT_DIR`（默认 `~/.rpi/agent`）下 `settings.json` 里的配置。若两处都未指定，则回退到 `<项目目录>/.rpi/sessions`；配置为全局目录可以避免在各项目下散落会话文件。

## 依赖说明

`Cargo.toml` 当前通过相对路径引用本仓库内 vendored 的副本：

```toml
rpi-httpcore = { path = "crates/rpi-httpcore", version = "0.1.36" }
```

crates.io 上已发布的 `rpi-httpcore` 0.1.36 尚未包含 `native_catalog` 支持。`crates/` 下的这份副本（及其路径依赖如 `rpi-extcore`）携带了这部分补丁：不改动注册表即可发现并读取原生项目/会话，并接通了对应的 `nativeCatalog` / `--native-catalog` 配置。等上游合入并发布后，即可切换回 crates.io 正式版本。

## 下一轮提示建议

一轮运行结束后，Web UI 会向后端请求下一轮提示建议。后端通过可配置模型运行无头
`rpi -p` 子进程，结果以灰字显示在空的输入框中。

![空输入框中的灰字下一轮提示建议](docs/screenshots/ghost-suggestion.png)

灰字建议只在输入框为空时显示。按 **Tab** 接受并填入草稿（光标移到末尾），或点击右侧的
**采用** 按钮（移动端软键盘没有 Tab 键时使用）；输入时会隐藏，清空输入框后同一条建议会
再次显示。已有草稿不会被覆盖。

![按 Tab 接受后的输入框](docs/screenshots/ghost-suggestion-accepted.png)

只有成功结束且未中止、非压缩的 settlement 才会触发建议请求；提交、开始新一轮运行或
切换会话都会清除灰字并丢弃进行中的结果。

### 配置

配置使用 `prompt-suggest.json`（依次为 `$RPI_CODING_AGENT_DIR` / `~/.rpi/agent`，
再到项目 `.rpi/`）和 `RPI_PROMPT_SUGGEST*` 环境变量：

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

- `model` 也可使用字符串简写：`"model": "provider/model"`。
- 未配置模型时使用当前会话的 provider/model；支持 `models.json` 中的自定义模型。
- 项目配置只能设置 `enabled`、`contextMessages`、`language` 以及模型的
  `provider`/`model`/`thinking`/`timeoutSeconds`；可执行路径 `rpiBin`、`baseUrl`
  与 `extraArgs` 仅接受 agent home 配置或环境变量。
- 环境变量：`RPI_PROMPT_SUGGEST=1|0`、`RPI_PROMPT_SUGGEST_MODEL=provider/model`、
  `RPI_PROMPT_SUGGEST_THINKING`、`RPI_PROMPT_SUGGEST_BASE_URL`、
  `RPI_PROMPT_SUGGEST_TIMEOUT`、`RPI_PROMPT_SUGGEST_CONTEXT`、
  `RPI_PROMPT_SUGGEST_LANGUAGE`、`RPI_PROMPT_SUGGEST_RPI_BIN`、
  `RPI_PROMPT_SUGGEST_EXTRA_ARGS`。

## 通过中继远程访问

`rpi --web` 默认只监听回环地址。要在任何地方访问，又不开放端口、不装 VPN、
不需要公网地址，就用 [`relay/`](relay/README.md) 里的 Cloudflare Worker 中继：

```sh
cd relay && npm install && npx wrangler deploy   # https://rpi-webui-relay.<你>.workers.dev
cd .. && rpi --web --relay=rpi-webui-relay.<你>.workers.dev
```

启动页会打印形如 `https://rpi-webui-relay.<你>.workers.dev/?k=4f2c…` 的链接。
打开一次即可：Worker 把访问密钥换成 HttpOnly Cookie 并跳转到 `/`，之后工作区
就在中继的根路径下运行，所有请求与本地完全一致。HTTP、SSE 和 WebSocket 都走
桌面端主动建立的那一条连接，断线会自动重连。

访问密钥只生成一次，保存在 `~/.rpi-webui/relay-token`（权限 `0600`）。它等同
于这台机器的密码——删除该文件即可让所有旧链接失效，也可用 `--relay-token` /
`RPI_WEB_RELAY_TOKEN` 指定固定值。`webui.json` 里的 `{"relay": "host"}` 和
环境变量 `RPI_WEB_RELAY` 同样有效。协议、限额以及中继能看到什么，见
[`relay/README.md`](relay/README.md)。

## 验证情况

- `rpi-extcore`：571 个单测通过（含新增测试：不生成注册表文件即可列出并读取 CLI 会话，默认模式仍只读注册表）。
- `rpi-web`：36 个单测通过，无回归。
- `rpi-webui`：50 个单测通过（含 relay 集成测试）；前端 `tsc --noEmit` 与 `vite build` 通过。
- macOS 真机（`rpi 1.0.1`）：从 `~/.rpi/sessions` 直接列出 20 个项目、104 个 CLI 会话，全程未创建 `~/.rpi-webui/` 目录。

## 许可证

MIT，见 [LICENSE](LICENSE)。
