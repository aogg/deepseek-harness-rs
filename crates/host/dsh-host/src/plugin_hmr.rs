//! Plugin hot reload (HMR) for the Rust host.
//!
//! Official DSH watches the profile and reloads changed bundles without
//! restarting the process. The Rust host has two halves to keep fresh:
//!
//! * the in-process plugin tree (`plugins.json` entries mounted into the
//!   loader), reconciled here after installs/removes and on profile file
//!   changes;
//! * the Node host sidecar for every plugin type (`plugins.reload` over IPC
//!   re-reads the profile and pushes a fresh `WebBootGraph`; only when the
//!   live reload fails is the sidecar invalidated and respawned).
//!
//! A non-recursive watcher on the profile directory covers manual edits to
//! `package.json`, `plugins.json`, `pnpm-workspace.yaml` and `cordis*.yml`.
//! Plugin operations call [`reconcile`] directly after a successful change.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use cordis::{ArcValue, Context, InjectSpec, Plugin, PluginError};
use dsh_cordis_loader::{EntryOptions, LoaderService};
use parking_lot::Mutex;

static STATE: OnceLock<Mutex<Option<HmrState>>> = OnceLock::new();
static REVISION: AtomicU64 = AtomicU64::new(1);

/// Monotonic profile revision, bumped whenever HMR applies a change.
pub fn revision() -> u64 {
    REVISION.load(Ordering::SeqCst)
}

struct HmrState {
    home: PathBuf,
    profile: String,
    ctx: Context,
    loader: Arc<LoaderService>,
    managed: Vec<String>,
}

pub(crate) struct NoopPlugin;

#[async_trait::async_trait]
impl Plugin for NoopPlugin {
    fn name(&self) -> Option<&'static str> {
        Some("noop")
    }
    fn inject(&self) -> InjectSpec {
        InjectSpec::new([])
    }
    async fn apply(&self, _ctx: &Context, _config: ArcValue) -> Result<(), PluginError> {
        Ok(())
    }
}

fn state_slot() -> &'static Mutex<Option<HmrState>> {
    STATE.get_or_init(|| Mutex::new(None))
}

fn bump_revision() {
    REVISION.fetch_add(1, Ordering::SeqCst);
}

/// Hot-swap the Node sidecar in place: ask the running host to reload its
/// bundle plugins and re-scan the Web client graph. On any failure (host not
/// running, protocol error) fall back to invalidating the process so the next
/// boot/request spawns a fresh host from the updated profile.
async fn reload_node_host(home: &Path, profile: &str) {
    if crate::node_plugin_host::reload_in_place(home, profile)
        .await
        .is_ok()
    {
        return;
    }
    crate::node_plugin_host::invalidate(home);
    crate::node_plugin_host::warmup(home, profile);
}

/// Register the profile for hot reload and start its file watcher.
pub fn install(ctx: &Context, home: &Path, profile: &str, loader: &Arc<LoaderService>) {
    let home = home.canonicalize().unwrap_or_else(|_| home.to_path_buf());
    *state_slot().lock() = Some(HmrState {
        home: home.clone(),
        profile: profile.to_string(),
        ctx: ctx.clone(),
        loader: loader.clone(),
        managed: Vec::new(),
    });
    let handle = tokio::runtime::Handle::try_current().ok();
    let watch_home = home.clone();
    let watch_profile = profile.to_string();
    let _ = std::thread::Builder::new()
        .name("dsh-plugin-hmr".into())
        .spawn(move || watch_profile_changes(watch_home, watch_profile, handle));
}

fn watch_profile_changes(
    home: PathBuf,
    profile: String,
    handle: Option<tokio::runtime::Handle>,
) {
    use notify::{RecursiveMode, Watcher};
    let directory = home.join("profiles").join(&profile);
    if !directory.is_dir() {
        return;
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    let Ok(mut watcher) = notify::recommended_watcher(move |event| {
        let _ = sender.send(event);
    }) else {
        return;
    };
    if watcher.watch(&directory, RecursiveMode::NonRecursive).is_err() {
        return;
    }
    loop {
        let event = match receiver.recv() {
            Ok(Ok(event)) => event,
            Ok(Err(_)) => continue,
            Err(_) => break,
        };
        if !matches!(
            event.kind,
            notify::EventKind::Create(_) | notify::EventKind::Modify(_) | notify::EventKind::Remove(_)
        ) {
            continue;
        }
        let relevant = event.paths.iter().any(|path| {
            matches!(
                path.file_name().and_then(|name| name.to_str()),
                Some("package.json" | "plugins.json" | "pnpm-workspace.yaml")
            ) || path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("cordis"))
        });
        if !relevant {
            continue;
        }
        // Debounce bursts of write events from an editor or pnpm.
        while receiver.recv_timeout(Duration::from_millis(120)).is_ok() {}
        if let Some(handle) = handle.as_ref() {
            let home = home.clone();
            let profile = profile.clone();
            handle.spawn(async move {
                if let Err(error) = reconcile(&home, &profile).await {
                    eprintln!("dsh: plugin hot reload failed: {error}");
                }
            });
        } else {
            bump_revision();
            crate::node_plugin_host::invalidate(&home);
        }
    }
}

/// Reconcile the mounted loader entries with `plugins.json` and hot-reload the
/// Node sidecar. Safe to call after every successful plugin operation.
pub async fn reconcile(home: &Path, profile: &str) -> Result<(), String> {
    bump_revision();
    reload_node_host(home, profile).await;
    let Some(slot) = STATE.get() else {
        return Ok(());
    };
    let (ctx, loader, managed) = {
        let guard = slot.lock();
        let Some(state) = guard.as_ref() else {
            return Ok(());
        };
        if state.profile != profile || state.home != home.canonicalize().unwrap_or_else(|_| home.to_path_buf()) {
            return Ok(());
        }
        (state.ctx.clone(), state.loader.clone(), state.managed.clone())
    };
    let _ = &ctx;
    let profile_dir = home.join("profiles").join(profile);
    let runtime = dsh_app_boot::plugin_profile::read_runtime(&profile_dir);
    let desired = &runtime.documents.entries;
    let desired_ids: HashSet<String> = desired
        .iter()
        .filter_map(|entry| {
            entry
                .get("id")
                .or_else(|| entry.get("name"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .collect();
    let mut kept: Vec<String> = Vec::new();
    for id in managed {
        if !desired_ids.contains(&id) {
            if let Err(error) = loader.tree.remove(&id).await {
                eprintln!("dsh: plugin hot reload could not remove {id}: {error}");
            }
        } else {
            kept.push(id);
        }
    }
    let existing: HashSet<String> = loader.tree.entries().iter().map(|entry| entry.id()).collect();
    for entry in desired {
        let key = entry
            .get("id")
            .or_else(|| entry.get("name"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        if key.is_empty() || existing.contains(&key) {
            continue;
        }
        let Some(name) = entry.get("name").and_then(serde_json::Value::as_str) else {
            continue;
        };
        if !loader.core.builtins.lock().contains_key(name) {
            // Pure Web / external plugin rows only need a Noop host fiber so
            // the loader tree can own enablement state.
            loader.core.register(name, Arc::new(NoopPlugin));
        }
        let options: EntryOptions = serde_json::from_value(entry.clone())
            .map_err(|error| format!("invalid loader entry {key}: {error}"))?;
        match loader.tree.create(options, None, None).await {
            Ok(id) => kept.push(id),
            Err(error) => eprintln!("dsh: plugin hot reload could not mount {key}: {error}"),
        }
    }
    if let Err(error) = loader.tree.await_ready().await {
        eprintln!("dsh: plugin hot reload activation error: {error}");
    }
    if let Some(state) = state_slot().lock().as_mut() {
        state.managed = kept;
    }
    Ok(())
}
