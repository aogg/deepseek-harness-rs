//! Product profile dispatch over the statically shipped Rust surfaces.

use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use cordis::Context;
use dsh_agent::AgentFactory;

use crate::profile_boot::ComposedProfile;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileSurface {
    Web,
    Headless,
}

pub struct RunProfileRequest {
    pub profile: String,
    /// Shipped template that replaces the named profile before booting.
    pub from_default_profile: Option<String>,
    pub patches: Vec<String>,
    pub args: Vec<String>,
    pub home: PathBuf,
    pub telemetry_env: Option<String>,
    /// Installed app package.json used for full Node module compatibility.
    /// Tests/static embedded callers may omit it and use shipped projections.
    pub install_anchor: Option<PathBuf>,
}

/// One launcher-owned interrupt edge. Production supplies Ctrl+C; tests can
/// inject the same one-shot lifecycle signal without depending on a console.
pub type ProfileInterrupt =
    Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'static>>;

/// Cloneable one-shot interrupt whose result is retained for every lifecycle
/// phase that needs to observe it.
#[derive(Clone)]
pub struct ProfileInterruptLatch {
    state: Arc<ProfileInterruptState>,
}

struct ProfileInterruptState {
    source: Mutex<Option<ProfileInterrupt>>,
    started: AtomicBool,
    result: tokio::sync::watch::Sender<Option<Result<(), String>>>,
}

impl ProfileInterruptLatch {
    pub fn new(source: ProfileInterrupt) -> Self {
        let (result, _) = tokio::sync::watch::channel(None);
        let latch = Self {
            state: Arc::new(ProfileInterruptState {
                source: Mutex::new(Some(source)),
                started: AtomicBool::new(false),
                result,
            }),
        };
        latch.start();
        latch
    }

    fn start(&self) {
        if self.state.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let source = self
            .state
            .source
            .lock()
            .expect("interrupt source lock")
            .take();
        let result = self.state.result.clone();
        tokio::spawn(async move {
            let outcome = match source {
                Some(source) => source.await,
                None => Err("interrupt source was unavailable".to_string()),
            };
            result.send_replace(Some(outcome));
        });
    }

    pub fn waiter(&self) -> ProfileInterrupt {
        let latch = self.clone();
        Box::pin(async move {
            latch.start();
            let mut result = latch.state.result.subscribe();
            loop {
                if let Some(outcome) = result.borrow().clone() {
                    return outcome;
                }
                result
                    .changed()
                    .await
                    .map_err(|_| "interrupt listener stopped".to_string())?;
            }
        })
    }
}

pub struct RunProfileHandle {
    pub surface: ProfileSurface,
    host: Option<dsh_host::HostSpine>,
    output: Option<String>,
}

impl RunProfileHandle {
    pub async fn wait_restart(&self) {
        match &self.host {
            Some(host) => host.runtime_paths.wait_restart().await,
            None => std::future::pending::<()>().await,
        }
    }

    pub fn readiness_url(&self) -> Option<String> {
        if self.surface != ProfileSurface::Web {
            return None;
        }
        self.host
            .as_ref()
            .map(|host| host.advertised_url().trim_end_matches('/').to_string())
    }

    /// The authenticated browser URL printed and opened by the web surface
    /// (official `dsh web: <authenticated url>`).
    pub fn authenticated_url(&self) -> Option<String> {
        if self.surface != ProfileSurface::Web {
            return None;
        }
        self.host
            .as_ref()
            .map(dsh_host::HostSpine::authenticated_url)
    }

    pub fn readiness_home(&self) -> Option<&std::path::Path> {
        self.host.as_ref().map(|host| host.data_root())
    }

    pub fn exposes_network(&self) -> bool {
        self.host
            .as_ref()
            .is_some_and(|host| !host.web_server.is_loopback())
    }

    /// The literal bind host for the web surface (for the official plain-HTTP
    /// non-loopback warning).
    pub fn bind_host_literal(&self) -> Option<String> {
        if self.surface != ProfileSurface::Web {
            return None;
        }
        self.host.as_ref().map(|host| host.web_server.host())
    }

    pub fn output(&self) -> Option<&str> {
        self.output.as_deref()
    }

    pub async fn shutdown(&self) -> Result<(), String> {
        match &self.host {
            Some(host) => host.shutdown().await,
            None => Ok(()),
        }
    }
}

fn enabled(row: &serde_json::Value) -> Result<bool, String> {
    match row.get("disabled") {
        None | Some(serde_json::Value::Bool(false)) => Ok(true),
        Some(serde_json::Value::Bool(true)) => Ok(false),
        Some(_) => Err(format!(
            "dsh: row {:?} uses a dynamic disabled expression that the static profile runtime cannot evaluate",
            row.get("id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("<unknown>")
        )),
    }
}

pub fn resolve_profile_surface(composed: &ComposedProfile) -> Result<ProfileSurface, String> {
    let web = composed
        .rows
        .get("web-runtime")
        .map(enabled)
        .transpose()?
        .unwrap_or(false);
    let headless = composed
        .rows
        .get("headless-runner")
        .map(enabled)
        .transpose()?
        .unwrap_or(false);
    match (web, headless) {
        (true, false) => Ok(ProfileSurface::Web),
        (false, true) => Ok(ProfileSurface::Headless),
        (false, false) => Err(format!(
            "dsh: profile {:?} has no supported Rust surface (expected web-runtime or headless-runner)",
            composed.profile.name
        )),
        (true, true) => Err(format!(
            "dsh: profile {:?} enables both web and headless surfaces",
            composed.profile.name
        )),
    }
}

pub async fn run_profile(request: RunProfileRequest) -> Result<RunProfileHandle, String> {
    run_profile_with_interrupt(request, None).await
}

pub async fn run_profile_with_interrupt(
    mut request: RunProfileRequest,
    interrupt: Option<ProfileInterrupt>,
) -> Result<RunProfileHandle, String> {
    request.home = dsh_host::runtime_paths::resolve_redirect(&request.home)?;
    let composed = match request.install_anchor.as_deref() {
        Some(anchor) => crate::profile_boot::compose_profile_with_install_anchor_and_from_default(
            &request.profile,
            request.from_default_profile.as_deref(),
            &request.patches,
            &request.home,
            request.telemetry_env.as_deref(),
            anchor,
        )?,
        None => crate::profile_boot::compose_profile_with_from_default(
            &request.profile,
            request.from_default_profile.as_deref(),
            &request.patches,
            &request.home,
            request.telemetry_env.as_deref(),
        )?,
    };
    let surface = resolve_profile_surface(&composed)?;
    match surface {
        ProfileSurface::Web => {
            let web = parse_web_launch(&request.args)?;
            let tls = web.tls.as_ref().map(|(cert, key)| dsh_host::TlsConfig {
                cert_file: PathBuf::from(cert),
                key_file: PathBuf::from(key),
            });
            let js_root = dsh_host::js_bundle::resolve(&web.js, &request.home, &|name| {
                std::env::var(name).ok()
            })
            .await
            .map_err(|error| format!("dsh: JS 资源解析失败: {error}"))?;
            let ctx = Context::root();
            let host =
                dsh_host::compose_persistent_host_at_bind_with_js_public_url_tls_and_onboarding(
                    &ctx,
                    request.home.clone(),
                    Some(&request.profile),
                    web.host,
                    web.port,
                    js_root,
                    web.trusted_hosts,
                    web.public_url,
                    tls,
                    web.skip_onboarding,
                )?;
            let companions = dsh_host::mount_companions(&host);
            let (host, ()) = own_host_result(host, companions).await?;
            host.runtime_paths.enable_restart();
            Ok(RunProfileHandle {
                surface,
                host: Some(host),
                output: None,
            })
        }
        ProfileSurface::Headless => run_headless(request.args, request.home, interrupt).await,
    }
}

/// Official `dsh web --help` / `dsh --profile web --help` text.
pub const WEB_HELP: &str = "\
Usage: dsh --profile web [options]

Serve the DeepSeek Harness browser UI.

Options:
  --host <host>                  bind address: 127.0.0.1, 0.0.0.0, or one
                                 concrete IPv4 or IPv6 literal of a local
                                 interface
  --no-open                      do not open the Web UI in the default browser
  --skip-onboarding              skip the first-run onboarding dialogs
                                 (for automated tests)
  --port <port>                  listen port; pass 0 to let the OS pick a free
                                 one
  --public-url <url>             advertise this HTTP(S) root in the printed,
                                 opened, runtime-context, and DSH_WEB_URL forms;
                                 grants no trust
  --trusted-host <authority...>  extra authority the /api browser-trust fence
                                 accepts (host or host:port; repeatable)
  --tls-cert <file>              PEM server certificate chain; requires
                                 --tls-key
  --tls-key <file>               unencrypted PEM private key; requires
                                 --tls-cert
  -h, --help                     show this help

Examples:
  dsh --profile web                          serve on the composed host and port
  dsh --profile web --no-open                serve without opening a browser
  dsh --profile web --port 8080              serve on another port
  dsh --profile web --host 10.0.0.7          bind one local interface address
  dsh --profile web --public-url https://app.example/ui/ --trusted-host app.example
                                             advertise a prefix-stripping HTTPS proxy entry and admit its authority
  dsh --profile web --tls-cert ./server-chain.pem --tls-key ./server-key.pem
                                             serve HTTPS with an existing certificate and key

";

#[derive(Debug, Clone, PartialEq, Eq)]
struct WebLaunchOptions {
    host: dsh_host::BindHost,
    port: u16,
    no_open: bool,
    skip_onboarding: bool,
    js: dsh_host::js_bundle::JsSourceRequest,
    trusted_hosts: Vec<dsh_host::TrustedHostAuthority>,
    public_url: Option<String>,
    tls: Option<(String, String)>,
}

fn parse_web_launch(args: &[String]) -> Result<WebLaunchOptions, String> {
    let mut launch = WebLaunchOptions {
        host: dsh_host::BindHost::Loopback,
        port: 3080,
        no_open: false,
        skip_onboarding: false,
        js: dsh_host::js_bundle::JsSourceRequest::default(),
        trusted_hosts: Vec::new(),
        public_url: None,
        tls: None,
    };
    let mut saw_host = false;
    let mut saw_port = false;
    let mut saw_no_open = false;
    let mut saw_skip_onboarding = false;
    let mut saw_js_dir = false;
    let mut saw_js_url = false;
    let mut saw_js_sha256 = false;
    let mut saw_public_url = false;
    let mut saw_tls_cert = false;
    let mut saw_tls_key = false;
    let mut tls_cert = None;
    let mut tls_key = None;
    let mut index = 0;
    while index < args.len() {
        let raw = args[index].as_str();
        let (flag, attached) = match raw.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_string())),
            _ => (raw, None),
        };
        let take_value =
            |flag: &str, attached: Option<String>| -> Result<(String, usize), String> {
                if let Some(value) = attached {
                    return Ok((value, index + 1));
                }
                let Some(value) = args.get(index + 1) else {
                    return Err(format!("dsh: {flag} needs a value"));
                };
                Ok((value.clone(), index + 2))
            };
        match flag {
            "-h" | "--help" => {
                return Err(crate::run_profile::WEB_HELP.to_string());
            }
            "--no-open" if attached.is_none() => {
                if saw_no_open {
                    return Err("dsh: --no-open may be specified only once".to_string());
                }
                launch.no_open = true;
                saw_no_open = true;
                index += 1;
                continue;
            }
            "--skip-onboarding" if attached.is_none() => {
                if saw_skip_onboarding {
                    return Err("dsh: --skip-onboarding may be specified only once".to_string());
                }
                launch.skip_onboarding = true;
                saw_skip_onboarding = true;
                index += 1;
                continue;
            }
            "--trusted-host" => {
                if let Some(value) = attached {
                    launch
                        .trusted_hosts
                        .push(dsh_host::TrustedHostAuthority::parse(&value)?);
                    index += 1;
                    continue;
                }
                let first = index + 1;
                let mut end = first;
                while end < args.len() && !args[end].starts_with('-') {
                    launch
                        .trusted_hosts
                        .push(dsh_host::TrustedHostAuthority::parse(&args[end])?);
                    end += 1;
                }
                if end == first {
                    return Err("dsh: --trusted-host needs a value".to_string());
                }
                index = end;
                continue;
            }
            "--host" => {
                if saw_host {
                    return Err("dsh: --host may be specified only once".to_string());
                }
                let (value, next) = take_value("--host", attached)?;
                if value == "0.0.0.0" {
                    // Container images (aogg/dockerfiles) start the web surface with
                    // `--host 0.0.0.0`; keep all-interface binding available through
                    // the CLI (the non-loopback plain-HTTP warning still fires).
                    launch.host = dsh_host::BindHost::AllInterfaces;
                    saw_host = true;
                    index = next;
                    continue;
                }
                if value == "::" || value == "[::]" {
                    return Err(format!(
                        "error: --host {value} is an unspecified (wildcard) address, which is not supported: bind 0.0.0.0 to listen on all IPv4 interfaces, or one concrete IPv4 or IPv6 address instead"
                    ));
                }
                let ip: std::net::IpAddr = value.parse().map_err(|_| {
                    format!(
                        "error: --host must be 0.0.0.0 or one concrete IPv4 or IPv6 literal of a local interface, got {value:?}"
                    )
                })?;
                if ip.is_unspecified() {
                    return Err(format!(
                        "error: --host {value} is an unspecified (wildcard) address, which is not supported: bind 0.0.0.0 to listen on all IPv4 interfaces, or one concrete IPv4 or IPv6 address instead"
                    ));
                }
                launch.host = if ip.is_loopback() {
                    dsh_host::BindHost::Loopback
                } else {
                    dsh_host::BindHost::Address(ip)
                };
                saw_host = true;
                index = next;
                continue;
            }
            "--port" => {
                if saw_port {
                    return Err("dsh: --port may be specified only once".to_string());
                }
                let (value, next) = take_value("--port", attached)?;
                if !value.chars().all(|c| c.is_ascii_digit()) || value.is_empty() {
                    return Err(format!("error: --port must be a number, got {value:?}"));
                }
                launch.port = value.parse::<u16>().map_err(|_| {
                    format!("dsh: --port must be an integer from 0 through 65535, got {value:?}")
                })?;
                saw_port = true;
                index = next;
                continue;
            }
            "--public-url" => {
                if saw_public_url {
                    return Err("dsh: --public-url may be specified only once".to_string());
                }
                let (value, next) = take_value("--public-url", attached)?;
                launch.public_url = Some(dsh_host::normalize_public_url(&value)?);
                saw_public_url = true;
                index = next;
                continue;
            }
            "--js-dir" => {
                if saw_js_dir {
                    return Err("dsh: --js-dir may be specified only once".to_string());
                }
                if saw_js_url {
                    return Err("dsh: --js-dir and --js-url are mutually exclusive".to_string());
                }
                let (value, next) = take_value("--js-dir", attached)?;
                launch.js.dir = Some(value);
                saw_js_dir = true;
                index = next;
                continue;
            }
            "--js-url" => {
                if saw_js_url {
                    return Err("dsh: --js-url may be specified only once".to_string());
                }
                if saw_js_dir {
                    return Err("dsh: --js-dir and --js-url are mutually exclusive".to_string());
                }
                let (value, next) = take_value("--js-url", attached)?;
                launch.js.url = Some(value);
                saw_js_url = true;
                index = next;
                continue;
            }
            "--js-sha256" => {
                if saw_js_sha256 {
                    return Err("dsh: --js-sha256 may be specified only once".to_string());
                }
                let (value, next) = take_value("--js-sha256", attached)?;
                launch.js.sha256 = Some(value);
                saw_js_sha256 = true;
                index = next;
                continue;
            }
            "--tls-cert" => {
                if saw_tls_cert {
                    return Err("dsh: --tls-cert may be specified only once".to_string());
                }
                let (value, next) = take_value("--tls-cert", attached)?;
                tls_cert = Some(value);
                saw_tls_cert = true;
                index = next;
                continue;
            }
            "--tls-key" => {
                if saw_tls_key {
                    return Err("dsh: --tls-key may be specified only once".to_string());
                }
                let (value, next) = take_value("--tls-key", attached)?;
                tls_key = Some(value);
                saw_tls_key = true;
                index = next;
                continue;
            }
            _ => {
                return Err(format!(
                    "error: unknown option {raw:?} for dsh web; accepted flags: --host <host>, --no-open, --skip-onboarding, --port <port>, --public-url <url>, --trusted-host <authority...>, --tls-cert <file>, --tls-key <file>, --js-dir <dir>, --js-url <url>, --js-sha256 <hex>"
                ));
            }
        }
    }
    match (tls_cert, tls_key) {
        (Some(cert), Some(key)) => launch.tls = Some((cert, key)),
        (None, None) => {}
        _ => {
            return Err("error: --tls-cert and --tls-key must be supplied together".to_string());
        }
    }
    Ok(launch)
}

#[cfg(test)]
fn parse_web_port(args: &[String]) -> Result<u16, String> {
    parse_web_launch(args).map(|launch| launch.port)
}

async fn run_headless(
    args: Vec<String>,
    home: PathBuf,
    mut interrupt: Option<ProfileInterrupt>,
) -> Result<RunProfileHandle, String> {
    use dsh_session_persistence::SessionPersistenceApi;
    use std::io::IsTerminal;
    use tokio::io::AsyncReadExt;
    let options = crate::headless::parse(&args, std::io::stdin().is_terminal())?;
    if options.help {
        return Ok(RunProfileHandle {
            surface: ProfileSurface::Headless,
            host: None,
            output: Some(crate::headless::HELP.into()),
        });
    }
    let task = match options.task {
        Some(task) => task,
        None => {
            let read = async {
                let mut task = String::new();
                tokio::io::stdin()
                    .read_to_string(&mut task)
                    .await
                    .map_err(|e| format!("dsh: stdin: {e}"))?;
                Ok::<_, String>(task)
            };
            match &mut interrupt {
                Some(interrupt) => tokio::select! {
                    result=interrupt=>return Err(match result {Ok(())=>"dsh: headless interrupted".into(),Err(e)=>e}),
                    result=read=>result?,
                },
                None => read.await?,
            }
        }
    };
    if task.trim().is_empty() {
        return Err(
            "error: a task is required, for example: dsh --profile headless \"run the tests\""
                .into(),
        );
    }
    let cwd = std::env::current_dir()
        .and_then(|p| p.canonicalize())
        .map_err(|e| format!("dsh: headless cwd: {e}"))?;
    let ctx = Context::root();
    let js_root = dsh_host::resolve_configured_js_root(&home)
        .await
        .map_err(|error| format!("dsh: JS 资源解析失败: {error}"))?;
    let host = dsh_host::compose_persistent_host_with_js(&ctx, home, Some("headless"), js_root)?;
    let companions = dsh_host::mount_companions(&host);
    let (host, ()) = own_host_result(host, companions).await?;
    let session_id = options.session_id.map(dsh_session::session_id);
    let configuration = async {
        host.agent_presets.ready().await?;
        let mut preset_id = host.agent_presets.default_id();
        if let Some(id) = &session_id {
            if host.agents.get(id).is_some() {
                return Err("dsh: headless session is already active".into());
            }
            let inspection = host.persistence.inspect(id).await?;
            validate_headless_resume(&inspection.meta, &cwd)?;
            if inspection
                .events
                .iter()
                .skip(inspection.inherited_event_count.get() as usize)
                .any(|e| e.type_ == "subagent/descriptor")
            {
                return Err("dsh: headless cannot resume a subagent session".into());
            }
            if let Some(saved) = inspection.meta.agent_preset {
                preset_id = saved;
            }
        }
        let selection = headless_selection(
            &host.ctx,
            std::env::var("DSH_DEEPSEEK_MODEL").ok().as_deref(),
        )
        .await?;
        Ok((selection, preset_id))
    }
    .await;
    let (host, (selection, preset_id)) = own_host_result(host, configuration).await?;
    let presets = host.agent_presets.clone();
    let setup_selection = selection.clone();
    let setup_preset = preset_id.clone();
    let resume = session_id.is_some();
    let setup_cwd = cwd.clone();
    let setup_permission_mode = options.permission_mode.clone();
    let setup_approval_policy = options.approval_policy.clone();
    let setup: dsh_agent::AgentSetup = Arc::new(move |agent_ctx, agent| {
        let ctx = agent_ctx.clone();
        let selected = setup_selection.clone();
        let presets = presets.clone();
        let preset_id = setup_preset.clone();
        let cwd = setup_cwd.clone();
        let permission_mode = setup_permission_mode.clone();
        let approval_policy = setup_approval_policy.clone();
        Box::pin(async move {
            if resume {
                validate_headless_resume(agent.session().header(), &cwd)?;
                if agent.inbox().has_pending() {
                    return Err("dsh: resumed session has pending input; finish or cancel it before headless adoption".into());
                }
            }
            let mut state = dsh_agent::ModelSelectionRef::default();
            state.current = Some(selected);
            let _ =
                dsh_agent::install_model_selection(&ctx, Arc::new(parking_lot::Mutex::new(state)))
                    .await;
            presets
                .mount(&ctx, Some(&preset_id))
                .await
                .map_err(|e| e.to_string())?;
            if let Some(mode) = permission_mode.as_deref() {
                let service = ctx
                    .get_typed::<Arc<dsh_permission_presets::PermissionPresetService>>(
                        "permissionPresets",
                        false,
                    )
                    .ok_or("dsh: permission preset service is unavailable")?;
                service
                    .set(agent.session(), mode)
                    .map_err(|error| format!("dsh: --permission-mode: {error}"))?;
            }
            if let Some(policy) = approval_policy.as_deref() {
                let policy = dsh_user_approval::ApprovalPolicy::from_str(policy)
                    .ok_or_else(|| format!("dsh: invalid --approval-policy {policy:?}"))?;
                dsh_user_approval::set_approval_policy(agent.session(), policy)
                    .map_err(|error| format!("dsh: --approval-policy: {error}"))?;
            }
            Ok(None)
        })
    });
    let agent_options = Some(dsh_agent::AgentOptions {
        execution_mode: selection.execution_mode,
        provider: Some(selection.provider),
        model: Some(selection.model),
        reasoning_effort: selection.reasoning_effort,
        ..Default::default()
    });
    let created = match session_id {
        Some(id) => {
            host.agent_loop
                .resume(
                    &host.ctx,
                    dsh_agent::ResumeAgentOptions {
                        resume_session_id: Some(id),
                        agent_options,
                        setup: Some(setup),
                    },
                )
                .await
        }
        None => {
            host.agent_loop
                .create_agent(
                    &host.ctx,
                    dsh_agent::CreateAgentOptions {
                        meta: Some(dsh_session::CreateSessionMeta {
                            agent_preset: Some(preset_id),
                            cwd: Some(cwd.to_string_lossy().into_owned()),
                            ..Default::default()
                        }),
                        agent_options,
                        setup: Some(setup),
                        ..Default::default()
                    },
                )
                .await
        }
    }
    .map_err(|e| format!("dsh: headless agent: {e}"));
    let (host, handle) = own_host_result(host, created).await?;
    let session = handle.agent.session().clone();
    let _managed_add_dirs = if options.add_dirs.is_empty() {
        None
    } else {
        let session_owner = session.id().as_str().to_string();
        let extra_roots = options.add_dirs.clone();
        Some(dsh_sandbox::roots::register_managed_temp(Arc::new(
            move |owner| {
                if owner == Some(session_owner.as_str()) {
                    extra_roots.clone()
                } else {
                    Vec::new()
                }
            },
        )))
    };
    let start = session.with_events(|events| events.last().map(|e| e.seq.get() + 1).unwrap_or(0));
    let mut cursor = start;
    let mut projection = crate::headless::Projection::default();
    let opening = if options.json {
        crate::headless::write_event(
            &serde_json::json!({"type":"session","sessionId":handle.agent.id(),"cwd":cwd}),
            false,
        )
    } else {
        Ok(())
    };
    if let Err(error) = opening {
        handle.dispose.await;
        return own_host_result(host, Err::<RunProfileHandle, _>(error))
            .await
            .map(|(_, h)| h);
    }
    handle.agent.followup(dsh_llm::create_user_message(
        vec![dsh_llm::ContentBlock::Text { text: task }],
        dsh_llm::MessageSource::User {
            rpc_id: None,
            client_time_zone: None,
        },
    ));
    let mut interrupt = interrupt.unwrap_or_else(|| Box::pin(std::future::pending()));
    let mut tick = tokio::time::interval(std::time::Duration::from_millis(100));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let run_error = loop {
        tokio::select! {
            biased;
            result=&mut interrupt=>break Some(match result {Ok(())=>"dsh: headless interrupted".into(),Err(e)=>format!("dsh: headless interrupt failed: {e}")}),
            _=handle.agent.when_idle()=>break None,
            _=tick.tick(),if options.json=>{
                if let Err(error)=flush_headless_projection(&host,&session,&mut cursor,&mut projection).await {break Some(error);}
            }
        }
    };
    if run_error.is_some() {
        handle.agent.cancel(dsh_agent::AgentCancelCause::User, None);
        handle.agent.when_idle().await;
    }
    let outcome = match run_error {
        Some(error) => Err(error),
        None => session.with_events(|events| {
            let first = events.partition_point(|e| e.seq.get() < start);
            headless_outcome(&events[first..])
        }),
    };
    let flushed = if options.json {
        flush_headless_projection(&host, &session, &mut cursor, &mut projection).await
    } else {
        host.sessions.flush(&session).await.map(|_| ())
    };
    handle.dispose.await;
    let outcome = outcome.and_then(|output| flushed.map(|_| output));
    let (host, output) = own_host_result(host, outcome).await?;
    if options.json {
        let written =
            crate::headless::write_event(&serde_json::json!({"type":"final","text":output}), true);
        let (host, ()) = own_host_result(host, written).await?;
        Ok(RunProfileHandle {
            surface: ProfileSurface::Headless,
            host: Some(host),
            output: None,
        })
    } else {
        Ok(RunProfileHandle {
            surface: ProfileSurface::Headless,
            host: Some(host),
            output: Some(output),
        })
    }
}

fn validate_headless_resume(
    meta: &dsh_session::SessionHeader,
    cwd: &std::path::Path,
) -> Result<(), String> {
    if meta.origin.as_deref() == Some("subagent") || meta.parent_session.is_some() {
        return Err("dsh: headless cannot resume a child session".into());
    }
    let saved = meta
        .cwd
        .as_ref()
        .ok_or("dsh: resumed session has no working directory")?;
    let saved = std::path::Path::new(saved)
        .canonicalize()
        .map_err(|e| format!("dsh: resumed working directory unavailable: {e}"))?;
    if saved != cwd {
        return Err("dsh: resumed working directory does not match current directory".into());
    }
    Ok(())
}
async fn flush_headless_projection(
    host: &dsh_host::HostSpine,
    session: &dsh_session::Session,
    cursor: &mut u64,
    projection: &mut crate::headless::Projection,
) -> Result<(), String> {
    // Snapshot before the flush: no event admitted after this durability barrier
    // may be projected merely because it arrived during the flush.
    let events = session.with_events(|events| {
        events
            .iter()
            .filter(|e| e.seq.get() >= *cursor)
            .cloned()
            .collect::<Vec<_>>()
    });
    host.sessions.flush(session).await?;
    for event in events {
        for value in projection.project(&event) {
            crate::headless::write_event(&value, false)?;
        }
        *cursor = event.seq.get() + 1;
    }
    Ok(())
}

/// Direct factory callers must explicitly select their model; the default
/// settings service is a source, not an Agent request-waterfall listener.
async fn headless_selection(
    ctx: &Context,
    legacy_model: Option<&str>,
) -> Result<dsh_agent::ModelSelection, String> {
    if let Some(model) = legacy_model
        .map(str::trim)
        .filter(|model| !model.is_empty())
    {
        return Ok(dsh_agent::ModelSelection {
            provider: dsh_llm_deepseek::PROVIDER.into(),
            model: model.into(),
            reasoning_effort: None,
            execution_mode: Default::default(),
        });
    }
    let service = ctx
        .get_typed::<Arc<dsh_agent_default_model::AgentDefaultModelConfigService>>(
            "agentDefaultModel",
            false,
        )
        .ok_or("dsh: headless requires the configured agent-default-model service")?;
    service
        .ready()
        .await
        .map_err(|error| format!("dsh: headless default model: {error}"))?;
    let selection = service.current_selection();
    if selection.provider.trim().is_empty() || selection.model.trim().is_empty() {
        return Err("dsh: agent-default-model must select a non-empty provider and model".into());
    }
    Ok(selection)
}

async fn own_host_result<T>(
    host: dsh_host::HostSpine,
    result: Result<T, String>,
) -> Result<(dsh_host::HostSpine, T), String> {
    match result {
        Ok(value) => Ok((host, value)),
        Err(error) => match host.shutdown().await {
            Ok(()) => Err(error),
            Err(shutdown) => Err(format!("{error}; shutdown failed: {shutdown}")),
        },
    }
}

fn headless_outcome(events: &[dsh_session::SessionEvent]) -> Result<String, String> {
    let Some(terminal_event) = events.iter().rev().find(|event| event.type_ == "turn/end") else {
        return Err("dsh: headless model produced no terminal result".to_string());
    };
    let terminal_turn = terminal_event
        .data
        .get("turn")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| "dsh: headless model produced an invalid terminal turn".to_string())?;
    let terminal = terminal_event
        .data
        .get("reason")
        .and_then(|value| serde_json::from_value::<dsh_session::TurnEndReason>(value.clone()).ok());
    let output = events
        .iter()
        .rev()
        .find(|event| {
            event.type_ == "assistant/message"
                && event.data.get("turn").and_then(serde_json::Value::as_u64) == Some(terminal_turn)
        })
        .and_then(|event| event.data.get("message"))
        .and_then(|value| serde_json::from_value::<dsh_llm::Message>(value.clone()).ok())
        .map(|message| {
            message
                .content
                .into_iter()
                .filter_map(|block| match block {
                    dsh_llm::ContentBlock::Text { text } => Some(text),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("")
        })
        .filter(|text| !text.is_empty());
    match (terminal, output) {
        (Some(dsh_session::TurnEndReason::Completed), Some(output)) => Ok(output),
        (Some(dsh_session::TurnEndReason::Error { error }), _) => Err(format!(
            "dsh: headless model failed [{}] {}",
            error.code, error.message
        )),
        (Some(reason), _) => Err(format!(
            "dsh: headless turn ended without assistant text ({})",
            reason.kind()
        )),
        (None, _) => Err("dsh: headless model produced no terminal result".to_string()),
    }
}

#[cfg(test)]
mod web_bind_tests {
    use super::parse_web_launch;
    use super::parse_web_port;

    #[test]
    fn web_port_parser_matches_official_host_rules() {
        use super::parse_web_launch;
        // 0.0.0.0 stays accepted for container images; IPv6 wildcards remain rejected.
        let all = parse_web_launch(&[
            "--host".to_string(),
            "0.0.0.0".to_string(),
            "--port".to_string(),
            "0".to_string(),
        ])
        .expect("0.0.0.0 host parses");
        assert_eq!(all.host, dsh_host::BindHost::AllInterfaces);
        for wildcard in ["::", "[::]"] {
            let error = parse_web_launch(&[
                "--host".to_string(),
                wildcard.to_string(),
                "--port".to_string(),
                "0".to_string(),
            ])
            .expect_err("IPv6 wildcard host must be rejected");
            assert!(error.contains("unspecified (wildcard) address"), "{error}");
        }
        assert_eq!(
            parse_web_port(&[
                "--port".to_string(),
                "4096".to_string(),
                "--host".to_string(),
                "127.0.0.1".to_string(),
            ]),
            Ok(4096)
        );
        // Concrete IPv4/IPv6 literals are accepted, including `=` syntax.
        let ipv4 = parse_web_launch(&["--host=192.168.1.10".to_string(), "--port=0".to_string()])
            .expect("concrete IPv4 host parses");
        assert_eq!(
            ipv4.host,
            dsh_host::BindHost::Address("192.168.1.10".parse().unwrap())
        );
        let ipv6 = parse_web_launch(&["--host".to_string(), "2001:db8::1".to_string()])
            .expect("concrete IPv6 host parses");
        assert_eq!(
            ipv6.host,
            dsh_host::BindHost::Address("2001:db8::1".parse().unwrap())
        );
        let error = parse_web_launch(&["--host".to_string(), "localhost".to_string()])
            .expect_err("non-IP host must fail");
        assert!(error.contains("concrete IPv4 or IPv6 literal"), "{error}");
    }

    #[test]
    fn web_launch_parses_official_flags_and_rejects_invalid_pairs() {
        let launch = parse_web_launch(&[
            "--port=3080".to_string(),
            "--no-open".to_string(),
            "--public-url=https://dsh.example/".to_string(),
            "--tls-cert=cert.pem".to_string(),
            "--tls-key".to_string(),
            "key.pem".to_string(),
        ])
        .expect("official web flags parse");
        assert_eq!(launch.port, 3080);
        assert!(launch.no_open);
        assert_eq!(launch.public_url.as_deref(), Some("https://dsh.example/"));
        assert_eq!(
            launch.tls,
            Some(("cert.pem".to_string(), "key.pem".to_string()))
        );

        let missing_key = parse_web_launch(&["--tls-cert".to_string(), "cert.pem".to_string()])
            .expect_err("unpaired tls options must fail");
        assert!(
            missing_key.contains("--tls-cert and --tls-key must be supplied together"),
            "{missing_key}"
        );
        let not_number = parse_web_launch(&["--port".to_string(), "abc".to_string()])
            .expect_err("non-numeric port must fail");
        assert!(
            not_number.contains("--port must be a number"),
            "{not_number}"
        );
        let unknown =
            parse_web_launch(&["--bogus".to_string()]).expect_err("unknown web option must fail");
        assert!(unknown.contains("unknown option"), "{unknown}");
    }

    #[test]
    fn web_launch_parses_skip_onboarding_switch() {
        let default = parse_web_launch(&["--port=0".to_string()]).expect("default launch parses");
        assert!(!default.skip_onboarding);

        let launch = parse_web_launch(&[
            "--no-open".to_string(),
            "--skip-onboarding".to_string(),
            "--port=0".to_string(),
        ])
        .expect("skip onboarding launch parses");
        assert!(launch.skip_onboarding);
        assert!(launch.no_open);

        let duplicate = parse_web_launch(&[
            "--skip-onboarding".to_string(),
            "--skip-onboarding".to_string(),
        ])
        .expect_err("duplicate skip onboarding must fail");
        assert!(
            duplicate.contains("--skip-onboarding may be specified only once"),
            "{duplicate}"
        );
        assert!(super::WEB_HELP.contains("--skip-onboarding"));
    }

    #[test]
    fn web_launch_parses_repeatable_trusted_hosts() {
        let launch = parse_web_launch(&[
            "--trusted-host".to_string(),
            "app.example".to_string(),
            "--trusted-host".to_string(),
            "tunnel.example:3080".to_string(),
        ])
        .expect("trusted hosts parse");
        assert_eq!(launch.trusted_hosts.len(), 2);
        assert_eq!(
            launch.trusted_hosts[0],
            dsh_host::TrustedHostAuthority::parse("app.example").unwrap()
        );
        assert_eq!(
            launch.trusted_hosts[1],
            dsh_host::TrustedHostAuthority::parse("tunnel.example:3080").unwrap()
        );

        let variadic = parse_web_launch(&[
            "--trusted-host".to_string(),
            "a.example".to_string(),
            "b.example:8443".to_string(),
            "--port".to_string(),
            "3080".to_string(),
        ])
        .expect("variadic trusted hosts parse");
        assert_eq!(variadic.trusted_hosts.len(), 2);
        assert_eq!(variadic.port, 3080);
    }

    #[test]
    fn web_launch_parses_wildcard_and_repeated_trusted_hosts() {
        let launch = parse_web_launch(&[
            "--trusted-host".to_string(),
            "*.example.com".to_string(),
            "--trusted-host".to_string(),
            "**.internal.example:3080".to_string(),
            "--trusted-host".to_string(),
            "api-*.example.com".to_string(),
            "--port".to_string(),
            "3080".to_string(),
        ])
        .expect("wildcard trusted hosts parse");
        assert_eq!(launch.trusted_hosts.len(), 3);
        assert_eq!(
            launch.trusted_hosts[0],
            dsh_host::TrustedHostAuthority::parse("*.example.com").unwrap()
        );
        assert_eq!(
            launch.trusted_hosts[1],
            dsh_host::TrustedHostAuthority::parse("**.internal.example:3080").unwrap()
        );
        assert_eq!(
            launch.trusted_hosts[2],
            dsh_host::TrustedHostAuthority::parse("api-*.example.com").unwrap()
        );
        assert_eq!(launch.port, 3080);

        let variadic = parse_web_launch(&[
            "--trusted-host".to_string(),
            "*.example.com".to_string(),
            "**.internal.example".to_string(),
            "--trusted-host".to_string(),
            "exact.example".to_string(),
        ])
        .expect("variadic wildcard trusted hosts parse");
        assert_eq!(variadic.trusted_hosts.len(), 3);

        let rejected = parse_web_launch(&["--trusted-host".to_string(), "*".to_string()])
            .expect_err("catch-all wildcard must be rejected");
        assert!(
            rejected.contains("bare host[:port] authority"),
            "{rejected}"
        );
    }

    #[test]
    fn web_launch_rejects_malformed_trusted_host() {
        let error = parse_web_launch(&[
            "--trusted-host".to_string(),
            "user@app.example/path".to_string(),
        ])
        .expect_err("malformed trusted host must fail");
        assert!(error.contains("bare host[:port] authority"), "{error}");
        let missing = parse_web_launch(&["--trusted-host".to_string()])
            .expect_err("missing trusted host value must fail");
        assert!(missing.contains("needs a value"), "{missing}");
    }
}

#[cfg(test)]
mod headless_selection_tests {
    use super::*;
    #[tokio::test]
    async fn configured_default_is_used_and_legacy_override_is_explicit() {
        let ctx = Context::root();
        dsh_agent_default_model::AgentDefaultModelConfigService::install(
            &ctx,
            dsh_agent_default_model::AgentDefaultModelConfig {
                provider: "configured-route".into(),
                model: "configured-model".into(),
            },
        );
        let selected = headless_selection(&ctx, None).await.unwrap();
        assert_eq!(
            (selected.provider.as_str(), selected.model.as_str()),
            ("configured-route", "configured-model")
        );
        assert_eq!(headless_selection(&ctx, Some(" ")).await.unwrap(), selected);
        let override_selection = headless_selection(&ctx, Some(" legacy-model "))
            .await
            .unwrap();
        assert_eq!(
            (
                override_selection.provider.as_str(),
                override_selection.model.as_str()
            ),
            (dsh_llm_deepseek::PROVIDER, "legacy-model")
        );
        assert!(override_selection.reasoning_effort.is_none());
    }
    #[tokio::test]
    async fn missing_default_fails_before_starting_a_model_turn() {
        assert!(
            headless_selection(&Context::root(), None)
                .await
                .unwrap_err()
                .contains("agent-default-model")
        );
    }
}
