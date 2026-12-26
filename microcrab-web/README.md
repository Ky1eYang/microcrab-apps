# microcrab-web

Browser interface, WebAssembly client-plugin runtime and WIT
([`crates/client/plugins/wit`](crates/client/plugins/wit)), and browser sandbox
Host resource staging for [`microcrab-apps`](../README.md).

The React/TypeScript frontend lives in `frontend/` and supports native Host
Projects, projectless Browser Sandbox workspaces, rich streaming Markdown
(Mermaid, KaTeX, ECharts, sanitized SVG), workspace file citations, Personal
Content Library management, and governed client plugins.

## Quick Start

Install Node.js (`>= 22.12`) and npm, then run from `microcrab-web/`:

```sh
npm run setup
npm run dev
```

- `npm run dev` serves the UI at `http://127.0.0.1:8080` and proxies `/api`
  (including WebSockets) to `http://127.0.0.1:4096`. Set `MICROCRAB_API_TARGET`
  in `frontend/.env.local` to target another running `microcrab-server`.
- `npm run build` type-checks the project and emits production static assets to
  `frontend/dist/` (served by `microcrab-server` via `public/` or `frontend_dir`).

## Plugins and browser Host resources

Standard UI builds do not compile WebAssembly plugins or bundle third-party
sandbox runtimes automatically. Stage needed resources under `frontend/public/`
before running a production `npm run build` so they are served from the same
origin with verified SHA-256 manifests:

- **Client plugins (`/plugins/`)**: Install maintained Zig client plugins from
  [`microcrab-frontend-plugins`](https://github.com/Ky1eYang/microcrab-frontend-plugins)
  into `frontend/public/plugins/` (or run `npm run plugins:build` for local Rust
  plugin fixtures).
- **Browser Sandbox runtime (`/browser-host/`)**: Validate and stage a prepared
  wasmsh / Pyodide asset distribution into `frontend/public/browser-host/`:

```sh
cargo xtask browser-host --assets-dir <prepared-pinned-assets-directory>
```

## Development and Documentation

Full workspace builds, UI design and security contracts, client-plugin tool
protocols, and Playwright acceptance matrices are maintained in the MicroCrab
superproject root (`docs/`).

## License

[MIT](LICENSE). Third-party dependencies and staged runtime assets retain their
respective licenses.
