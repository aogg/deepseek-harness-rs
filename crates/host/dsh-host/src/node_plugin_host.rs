//! Out-of-process Node/Cordis host for profile bundle plugins (the plugin's
//! Node "host half").
//!
//! Pure Web plugins run entirely in the browser and are discovered by
//! `client_plugins`. Bundle plugins such as `dsh-context` also patch the Cordis
//! profile and register tools, events and `/api/<plugin>/*` routes from a Node
//! host half. This module starts the JS plugin host shipped by
//! `deepseek-harness-rs-js` at `<JS_ROOT>/runtime-js/plugin-host/index.cjs`
//! (no dependency on the official `@deepseek-ai/dsh` package), talks to it over
//! stdio NDJSON (protocol v0), registers the tools it reports into the Rust
//! tool runtime and transparently proxies matched `/api/<plugin>/*` requests to
//! its loopback HTTP server (any method, headers and streamed responses).
//!
//! The host is invalidated on plugin/profile HMR changes and respawned on the
//! next request or boot.

use std::{
    collections::{BTreeMap, HashMap},
    io::{BufRead, BufReader, Read, Write as _},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, OnceLock,
        mpsc::{SyncSender, sync_channel},
    },
    time::Duration,
};

use dsh_llm::ContentBlock;
use dsh_tools::{ToolBodyError, ToolDefinition, ToolOutputDefinition, ToolRuntime};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::oneshot;

const PROTOCOL_VERSION: u64 = 0;
const HOST_START_TIMEOUT: Duration = Duration::from_secs(60);
const DEFAULT_TOOL_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

struct IpcClient {
    writer: Mutex<ChildStdin>,
    pending: Mutex<HashMap<String, oneshot::Sender<Result<Value, String>>>>,
    next_id: std::sync::atomic::AtomicU64,
}

impl IpcClient {
    fn new(writer: ChildStdin) -> Arc<Self> {
        Arc::new(Self {
            writer: Mutex::new(writer),
            pending: Mutex::new(HashMap::new()),
            next_id: std::sync::atomic::AtomicU64::new(1),
        })
    }

    fn write_frame(&self, frame: &Value) -> Result<(), String> {
        let mut line = serde_json::to_string(frame).map_err(|error| error.to_string())?;
        line.push('\n');
        if line.len() > MAX_FRAME_BYTES {
            return Err("IPC frame exceeds 4 MiB limit".to_string());
        }
        let mut writer = self.writer.lock();
        writer
            .write_all(line.as_bytes())
            .and_then(|_| writer.flush())
            .map_err(|error| format!("写入 Node 插件宿主 stdin 失败：{error}"))
    }

    fn notify(&self, method: &str, params: Value) {
        let _ = self.write_frame(&json!({
            "type": "notification",
            "method": method,
            "params": params,
        }));
    }

    async fn request(
        self: &Arc<Self>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = format!(
            "r-{}",
            self.next_id.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let (sender, receiver) = oneshot::channel();
        self.pending.lock().insert(id.clone(), sender);
        let frame = json!({
            "type": "request",
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(error) = self.write_frame(&frame) {
            self.pending.lock().remove(&id);
            return Err(error);
        }
        match tokio::time::timeout(timeout, receiver).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err("Node 插件宿主已关闭，未返回响应".to_string()),
            Err(_) => {
                self.pending.lock().remove(&id);
                Err(format!(
                    "Node 插件宿主请求超时（{}ms）：{method}",
                    timeout.as_millis()
                ))
            }
        }
    }

    fn resolve_response(&self, id: &str, result: Result<Value, String>) {
        if let Some(sender) = self.pending.lock().remove(id) {
            let _ = sender.send(result);
        }
    }

    fn close(&self, message: &str) {
        let pending = std::mem::take(&mut *self.pending.lock());
        for (_, sender) in pending {
            let _ = sender.send(Err(message.to_string()));
        }
    }
}

struct HostShared {
    ipc: Arc<IpcClient>,
    data_root: PathBuf,
    profile: String,
    runtime: Option<tokio::runtime::Handle>,
    tool_disposers: Mutex<HashMap<String, cordis::Disposer>>,
    storage_lock: Mutex<()>,
}

impl HostShared {
    fn log(&self, message: &str) {
        let cache = self.data_root.join("cache");
        let _ = std::fs::create_dir_all(&cache);
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(cache.join("node-plugin-host.log"))
        {
            let _ = writeln!(file, "[dsh] {message}");
        }
    }

    fn storage_path(&self) -> PathBuf {
        self.data_root.join("cache").join("plugin-host-storage.json")
    }

    fn read_storage(&self) -> BTreeMap<String, Value> {
        std::fs::read(self.storage_path())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn write_storage(&self, storage: &BTreeMap<String, Value>) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(storage).map_err(|error| error.to_string())?;
        let path = self.storage_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let temporary = path.with_extension("json.tmp");
        std::fs::write(&temporary, bytes).map_err(|error| error.to_string())?;
        std::fs::rename(&temporary, &path).map_err(|error| error.to_string())
    }
}

struct Host {
    port: u16,
    token: String,
    client: reqwest::Client,
    child: Mutex<Child>,
    shared: Arc<HostShared>,
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.lock().kill();
        let _ = self.child.lock().wait();
        clear_graph(&self.shared.data_root, &self.shared.profile);
        let disposers: Vec<_> = self
            .shared
            .tool_disposers
            .lock()
            .drain()
            .map(|(_, disposer)| disposer)
            .collect();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            for disposer in disposers {
                handle.spawn(disposer());
            }
        }
        self.shared.ipc.close("Node 插件宿主已失效");
    }
}

#[derive(Default)]
struct HostConfig {
    js_roots: HashMap<PathBuf, PathBuf>,
    bridge: Option<BridgeContext>,
}

struct BridgeContext {
    ctx: cordis::Context,
    tools: Arc<ToolRuntime>,
}

fn config() -> &'static Mutex<HostConfig> {
    static CONFIG: OnceLock<Mutex<HostConfig>> = OnceLock::new();
    CONFIG.get_or_init(|| Mutex::new(HostConfig::default()))
}

fn hosts() -> &'static Mutex<HashMap<PathBuf, Arc<Host>>> {
    static HOSTS: OnceLock<Mutex<HashMap<PathBuf, Arc<Host>>>> = OnceLock::new();
    HOSTS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Serializes host startup so concurrent proxy/warmup requests cannot spawn
/// multiple Node processes for the same data root and then drop (and kill) the
/// earlier live host after overwriting the cache entry.
fn host_startup_lock() -> &'static Mutex<()> {
    static STARTUP: OnceLock<Mutex<()>> = OnceLock::new();
    STARTUP.get_or_init(|| Mutex::new(()))
}

fn host_key(data_root: &Path) -> PathBuf {
    data_root
        .canonicalize()
        .unwrap_or_else(|_| data_root.to_path_buf())
}

fn graphs() -> &'static Mutex<HashMap<String, Value>> {
    static GRAPHS: OnceLock<Mutex<HashMap<String, Value>>> = OnceLock::new();
    GRAPHS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn graph_key(data_root: &Path, profile: &str) -> String {
    format!("{}\0{profile}", host_key(data_root).display())
}

/// Latest `WebBootGraph` pushed by the Node plugin host for this data root and
/// profile (seeded from the `ready` frame, refreshed by `plugins.graph`
/// notifications). `None` once the host exits: without a graph no external
/// Web plugin is injected and the Rust shell keeps working.
pub fn latest_graph(data_root: &Path, profile: &str) -> Option<Value> {
    graphs().lock().get(&graph_key(data_root, profile)).cloned()
}

fn record_graph(data_root: &Path, profile: &str, graph: &Value) {
    if !graph.is_object() {
        return;
    }
    graphs()
        .lock()
        .insert(graph_key(data_root, profile), graph.clone());
    // Diagnostics snapshot for support bundles; the in-memory copy is authoritative.
    let cache = data_root.join("cache");
    let _ = std::fs::create_dir_all(&cache);
    let path = cache.join(format!("plugin-graph-{profile}.json"));
    if let Ok(bytes) = serde_json::to_vec_pretty(graph) {
        let temporary = path.with_extension("json.tmp");
        if std::fs::write(&temporary, bytes).is_ok() {
            let _ = std::fs::rename(&temporary, &path);
        }
    }
}

fn clear_graph(data_root: &Path, profile: &str) {
    graphs().lock().remove(&graph_key(data_root, profile));
}

/// Register the JS asset root and Rust tool runtime used by the Node plugin
/// host, then eagerly start the host when the profile has bundle plugins so
/// their tools are registered before the first user turn.
pub fn install(
    ctx: &cordis::Context,
    tools: &Arc<ToolRuntime>,
    data_root: &Path,
    profile: &str,
    js_root: &Path,
) -> Result<(), String> {
    let key = host_key(data_root);
    {
        let mut state = config().lock();
        state.js_roots.insert(key.clone(), js_root.to_path_buf());
        state.bridge = Some(BridgeContext {
            ctx: ctx.clone(),
            tools: tools.clone(),
        });
    }
    if !profile_has_plugins(&data_root.join("profiles").join(profile)) {
        return Ok(());
    }
    let host = ensure_host_sync(&key, data_root, profile)?;
    hosts().lock().insert(key, host);
    Ok(())
}

/// Register only the JS asset root (used by tests and non-HTTP hosts).
pub fn configure_js_root(data_root: &Path, js_root: &Path) {
    config()
        .lock()
        .js_roots
        .insert(host_key(data_root), js_root.to_path_buf());
}

fn resolve_js_root(data_root: &Path) -> Option<PathBuf> {
    let key = host_key(data_root);
    if let Some(root) = config().lock().js_roots.get(&key).cloned() {
        return Some(root);
    }
    for name in ["DSH_JS_ROOT", "DSH_JS_DIR"] {
        if let Ok(value) = std::env::var(name)
            && !value.trim().is_empty()
        {
            return Some(PathBuf::from(value));
        }
    }
    None
}

fn host_entry(js_root: &Path) -> PathBuf {
    js_root.join("runtime-js/plugin-host/index.cjs")
}

fn dev_plugin_dirs() -> Vec<PathBuf> {
    std::env::var_os("DSH_PLUGIN_DEV_PATHS")
        .map(|value| std::env::split_paths(&value).collect())
        .unwrap_or_default()
}

fn dev_bundle_dir(name: &str) -> Option<PathBuf> {
    for directory in dev_plugin_dirs() {
        let Ok(raw) = std::fs::read(directory.join("package.json")) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_slice::<Value>(&raw) else {
            continue;
        };
        if manifest.get("name").and_then(Value::as_str) == Some(name)
            && manifest.pointer("/dsh/bundle/patch").is_some()
        {
            return Some(directory);
        }
    }
    None
}

/// Any plugin type hosted by the Node plugin host: Node host halves
/// (`dsh.bundle.patch`) and pure Web client halves (`dsh.client.platform=web`).
fn manifest_declares_plugin(manifest: &Value) -> bool {
    manifest.pointer("/dsh/bundle/patch").is_some()
        || manifest.pointer("/dsh/client/platform").and_then(Value::as_str) == Some("web")
}

fn profile_has_plugins(profile_dir: &Path) -> bool {
    if !dev_plugin_dirs().is_empty() {
        for directory in dev_plugin_dirs() {
            let Ok(raw) = std::fs::read(directory.join("package.json")) else {
                continue;
            };
            let Ok(manifest) = serde_json::from_slice::<Value>(&raw) else {
                continue;
            };
            if manifest_declares_plugin(&manifest) {
                return true;
            }
        }
    }
    let Ok(raw) = std::fs::read(profile_dir.join("package.json")) else {
        return false;
    };
    let Ok(manifest) = serde_json::from_slice::<Value>(&raw) else {
        return false;
    };
    let Some(dependencies) = manifest.get("dependencies").and_then(Value::as_object) else {
        return false;
    };
    let node_modules = profile_dir.join("node_modules");
    for name in dependencies.keys() {
        let mut directory = node_modules.clone();
        for part in name.split('/') {
            directory.push(part);
        }
        let Ok(package) = std::fs::read(directory.join("package.json")) else {
            continue;
        };
        let Ok(package) = serde_json::from_slice::<Value>(&package) else {
            continue;
        };
        if manifest_declares_plugin(&package) {
            return true;
        }
    }
    false
}

fn log_tail(path: &Path) -> String {
    std::fs::read(path)
        .map(|bytes| {
            let text = String::from_utf8_lossy(&bytes);
            let trimmed = text.trim();
            let max = 2000;
            if trimmed.len() <= max {
                trimmed.to_string()
            } else {
                let mut start = trimmed.len() - max;
                while !trimmed.is_char_boundary(start) {
                    start += 1;
                }
                trimmed[start..].to_string()
            }
        })
        .unwrap_or_default()
}

fn append_log(path: &Path, message: &str) {
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{message}");
    }
}

fn node_version_ok(node: &str) -> Result<(), String> {
    let output = Command::new(node)
        .arg("--version")
        .output()
        .map_err(|error| format!("未找到可用的 Node.js 运行时（{node}）：{error}；请安装 Node.js 22+ 或设置 DSH_NODE_BIN"))?;
    if !output.status.success() {
        return Err(format!("Node.js 运行时不可用（{node} --version 失败）"));
    }
    let version = String::from_utf8_lossy(&output.stdout);
    let trimmed = version.trim().trim_start_matches('v');
    let major = trimmed
        .split('.')
        .next()
        .and_then(|part| part.parse::<u32>().ok())
        .unwrap_or(0);
    if major < 22 {
        return Err(format!(
            "Node.js 版本过低（v{trimmed}），插件宿主需要 Node.js 22+；请设置 DSH_NODE_BIN"
        ));
    }
    Ok(())
}

fn spawn_host_sync(data_root: &Path, profile: &str) -> Result<Host, String> {
    let js_root = resolve_js_root(data_root).ok_or_else(|| {
        "未配置 JS 资源目录（--js-dir/DSH_JS_DIR/DSH_JS_ROOT），无法启动 JS 插件宿主".to_string()
    })?;
    let entry = host_entry(&js_root);
    if !entry.is_file() {
        return Err(format!(
            "未找到 JS 插件宿主入口 {}；请确认 deepseek-harness-rs-js 已包含 runtime-js/plugin-host",
            entry.display()
        ));
    }
    let node = std::env::var("DSH_NODE_BIN")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "node".to_string());
    node_version_ok(&node)?;

    let cache = data_root.join("cache");
    let _ = std::fs::create_dir_all(&cache);
    let log_path = cache.join("node-plugin-host.log");
    append_log(
        &log_path,
        &format!("[node-plugin-host] starting {entry:?} profile={profile}"),
    );
    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|error| format!("打开 Node 插件宿主日志失败：{error}"))?;
    let log_file_err = log_file
        .try_clone()
        .map_err(|error| format!("复制 Node 插件宿主日志句柄失败：{error}"))?;
    let mut command = Command::new(&node);
    command
        .arg(&entry)
        .env("DSH_HOME", data_root)
        .env("DSH_PROFILE", profile)
        .env("DSH_JS_ROOT", &js_root)
        .env("NO_COLOR", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(log_file_err));
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            command.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("启动 Node 插件宿主失败（{node}）：{error}"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Node 插件宿主没有 stdout".to_string())?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "Node 插件宿主没有 stdin".to_string())?;
    let ipc = IpcClient::new(stdin);
    let shared = Arc::new(HostShared {
        ipc: ipc.clone(),
        data_root: data_root.to_path_buf(),
        profile: profile.to_string(),
        runtime: tokio::runtime::Handle::try_current().ok(),
        tool_disposers: Mutex::new(HashMap::new()),
        storage_lock: Mutex::new(()),
    });
    let (ready_tx, ready_rx) = sync_channel::<Result<Value, String>>(1);
    let reader_shared = shared.clone();
    let reader_thread = std::thread::Builder::new()
        .name("dsh-node-plugin-host".into())
        .spawn(move || {
            read_host_frames(stdout, reader_shared, ready_tx);
        })
        .map_err(|error| format!("启动 Node 插件宿主读取线程失败：{error}"))?;
    match ready_rx.recv_timeout(HOST_START_TIMEOUT) {
        Ok(Ok(ready)) => {
            let port = ready
                .pointer("/http/port")
                .and_then(Value::as_u64)
                .and_then(|port| u16::try_from(port).ok())
                .ok_or_else(|| {
                    let _ = child.kill();
                    format!("Node 插件宿主握手缺少 http.port：{}", log_tail(&log_path))
                })?;
            let token = ready
                .pointer("/http/token")
                .and_then(Value::as_str)
                .filter(|token| !token.is_empty())
                .ok_or_else(|| {
                    let _ = child.kill();
                    format!("Node 插件宿主握手缺少 http.token：{}", log_tail(&log_path))
                })?
                .to_string();
            let version = ready
                .get("protocolVersion")
                .and_then(Value::as_u64)
                .unwrap_or_default();
            if version != PROTOCOL_VERSION {
                let _ = child.kill();
                return Err(format!(
                    "Node 插件宿主协议版本不兼容：宿主 v{version}，当前 dsh-rs 需要 v{PROTOCOL_VERSION}"
                ));
            }
            if let Some(graph) = ready.get("graph") {
                record_graph(data_root, profile, graph);
            }
            append_log(&log_path, &format!("[node-plugin-host] ready port={port}"));
            let client = reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|error| format!("创建 Node 插件宿主客户端失败：{error}"))?;
            // Keep the reader thread detached; it exits when stdout closes.
            drop(reader_thread);
            Ok(Host {
                port,
                token,
                client,
                child: Mutex::new(child),
                shared,
            })
        }
        Ok(Err(error)) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(format!("Node 插件宿主启动失败：{error}：{}", log_tail(&log_path)))
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(format!(
                "Node 插件宿主启动超时（{}s）：{}",
                HOST_START_TIMEOUT.as_secs(),
                log_tail(&log_path)
            ))
        }
    }
}

fn read_host_frames(
    stdout: impl Read,
    shared: Arc<HostShared>,
    ready_tx: SyncSender<Result<Value, String>>,
) {
    let mut ready_sent = false;
    let reader = BufReader::new(stdout);
    for line in reader.lines() {
        let line = match line {
            Ok(line) => line,
            Err(error) => {
                if !ready_sent {
                    let _ = ready_tx.send(Err(format!("读取 Node 插件宿主输出失败：{error}")));
                }
                shared.log(&format!("stdout read error: {error}"));
                break;
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let frame: Value = match serde_json::from_str(trimmed) {
            Ok(frame) => frame,
            Err(error) => {
                shared.log(&format!("non-json stdout line: {trimmed} ({error})"));
                continue;
            }
        };
        match frame.get("type").and_then(Value::as_str).unwrap_or("") {
            "ready" => {
                if !ready_sent {
                    ready_sent = true;
                    let _ = ready_tx.send(Ok(frame));
                }
            }
            "response" => {
                let id = frame.get("id").and_then(Value::as_str).unwrap_or("");
                let result = match frame.get("error") {
                    Some(error) if !error.is_null() => Err(error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("plugin host error")
                        .to_string()),
                    _ => Ok(frame.get("result").cloned().unwrap_or(Value::Null)),
                };
                shared.ipc.resolve_response(id, result);
            }
            "notification" => {
                let method = frame.get("method").and_then(Value::as_str).unwrap_or("");
                let params = frame.get("params").cloned().unwrap_or(Value::Null);
                handle_host_notification(&shared, method, params);
            }
            "request" => {
                let id = frame.get("id").cloned().unwrap_or(Value::Null);
                let method = frame
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let params = frame.get("params").cloned().unwrap_or(Value::Null);
                let shared = shared.clone();
                let ipc = shared.ipc.clone();
                let runtime = shared.runtime.clone();
                let respond = move |result: Result<Value, String>| {
                    let response = match result {
                        Ok(result) => json!({"type": "response", "id": id, "result": result}),
                        Err(message) => json!({
                            "type": "response",
                            "id": id,
                            "error": {"code": "plugin_error", "message": message}
                        }),
                    };
                    let _ = ipc.write_frame(&response);
                };
                if let Some(handle) = runtime {
                    let shared_async = shared.clone();
                    handle.spawn(async move {
                        let result = handle_host_request(&shared_async, &method, params).await;
                        respond(result);
                    });
                } else {
                    let result = futures::executor::block_on(handle_host_request(
                        &shared, &method, params,
                    ));
                    respond(result);
                }
            }
            other => shared.log(&format!("unknown host frame type: {other}")),
        }
    }
    shared.ipc.close("Node 插件宿主已退出");
    if !ready_sent {
        let _ = ready_tx.send(Err("Node 插件宿主提前退出".to_string()));
    }
}

fn handle_host_notification(shared: &Arc<HostShared>, method: &str, params: Value) {
    let schedule = |task: Box<dyn FnOnce() + Send>| {
        if let Some(handle) = shared.runtime.clone() {
            handle.spawn(async move { task() });
        } else {
            shared.log(&format!("no tokio runtime to handle host notification {method}"));
        }
    };
    match method {
        "plugins.graph" => {
            if let Some(graph) = params.get("graph") {
                record_graph(&shared.data_root, &shared.profile, graph);
            }
        }
        "tools.register" => {
            let shared = shared.clone();
            schedule(Box::new(move || register_remote_tool(&shared, &params)));
        }
        "tools.unregister" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("").to_string();
            let shared = shared.clone();
            schedule(Box::new(move || {
                if let Some(disposer) = shared.tool_disposers.lock().remove(&name)
                    && let Some(handle) = shared.runtime.clone()
                {
                    handle.spawn(disposer());
                }
            }));
        }
        "events.publish" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("").to_string();
            let payload = params.get("payload").cloned().unwrap_or(Value::Null);
            let shared = shared.clone();
            schedule(Box::new(move || {
                let bridge = config().lock().bridge.as_ref().map(|bridge| bridge.ctx.clone());
                if let Some(ctx) = bridge {
                    let value: Arc<dyn std::any::Any + Send + Sync> = Arc::new(json!({
                        "name": name,
                        "payload": payload,
                    }));
                    ctx.emit("plugin/event", vec![value]);
                }
                let _ = &shared;
            }));
        }
        other => shared.log(&format!("unknown host notification: {other}")),
    }
}

fn register_remote_tool(shared: &Arc<HostShared>, params: &Value) {
    let Some(name) = params.get("name").and_then(Value::as_str).filter(|name| !name.is_empty())
    else {
        return;
    };
    let bridge = config().lock().bridge.as_ref().map(|bridge| BridgeContext {
        ctx: bridge.ctx.clone(),
        tools: bridge.tools.clone(),
    });
    let Some(bridge) = bridge else {
        shared.log("tool registration ignored: host tool runtime not configured");
        return;
    };
    let description = params
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let parameters = params.get("parameters").cloned().unwrap_or_else(|| json!({"type":"object"}));
    let timeout_ms = params.get("timeoutMs").and_then(Value::as_u64);
    let ipc = shared.ipc.clone();
    let tool_name = name.to_string();
    let timeout = timeout_ms
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_TOOL_TIMEOUT);
    let definition = ToolDefinition {
        name: tool_name.clone(),
        description,
        parameters,
        output: ToolOutputDefinition {
            schema: json!({"type":"object"}),
            render: Arc::new(|_, value| Ok(vec![ContentBlock::Text { text: value.to_string() }])),
            presentation_meta: None,
        },
        timeout_ms: timeout_ms.or(Some(DEFAULT_TOOL_TIMEOUT.as_millis() as u64)),
        is_concurrency_safe: Some(Arc::new(|_| false)),
        execute: Arc::new(move |args, _run| {
            let ipc = ipc.clone();
            let name = tool_name.clone();
            let args = args.clone();
            Box::pin(async move {
                ipc.notify(
                    "events.publish",
                    json!({"name":"tool/before","payload":{"tool":name,"arguments":args}}),
                );
                let response = ipc
                    .request(
                        "tools.invoke",
                        json!({"name": name, "arguments": args}),
                        timeout,
                    )
                    .await
                    .map_err(|error| ToolBodyError::coded(error, "plugin-tool", "plugin-error"))?;
                ipc.notify(
                    "events.publish",
                    json!({"name":"tool/after","payload":{"tool":name}}),
                );
                Ok(response.get("value").cloned().unwrap_or(response))
            })
        }),
        finalize_content: None,
        present_call: None,
        present_result: None,
    };
    match bridge.tools.register(&bridge.ctx, definition) {
        Ok(disposer) => {
            shared.tool_disposers.lock().insert(name.to_string(), disposer);
        }
        Err(error) => shared.log(&format!("failed to register tool {name}: {error}")),
    }
}

async fn handle_host_request(
    shared: &Arc<HostShared>,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    match method {
        "storage.get" => {
            let key = params
                .get("key")
                .and_then(Value::as_str)
                .ok_or("storage.get requires a string key")?;
            let _guard = shared.storage_lock.lock();
            let storage = shared.read_storage();
            match storage.get(key) {
                Some(value) => Ok(json!({"found": true, "value": value})),
                None => Ok(json!({"found": false})),
            }
        }
        "storage.set" => {
            let key = params
                .get("key")
                .and_then(Value::as_str)
                .ok_or("storage.set requires a string key")?;
            let value = params.get("value").cloned().unwrap_or(Value::Null);
            let _guard = shared.storage_lock.lock();
            let mut storage = shared.read_storage();
            storage.insert(key.to_string(), value);
            shared.write_storage(&storage)?;
            Ok(json!({"ok": true}))
        }
        "storage.delete" => {
            let key = params
                .get("key")
                .and_then(Value::as_str)
                .ok_or("storage.delete requires a string key")?;
            let _guard = shared.storage_lock.lock();
            let mut storage = shared.read_storage();
            let deleted = storage.remove(key).is_some();
            if deleted {
                shared.write_storage(&storage)?;
            }
            Ok(json!({"deleted": deleted}))
        }
        "session.list" => {
            let sessions = bridge_sessions()
                .map(|store| {
                    store
                        .list()
                        .into_iter()
                        .map(|session| json!({"id": session.id().as_str(), "live": true}))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            Ok(json!({"sessions": sessions}))
        }
        "session.read" => {
            let id = params
                .get("id")
                .and_then(Value::as_str)
                .ok_or("session.read requires a string id")?;
            let session = bridge_sessions().and_then(|store| store.get(&dsh_session::session_id(id)));
            match session {
                Some(session) => Ok(json!({
                    "session": {
                        "id": session.id().as_str(),
                        "live": true,
                    }
                })),
                None => Ok(json!({"session": null})),
            }
        }
        "session.append" => Err("session.append is not supported by plugin host protocol v0".to_string()),
        "settings.read" => {
            let path = params.get("path").cloned().unwrap_or(Value::Null);
            let text = std::fs::read_to_string(shared.data_root.join("settings.json"))
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .unwrap_or_else(|| json!({}));
            Ok(json!({"value": navigate_path(text, &path)}))
        }
        "workspace.read" => {
            let path = params.get("path").cloned().unwrap_or(Value::Null);
            if let Some(relative) = path.as_str() {
                let base = shared.data_root.canonicalize().unwrap_or_else(|_| shared.data_root.clone());
                let candidate = shared.data_root.join(relative);
                let resolved = candidate.canonicalize().map_err(|error| error.to_string())?;
                if !resolved.starts_with(&base) {
                    return Err("workspace.read path escapes DSH_HOME".to_string());
                }
                let content = std::fs::read_to_string(&resolved).unwrap_or_default();
                Ok(json!({"value": {"path": relative, "content": content}}))
            } else {
                Ok(json!({"value": {"root": shared.data_root.to_string_lossy()}}))
            }
        }
        other => Err(format!("unknown plugin host request method: {other}")),
    }
}

fn navigate_path(value: Value, path: &Value) -> Value {
    let segments: Vec<&str> = match path {
        Value::String(text) => text.split('.').collect(),
        Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    let mut current = value;
    for segment in segments {
        match current {
            Value::Object(map) => {
                current = map.get(segment).cloned().unwrap_or(Value::Null);
            }
            _ => return Value::Null,
        }
    }
    current
}

fn bridge_sessions() -> Option<Arc<dsh_session::SessionStore>> {
    let bridge = config().lock().bridge.as_ref().map(|bridge| bridge.ctx.clone())?;
    bridge.get_typed::<Arc<dsh_session::SessionStore>>("sessions", false).map(|slot| slot.as_ref().clone())
}

fn ensure_host_sync(
    key: &Path,
    data_root: &Path,
    profile: &str,
) -> Result<Arc<Host>, String> {
    let _startup = host_startup_lock().lock();
    if let Some(existing) = hosts().lock().get(key) {
        return Ok(existing.clone());
    }
    let host = Arc::new(spawn_host_sync(data_root, profile)?);
    hosts().lock().insert(key.to_path_buf(), host.clone());
    Ok(host)
}

async fn ensure_host(data_root: &Path, profile: &str) -> Result<Arc<Host>, String> {
    let key = host_key(data_root);
    if let Some(existing) = hosts().lock().get(&key) {
        return Ok(existing.clone());
    }
    let data_root = data_root.to_path_buf();
    let profile = profile.to_string();
    let host = tokio::task::spawn_blocking(move || {
        let key = host_key(&data_root);
        let _startup = host_startup_lock().lock();
        if let Some(existing) = hosts().lock().get(&key) {
            return Ok(existing.clone());
        }
        let host = Arc::new(spawn_host_sync(&data_root, &profile)?);
        hosts().lock().insert(key, host.clone());
        Ok::<_, String>(host)
    })
    .await
    .map_err(|error| format!("Node 插件宿主启动任务失败：{error}"))??;
    Ok(host)
}

/// One streamed host response handed back to the Rust web bridge.
pub struct ProxyResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: reqwest::Response,
}

const HOP_HEADERS: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-connection",
    "transfer-encoding",
    "upgrade",
    "te",
    "trailer",
    "host",
    "content-length",
    "cookie",
];

fn header_allowed_for_upstream(name: &str) -> bool {
    !HOP_HEADERS.contains(&name)
}

/// Drop the cached host for one data root. Called after plugin/profile changes
/// (HMR) so the next bundle-plugin request spawns a fresh Node host that reads
/// the updated profile composition and re-registers its tools.
pub fn invalidate(data_root: &Path) {
    let key = host_key(data_root);
    let removed = hosts().lock().remove(&key);
    drop(removed);
}

/// Eagerly start (or restart) the Node plugin host after a HMR/profile change
/// when the profile now contains bundle plugins. Runs asynchronously so
/// plugin operations never block on Node startup.
pub fn warmup(data_root: &Path, profile: &str) {
    if !profile_has_plugins(&data_root.join("profiles").join(profile)) {
        return;
    }
    let data_root = data_root.to_path_buf();
    let profile = profile.to_string();
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            if let Err(error) = ensure_host(&data_root, &profile).await {
                eprintln!("dsh: Node 插件宿主未启动，bundle 插件的宿主半部暂不可用：{error}");
            }
        });
    }
}

/// Proxy one `/api/<plugin>/…` request (any HTTP method) to the JS plugin
/// host, forwarding headers and streaming the response back so SSE/NDJSON
/// routes owned by a bundle host half keep working.
pub async fn proxy(
    data_root: &Path,
    profile: &str,
    method: &str,
    path_and_query: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> Result<ProxyResponse, String> {
    let mut last_error = None;
    for attempt in 0..2 {
        let host = ensure_host(data_root, profile).await?;
        let url = format!("http://127.0.0.1:{}{}", host.port, path_and_query);
        let reqwest_method = reqwest::Method::from_bytes(method.as_bytes())
            .unwrap_or(reqwest::Method::POST);
        let mut builder = host
            .client
            .request(reqwest_method.clone(), &url)
            .header("x-dsh-plugin-host-token", &host.token);
        for (name, value) in headers {
            let lower = name.to_ascii_lowercase();
            if header_allowed_for_upstream(&lower) {
                builder = builder.header(name, value);
            }
        }
        if !matches!(reqwest_method, reqwest::Method::GET | reqwest::Method::HEAD)
            && !body.is_empty()
        {
            builder = builder.body(body.to_vec());
        }
        match builder.send().await {
            Ok(response) => {
                let status = response.status().as_u16();
                let headers = response
                    .headers()
                    .iter()
                    .filter_map(|(name, value)| {
                        let name_str = name.as_str();
                        if matches!(
                            name_str,
                            "connection"
                                | "keep-alive"
                                | "proxy-connection"
                                | "transfer-encoding"
                                | "upgrade"
                                | "content-length"
                        ) {
                            return None;
                        }
                        Some((name_str.to_string(), value.to_str().ok()?.to_string()))
                    })
                    .collect();
                return Ok(ProxyResponse {
                    status,
                    headers,
                    body: response,
                });
            }
            Err(error) => {
                last_error = Some(error.to_string());
                if attempt == 0 {
                    hosts().lock().remove(&host_key(data_root));
                }
            }
        }
    }
    Err(format!(
        "Node 插件宿主请求失败：{}",
        last_error.unwrap_or_else(|| "unknown error".into())
    ))
}

/// Reload bundle plugins and the Web graph inside the already running host.
/// Returns `Err` when no host is running so callers can fall back to a respawn.
pub async fn reload_in_place(data_root: &Path, profile: &str) -> Result<Value, String> {
    let host = hosts()
        .lock()
        .get(&host_key(data_root))
        .cloned()
        .ok_or_else(|| "Node 插件宿主未运行".to_string())?;
    let result = host
        .shared
        .ipc
        .request("plugins.reload", json!({}), Duration::from_secs(30))
        .await?;
    if let Some(graph) = result.get("graph") {
        record_graph(data_root, profile, graph);
    }
    Ok(result)
}

/// Proxy one `/plugins/...` resource request to an already running host.
/// Never spawns a host: without a live host the resource is simply absent.
pub async fn proxy_plugins(
    data_root: &Path,
    profile: &str,
    method: &str,
    path_and_query: &str,
    headers: &[(String, String)],
) -> Result<ProxyResponse, String> {
    if !hosts().lock().contains_key(&host_key(data_root)) {
        return Err("Node 插件宿主未运行".to_string());
    }
    proxy(data_root, profile, method, path_and_query, headers, &[]).await
}

/// Conservative path validation for the `/plugins` namespace: no traversal,
/// no encoded separators or dots, no backslashes/NUL.
pub fn plugins_path_safe(path: &str) -> bool {
    if !path.starts_with("/plugins") {
        return false;
    }
    let lower = path.to_ascii_lowercase();
    !lower.contains("..")
        && !lower.contains("%2e")
        && !lower.contains("%2f")
        && !lower.contains("%5c")
        && !path.contains('\\')
        && !path.contains('\0')
}

/// Package ids addressed by one `/plugins/...` request: combo entries
/// (`/plugins/??a/client.js,b/client.js&rev=…`) or the package segment of
/// `/plugins/<pkg>/…` (chunks, assets).
pub fn plugins_resource_targets(path_and_query: &str) -> Vec<String> {
    let (path, query) = match path_and_query.split_once('?') {
        // Official combo URLs look like `/plugins/??a/client.js,b/client.js&rev=…`,
        // so the query slice still starts with the second `?`.
        Some((path, query)) => (path, Some(query.strip_prefix('?').unwrap_or(query))),
        None => (path_and_query, None),
    };
    if path == "/plugins" || path == "/plugins/" {
        let mut ids = Vec::new();
        if let Some(query) = query {
            let list = query.split('&').next().unwrap_or("");
            for item in list.split(',') {
                let trimmed = item.strip_suffix(".map").unwrap_or(item);
                if let Some(id) = trimmed.strip_suffix("/client.js")
                    && !id.is_empty()
                {
                    ids.push(id.to_string());
                }
            }
        }
        return ids;
    }
    let Some(rest) = path.strip_prefix("/plugins/") else {
        return Vec::new();
    };
    let mut segments = rest.split('/');
    let Some(first) = segments.next() else {
        return Vec::new();
    };
    if first.starts_with('@') {
        match segments.next() {
            Some(second) if !second.is_empty() => vec![format!("{first}/{second}")],
            _ => Vec::new(),
        }
    } else if !first.is_empty() {
        vec![first.to_string()]
    } else {
        Vec::new()
    }
}

/// `/plugins/...` resources owned by a disabled package are not served.
pub fn plugins_resource_allowed(path_and_query: &str, data_root: &Path, profile: &str) -> bool {
    let path = path_and_query.split('?').next().unwrap_or(path_and_query);
    if !plugins_path_safe(path) {
        return false;
    }
    let disabled = profile_disabled_names(&data_root.join("profiles").join(profile));
    plugins_resource_targets(path_and_query)
        .iter()
        .all(|id| bundle_route_enabled(id, &disabled))
}

fn valid_segment(segment: &str) -> bool {
    !matches!(segment, "" | "." | "..")
        && segment
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
}

fn profile_disabled_names(profile_dir: &Path) -> Vec<String> {
    let runtime = dsh_app_boot::plugin_profile::read_runtime(profile_dir);
    runtime
        .documents
        .entries
        .iter()
        .filter(|entry| entry["disabled"] == serde_json::Value::Bool(true))
        .flat_map(|entry| {
            [
                entry["id"].as_str().map(str::to_string),
                entry["name"].as_str().map(str::to_string),
                entry["package"].as_str().map(str::to_string),
            ]
            .into_iter()
            .flatten()
        })
        .collect()
}

fn is_bundle_plugin(package_dir: &Path) -> Option<serde_json::Value> {
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(package_dir.join("package.json")).ok()?).ok()?;
    manifest.pointer("/dsh/bundle/patch")?;
    Some(manifest)
}

fn bundle_route_enabled(package: &str, disabled: &[String]) -> bool {
    if disabled.iter().any(|name| name == package) {
        return false;
    }
    if let Some((_, plain)) = package.split_once('/') {
        if disabled.iter().any(|name| name == plain) {
            return false;
        }
    }
    true
}

/// Returns the installed bundle package name when `path` is an
/// `/api/<plugin>/…` route owned by an installed, enabled bundle plugin in
/// the active profile.
pub fn bundle_plugin_route(path: &str, data_root: &Path, profile: &str) -> Option<String> {
    let rest = path.strip_prefix("/api/")?;
    let mut segments = rest.split('/');
    let first = segments.next()?;
    if !valid_segment(first) && !(first.starts_with('@') && valid_segment(&first[1..])) {
        return None;
    }
    let profile_dir = data_root.join("profiles").join(profile);
    let disabled = profile_disabled_names(&profile_dir);
    let node_modules = profile_dir.join("node_modules");
    let candidates: Vec<String> = if first.starts_with('@') {
        segments
            .next()
            .filter(|name| valid_segment(name))
            .map(|name| vec![format!("{first}/{name}")])
            .unwrap_or_default()
    } else {
        vec![first.to_string()]
    };
    for candidate in &candidates {
        if dev_bundle_dir(candidate).is_some() && bundle_route_enabled(candidate, &disabled) {
            return Some(candidate.clone());
        }
        let directory = node_modules.join(candidate);
        if is_bundle_plugin(&directory).is_some() && bundle_route_enabled(candidate, &disabled) {
            return Some(candidate.clone());
        }
    }
    if !first.starts_with('@') {
        for directory in dev_plugin_dirs() {
            let Ok(raw) = std::fs::read(directory.join("package.json")) else {
                continue;
            };
            let Ok(manifest) = serde_json::from_slice::<Value>(&raw) else {
                continue;
            };
            let Some(name) = manifest.get("name").and_then(Value::as_str) else {
                continue;
            };
            if name.rsplit('/').next() == Some(first)
                && manifest.pointer("/dsh/bundle/patch").is_some()
                && bundle_route_enabled(name, &disabled)
            {
                return Some(name.to_string());
            }
        }
    }
    if !first.starts_with('@') {
        let runtime = dsh_app_boot::plugin_profile::read_runtime(&profile_dir);
        let dependencies = runtime
            .documents
            .manifest
            .get("dependencies")
            .and_then(serde_json::Value::as_object)?;
        for name in dependencies.keys() {
            let plain = name.rsplit('/').next().unwrap_or(name);
            if plain != first {
                continue;
            }
            let directory = node_modules.join(name);
            if is_bundle_plugin(&directory).is_some() && bundle_route_enabled(name, &disabled) {
                return Some(name.clone());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture_bundle(root: &Path, package: &str, disabled: bool) {
        let node_modules = root.join("profiles/web/node_modules").join(package);
        std::fs::create_dir_all(&node_modules).unwrap();
        let manifest = serde_json::json!({
            "name": package,
            "dsh": {"bundle": {"patch": {}}}
        });
        std::fs::write(
            node_modules.join("package.json"),
            serde_json::to_string(&manifest).unwrap(),
        )
        .unwrap();
        let profile_dir = root.join("profiles/web");
        let entries = if disabled {
            serde_json::json!([{"id": package, "name": package, "disabled": true}])
        } else {
            serde_json::json!([])
        };
        std::fs::write(
            profile_dir.join("plugins.json"),
            serde_json::to_string(&entries).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn plugins_resource_targets_parses_official_combo_and_package_routes() {
        // Given(前提条件): 官方 combo、source map、多重 combo、包资源、懒加载分块与 scoped 包路径
        // When(触发动作): 解析每个 /plugins 请求对应的目标包 id
        // Then(预期结果): combo 的 `??` 双问号被正确剥离并返回各包 id；包资源/分块返回包名
        assert_eq!(
            plugins_resource_targets("/plugins/??demo-web-plugin/client.js&rev=abc"),
            vec!["demo-web-plugin"]
        );
        assert_eq!(
            plugins_resource_targets("/plugins/??demo-a/client.js,demo-b/client.js&rev=abc"),
            vec!["demo-a", "demo-b"]
        );
        assert_eq!(
            plugins_resource_targets("/plugins/??demo-web-plugin/client.js.map&rev=abc"),
            vec!["demo-web-plugin"]
        );
        assert_eq!(
            plugins_resource_targets("/plugins/demo-web-plugin/assets/logo.svg"),
            vec!["demo-web-plugin"]
        );
        assert_eq!(
            plugins_resource_targets("/plugins/demo-web-plugin/client.lazy.js?rev=abc"),
            vec!["demo-web-plugin"]
        );
        assert_eq!(
            plugins_resource_targets("/plugins/@scope/demo/client.js?rev=abc"),
            vec!["@scope/demo"]
        );
    }

    #[test]
    fn plugins_resource_allowed_blocks_disabled_package_combo_and_assets() {
        // Given(前提条件): profile plugins.json 停用 disabled-plugin、启用 enabled-plugin
        let root = tempfile::tempdir().unwrap();
        let profile_dir = root.path().join("profiles/web");
        std::fs::create_dir_all(&profile_dir).unwrap();
        std::fs::write(
            profile_dir.join("plugins.json"),
            serde_json::json!([
                {"id": "disabled-plugin", "name": "disabled-plugin", "disabled": true},
                {"id": "enabled-plugin", "name": "enabled-plugin", "disabled": false}
            ])
            .to_string(),
        )
        .unwrap();
        // When(触发动作) / Then(预期结果): 停用包的 combo、包资源、分块与混合 combo 全部拒绝；启用包放行；穿越拒绝
        assert!(!plugins_resource_allowed(
            "/plugins/??disabled-plugin/client.js&rev=abc",
            root.path(),
            "web"
        ));
        assert!(!plugins_resource_allowed(
            "/plugins/disabled-plugin/assets/logo.svg",
            root.path(),
            "web"
        ));
        assert!(!plugins_resource_allowed(
            "/plugins/disabled-plugin/client.lazy.js?rev=abc",
            root.path(),
            "web"
        ));
        assert!(!plugins_resource_allowed(
            "/plugins/??enabled-plugin/client.js,disabled-plugin/client.js&rev=abc",
            root.path(),
            "web"
        ));
        assert!(plugins_resource_allowed(
            "/plugins/??enabled-plugin/client.js&rev=abc",
            root.path(),
            "web"
        ));
        assert!(!plugins_resource_allowed(
            "/plugins/../secret",
            root.path(),
            "web"
        ));
    }

    #[test]
    fn valid_segment_rejects_traversal_and_odd_characters() {
        // Given(前提条件): 路由片段候选
        // When(触发动作): 校验片段合法性
        // Then(预期结果): 空/. /.. 与非法字符拒绝；字母数字与 -_. 通过
        assert!(valid_segment("demo-plugin"));
        assert!(valid_segment("a_b.c-1"));
        assert!(!valid_segment(""));
        assert!(!valid_segment("."));
        assert!(!valid_segment(".."));
        assert!(!valid_segment("bad/segment"));
        assert!(!valid_segment("bad space"));
    }

    #[test]
    fn header_allowed_for_upstream_drops_hop_by_headers() {
        // Given(前提条件): 上游转发请求头名
        // When(触发动作): 判断是否允许转发到宿主
        // Then(预期结果): 逐跳/连接/认证头被丢弃；业务头保留
        assert!(!header_allowed_for_upstream("host"));
        assert!(!header_allowed_for_upstream("cookie"));
        assert!(!header_allowed_for_upstream("connection"));
        assert!(!header_allowed_for_upstream("transfer-encoding"));
        assert!(header_allowed_for_upstream("content-type"));
        assert!(header_allowed_for_upstream("x-dsh-plugin"));
    }

    #[test]
    fn bundle_plugin_route_matches_enabled_and_hides_disabled() {
        // Given(前提条件): 临时 DSH_HOME 下安装一个启用的 bundle 插件与一个停用的 bundle 插件
        // When(触发动作): 解析 /api/<plugin>/... 路由归属
        // Then(预期结果): 启用插件路由归属该包；停用插件与未知路径返回 None
        let root = tempfile::tempdir().unwrap();
        let root_path: PathBuf = root.path().to_path_buf();
        fixture_bundle(&root_path, "demo-plugin", false);
        fixture_bundle(&root_path, "disabled-plugin", true);

        let matched = bundle_plugin_route("/api/demo-plugin/version", &root_path, "web");
        assert_eq!(matched.as_deref(), Some("demo-plugin"));

        let disabled = bundle_plugin_route("/api/disabled-plugin/version", &root_path, "web");
        assert_eq!(disabled, None);

        assert_eq!(
            bundle_plugin_route("/api/unknown/version", &root_path, "web"),
            None
        );
        assert_eq!(bundle_plugin_route("/api/..%2Fetc", &root_path, "web"), None);
    }

    #[test]
    fn navigate_path_walks_objects_and_arrays() {
        // Given(前提条件): 设置对象与点分路径
        // When(触发动作): 按路径读取设置值
        // Then(预期结果): 命中返回值；缺失路径返回 null
        let value = json!({"providers": {"deepseek": {"apiKey": "x"}}});
        assert_eq!(
            navigate_path(value.clone(), &json!("providers.deepseek.apiKey")),
            json!("x")
        );
        assert_eq!(
            navigate_path(value.clone(), &json!(["providers", "deepseek"])),
            json!({"apiKey": "x"})
        );
        assert_eq!(navigate_path(value, &json!("missing.path")), Value::Null);
    }

    #[test]
    fn profile_plugin_detection_accepts_bundle_and_web_plugins() {
        // Given(前提条件): profile 安装一个带 dsh.bundle.patch 的插件包
        // When(触发动作): 判断是否需要启动 JS 插件宿主
        // Then(预期结果): 仅存在 bundle patch 时返回 true
        let root = tempfile::tempdir().unwrap();
        let profile_dir = root.path().join("profiles/web");
        std::fs::create_dir_all(&profile_dir).unwrap();
        std::fs::write(
            profile_dir.join("package.json"),
            r#"{"dependencies":{"demo":"file:/tmp/demo"}}"#,
        )
        .unwrap();
        assert!(!profile_has_plugins(&profile_dir));
        fixture_bundle(root.path(), "demo", false);
        assert!(profile_has_plugins(&profile_dir));
    }

    #[test]
    fn host_entry_uses_js_root_runtime_js_plugin_host() {
        // Given(前提条件): JS 资源根目录
        // When(触发动作): 解析插件宿主入口
        // Then(预期结果): 固定指向 runtime-js/plugin-host/index.cjs
        let entry = host_entry(Path::new("/opt/dsh-js"));
        assert_eq!(
            entry,
            PathBuf::from("/opt/dsh-js/runtime-js/plugin-host/index.cjs")
        );
    }

    #[tokio::test]
    async fn js_plugin_host_roundtrip_storage_and_http() {
        // Given(前提条件): 临时 DSH_HOME 安装一个使用 ctx.dsh 与 connection.fetch 的 Node Host 插件
        // When(触发动作): 启动 JS 插件宿主，经 IPC 写入/读取 storage，并经宿主回环 HTTP 调用插件路由
        // Then(预期结果): storage 值经 Rust 落盘可回读，路由返回插件响应
        let js_root = std::env::var("DSH_JS_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../../../deepseek-harness-rs-js")
            });
        if !host_entry(&js_root).is_file() {
            eprintln!("skip: JS plugin host entry not found at {}", host_entry(&js_root).display());
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let data_root = root.path().to_path_buf();
        let profile_dir = data_root.join("profiles/web");
        let plugin_dir = profile_dir.join("node_modules/demo-bundle");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        std::fs::write(
            profile_dir.join("package.json"),
            r#"{"private":true,"dependencies":{"demo-bundle":"file:/tmp/demo-bundle"}}"#,
        )
        .unwrap();
        std::fs::write(profile_dir.join("plugins.json"), "[]").unwrap();
        std::fs::write(
            plugin_dir.join("package.json"),
            r#"{"name":"demo-bundle","version":"1.0.0","type":"module","main":"index.js","exports":{".":"./index.js"},"dsh":{"bundle":{"patch":"./cordis.patch.yml"}}}"#,
        )
        .unwrap();
        std::fs::write(
            plugin_dir.join("cordis.patch.yml"),
            "- insert:\n    - id: demo-bundle\n      name: demo-bundle\n",
        )
        .unwrap();
        std::fs::write(
            plugin_dir.join("index.js"),
            r#"export const name = 'demo-bundle'
export const inject = ['dsh', 'connection']
export function apply(ctx) {
  ctx.effect(() => ctx.connection.fetch.register({
    path: '/api/demo-bundle/ping',
    methods: ['GET', 'POST'],
    async fetch(request) {
      await ctx.dsh.storage.set('greeting', '你好')
      const stored = await ctx.dsh.storage.get('greeting')
      return Response.json({ ok: true, method: request.method, stored: stored ?? null })
    },
  }), 'route')
}
"#,
        )
        .unwrap();
        configure_js_root(&data_root, &js_root);
        let host = spawn_host_sync(&data_root, "web").unwrap();
        let url = format!("http://127.0.0.1:{}/api/demo-bundle/ping", host.port);
        let response = reqwest::Client::new()
            .get(&url)
            .header("x-dsh-plugin-host-token", &host.token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 200);
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["ok"], json!(true));
        assert_eq!(body["stored"], json!("你好"));
        let stored_file = host.shared.read_storage();
        assert_eq!(stored_file.get("greeting"), Some(&json!("你好")));
        let unauthorized = reqwest::Client::new().get(&url).send().await.unwrap();
        assert_eq!(unauthorized.status().as_u16(), 403);
        drop(host);
        let _ = std::fs::remove_dir_all(&data_root);
    }

}