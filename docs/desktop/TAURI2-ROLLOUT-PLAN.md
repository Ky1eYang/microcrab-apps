# MicroCrab Desktop（Tauri 2）推行方案

- 日期：2027-01-02（UTC+8）
- 基线仓库：`Ky1eYang/microcrab-apps` `origin/main`（`7d5b33a` / `microcrab-web 0.7.34`）
- 开发分支：`feat/desktop-tauri2`（桌面端初始版本 `0.1.0`，后续每次更新/修复递增 patch 版本号）
- 设计依据：用户已拍板的 v3 设计定稿（`FINAL-DESIGN.md`、`RESEARCH-v3.md`、`mockups/v3/` 13 张效果图及 `theme-microcrab-desktop.css`）

---

## 1. 总体架构

首版采用 **Tauri 2 + 现有 `microcrab-web`（React / TypeScript）** 架构，长期演进至 CPUI。核心原则：**前端通过可替换传输层（Replaceable Transport Layer）解耦网络与宿主环境，所有敏感凭据（Bearer Token、Vault Seed）、多服务器 HTTP/WS 连接、OAuth2 回环监听与本机守护进程 stdio 桥接均收口在 Rust 侧**，WebView 脚本不直接接触令牌与私钥。

```mermaid
flowchart TB
    subgraph UI["Tauri 2 WebView (microcrab-web React/TS)"]
        Layout["Desktop Shell & 3-Pane Layout<br/>(v3 Theme Tokens / 13 Mockups)"]
        AppState["Session / Task / Inspector State<br/>(Shared with Web)"]
        Transport["Replaceable Transport Layer<br/>(ClientTransport Interface)"]
        PluginFrame["PluginWebview iframe<br/>(sandbox=allow-scripts, No Tauri IPC)"]
        Layout --> AppState --> Transport
        AppState -. "postMessage (ABI v4)" .-> PluginFrame
    end

    subgraph Rust["Tauri 2 Rust Core (crates/surfaces/desktop)"]
        Cmd["Tauri Commands & Channels<br/>(transport_http / transport_ws_* / auth_* / daemon_*)"]
        AuthMgr["OAuth2 Loopback Listener<br/>(127.0.0.1:ephemeral + PKCE S256)"]
        Keychain["OS Keychain / Vault Seed Store<br/>(macOS Keychain / Win CredMan / Linux Secret Service)"]
        ServerPool["Multi-Server HTTP/WS Pool<br/>(reqwest + tokio-tungstenite, Bearer + Origin)"]
        DaemonMgr["Local Daemon Supervisor<br/>(NDJSON over stdio, stderr log ring)"]
        Cmd --> AuthMgr
        Cmd --> Keychain
        Cmd --> ServerPool
        Cmd --> DaemonMgr
    end

    Transport <-->|"Tauri invoke / Channel"| Cmd
    AuthMgr <-->|"System Browser"| IdP["OIDC / AuthPortal IdP"]
    ServerPool <-->|"HTTPS + WSS<br/>Authorization: Bearer<br/>Origin: server_origin"| RemoteServer["microcrab-server (Multi-Server)"]
    DaemonMgr <-->|"stdin/stdout NDJSON<br/>(Protocol Only; Logs -> stderr)"| LocalDaemon["Local microcrab-daemon"]
```

---

## 2. 仓库布局与组件划分

遵循 `microcrab-apps` 现有 `crates/surfaces/*` 惯例（与 `crates/surfaces/server`、`crates/surfaces/flutter-mobile` 并列）：

| 路径 | 职责 |
| --- | --- |
| `crates/surfaces/desktop/` | Tauri 2 Rust 宿主 crate（`microcrab-desktop`，初始版本 `0.1.0`）：窗口与配置（`tauri.conf.json`）、多服务器 HTTP/WS 传输客户端、OAuth2 回环登录、OS 凭据/Vault 种子存储、本机守护进程管理、系统通知。 |
| `microcrab-web/frontend/src/client/transport.ts` | 可替换传输层抽象（`ClientTransport`、`WebSocketHandle`、默认 Web 实现 + Desktop Tauri 桥接实现）。 |
| `microcrab-web/frontend/src/styles/theme-microcrab-desktop.css` | 源自 v3 定稿的桌面端设计令牌（`data-style="microcrab-desktop"`，灰阶强调色 `#33363D` / `#D4D8DF`，次要文字 `#464C57` / `#AEB4BF`）。 |
| `crates/surfaces/server/src/auth/` | 服务端新增桌面端 OAuth2 令牌交换端点（`GET /api/auth/desktop/login`、`POST /api/auth/desktop/exchange`）以及 `Authorization: Bearer` 认证支持。 |

Workspace 集成：`crates/surfaces/desktop` 纳入根 `Cargo.toml` workspace members 或保持独立编译边界（避免无 GTK/WebKit 环境的纯 server CI 受影响；推荐在根 `Cargo.toml` `exclude` 中保留 desktop，由专用 desktop CI 与 `cargo build --manifest-path crates/surfaces/desktop/Cargo.toml` 构建，确保 server-only 环境零额外系统依赖，最小化熵增）。

---

## 3. 可替换传输层（Replaceable Transport Layer）设计

### 3.1 收口范围

当前 `microcrab-web/frontend/src/` 中直接调用 `fetch()` 与 `new WebSocket()` 的位置已全量盘点：
- **核心 REST**：`src/client/api.ts`（`api/health`、`api/auth/session`、`api/auth/logout`、通用 `http()`）、`src/client/setup.ts`、`src/client/instance.ts`、`src/client/api/user-resources.ts`
- **核心 WS**：`src/client/api.ts`（全局 WS）、`src/client/socket/session.ts`（会话 WS）、`src/client/api/host-transport.ts`、`src/client/host-outbound.ts`
- **插件与代理网络**：`src/client/http-transport.ts`、`src/client/wisp-http.ts`、`src/plugins/network.ts`、`src/client/plugin-assets.ts`

### 3.2 接口设计

```ts
export interface TransportFetchRequest {
  url: string;
  method?: string;
  headers?: Record<string, string>;
  body?: string | Uint8Array;
  signal?: AbortSignal;
  serverId?: string;        // 多服务器模式路由键；本机模式为 "local"
  credentials?: RequestCredentials;
  cache?: RequestCache;
  redirect?: RequestRedirect;
}

export interface TransportWebSocket {
  readonly readyState: number;
  onopen: ((ev: Event) => void) | null;
  onmessage: ((ev: MessageEvent) => void) | null;
  onerror: ((ev: Event) => void) | null;
  onclose: ((ev: CloseEvent) => void) | null;
  send(data: string | ArrayBuffer | Uint8Array): void;
  close(code?: number, reason?: string): void;
}

export interface ClientTransport {
  readonly kind: "web" | "tauri";
  fetch(url: string | URL, init?: RequestInit & { serverId?: string }): Promise<Response>;
  openWebSocket(url: string, protocols?: string | string[], serverId?: string): TransportWebSocket;
}
```

- **Web 实现（`WebClientTransport`）**：直接透传浏览器原生 `window.fetch` 与 `new WebSocket`，**零行为变化**，现有 `microcrab-web` 构建、lint、`check:arch` 及 Playwright 回归 100% 保持兼容。
- **Desktop 实现（`TauriClientTransport`）**：检测到 `window.__TAURI_INTERNALS__` 时自动激活：
  - HTTP 请求通过 `invoke("transport_http", ...)` 交由 Rust 侧发出，Rust 自动附加该 `serverId` 对应的 `Authorization: Bearer <token>`、`Origin: <server_origin>`、`X-MicroCrab-Vault-Key`，返回状态码、响应头与响应体（封装为标准 `Response`）。
  - WebSocket 通过 `invoke("transport_ws_open", { url, protocols, serverId, onEvent: Channel })` 建立，Rust 侧通过 `tauri::ipc::Channel` 推送 `open / message / error / close` 事件，`send`/`close` 通过对应 command 转发。
  - 本地静态资源（如 `/plugins/current.json`）仍走 WebView 本地 asset 加载，不绕远端服务器。

---

## 4. 服务端桌面端 OAuth2 令牌交换契约

### 4.1 协议流程（RFC 8252 Loopback + PKCE S256）

1. **桌面端发起登录**：
   - Rust 侧在 `127.0.0.1:0` 启动一次性回环 HTTP 监听（系统随机端口，默认 5 分钟超时，支持取消）。
   - 生成桌面端 `state`（32 字节随机 base64url）与 PKCE `code_verifier`（43~128 字符）/ `code_challenge = BASE64URL(SHA256(code_verifier))`。
   - 调用系统默认浏览器打开：
     `GET {server_origin}/api/auth/desktop/login?redirect_uri=http://127.0.0.1:<port>/callback&code_challenge=<S256>&code_challenge_method=S256&state=<desktop_state>[&login_hint=...]`
2. **服务端校验与重定向至 IdP**：
   - 严格校验 `redirect_uri`：仅允许 `http://127.0.0.1:<port>/...` 或 `http://[::1]:<port>/...`（端口 `> 0`，无 userinfo、无 fragment）。
   - 严格校验 `code_challenge_method == "S256"`、`code_challenge`（43..=128 合法 base64url）与 `state`（1..=512）。
   - 复用现有 OIDC/dev-oidc 授权流程重定向到 IdP，在 `PendingLogin` 中记录 `desktop_flow: Some(DesktopPendingFlow { redirect_uri, code_challenge, state })`。
3. **IdP 回调 `GET /api/auth/callback`**：
   - 执行与浏览器登录完全一致的 `LOGIN_COOKIE` 绑定校验、RFC 9207 `iss` 校验、IdP code 换取与 ID Token 验签、组策略校验。
   - 若 `pending.desktop_flow` 存在：不签发浏览器 `SESSION_COOKIE`，而是在服务端签发一个 **60 秒有效、单次消费** 的随机 `desktop_code`，存入有界内存表 `desktop_codes`（绑定 `redirect_uri`、`code_challenge` 与已签发的 session JWT + `Principal` + 可选 `effective_role`），并 302 重定向到：
     `{desktop_redirect_uri}?code={desktop_code}&state={desktop_state}`
   - 若 IdP 返回错误，重定向到 `{desktop_redirect_uri}?error={reason}&state={desktop_state}`。
4. **桌面端换取 Bearer Token**：
   - 回环监听收到回调，校验 `state` 一致后返回本地“登录已完成，可关闭此标签页”静态 HTML 并立即关闭监听端口。
   - Rust 侧直接请求：
     ```http
     POST {server_origin}/api/auth/desktop/exchange
     Content-Type: application/json
     Origin: {server_origin}

     {
       "code": "<desktop_code>",
       "code_verifier": "<pkce_verifier>",
       "redirect_uri": "http://127.0.0.1:<port>/callback"
     }
     ```
   - 服务端在锁内原子移除并消费 `desktop_code`，校验未过期、`redirect_uri` 精确一致、`BASE64URL(SHA256(code_verifier)) == code_challenge`（常量时间比对），返回 `200 OK`（`Cache-Control: no-store`）：
     ```json
     {
       "access_token": "<revocable-session-jwt>",
       "token_type": "Bearer",
       "principal": { "owner": "...", "subject": "...", "display_name": "...", "expires_at": 253402300799 },
       "effective_role": { "role": "personal", "source": "unmapped" }
     }
     ```
5. **全链路 Bearer 认证**：
   - `Auth::authenticate_principal_and_role` 优先解析 `Authorization: Bearer <token>`（若存在但格式非法直接返回 `401`，不回退 Cookie），缺省时回退现有 `microcrab_session` Cookie。
   - `GET /api/auth/session` 支持 Bearer 认证（Bearer 请求不再因缺少 Cookie 报错，也不写回 `Set-Cookie`）。
   - `POST /api/auth/logout` 支持 Bearer 认证并服务端吊销对应 grant（`jti`），使已有 WS/HTTP 立即失效。
   - **安全不变量**：不削弱浏览器端的 CSRF/Cookie/Origin 防护；`desktop_code` 只能消费一次且受 PKCE S256 保护，防本机其他进程截获重放。

---

## 5. 本机守护进程（Local Daemon）stdio 线缆格式与生命周期

### 5.1 线缆格式（Wire Framing Spec）

按用户决定，本机守护进程 **完全复用服务端协议（REST + Global WS + Per-Session WS），只将传输载体换为 stdio**，且 **`stdout` 仅承载协议帧，所有日志严格输出至 `stderr`**。

采用 **NDJSON（Newline-Delimited JSON，UTF-8 单行 JSON + `\n`）** 作为多路复用信封：
- 单帧上限：`16 MiB`（与现有 `MAX_FRAME` 对齐）；超限立即关闭流并报错。
- 二进制内容（如文件上传/引用附件）使用 standard base64 编码置于 `body_b64` / `data_b64`。

| 方向 | 帧 `type` | 关键字段 | 说明 |
| --- | --- | --- | --- |
| Daemon → Desktop | `daemon.ready` | `protocol_version: 1`, `daemon_version`, `capabilities` | 守护进程就绪握手 |
| Desktop ↔ Daemon | `daemon.ping` / `daemon.pong` | `seq` | 心跳保活（15s 间隔，3 次无响应判死） |
| Desktop → Daemon | `daemon.shutdown` | `reason` | 优雅关闭指令 |
| Desktop → Daemon | `http.request` | `req_id`, `method`, `path`, `headers`, `body_b64?` | 映射服务端 REST 路由 |
| Daemon → Desktop | `http.response` | `req_id`, `status`, `headers`, `body_b64` | 对应 REST 响应 |
| Desktop → Daemon | `ws.open` | `stream_id`, `path`, `headers` | 映射 `/api/v1/ws` 或 `/api/v1/sessions/{id}/ws` |
| Daemon → Desktop | `ws.opened` | `stream_id` | WS 建连确认 |
| Desktop ↔ Daemon | `ws.frame` | `stream_id`, `kind: "text"\|"binary"`, `data` | 透传原服务端 WS 帧 |
| Desktop ↔ Daemon | `ws.close` | `stream_id`, `code`, `reason` | 关闭虚拟 WS 流 |

### 5.2 守护进程生命周期

- **默认工作方式**：首次启动默认本机守护进程模式，无需 OAuth2 登录。
- **启动**：桌面端查找随包安装的 `microcrab-server`（`--stdio-daemon` 模式）或用户自定义路径，以 `stdin=piped, stdout=piped, stderr=piped` 启动，等待 `daemon.ready`（超时 10s）。
- **日志**：Rust 侧后台任务持续读取 `stderr` 写入有界环形缓冲（最近 2000 行 / 1 MiB），供设置页“查看日志”展示，严禁污染 `stdout`。
- **停止与切换**：用户切换至服务器模式或退出桌面端时，先检查运行中任务（按 v3 规则弹窗确认），发送 `daemon.shutdown` 等待 3s；未退出则发送 `SIGTERM`（Windows `TerminateProcess`），再等 2s 强杀。
- **崩溃恢复**：意外退出时记录退出码与末尾 stderr，将状态置为“启动失败或守护进程意外退出”，向前端广播状态变更，提供“重试 / 查看日志 / 检查可执行文件”，不静默无限重启。

---

## 6. Vault 密钥种子与凭据存储

- **存储介质**：使用 OS 原生凭据库（Rust `keyring` / 平台原生 API：macOS Keychain、Windows Credential Manager、Linux Secret Service `org.freedesktop.secrets`），**不依赖 WebView IndexedDB**，避免 WebView 缓存清理导致密钥永久丢失。
- **条目命名空间**：
  - Bearer Token：`service = "site.zhihou.microcrab.desktop"`, `account = "bearer:{server_id}"`
  - Vault Seed（32 字节 CSPRNG）：`account = "vault-seed:{server_id}:{owner}"`（本机模式为 `"vault-seed:local"`）
- **Linux 无 Secret Service 处理（安全硬约束）**：
  - 探测不到可用 Secret Service 时，**严禁静默降级为明文落盘**。
  - 返回结构化错误 `keychain_unavailable`，前端弹出明确提示：建议安装/解锁 `gnome-keyring` / `kwallet`，或由用户显式选择“仅本次会话在内存中保存（退出即销毁）”。
- **请求注入**：Rust 传输层在向服务器发送 REST 请求时自动注入 `X-MicroCrab-Vault-Key`，WS 建连/重连后由客户端状态层触发 `vault.unlock`。

---

## 7. 插件隔离、IPC 与 CSP 边界

- **零 Tauri IPC 暴露**：
  - Tauri 2 Capabilities 严格绑定到 `main` 窗口的主 origin（`tauri://localhost` / `http://tauri.localhost`）。
  - 插件 `PluginWebview` 继续运行在 `<iframe sandbox="allow-scripts">`（不授予 `allow-same-origin`），处于 opaque origin，无法访问 `window.parent` 或 `window.__TAURI_INTERNALS__`。
  - 插件网络代理（`src/plugins/network.ts`）由主窗口经审批后通过 `ClientTransport` 转发，不把凭据或桌面管理指令暴露给插件。
- **CSP 与 `srcDoc` 原型验证**：
  - 盲审风险：Tauri 2 默认对打包 HTML 注入 CSP nonce，可能拦截 `PluginWebview` 动态构造的 `srcDoc` 内联脚本。
  - 策略：在打包构建中实测 ABI v4 插件渲染；配置精确 CSP（主文档禁用 `unsafe-eval`，对插件沙箱 iframe 采用隔离的 `blob:` 或显式安全策略），并执行用户确认的降级规则——**若原型验证失败，仅停用检查器“插件”标签并展示不可用说明，绝不放宽插件隔离换取可用**。

---

## 8. 认证、Origin、TLS 与安全约束

| 约束项 | 实施方案 |
| --- | --- |
| **WS `check_origin` 拒绝缺失 Origin** | Rust 侧 `tokio-tungstenite` 建连与 `reqwest` 变更请求均显式设置 `Origin: <server_origin>`（与该服务器自身 origin 一致），无需把 `tauri.localhost` 加入远端白名单。 |
| **Windows Origin 差异** | Tauri 2 在 Windows 上默认 `http://tauri.localhost`（或 `https://tauri.localhost`），macOS/Linux 为 `tauri://localhost`；前端代码不硬编码 origin，统一通过 `ClientTransport` 通信。 |
| **TLS 证书校验** | 默认使用 `rustls` + 系统根证书严格校验；支持按服务器配置自定义 CA PEM 或 SHA-256 证书指纹固定（与 Flutter 客户端一致），绝不默认跳过校验。 |
| **自定义 URI Scheme** | 首版不提供自定义 scheme 登录入口；若未来扩展，须采用 RFC 8252 反向域名格式（`site.zhihou.microcrab:/oauth/callback`）。 |

---

## 9. 打包、签名、自动更新与测试策略

- **打包产物**：
  - Linux：`deb`、`AppImage`（`cargo tauri build`，本机可构建验证）。
  - macOS：`dmg` / `app`（Universal 或 arm64/x64，需 Apple Developer ID 签名与 Notarization）。
  - Windows：NSIS `.exe` / `.msi`（WebView2 Evergreen，需代码签名证书）。
- **自动更新**：预留 `tauri-plugin-updater` + Ed25519 签名更新清单（JSON）；遵循每版递增 patch 版本号规则（`0.1.0` → `0.1.1`）。
- **测试矩阵**：
  1. **Server 单元测试**：`cargo test -p microcrab-server --lib auth::tests` 覆盖桌面端 `/api/auth/desktop/login`、`/api/auth/desktop/exchange`（PKCE 校验、单次消费、过期、redirect_uri 非回环拒绝）、Bearer 认证、`/api/auth/session`、`/api/auth/logout`。
  2. **Desktop Rust 测试**：`cargo test --manifest-path crates/surfaces/desktop/Cargo.toml` 覆盖 HTTP/WS 传输客户端、Origin 注入、loopback OAuth 回调解析、NDJSON 帧编解码。
  3. **Web 前端验证**：`npm run check && npm run lint && npm run check:arch && npm run build` 保证 Web 端零回归。
  4. **集成与视觉验证**：Desktop Rust 客户端直连真实 `dev-oidc` server 跑通登录→会话→流式→登出；UI 对照 `mockups/v3/` 13 张效果图做亮暗主题核对。

---

## 10. 分阶段实施路线

| 阶段 | 目标与交付物 | 验收标准 |
| --- | --- | --- |
| **P0：骨架与基础契约** | `crates/surfaces/desktop` Tauri 2 骨架（加载 `microcrab-web/frontend/dist`）；`ClientTransport` 抽象与 Web 零回归；v3 桌面端主题 CSS 令牌接入；服务端 `desktop/login` + `desktop/exchange` + Bearer 认证与单测。 | `cargo build` + `microcrab-web build` + server auth 单测全绿；桌面二进制可构建。 |
| **P1：服务器模式闭环** | Rust 多服务器 HTTP/WS 连接池（Bearer + Origin + Vault Header）；OAuth2 Loopback 登录 5 状态（06a–06e）；OS Keychain 凭据与 Vault Seed 管理；多服务器侧栏树与“设置 → 工作方式与账号”。 | 连真实 `dev-oidc` server 完成登录、会话收发、流式输出、登出与过期恢复。 |
| **P2：本机守护进程模式** | `microcrab-server` `--stdio-daemon` 本机守护进程与 stdin/stdout NDJSON 桥接（不启动本机回环 HTTP 服务）；Desktop 守护进程生命周期管理、stderr 日志查看、工作方式互斥切换（含运行中任务确认与失败回退）。 | 默认首次启动进入本机模式，完整跑通对话、工具调用、审批与模式切换。 |
| **P3：检查器、差异、任务总览与通知** | 三栏响应式桌面布局（两行/窄屏单行输入框、窗口状态记忆）；5 检查器标签与只读单栏/并排差异视图；任务总览与批量停止确认；前台应用内提示条 + 后台系统通知；插件 CSP 原型验证与降级保护；快捷键与无障碍。 | 对照 `mockups/v3/` 13 张效果图逐项核对通过。 |
| **P4：打包、签名与发布** | Linux（deb/AppImage）、macOS（dmg + notarization）、Windows（NSIS/msi）CI 流水线；自动更新签名与发布清单；性能与体积瘦身。 | 三端安装包可安装运行、签名有效、更新校验通过。 |

---

## 11. 风险与待用户确认事项

### 关键风险
1. **PluginWebview `srcDoc` 与 Tauri CSP nonce 冲突**：打包产物中需实测 ABI v4 插件；已明确失败时仅停用插件标签的兜底策略。
2. **Linux 桌面环境无 Secret Service（如极简 WM / Headless）**：严禁明文降级，需显式提示并由用户确认会话内存模式。
3. **本机守护进程二进制体积与启动延迟**：沿用仓库 `release-host`/`opt-level="s"` 精简编译配置，并通过 `daemon.ready` 异步握手避免阻塞窗口首屏渲染。

### 后续阶段（P4 前）需用户提供/拍板的外部事项
1. **代码签名与公证凭据**：macOS Apple Developer ID + App-Specific Password（Notarization）、Windows 代码签名证书（若需正式对外分发）。
2. **自动更新托管地址与公钥**：更新清单（`latest.json`）发布位置（如 GitHub Releases / 自有域名）及 Ed25519 公私钥管理方式。
3. **Linux 无 Keychain 时的降级体验（待最终确认 / pending final sign-off）**：当前采用临时默认行为：用户显式同意后仅在本次会话内存中保存凭据，退出即销毁；不静默写入明文文件。该默认行为仍待用户最终确认。

---

## 12. 实施进度（desktop 0.1.2，2027-01-02 UTC+8）

### 已完成：P0 与 P1
- **P0**：Tauri 2 桌面骨架、可替换 `ClientTransport`、v3 桌面主题，以及服务端桌面登录与 Bearer 认证。
- **认证复用**：`7d5b33a` 中的 `/token` 和 `/jwks` 仅属于模拟 IdP 测试服务；开发模式下另有 `/api/dev/oidc/token` 和 `/api/dev/oidc/jwks`。生产 `microcrab-server` 的会话 JWT 由现有 `Auth::issue_identity` / `Auth::issue_local` 使用 HS256 签发。桌面端复用这些签发、验证和吊销逻辑，没有新增并行签名机制，也不与原有路由冲突。
- **托管本地账号**：`authority_kind=local` 时，`GET /api/auth/desktop/login` 跳转到 `/login?desktop_state=...`；`/login` 页面提交 `POST /api/auth/local/login`，服务端校验浏览器绑定后生成一次性 `desktop_code`，通过回环地址返回桌面端，再由 `POST /api/auth/desktop/exchange` 使用 PKCE S256 换取 Bearer 令牌。该流程已有服务端单元测试；本次未另行启动托管本地账号实例进行实时端到端测试。
- **P1 界面**：桌面端侧栏列出本机和已保存服务器；“工作方式与账号”提供互斥模式、服务器管理及高级 Origin / 证书指纹设置；实现 06a–06e 五种登录状态和模式切换确认、失败重试或切回。首次启动默认为本机模式且不要求登录。桌面界面仅在 Tauri 环境启用，Web 行为保持不变。
- **凭据**：Bearer Token 与 Vault Seed 使用 Rust `keyring` 存入系统凭据库。Linux 无 Secret Service 时，用户明确同意后仅保存在会话内存中；此默认策略待最终确认。
- **实时端到端**：`crates/surfaces/desktop/examples/desktop_e2e.rs` 驱动 `TransportManager` 的 HTTP 和 WebSocket，对 `127.0.0.1:18580` 上的 `dev_oidc` 服务完成回环登录、PKCE 交换、Bearer 会话、创建会话、带正确 Origin 的 WS 对话流、Vault Header 解锁及登出吊销。Chat Only 已移除；当前项目外会话使用 `browser_sandbox`（Android 为 `android_sandbox`）。测试调用 WebView 使用的同一个 `BrowserHost.prototype.descriptor()` 生成描述信息和摘要，连接可用的 `browser_sandbox`。无头测试仅响应初始恢复请求，并完成一次无需工具的真实模型对话；正常桌面服务器模式仍由 WebView 中的浏览器宿主执行文件和进程操作。
- **运行端到端测试**：启动配置了 `auth.dev_oidc=true` 和 Agent 的 `microcrab-server`，然后在仓库根目录执行 `cargo run --manifest-path crates/surfaces/desktop/Cargo.toml --example desktop_e2e -- http://127.0.0.1:18580`（需要 Node.js）。
- **发布产物**：Linux x86_64 的 `microcrab-desktop_0.1.1_amd64.deb`、独立二进制及 SHA256 校验文件；GUI 在 Xvfb 下截图验证主窗口、设置页和登录界面。

### 已完成：P2 本机守护进程生命周期（desktop 0.1.2）
- 服务端新增 `microcrab-server --stdio-daemon --data-dir ... --work-dir ... [--config ...]`。HTTP 直接进入现有 Axum 路由，WebSocket 通过内存双工流接入同一路由，不监听 TCP。stdout 只输出 NDJSON 协议帧，日志写 stderr。守护进程使用仅由父进程管道信任的内部本地身份，认证端点使用回环地址。
- 桌面端 `DaemonSupervisor` 负责启动并等待 `daemon.ready`（10 秒）、每 15 秒心跳且连续 3 次无响应判定失败、stderr 环形日志（2000 行 / 1 MiB）、停止时依次发送 `daemon.shutdown`（等待 3 秒）、SIGTERM（等待 2 秒）和强制结束。意外退出会记录退出码和末尾 stderr，状态变为失败，不自动重启，界面提供重试、查看日志和检查可执行文件。
- 首次启动默认本机守护进程模式，不要求登录。有运行中任务时，切换工作方式、停止或重启守护进程、关闭窗口都需要确认。切换失败时停留在新方式，可重试或切回。
- 通知：窗口在前台时使用应用内提示条（查看、关闭）；窗口在后台时使用系统通知。通知只包含类别和会话标识。
- Linux 发布包把 `microcrab-server` 和 `agents/coding.wasm` 放入 `/usr/lib/microcrab-desktop/`。便携压缩包把二者放在桌面程序旁边。
- 验证：桌面单元测试 10 项、守护进程生命周期测试 6 项、真实 stdio 守护进程集成测试 2 项、服务端 stdio 单元测试 2 项均通过。打包后的 0.1.2 在 Xvfb 首次启动时拉起了随包安装的守护进程，侧栏和状态栏显示“运行中”。

### 已完成：P2 对话接入（desktop 0.1.3，2027-01-02 UTC+8）

桌面主窗口已接入共享的 Web 对话界面，本机守护进程模式下输入框可以就绪、创建会话并完成真实模型回复。

根因与修复：

- **登录页重载循环**：账号偏好接口只接受浏览器 Cookie。stdio 守护进程原先给每个请求注入 `Authorization: Bearer`，偏好请求返回 401，共享前端随后跳转 `/login`。在 Tauri 里这会整页重载，工作区准备被反复打断。现在守护进程改为附带 `microcrab_session` Cookie，不再发送 `Authorization`，Cookie 专用接口可以识别本机身份，服务端对普通 Bearer 的限制保持不变。桌面端的 `navigateLoginPage` 也不再执行 `location.replace`，避免认证失败时再次整页重载。
- **浏览器宿主资源哈希**：`app.security.csp` 非空时，`tauri-codegen` 会解析并重新序列化 `frontendDist` 里的每个 HTML，包括 `browser-host` 的 `realm.html`。重写后的字节与清单中的 SHA-256 不一致，默认插件安装失败，输入框停在“正在准备浏览器工作区”。现在 `app.security.csp` 为 `null`，由 `build-frontend.py` 只在 `dist/index.html` 写入同等的 `<meta http-equiv="Content-Security-Policy">`，不改写带哈希的 `realm.html`。
- **OPFS 不可用**：Linux WebKitGTK 在 `tauri://localhost` 下没有 `navigator.storage.getDirectory`。`opfs.mjs` 在缺少 OPFS 时改用 IndexedDB 的 `blobs` 存储，并在缺少 Web Locks 时使用进程内锁回退。
- **stdio 守护进程的嵌入宿主**：`--stdio-daemon` 曾通过 `application_with_host` 带上启动目录的本地文件系统宿主，会话因此按嵌入模式运行，浏览器沙箱执行器无法绑定。现在改为 `application()`，由浏览器宿主承担工作区。

验证：

- Xvfb 本机模式：输入框离开“正在准备浏览器工作区”，可以选择 `coding · plan` 和模型。新建会话后真实模型回复 `desktop-e2e-ok`。
- 工具调用：`wasmsh` 弹出权限审核，点击“允许本次”后调用结束，但 shell 宿主超时，没有返回 `echo` 输出。模型回复无法确认命令是否执行。工具在桌面 WebView 中的实际执行仍未通过。
- 测试：桌面单元测试 10 项、守护进程生命周期 6 项、服务端 stdio 集成测试 2 项、服务端 stdio 单元测试 2 项、打包测试 8 项通过。前端 `tsc -b` 通过；`biome lint` 仍有既有 warning。
- 发布包：`microcrab-desktop-0.1.3-linux-x86_64`、`microcrab-server-0.1.3-linux-x86_64`、`.deb` 和 `.tar.gz`。便携包在 Xvfb 首次启动时拉起随包的 stdio 守护进程，输入框就绪。

### 已完成：P2 shell 工具修复与 P3 MVP（desktop 0.1.4，2027-01-02 UTC+8）

- **wasmsh 修复**：桌面入口页的 CSP 会被 blob 执行沙箱继承，原先阻止了 `realm.html` 的内联引导脚本，导致批准 `wasmsh` 后初始化超时。现在入口 CSP 允许 `blob:` 脚本，并允许经过校验的 `realm.html` 引导脚本的精确 SHA-256。WebKitGTK 的不透明源 Worker 还会拒绝从嵌套 `blob:` URL 加载脚本；现在监督器把已校验的 `shell.mjs` 直接拼入经典 Worker 源码，保留原有沙箱隔离。Xvfb 下点击“允许本次”后，`echo approval-click-ok` 返回退出码 0 和 `approval-click-ok`，工具详情与模型回复均显示该输出（`12-tool-exec-ok.png`）。
- **TLS 证书指纹**：设置了 SHA-256 证书指纹的服务器，其 HTTP、WebSocket、连接测试和 OAuth 令牌交换都校验叶子证书指纹及 TLS 握手签名；指纹不匹配时拒绝连接。未设置指纹时沿用默认证书校验。
- **布局与窗口状态**：左侧导航、中间对话、右侧可收起检查器构成三栏布局，分栏可拖动，窄窗口下侧栏和检查器以覆盖层显示。窗口尺寸、位置、最大化状态以及分栏宽度和开关保存在 `window-state.json`，重启后恢复。桌面端右键菜单不提供“在新窗口中打开”。
- **检查器与任务总览**：检查器提供变更（只读差异，Alt+↑/↓ 切换）、轨迹、产物、子智能体和插件五个标签。插件总体验证失败，或全部插件验证失败时，仅停用插件标签并说明原因。任务总览可按状态筛选任务，批量停止前需要确认。
- **通知与快捷键**：真实会话事件接入通知；前台显示应用内提示条，后台发送系统通知，任务完成仅在后台通知。提供新建会话、搜索、任务总览（Mod+Shift+O）、侧栏、检查器（Mod+Alt+B）、检查器标签、设置等快捷键，Mod+/ 打开快捷键列表。
- **测试**：桌面 Rust 单元及 TLS 测试 14 项（其中 TLS 3 项）、守护进程生命周期 6 项、服务端 stdio 单元测试 2 项、服务端 stdio 集成测试 2 项、browser-host 71 项、前端传输 6 项、Python 打包 8 项，全部通过；前端 `tsc -b` 通过。
- **发布包**：`microcrab-desktop-0.1.4-linux-x86_64`、`microcrab-server-0.1.4-linux-x86_64`、`.deb` 和 `.tar.gz`。打包后的便携版在 Xvfb 下检查了三栏检查器、只读差异空状态、任务总览和快捷键弹窗（`13`–`16` 截图）；重启后恢复了检查器及其标签。

### desktop 0.1.5 修复（独立分支 `fix/desktop-p3-notifications-overview`）

- 本机模式只使用本机守护进程发送通知，避免与前端重复；服务器模式继续由前端发送通知。
- 审批或提问处理结束后移除对应通知，保留同一会话中其他未处理请求的通知。
- 应用内通知移至中间对话区上方，避免遮住检查器标签。
- 打开任务总览时保留对话界面；返回时若原会话丢失，重新打开原会话。显式选择其他会话或新建会话仍按用户操作执行。
- 0.1.5 已打包，并已在 Linux 桌面窗口中复验通知、审批及任务总览修复。

### desktop 0.1.6 插件视图修复（独立分支 `fix/desktop-plugin-webview`）

- 原桌面端主文档的 CSP 会被插件的 `srcDoc` 继承，导致插件内联脚本被拦截，插件无法完成握手。
- 桌面端改为加载独立的 `desktop-plugin-frame.html`，由该页面创建内层沙箱 `srcDoc`。两层均仅授予 `allow-scripts`，主文档 CSP 和插件自身的 CSP 保持不变；Web 端仍使用原有加载方式。
- 已在 Chrome 中使用实际组件验证桌面端 CSP 下的插件渲染、交互、状态更新、高度调整、隔离和导航检测，并回归验证 Web 端。TypeScript 检查通过。已临时构建 0.1.6 并在 Linux 桌面窗口中验证：展开的插件页面可以渲染和交互，但检查器内的插件标签仍为空白。未将 0.1.6 安装包加入交付目录。

### desktop 0.1.7 检查器插件修复（独立分支 `fix/desktop-plugin-inspector`）

- 桌面检查器之前直接复用 Web 右侧栏的显示状态；Web 右侧栏默认收起，因此即使桌面检查器已打开，会话中的插件标签也是空白。现在桌面检查器使用自身的显示状态，Web 端行为不变。
- TypeScript 检查和 8 项 Python 打包测试通过。已生成 Linux `.deb` 和便携包。
- 在 Linux Tauri 桌面窗口中，使用默认设置打开会话后，检查器可显示 Prompt Redactor 插件，并成功将输入中的示例邮箱替换为 `[REDACTED]`。切换检查器标签以及关闭后重新打开，插件仍能显示。
- 未打开会话时，检查器内的插件标签仍不显示该插件；可通过插件右上角的展开按钮使用。0.1.6 的展开页面已在桌面窗口中验证。
- 服务端代码自 0.1.5 以来未变，0.1.7 的服务端二进制与 0.1.5 相同。

### 尚未完成

- **P3 后续完善**：当前快捷键尚未覆盖设计文档中的全部操作（如跳转到下一个待处理会话、切换会话、最大化检查器、选择模型、上下文用量）；无障碍检查仍需补充。0.1.4 在 Xvfb 中发现的重复或残留通知、通知遮挡检查器标签、关闭任务总览后丢失原会话，已在 0.1.5 代码中修复并在 Linux 桌面窗口中复验。
- **P4**：Linux、macOS、Windows 的 CI 打包与代码签名、macOS 公证、Windows 与 macOS 实机验证、自动更新及性能优化。
