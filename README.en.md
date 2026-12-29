# DeepSeek Harness Rust

[简体中文](README.md) | [English](README.en.md)

DeepSeek Harness Rust is a Rust migration of the DeepSeek Harness Host. It serves the browser application through the production `dsh web` entry point while preserving session, tool, plugin, storage, and RPC compatibility boundaries.

> This project is a prerelease. Treat the capability table below and each GitHub Release note as the authoritative status. Documentation files under `docs/` are currently written in Chinese.

Current release line: [`0.1.3-alpha.38-r14`](https://github.com/qiu7824/deepseek-harness-rs/releases/tag/v0.1.3-alpha.38-r14); published, downloaded in full and independently audited. This revision includes Windows installed-startup fixes and retains deadline classification, preset-disposal ownership and controlled-clock regressions. See the [alpha.38 release notes](release/notes/v0.1.3-alpha.38.md). r14 comes from source `64a13e25`; check `--build-info` and the packaged build manifests to confirm identity.

See the [v0.1.7-rc.2 evaluation](docs/upstream-v0.1.7-rc.2-evaluation.zh.md) and [development plan](docs/plans/更新计划.md) for cross-version adaptation and remaining work; the [dsh-v0.2.1-alpha.1 source evaluation](docs/upstream-dsh-v0.2.1-alpha.1-evaluation.zh.md) records coverage, protocol differences and adaptation plans. The [reliability review](docs/hermes-agent-reliability-review-20260928.zh.md) records verification scope for file isolation, execution receipts, manually managed skill versions and message recovery; desktop verification scope is tracked in the [platform matrix](docs/desktop-platforms.zh.md) and [experience upgrade review](docs/desktop-fidelity/flutter-upgrade-2026-09-29.md).

## Documentation

| Document | Contents |
|---|---|
| [Installation guide](docs/installation.md) | Installers and portable packages per platform, startup, data root, JS assets, building from source, third-party plugins, troubleshooting |
| [Configuration](docs/configuration.md) | `DSH_HOME` layout, configuration sources and precedence, every section and field of `settings.json`, environment variables, profile patch layers |
| [Command line](docs/cli.md) | `dsh` global options, `web` / `headless` / `plugin` / `history` / `sandbox` subcommands, `dsh-launcher` flags, internal entry points, exit codes |
| [deepseek-harness-rs-js](https://github.com/aogg/deepseek-harness-rs-js) | Standalone Web frontend, bundled/runtime plugins, `runtime-js/`, bundle packaging and [JS source parameters](https://github.com/aogg/deepseek-harness-rs-js/blob/main/docs/js-source.md) |
| [Storage compatibility](docs/storage-compatibility.md) | Projection cache v3/v4/v5 compatibility and recovery |
| [Protocol matrix](docs/protocol-matrix.md) | Provider/API status and evidence |
| [Development plan](docs/plans/更新计划.md) | Cross-version adaptation and remaining work |

## Frontend and backend repositories

Since `0.1.3-alpha.38` the frontend and backend are split into two repositories:

- **deepseek-harness-rs (this repository)**: Rust Host, `dsh` CLI, `dsh-launcher`, the Flutter desktop client and the native sandbox. The primary installation, configuration and CLI documentation lives under `docs/` here.
- **[deepseek-harness-rs-js](https://github.com/aogg/deepseek-harness-rs-js)**: standalone Web frontend (`web/`), bundled/runtime plugins (`plugins/`), JS runtime kernels (`runtime-js/`) and the installer migration script (`installer/`). That repository's own documentation mostly references these guides and only adds its build/bundle specifics.

The Rust Host consumes JS assets only through the `JS_ROOT` directory convention (`web/dist/index.html`, `web/dist/plugins/manifest.json`, `plugins/<pkg>/`, `runtime-js/`), without changing `@deepseek-ai/*` package names or plugin ids. JS sources are resolved from CLI (`--js-dir` / `--js-url` / `--js-sha256`), environment (`DSH_JS_DIR` / `DSH_JS_URL` / `DSH_JS_SHA256`), `jsBundle` in `$DSH_HOME/settings.json`, or the executable-adjacent directory. See [installation guide §4](docs/installation.md#4-js-资产独立仓库-deepseek-harness-rs-js) and [configuration](docs/configuration.md#32-宿主启动配置手动编辑时最常用).

## Install and start

Official releases provide the **Web core (`core`)** package and the **Flutter desktop client**, sharing the Rust Host and HTTP/WebSocket protocol; every platform ships installers and portable packages, and the Flutter source lives in [`apps/desktop_flutter`](apps/desktop_flutter). Release packages already bundle the Rust Host, `config/agent-presets`, Node and ripgrep runtimes, and the Web frontend and bundled plugins from `deepseek-harness-rs-js`; users of official packages do not need to install the JS repository separately.

- Downloads: use **Assets** on the [Releases](https://github.com/qiu7824/deepseek-harness-rs/releases) page (current [v0.1.3-alpha.38-r14](https://github.com/qiu7824/deepseek-harness-rs/releases/tag/v0.1.3-alpha.38-r14)) for platform installers, portable packages and `SHA256SUMS-*.txt`.
- New Windows installations default to `D:\Program Files (x86)\DeepSeek Harness-rs\<variant>`; upgrades retain the previous directory. Run `dsh-launcher.exe` for the Web core package, or `dsh_desktop.exe` for the Flutter desktop package; closing the desktop window keeps the background Host and its tasks running.
- Linux confined shells and native terminals require `bubblewrap` (declared by the DEB). AppArmor notes for Ubuntu user-namespace restrictions, macOS install locations, building from source and troubleshooting are all in the [installation guide](docs/installation.md).

## Data and configuration

Default data root: `%LOCALAPPDATA%\DeepSeek Harness` on Windows and `~/.dsh` on Linux/macOS; override it with `DSH_HOME` or migrate it in Settings → Directories and runtime (verified copy first, redirect marker written on success, original data retained). The main configuration file is `$DSH_HOME/settings.json`, with sections such as `jsBundle`, `storage-paths`, `agent-default-model`, `permission`, `security`, `memory`, `subagent`, `llm-deepseek` and `llm-pi-ai`. Full fields, defaults, validation rules and environment variables are listed in the [configuration guide](docs/configuration.md).

## Command line

```bash
./deepseek-harness-rs web
./deepseek-harness-rs web --port 58080
./deepseek-harness-rs --profile headless "run the tests"
./deepseek-harness-rs plugin --profile web list
```

All `dsh` / `deepseek-harness-rs` subcommands and options, `dsh-launcher` flags, exit codes and internal entry points are documented in the [CLI guide](docs/cli.md).

## Recent changes (0.1.3-alpha.38)

- **Flutter desktop experience**: consistent light/dark themes, text scaling and semantic icons; command search, focus navigation and configurable shortcuts. Workspace drafts and history reading positions persist, and hidden previews release resources.
- **Desktop interaction fixes**: fix the window-close crash and save drafts before closing while the background Host and tasks continue. Settled replies show an artifact card with inline previews and file actions.
- **Managed Host startup**: the operating system assigns local ports, and clients verify the actual readiness address and process identity. Reuse records follow data-directory migrations, and background logs persist.
- **Model protocol compatibility**: compatible tool input schemas prevent Devin / Claude from rejecting root-level composition; local argument validation still uses the original tool rules.
- **Office and file management**: native `office_read` reads DOCX paragraphs/tables and XLSX cells; `office_write` produces real DOCX/XLSX files; overwrites and file management require manual approval.
- **Image generation and editing**: generated and edited images become session attachments for reuse; explicitly text-only models receive references and descriptions.
- **File isolation and execution**: isolate private directories, attachments and managed temporary files by session; native sandboxes support exact read roots and long Windows paths.
- **Simplified execution flow**: retire the project task board, task contracts, task acceptance APIs, completion gates and automatic acceptance continuation; goals, plans, background jobs and schedules continue independently.
- **Reminder permissions**: restrict discovery and direct invocation of optional `schedule_*` reminders in Minimal, blank and subagents; built-in persistent `scheduled_task_*` tools retain their contract.
- **UU display and manual handoff**: after binding a UU device in Settings → Plugins → Computer Use and remote devices, open the `Computer Use` workbench panel in a conversation to view the display and hand control back and forth (`uu_terminal` provides the remote command line).

Historical changes remain in the [alpha.36](release/notes/v0.1.3-alpha.36.md), [alpha.31](release/notes/v0.1.3-alpha.31.md) and [alpha.22](release/notes/v0.1.3-alpha.22.md) release notes. The Rust edition maintains its own bounded conversation history, targeted navigation, native launcher and themes; release numbers identify the Rust release line and do not claim complete Node feature or on-disk format parity. See [Rust conversation scrolling](docs/rust-conversation-scrolling.zh.md).

## Providers and protocols

Configure an API key or connect an account in Settings → Models. Credentials remain on the local device, with token renewal and sign-out support. Each model has a visibility switch, and reasoning levels prefer provider-supplied metadata.

| Protocol/API | Status |
|---|---|
| DeepSeek/OpenAI-compatible Chat Completions | Connected to the production Rust adapter |
| OpenAI Responses | Explicit `api: openai-responses` route implemented; tool, reasoning, image, usage, and SSE fixtures pass; real-provider verification requires user configuration |
| Azure OpenAI Responses | Production provider closure incomplete |
| OpenAI Codex Responses | Device authorization, token renewal, and Responses routing; users complete account authorization in Settings |
| Anthropic Messages | Native text, tool, image, thinking, and usage conversion using API keys; Claude subscriptions use the official Claude Code subagent |
| Bedrock Converse Stream | Not implemented |

Account quotas and per-request cache tokens are separate statistics. Cache-hit rates use only explicitly reported values. See [`docs/protocol-matrix.md`](docs/protocol-matrix.md) for evidence and scope; a type name or crate alone is not proof of production support.

## Skills, MCP, and memory

Settings → Skills and MCP manages skill files and MCP servers, including enable/disable, editing, and connection tests. Memory settings support searching, toggling, and maintaining lessons from known errors. See the [capabilities guide](docs/learning-and-capabilities.zh.md).

## Web plugins

Pure Web plugins need no Node, npm or pnpm: the Rust Host validates, discovers, registers and statically serves prebuilt `client.js`. `package.json` must declare `dsh.client.platform = "web"` and `exports["./client"]`, and GitHub sources must be pinned to a full 40-character commit SHA. Plugins run in the application origin with page-level JavaScript capabilities, so install only trusted, reviewed code. Web + Node Host plugins load only their Web portion; Node Host/native-only plugins do not run. Installation, upgrades, compatibility and trust boundaries are covered in [installation guide §6](docs/installation.md#6-安装第三方插件) and [CLI guide §5](docs/cli.md#5-插件管理-dsh-plugin).

Bundled plugins:

- `dsh-voice-input`: browser speech input.
- `dsh-context-jump`: an indexed conversation rail that loads bounded history around user-message targets.
- `dsh-better-sidebar`: resizable workbench panes, workspace files, terminals and web previews.
- `dsh-sidebar-workbench-suite`: Markdown/code/structured-data viewers, background jobs and the shared browser/desktop control panel.

## Capability status

| Capability | Status |
|---|---|
| Sessions, persistence, history paging | Strong `SessionSeq` / `SessionLogOffset` coordinates, explicit bounded reads, and v0 JSONL/Zstd `seedLength` compatibility are implemented |
| DeepSeek streaming, reasoning, tools, images, usage | Implemented; final Release still requires real-provider verification |
| Subagents | Continuable direct parent/child messaging uses `send_message({ agent_id, message })` in both directions; optional Codex/Claude Code providers are not installed by default |
| Web fetch | Rust-native `web_fetch` is implemented with public HTTP(S)-only, redirect/DNS/IP, timeout, size, and cancellation bounds |
| Model discovery | Saved Profile headers are resolved server-side without returning credentials to the browser; the model picker supports filtered search and visible-only selection |
| Workflows | Engine remains available; the PTC/code preset deliberately omits the generic `workflow` tool while retaining `run_code` and Ralph |
| Terminal | Persistent terminal lifecycle implemented; UU remote terminals additionally depend on target login, unlock, and terminal capability |
| UU desktop control | Isolated controller, dynamic client detection, live video, and input transport implemented; connection and lock-screen capture verified, application input pending unlocked-device validation |
| Screen annotations | Current screenshot, text, and normalized coordinates are saved in a durable user message; drafts are isolated by session |
| MCP | Production settings, stdio/HTTP connections, tool registration, enable/disable, and connection tests |
| LSP | Registry/tool libraries implemented; not composed into the production Host |
| ACP | Protocol entry exists; real prompt/cancel regression is not closed |

Sidebar support and its upstream compatibility limits are documented in [sidebar capabilities](docs/sidebar-capabilities.md); browser executors, model tools, and UU remote integration are described in [browser control](docs/browser-control-and-model-tools.zh.md).

## Build

Rust is pinned to 1.97.1; source builds also need `rg` (ripgrep), Node/npm and a separate `deepseek-harness-rs-js` checkout. Full steps are in [installation guide §5](docs/installation.md#5-源码构建与自定义安装).

```bash
cargo build --release -p dsh-host-cli --bin dsh -p dsh-launcher --bin dsh-launcher
```

Core gates:

```bash
cargo fmt --all -- --check
python tools/verify_product_surface.py
python -m unittest discover -s tools/tests -p "test_memory_*.py" -v
python tools/validate_memory_baseline.py --report docs/memory/production-baseline.jsonl --markdown docs/memory/production-baseline.md
cargo test -p dsh-llm-deepseek --all-targets
cargo test -p dsh-host --lib -- --test-threads=1
cargo test -p dsh-host-cli --lib -- --test-threads=1
```

## Security boundaries

- Remote plaintext HTTP is rejected by default; bounded loopback fixtures are the exception. `--host 0.0.0.0` has no transport authentication and belongs only on trusted networks with a firewall.
- Credentials are resolved through the credential service and are not stored in source, recordings, or Releases.
- Plugin package names, entry paths, symlinks, sizes, and traversal attempts fail closed.
- Windows tool execution uses the native sandbox backends and approval policy boundaries.
- Release archives contain runtime assets only, not source tests, sessions, caches, or credentials.

See `PLUGIN_SECURITY.md` for the Web plugin trust boundary.

## Known limitations

- The upstream v0.2.0-rc.1 Web client build and Remote contract inventory are complete, but replacing the current Web interface still requires further adaptation; see the [Web migration plan](docs/plans/web-upstream-v0.2.0-rebase.zh.md).
- One-click automatic updates, complete onboarding, and native input-method, screen-reader and cross-platform desktop verification have remaining work. See the [desktop platform matrix](docs/desktop-platforms.zh.md).
- The generic pi-ai provider catalog has not been fully ported.
- UU live verification covers connection and the Windows lock screen; application input and remote terminal commands still require validation after the target is unlocked.
- Multi-account authorization, switching, and recovery pass fixture tests; complete switching between two real accounts remains unverified.
- LSP remains a library-level implementation without production Host composition.
- ACP real prompt/cancel and Python SDK real-turn regressions remain open.
- Conversation navigation uses the user-message index and targeted history pages; full conversation data stays on the Host.
- Linux and macOS are considered published only after every GitHub Actions matrix asset succeeds.

## License

MIT. See [`LICENSE`](LICENSE) and [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md).