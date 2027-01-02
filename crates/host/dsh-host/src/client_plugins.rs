//! Boot-payload helpers for optional plugins.
//!
//! External/Web plugin discovery, bundling, caching and `/plugins` resource
//! serving now belong to the Node plugin host (`deepseek-harness-rs-js`'s
//! `runtime-js/plugin-host`): the Rust side only materializes bundled packages
//! into the profile, injects the host's latest `WebBootGraph` into the boot
//! payload and applies the profile's disable graph.

use std::path::Path;

use dsh_app_boot::plugin_profile::{Profile, read_runtime};
use serde_json::{Value, json};

const RETIRED_BUNDLED_PLUGINS: [&str; 1] = ["dsh-task-manager"];

fn remove_retired_bundled(profile: &Path) -> Result<(), String> {
    let profile = Profile::open(profile)?;
    let mut documents = profile.documents()?;
    for name in RETIRED_BUNDLED_PLUGINS {
        if documents
            .manifest
            .get("dependencies")
            .and_then(|value| value.get(name))
            .and_then(Value::as_str)
            != Some("bundled")
        {
            continue;
        }
        let mut changed = documents
            .manifest
            .get_mut("dependencies")
            .and_then(Value::as_object_mut)
            .is_some_and(|deps| deps.remove(name).is_some());
        let before = documents.entries.len();
        documents.entries.retain(|entry| entry["id"] != name);
        changed |= before != documents.entries.len();
        changed |= dsh_app_boot::plugin_profile::package_path(profile.root(), name)?.exists();
        if changed {
            profile.replace(documents.clone(), Some((name, None)))?;
        }
    }
    Ok(())
}

#[cfg(test)]
fn copy_bundled_tree(source: &Path, destination: &Path) -> Result<(), String> {
    std::fs::create_dir_all(destination)
        .map_err(|error| format!("create {}: {error}", destination.display()))?;
    for entry in
        std::fs::read_dir(source).map_err(|error| format!("read {}: {error}", source.display()))?
    {
        let entry = entry.map_err(|error| format!("read bundled plugin: {error}"))?;
        let kind = entry
            .file_type()
            .map_err(|error| format!("stat bundled plugin: {error}"))?;
        let target = destination.join(entry.file_name());
        if kind.is_symlink() {
            return Err(format!(
                "bundled plugin contains a symlink: {}",
                entry.path().display()
            ));
        }
        if kind.is_dir() {
            copy_bundled_tree(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), target)
                .map_err(|error| format!("copy bundled plugin: {error}"))?;
        }
    }
    Ok(())
}

fn bundled_tree_matches(source: &Path, destination: &Path) -> bool {
    let Ok(source_entries) = std::fs::read_dir(source) else {
        return false;
    };
    let Ok(destination_entries) = std::fs::read_dir(destination) else {
        return false;
    };
    let mut source_names = Vec::new();
    for entry in source_entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            return false;
        };
        let name = entry.file_name();
        let target = destination.join(&name);
        let matches = if kind.is_dir() {
            target.is_dir() && bundled_tree_matches(&entry.path(), &target)
        } else if kind.is_file() {
            target.is_file() && std::fs::read(entry.path()).ok() == std::fs::read(&target).ok()
        } else {
            false
        };
        if !matches {
            return false;
        }
        source_names.push(name);
    }
    let mut destination_names = destination_entries
        .flatten()
        .map(|entry| entry.file_name())
        .collect::<Vec<_>>();
    source_names.sort();
    destination_names.sort();
    source_names == destination_names
}

/// Default-enabled roster for official packages staged under `JS_ROOT/plugins`.
///
/// `JS_ROOT/plugins/official-plugins.json` is produced by the JS asset repo
/// (`tools/stage_official_plugins.py`) from the official `base` + `web-app`
/// bundle patches: every staged official package is bundled by default, but
/// only the ones listed as `defaultEnabled: true` take part in the initial
/// graph — the rest are built in and can be switched on from the plugin page.
fn official_default_enabled(bundled_root: &Path) -> std::collections::HashMap<String, bool> {
    let mut map = std::collections::HashMap::new();
    let Ok(raw) = std::fs::read(bundled_root.join("official-plugins.json")) else {
        return map;
    };
    let Ok(doc) = serde_json::from_slice::<Value>(&raw) else {
        return map;
    };
    let Some(entries) = doc.get("entries").and_then(Value::as_array) else {
        return map;
    };
    for row in entries {
        let Some(name) = row.get("name").and_then(Value::as_str) else {
            continue;
        };
        let default_enabled = row
            .get("defaultEnabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        map.insert(name.to_owned(), default_enabled);
    }
    map
}

pub fn materialize_bundled(profile: &Path, bundled_root: &Path) -> Result<(), String> {
    remove_retired_bundled(profile)?;
    let profile = Profile::open(profile)?;
    let mut documents = profile.documents()?;
    if !bundled_root.is_dir() {
        return profile.checkpoint();
    }
    let root = bundled_root;
    let official = official_default_enabled(root);
    // 官方包属于 installation-owned 资产，不登记为 profile 依赖：官方 rc.2 的「已安装」列表只来自
    // profile package.json 的 dependencies，内置/官方包不进这个列表（否则插件页「已安装」会被 152 个
    // 官方包刷屏）。包目录仍复制进 profile node_modules（JS 插件宿主按 plugins.json 条目定位它们）。
    // 旧 profile 里遗留的官方 bundled 依赖在这里一次性清理。
    let mut cleaned_official_dependencies = false;
    if let Some(dependencies) = documents
        .manifest
        .get_mut("dependencies")
        .and_then(Value::as_object_mut)
    {
        for name in official.keys() {
            if dependencies.get(name).and_then(Value::as_str) == Some("bundled") {
                dependencies.remove(name);
                cleaned_official_dependencies = true;
            }
        }
    }
    if cleaned_official_dependencies {
        profile.replace(documents.clone(), None)?;
    }
    for entry in std::fs::read_dir(root).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let Ok(raw) = std::fs::read(entry.path().join("package.json")) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_slice::<Value>(&raw) else {
            continue;
        };
        let Some(name) = manifest["name"].as_str() else {
            continue;
        };
        if documents
            .manifest
            .get("dependencies")
            .and_then(|value| value.get(name))
            .and_then(Value::as_str)
            .is_some_and(|source| source != "bundled")
        {
            continue;
        }
        let is_official = official.contains_key(name);
        let destination = dsh_app_boot::plugin_profile::package_path(profile.root(), name)?;
        let refresh = !bundled_tree_matches(&entry.path(), &destination);
        let mut next = documents.clone();
        if !is_official {
            next.manifest
                .as_object_mut()
                .ok_or("invalid profile manifest")?
                .entry("dependencies")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .ok_or("invalid profile dependencies")?
                .entry(name)
                .or_insert_with(|| json!("bundled"));
        }
        if !has_bundled_entry(&next.entries, name) {
            let disabled = match official.get(name) {
                Some(default_enabled) => !*default_enabled,
                None => matches!(name, "dsh-auto-review" | "dsh-time-context" | "dsh-schedule"),
            };
            next.entries
                .push(json!({"id":name,"name":name,"disabled":disabled}));
        }
        if refresh || next.manifest != documents.manifest || next.entries != documents.entries {
            let source = entry.path();
            profile.replace(
                next.clone(),
                if refresh {
                    Some((name, Some(source.as_path())))
                } else {
                    None
                },
            )?;
            documents = next;
        }
    }
    profile.checkpoint()
}

fn has_bundled_entry(entries: &[Value], name: &str) -> bool {
    entries.iter().any(|row| {
        row["id"] == name
            || row["name"].as_str().and_then(native_client_id) == Some(name)
            || row["group"] == true
                && row["config"]
                    .as_array()
                    .is_some_and(|children| has_bundled_entry(children, name))
    })
}

fn native_client_id(module: &str) -> Option<&'static str> {
    match module {
        "dsh-schedule" | "@deepseek-ai/dsh-schedule" => Some("dsh-schedule"),
        "dsh-time-context" | "@deepseek-ai/dsh-time-context" => Some("dsh-time-context"),
        "dsh-auto-review" | "@deepseek-ai/dsh-experimental-auto-review" => Some("dsh-auto-review"),
        _ => None,
    }
}

pub(crate) fn disabled_plugins(profile: &Path) -> std::collections::HashSet<String> {
    fn collect(
        entries: &[Value],
        parent_disabled: bool,
        disabled: &mut std::collections::HashSet<String>,
    ) {
        for entry in entries {
            let is_disabled = parent_disabled || entry["disabled"] == true;
            if is_disabled {
                if let Some(id) = entry["id"].as_str() {
                    disabled.insert(id.to_owned());
                }
                if let Some(id) = entry["name"].as_str().and_then(native_client_id) {
                    disabled.insert(id.to_owned());
                }
                if let Some(package) = entry["package"].as_str() {
                    disabled.insert(package.to_owned());
                    if let Some(plain) = native_client_id(package) {
                        disabled.insert(plain.to_owned());
                    }
                }
            }
            if entry["group"] == true {
                if let Some(children) = entry["config"].as_array() {
                    collect(children, is_disabled, disabled);
                }
            }
        }
    }
    let mut disabled = std::collections::HashSet::new();
    collect(
        &read_runtime(profile).documents.entries,
        false,
        &mut disabled,
    );
    disabled
}

pub(crate) fn apply_enabled_graph(
    payload: &mut Value,
    disabled: &std::collections::HashSet<String>,
) {
    let Some(entries) = payload.get("entries").and_then(Value::as_array).cloned() else {
        return;
    };
    let mut unavailable = disabled.clone();
    loop {
        let before = unavailable.len();
        for entry in &entries {
            if entry
                .get("inject")
                .and_then(Value::as_array)
                .is_some_and(|deps| {
                    deps.iter()
                        .filter_map(Value::as_str)
                        .any(|id| unavailable.contains(id))
                })
            {
                if let Some(id) = entry.get("id").and_then(Value::as_str) {
                    unavailable.insert(id.to_string());
                }
            }
        }
        if unavailable.len() == before {
            break;
        }
    }
    // Keep the trusted bundle catalog available for live re-enablement.
    payload["availableEntries"] = Value::Array(entries.clone());
    payload["entries"] = Value::Array(
        entries
            .into_iter()
            .filter(|entry| {
                entry
                    .get("id")
                    .and_then(Value::as_str)
                    .is_none_or(|id| !unavailable.contains(id))
            })
            .collect(),
    );
}

/// Merge the Node plugin host's `WebBootGraph` into the boot payload.
///
/// Core prebuilt UI entries from `dist/web/plugins/manifest.json` stay in
/// place. Host-owned Web packages are appended as manageable entries (official
/// combo URLs) and refreshed in place when the id already has a manageable
/// row. Host-managed external entries that vanished from the graph (package
/// uninstalled) are dropped from the payload.
pub fn apply_host_graph(payload: &mut Value, graph: &Value) {
    let Some(entries) = payload.get_mut("entries").and_then(Value::as_array_mut) else {
        return;
    };
    let graph_entries: Vec<Value> = graph
        .get("entries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut host_ids = std::collections::HashSet::new();
    for row in &graph_entries {
        let Some(id) = row.get("id").and_then(Value::as_str) else {
            continue;
        };
        // Skins are retired; profiles that still list the skin center load
        // without it.
        if id == "dsh-skin-center" {
            continue;
        }
        host_ids.insert(id.to_string());
        let inject = row.get("inject").cloned().unwrap_or_else(|| json!([]));
        let immediately = row.get("immediately").and_then(Value::as_bool).unwrap_or(false);
        if let Some(existing) = entries
            .iter_mut()
            .find(|entry| entry.get("id").and_then(Value::as_str) == Some(id))
        {
            if existing.get("manageable").and_then(Value::as_bool) == Some(true) {
                existing["url"] = row.get("url").cloned().unwrap_or(Value::Null);
                existing["rev"] = row.get("rev").cloned().unwrap_or(Value::Null);
                existing["inject"] = inject;
                existing["immediately"] = json!(immediately);
                if let Some(external) = row.get("external") {
                    existing["external"] = external.clone();
                }
                if let Some(isolation) = row.get("isolation") {
                    existing["isolation"] = isolation.clone();
                }
            }
            continue;
        }
        let mut entry = json!({
            "id": id,
            "url": row.get("url").cloned().unwrap_or(Value::Null),
            "rev": row.get("rev").cloned().unwrap_or(Value::Null),
            "inject": inject,
            "immediately": immediately,
            "manageable": true
        });
        if let Some(external) = row.get("external") {
            entry["external"] = external.clone();
        }
        if let Some(isolation) = row.get("isolation") {
            entry["isolation"] = isolation.clone();
        }
        entries.push(entry);
    }
    entries.retain(|entry| {
        let Some(id) = entry.get("id").and_then(Value::as_str) else {
            return true;
        };
        if host_ids.contains(id) {
            return true;
        }
        if entry.get("manageable").and_then(Value::as_bool) != Some(true) {
            return true;
        }
        // Host-owned entries always carry a combo client URL; core prebuilt
        // manifest entries stay (`/plugins/<file>.js`).
        !entry
            .get("url")
            .and_then(Value::as_str)
            .is_some_and(|url| url.contains("client.js"))
    });
    if let Some(batches) = graph.get("batches") {
        payload["batches"] = batches.clone();
    }
    if let Some(rev) = graph.get("rev") {
        payload["webGraphRev"] = rev.clone();
    }
    if let Some(release) = graph.get("release") {
        payload["release"] = release.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsh_app_boot::plugin_profile::Documents;
    use http::Method;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn boot_payload_respects_custom_native_ids_and_disabled_ancestor_groups() {
        let root =
            std::env::temp_dir().join(format!("native-plugin-boot-{}", uuid::Uuid::new_v4()));
        let profile_path = root.join("profiles/web");
        let entries = vec![
            json!({"id":"my-reminders","name":"@deepseek-ai/dsh-schedule","disabled":true}),
            json!({"id":"optional-group","name":"group","group":true,"disabled":true,"config":[
                {"id":"my-clock","name":"@deepseek-ai/dsh-time-context","disabled":false},
                {"id":"nested","name":"group","group":true,"config":[
                    {"id":"my-review","name":"@deepseek-ai/dsh-experimental-auto-review","disabled":false}
                ]}
            ]}),
        ];
        {
            let profile = Profile::open(&profile_path).unwrap();
            profile
                .replace(
                    dsh_app_boot::plugin_profile::Documents {
                        manifest: json!({"dependencies":{}}),
                        entries,
                    },
                    None,
                )
                .unwrap();
        }
        let ctx = cordis::Context::root();
        let host = crate::compose_persistent_host_at(&ctx, &root, Some("web")).unwrap();
        let html = host
            .web_server
            .apply_index_taps("<html><head></head><body></body></html>");
        let raw = html
            .split_once("__DSH_BOOT__\"]=")
            .unwrap()
            .1
            .split_once(";</script>")
            .unwrap()
            .0;
        let mut boot: Value = serde_json::from_str(raw).unwrap();
        // 新架构下 bundle 原生 Web 条目由 Node 宿主图提供；单测环境宿主机未就绪时，
        // 用等价宿主图驱动 apply_host_graph + apply_enabled_graph 同一管线验证启用语义。
        let host_graph = json!({
            "entries": [
                {"id":"dsh-schedule","url":"plugins/??dsh-schedule/client.js&rev=111111111111","rev":"111111111111","immediately":false,"manageable":true},
                {"id":"dsh-time-context","url":"plugins/??dsh-time-context/client.js&rev=222222222222","rev":"222222222222","immediately":false,"manageable":true},
                {"id":"dsh-auto-review","url":"plugins/??dsh-auto-review/client.js&rev=333333333333","rev":"333333333333","immediately":false,"manageable":true}
            ],
            "batches": [{"url":"plugins/??dsh-schedule/client.js,dsh-time-context/client.js,dsh-auto-review/client.js&rev=444444444444","entries":["dsh-schedule","dsh-time-context","dsh-auto-review"]}],
            "rev": "444444444444"
        });
        apply_host_graph(&mut boot, &host_graph);
        let disabled = disabled_plugins(&profile_path);
        apply_enabled_graph(&mut boot, &disabled);
        for id in ["dsh-schedule", "dsh-time-context", "dsh-auto-review"] {
            assert!(
                boot["availableEntries"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|entry| entry["id"] == id),
                "{id} remains available for explicit enablement"
            );
            assert!(
                !boot["entries"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|entry| entry["id"] == id),
                "{id} must not load through a disabled alias or parent group"
            );
        }
        for id in [
            "my-reminders",
            "my-clock",
            "my-review",
            "optional-group",
            "nested",
        ] {
            assert!(disabled.contains(id));
        }
        let response = crate::to_fetch_handler(host.api_proxy.clone()).handle(crate::CarrierRequest {
            method:Method::POST, path:"/api/pluginInventory.getConfig".into(), query:vec![], headers:vec![("content-type".into(),"application/json".into())],
            body:Some(json!({"type":"client-request","rpcId":"custom-plugin-id","method":"pluginInventory.getConfig","payload":{"entryId":"my-reminders"}}).to_string().into_bytes()),
        }).await;
        let crate::CarrierBody::Bytes(bytes) = response.into_body() else {
            panic!("unary result required")
        };
        let response: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(response["result"]["ok"], true, "{response}");
        assert_eq!(response["result"]["value"]["entryId"], "my-reminders");
        host.shutdown().await.unwrap();
        drop(host);
        drop(ctx);
        assert!(
            root.canonicalize()
                .unwrap()
                .starts_with(std::env::temp_dir().canonicalize().unwrap())
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bundled_native_plugin_aliases_in_groups_keep_their_existing_entry() {
        let entries = json!([{"id":"group","group":true,"config":[
            {"id":"custom-reminders","name":"@deepseek-ai/dsh-schedule","disabled":false,"config":{"deliveryHistoryRecords":321}},
            {"id":"custom-clock","name":"@deepseek-ai/dsh-time-context","disabled":true,"config":{"refreshIntervalMs":0}}
        ]}]);
        let rows = entries.as_array().unwrap();
        assert!(has_bundled_entry(rows, "dsh-schedule"));
        assert!(has_bundled_entry(rows, "dsh-time-context"));
        assert!(!has_bundled_entry(rows, "dsh-auto-review"));
    }

    #[test]
    fn explicit_user_package_is_not_removed_as_a_retired_bundled_plugin() {
        let root = std::env::temp_dir().join(format!("keep-user-plugin-{}", uuid::Uuid::new_v4()));
        let package = root.join("node_modules/dsh-task-manager");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(
            root.join("package.json"),
            json!({"dependencies":{"dsh-task-manager":"github:owner/repo#commit"}}).to_string(),
        )
        .unwrap();
        std::fs::write(
            root.join("plugins.json"),
            json!([{"id":"dsh-task-manager","name":"dsh-task-manager","disabled":true}])
                .to_string(),
        )
        .unwrap();
        std::fs::write(package.join("client.js"), b"owned custom package").unwrap();
        remove_retired_bundled(&root).unwrap();
        assert!(package.join("client.js").is_file());
        assert!(
            std::fs::read_to_string(root.join("package.json"))
                .unwrap()
                .contains("github:owner/repo")
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn retired_task_manager_is_removed_from_existing_profile() {
        let profile =
            std::env::temp_dir().join(format!("dsh-retired-task-manager-{}", uuid::Uuid::new_v4()));
        let plugin = profile.join("node_modules").join("dsh-task-manager");
        std::fs::create_dir_all(&plugin).expect("create retired plugin fixture");
        std::fs::write(
            profile.join("package.json"),
            br#"{"dependencies":{"dsh-task-manager":"bundled","keep":"1.0.0"}}"#,
        )
        .expect("write package fixture");
        std::fs::write(
            profile.join("plugins.json"),
            br#"[{"id":"dsh-task-manager","disabled":false},{"id":"keep","disabled":false}]"#,
        )
        .expect("write inventory fixture");

        remove_retired_bundled(&profile).expect("retire bundled plugin");

        let package: Value = serde_json::from_slice(
            &std::fs::read(profile.join("package.json")).expect("read package"),
        )
        .expect("parse package");
        assert!(package["dependencies"].get("dsh-task-manager").is_none());
        assert_eq!(package["dependencies"]["keep"], "1.0.0");
        let inventory: Vec<Value> = serde_json::from_slice(
            &std::fs::read(profile.join("plugins.json")).expect("read inventory"),
        )
        .expect("parse inventory");
        assert_eq!(inventory.len(), 1);
        assert_eq!(inventory[0]["id"], "keep");
        assert!(!plugin.exists());
        std::fs::remove_dir_all(profile).expect("remove fixture");
    }

    #[test]
    fn bundled_client_plugin_refreshes_an_existing_profile_copy() {
        let profile = std::env::temp_dir().join(format!(
            "dsh-bundled-plugin-refresh-{}",
            uuid::Uuid::new_v4()
        ));
        let source = profile.join("source");
        let destination = profile.join("destination");
        std::fs::create_dir_all(source.join("lib")).expect("create source");
        std::fs::create_dir_all(destination.join("lib")).expect("create destination");
        std::fs::write(source.join("package.json"), br#"{"version":"2"}"#)
            .expect("write source manifest");
        std::fs::write(source.join("lib/client.js"), b"new").expect("write source client");
        std::fs::write(destination.join("package.json"), br#"{"version":"1"}"#)
            .expect("write stale manifest");
        std::fs::write(destination.join("lib/client.js"), b"old").expect("write stale client");

        copy_bundled_tree(&source, &destination).expect("refresh bundled plugin");

        assert_eq!(
            std::fs::read(destination.join("package.json")).expect("read manifest"),
            br#"{"version":"2"}"#
        );
        assert_eq!(
            std::fs::read(destination.join("lib/client.js")).expect("read client"),
            b"new"
        );
        std::fs::remove_dir_all(profile).expect("remove fixture");
    }

    /// Given(前提条件): JS_ROOT/plugins 里有官方包（official-plugins.json 标 1 个默认启用、1 个默认不启用）与 1 个 rs 自有插件；
    ///                    旧 profile 里已把官方包登记为 bundled 依赖；
    /// When(触发动作): 宿主启动调用 materialize_bundled；
    /// Then(预期结果): 官方默认启用包 entry 为 enabled，官方未列入默认名单的包 entry 为 disabled=true，
    ///                 rs 自有插件沿用旧规则默认启用并登记为 bundled 依赖；官方包不再出现在 profile dependencies，
    ///                 但包目录仍复制到 profile node_modules 供 JS 插件宿主发现。
    #[test]
    fn bundled_official_defaults_follow_official_roster() {
        let root = std::env::temp_dir().join(format!(
            "dsh-bundled-official-defaults-{}",
            uuid::Uuid::new_v4()
        ));
        let profile = root.join("profiles/web");
        let bundled = root.join("plugins");
        for (dir, manifest) in [
            ("official-a", r#"{"name":"@deepseek-ai/dsh-client-ui-a","version":"1"}"#),
            ("official-b", r#"{"name":"@deepseek-ai/dsh-client-ui-b","version":"1"}"#),
            ("rs-origin", r#"{"name":"dsh-artifacts","version":"1"}"#),
        ] {
            std::fs::create_dir_all(bundled.join(dir)).expect("create bundled package");
            std::fs::write(bundled.join(dir).join("package.json"), manifest).expect("write manifest");
        }
        std::fs::write(
            bundled.join("official-plugins.json"),
            br#"{"entries":[{"name":"@deepseek-ai/dsh-client-ui-a","defaultEnabled":true},{"name":"@deepseek-ai/dsh-client-ui-b","defaultEnabled":false}]}"#,
        )
        .expect("write official roster");
        std::fs::create_dir_all(&profile).expect("create profile");
        std::fs::write(
            profile.join("package.json"),
            json!({"private":true,"dependencies":{
                "@deepseek-ai/dsh-client-ui-a":"bundled",
                "@deepseek-ai/dsh-client-ui-b":"bundled"
            }})
            .to_string(),
        )
        .expect("write legacy profile manifest");

        materialize_bundled(&profile, &bundled).expect("materialize bundled plugins");

        let documents = Profile::open(&profile)
            .expect("open profile")
            .documents()
            .expect("read documents");
        let disabled_of = |name: &str| {
            documents
                .entries
                .iter()
                .find(|row| row["name"] == name)
                .unwrap_or_else(|| panic!("missing entry {name}"))["disabled"]
                .clone()
        };
        assert_eq!(disabled_of("@deepseek-ai/dsh-client-ui-a"), json!(false));
        assert_eq!(disabled_of("@deepseek-ai/dsh-client-ui-b"), json!(true));
        assert_eq!(disabled_of("dsh-artifacts"), json!(false));
        let dependencies = &documents.manifest["dependencies"];
        for name in ["@deepseek-ai/dsh-client-ui-a", "@deepseek-ai/dsh-client-ui-b"] {
            assert!(
                dependencies.get(name).is_none(),
                "{name} is official and must stay out of profile dependencies"
            );
            assert!(
                profile.join("node_modules").join(name).join("package.json").is_file(),
                "{name} package copy stays in node_modules for the JS plugin host"
            );
        }
        assert_eq!(dependencies["dsh-artifacts"], json!("bundled"));
        std::fs::remove_dir_all(root).expect("remove fixture");
    }
}
