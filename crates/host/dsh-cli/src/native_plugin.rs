use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output};

use dsh_app_boot::plugin_profile::{
    BundlePluginRow, Documents, Profile, copy_package, validate_bundle_package,
};
use dsh_app_boot::plugin_source::PluginSource;
use serde_json::{Map, Value, json};

fn valid_package_name(name: &str) -> bool {
    let parts: Vec<_> = name.split('/').collect();
    match parts.as_slice() {
        [plain] => {
            !matches!(*plain, "" | "." | "..")
                && plain
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        }
        [scope, plain] if scope.starts_with('@') => {
            scope.len() > 1
                && scope[1..]
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
                && !matches!(*plain, "" | "." | "..")
                && plain
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        }
        _ => false,
    }
}

fn package_dir(profile: &Path, name: &str) -> Result<PathBuf, String> {
    if !valid_package_name(name) {
        return Err(format!("dsh: invalid plugin package name {name:?}"));
    }
    let mut path = profile.join("node_modules");
    for part in name.split('/') {
        path.push(part);
    }
    Ok(path)
}

fn read_manifest(path: &Path) -> Result<Value, String> {
    serde_json::from_slice(
        &std::fs::read(path).map_err(|error| format!("read {}: {error}", path.display()))?,
    )
    .map_err(|error| format!("parse {}: {error}", path.display()))
}

fn web_client_export(manifest: &Value) -> Option<&str> {
    if manifest
        .pointer("/dsh/client/platform")
        .and_then(Value::as_str)
        != Some("web")
    {
        return None;
    }
    let export = manifest.get("exports")?.get("./client")?;
    match export {
        Value::String(path) => Some(path),
        Value::Object(object) => object
            .get("default")
            .or_else(|| object.get("browser"))
            .and_then(Value::as_str),
        _ => None,
    }
}

/// Validate `exports["./client"]`: the file must exist inside the package.
/// No extension or size limit is imposed any more: official rc bundles may be
/// arbitrarily large and are streamed by the Node plugin host instead of being
/// read into Rust memory.
fn validate_client_export(root: &Path, export: &str) -> Result<(), String> {
    let relative = export.strip_prefix("./").unwrap_or(export);
    let path = Path::new(relative);
    if path.is_absolute()
        || path.components().any(|part| {
            matches!(
                part,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err("dsh: unsafe plugin client export".to_string());
    }
    let canonical_root = root
        .canonicalize()
        .map_err(|error| format!("canonicalize plugin: {error}"))?;
    let client = root
        .join(path)
        .canonicalize()
        .map_err(|error| format!("plugin client export is missing: {error}"))?;
    if !client.starts_with(&canonical_root) {
        return Err("dsh: plugin client export escapes its package".to_string());
    }
    if !client
        .metadata()
        .map_err(|error| format!("stat plugin client: {error}"))?
        .is_file()
    {
        return Err("dsh: plugin client export is not a file".to_string());
    }
    Ok(())
}

fn validate_web_plugin(root: &Path) -> Result<(String, bool), String> {
    let manifest = read_manifest(&root.join("package.json"))?;
    let name = manifest
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| "dsh: plugin package.json has no name".to_string())?;
    if !valid_package_name(name) {
        return Err(format!(
            "dsh: plugin declares invalid package name {name:?}"
        ));
    }
    let export = web_client_export(&manifest).ok_or_else(|| {
        "dsh: 插件清单缺少 dsh.client.platform=web + exports[\"./client\"] 或 dsh.bundle.patch；Web、Node 与混合插件至少需要其中一项".to_string()
    })?;
    validate_client_export(root, export)?;
    let has_host = manifest.pointer("/dsh/bundle/patch").is_some();
    Ok((name.to_string(), has_host))
}

fn inspect_local_source(profile: &Profile, path: &Path) -> Result<(PathBuf, String, bool, bool), String> {
    let meta = std::fs::symlink_metadata(path).map_err(|error| {
        format!(
            "dsh: 本地插件目录不存在或无法访问 {}: {error}",
            path.display()
        )
    })?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!(
            "dsh: 本地插件来源必须是普通目录（不支持符号链接）: {}",
            path.display()
        ));
    }
    let canonical = path
        .canonicalize()
        .map_err(|error| format!("dsh: 本地插件目录无法解析 {}: {error}", path.display()))?;
    let canonical_profile = profile
        .root()
        .canonicalize()
        .map_err(|error| format!("dsh: 无法解析 Profile 目录: {error}"))?;
    if canonical.starts_with(&canonical_profile) {
        return Err("dsh: 本地插件目录不能位于 Profile 目录内，请使用插件源码目录".to_string());
    }
    let manifest = read_manifest(&canonical.join("package.json"))
        .map_err(|error| format!("dsh: 本地插件目录缺少可读的 package.json：{error}"))?;
    let name = manifest
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| "dsh: plugin package.json has no name".to_string())?
        .to_string();
    if !valid_package_name(&name) {
        return Err(format!("dsh: plugin declares invalid package name {name:?}"));
    }
    let has_web = web_client_export(&manifest).is_some();
    let has_bundle = manifest.pointer("/dsh/bundle/patch").is_some();
    if !has_web && !has_bundle {
        return Err(
            "dsh: 插件清单缺少 dsh.client.platform=web + exports[\"./client\"] 或 dsh.bundle.patch；Web、Node 与混合插件至少需要其中一项".to_string(),
        );
    }
    if has_web {
        let export = web_client_export(&manifest).expect("checked web client export");
        validate_client_export(&canonical, export)?;
    }
    if has_bundle {
        validate_bundle_package(&canonical, &manifest)?;
    }
    Ok((canonical, name, has_web, has_bundle))
}

fn node_program() -> String {
    std::env::var("DSH_NODE_BIN")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "node".to_string())
}

/// Node-host bundle plugins require Node.js 22+ (the JS plugin host shipped in
/// deepseek-harness-rs-js runs on Node 22). Pure Web plugins do not.
fn ensure_node_runtime() -> Result<(), String> {
    let node = node_program();
    let output = Command::new(&node)
        .arg("--version")
        .output()
        .map_err(|error| {
            format!(
                "dsh: 安装 dsh.bundle 插件需要 Node.js 22+（{} 不可用：{error}）；请安装 Node.js 或设置 DSH_NODE_BIN",
                node
            )
        })?;
    if !output.status.success() {
        return Err(format!("dsh: Node.js 运行时不可用（{node} --version 失败）"));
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
            "dsh: 安装 dsh.bundle 插件需要 Node.js 22+，当前为 v{trimmed}；请安装新版本或设置 DSH_NODE_BIN"
        ));
    }
    Ok(())
}

fn add_entry(documents: &mut Documents, name: &str) {
    let legacy = format!("web:{name}");
    let previous = documents
        .entries
        .iter()
        .find(|entry| entry["id"] == name || entry["id"] == legacy)
        .cloned();
    documents
        .entries
        .retain(|entry| entry["id"] != name && entry["id"] != legacy);
    let mut entry = previous.unwrap_or_else(|| json!({"disabled":false}));
    entry["id"] = json!(name);
    entry["name"] = json!(name);
    documents.entries.push(entry);
}

fn add_bundle_entries(documents: &mut Documents, name: &str, rows: &[BundlePluginRow]) {
    let legacy = format!("web:{name}");
    let previous_package = documents
        .entries
        .iter()
        .find(|entry| entry["id"] == name || entry["id"] == legacy)
        .cloned();
    let previous_rows: Map<String, Value> = documents
        .entries
        .iter()
        .filter(|entry| entry["package"] == name)
        .filter_map(|entry| entry["id"].as_str().map(|id| (id.to_string(), entry.clone())))
        .collect();
    documents.entries.retain(|entry| {
        entry["id"] != name && entry["id"] != legacy && entry["package"] != name
    });
    let package_disabled = rows
        .iter()
        .find(|row| row.id == name)
        .map(|row| row.disabled)
        .unwrap_or(false);
    let mut package_entry = previous_package.unwrap_or_else(|| json!({"disabled":false}));
    package_entry["id"] = json!(name);
    package_entry["name"] = json!(name);
    package_entry["package"] = json!(name);
    if package_disabled && package_entry.get("disabled").and_then(Value::as_bool) != Some(true) {
        package_entry["disabled"] = json!(true);
    }
    documents.entries.push(package_entry);
    for row in rows {
        if row.id == name {
            continue;
        }
        let mut entry = previous_rows
            .get(&row.id)
            .cloned()
            .unwrap_or_else(|| json!({"disabled":false}));
        entry["id"] = json!(row.id);
        entry["name"] = json!(row.name);
        entry["package"] = json!(name);
        if row.disabled {
            entry["disabled"] = json!(true);
        }
        documents.entries.push(entry);
    }
}

fn update_documents(
    mut documents: Documents,
    name: &str,
    spec: Option<&str>,
) -> Result<Documents, String> {
    let dependencies = documents
        .manifest
        .as_object_mut()
        .ok_or("invalid profile manifest")?
        .entry("dependencies")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("invalid dependencies")?;
    if let Some(spec) = spec {
        dependencies.insert(name.into(), json!(spec));
    } else {
        dependencies.remove(name);
    }
    if spec.is_some() {
        // 更新安装时保留同名的既有条目（disabled 状态与用户配置），与 `add_entry` 一致
        add_entry(&mut documents, name);
    } else {
        let legacy = format!("web:{name}");
        documents
            .entries
            .retain(|entry| entry["id"] != name && entry["id"] != legacy);
    }
    Ok(documents)
}

fn set_bundle_registered(manifest: &mut Value, name: &str, registered: bool) -> Result<(), String> {
    let object = manifest
        .as_object_mut()
        .ok_or("invalid profile manifest")?;
    if registered {
        let dsh = object.entry("dsh").or_insert_with(|| json!({}));
        let dsh = dsh.as_object_mut().ok_or("invalid dsh manifest section")?;
        let profile = dsh.entry("profile").or_insert_with(|| json!({}));
        let profile = profile.as_object_mut().ok_or("invalid dsh.profile section")?;
        let bundles = profile.entry("bundles").or_insert_with(|| json!([]));
        let bundles = bundles.as_array_mut().ok_or("invalid dsh.profile.bundles")?;
        if !bundles.iter().any(|item| item.as_str() == Some(name)) {
            bundles.push(json!(name));
        }
    } else if let Some(bundles) = object
        .get_mut("dsh")
        .and_then(|dsh| dsh.get_mut("profile"))
        .and_then(|profile| profile.get_mut("bundles"))
        .and_then(Value::as_array_mut)
    {
        bundles.retain(|item| item.as_str() != Some(name));
    }
    Ok(())
}

fn local_plugin_stage(profile: &Profile, path: &Path, staging: &Path) -> Result<(), String> {
    let canonical = inspect_local_source(profile, path)?.0;
    copy_package(&canonical, staging).map_err(|error| format!("dsh: 复制本地插件失败：{error}"))
}

fn pnpm_program() -> &'static str {
    if cfg!(windows) { "pnpm.cmd" } else { "pnpm" }
}

fn run_pnpm(profile: &Path, args: &[&str]) -> Result<Output, String> {
    let mut command = Command::new(pnpm_program());
    command
        .current_dir(profile)
        .args(args)
        .env("NO_COLOR", "1");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    command
        .output()
        .map_err(|error| format!("dsh: failed to run pnpm ({}): {error}", args.join(" ")))
}

fn tail_text(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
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
}

fn combined_output(output: &Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    match (stdout.trim().is_empty(), stderr.trim().is_empty()) {
        (true, true) => String::new(),
        (false, true) => tail_text(stdout.as_bytes()),
        (true, false) => tail_text(stderr.as_bytes()),
        (false, false) => format!("{}\n{}", tail_text(stdout.as_bytes()), tail_text(stderr.as_bytes())),
    }
}

fn strip_ansi(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            output.push(ch);
        }
    }
    output
}

/// Value pnpm leaves for a build script that still needs a decision.
const UNDECIDED_BUILD: &str = "set this to true or false";
/// `allowBuilds` key carrying a git URL credential is never recorded.
fn carries_credential(key: &str) -> bool {
    let Some(at) = key.find("@git+") else {
        return false;
    };
    let url = &key[at + "@git+".len()..];
    let url = url.split_once('#').map(|(head, _)| head).unwrap_or(url);
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    let Some((userinfo, _)) = authority.rsplit_once('@') else {
        return false;
    };
    let (user, password) = userinfo
        .split_once(':')
        .map_or((userinfo, ""), |(user, password)| (user, password));
    !password.is_empty() || !user.is_empty()
}

/// Read the exact `allowBuilds` keys a pnpm run reported as ignored build
/// scripts or as a git-hosted package it refused to prepare (official
/// `blockedBuildNames`).
fn blocked_build_names(output: &str) -> Vec<String> {
    let text = strip_ansi(output);
    let mut names: Vec<String> = Vec::new();
    for line in text.lines() {
        if let Some(position) = line.find("Ignored build scripts:") {
            let rest = &line[position + "Ignored build scripts:".len()..];
            // pnpm 会在名单后追加 `. Run "pnpm approve-builds" ...` 说明句：
            // 先截断说明句，再去掉条目末尾的句号，得到可用于 allowBuilds 的包名
            let list = rest.split(". Run ").next().unwrap_or(rest);
            for part in list.split(',') {
                let name = part.trim().trim_end_matches('.').trim();
                if !name.is_empty() {
                    names.push(name.to_string());
                }
            }
        }
    }
    if let Some(position) = text.find("ERR_PNPM_GIT_DEP_PREPARE_NOT_ALLOWED") {
        let tail = &text[position..];
        if let Some(allow) = tail.find("allowBuilds:") {
            let mut lines = tail[allow + "allowBuilds:".len()..].lines();
            for line in lines.by_ref() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if !line.starts_with(' ') && !line.starts_with('\t') {
                    break;
                }
                if let Some(key) = trimmed.strip_suffix(": true") {
                    let key = key.trim().trim_matches('"').trim_matches('\'');
                    if !key.is_empty() {
                        names.push(key.to_string());
                    }
                    break;
                }
            }
        }
    }
    let mut unique: Vec<String> = Vec::new();
    for raw in names {
        let name = raw.trim();
        if name.is_empty()
            || name.contains('*')
            || name.contains('?')
            || carries_credential(name)
        {
            continue;
        }
        if !unique.iter().any(|existing| existing == name) {
            unique.push(name.to_string());
        }
    }
    unique
}

struct BuildPolicy {
    lines: Vec<String>,
    entries: Vec<(String, String)>,
}
fn parse_policy_line(line: &str) -> Option<(String, String)> {
    let trimmed = line.trim();
    let (key, value) = trimmed.rsplit_once(": ")?;
    let key = key.trim().trim_matches('"').trim_matches('\'');
    if key.is_empty() {
        return None;
    }
    Some((key.to_string(), value.trim().trim_matches('"').trim_matches('\'').to_string()))
}
fn read_build_policy(profile: &Path) -> Result<BuildPolicy, String> {
    let path = profile.join("pnpm-workspace.yaml");
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let lines: Vec<String> = text.lines().map(str::to_string).collect();
    let mut entries = Vec::new();
    let mut inside = false;
    for line in &lines {
        let trimmed = line.trim();
        if !inside {
            if trimmed == "allowBuilds:" {
                inside = true;
            }
            continue;
        }
        if trimmed.is_empty() {
            continue;
        }
        if !line.starts_with(' ') && !line.starts_with('\t') {
            break;
        }
        if trimmed.starts_with('&') || trimmed.starts_with('*') {
            return Err("allowBuilds 不能包含 YAML 锚点或别名".to_string());
        }
        if let Some((key, value)) = parse_policy_line(line) {
            entries.push((key, value));
        }
    }
    Ok(BuildPolicy { lines, entries })
}
fn pending_from_entries(entries: &[(String, String)]) -> Vec<String> {
    entries
        .iter()
        .filter(|(key, value)| {
            !key.contains('*') && !key.contains('?') && value == UNDECIDED_BUILD
        })
        .map(|(key, _)| key.clone())
        .collect()
}
fn write_build_policy(
    profile: &Path,
    updates: &[(String, String)],
    inserts: &[(String, String)],
) -> Result<(), String> {
    let path = profile.join("pnpm-workspace.yaml");
    let policy = read_build_policy(profile)?;
    let mut lines = policy.lines;
    let Some(block) = lines.iter().position(|line| line.trim() == "allowBuilds:") else {
        if !lines.is_empty() && lines.last().is_some_and(|line| !line.trim().is_empty()) {
            lines.push(String::new());
        }
        lines.push("allowBuilds:".into());
        for (key, value) in inserts {
            lines.push(format!("  {key}: {value}"));
        }
        let mut output = lines.join("\n");
        output.push('\n');
        return std::fs::write(&path, output).map_err(|error| format!("dsh: 写入 allowBuilds 失败：{error}"));
    };
    let mut end = block + 1;
    while end < lines.len() {
        let line = &lines[end];
        if line.trim().is_empty() {
            end += 1;
            continue;
        }
        if !line.starts_with(' ') && !line.starts_with('\t') {
            break;
        }
        end += 1;
    }
    let mut present = std::collections::HashSet::new();
    for index in block + 1..end {
        if let Some((key, _)) = parse_policy_line(&lines[index]) {
            present.insert(key.clone());
            if let Some((_, value)) = updates.iter().find(|(update, _)| update == &key) {
                lines[index] = format!("  {key}: {value}");
            }
        }
    }
    let mut insertion_at = end;
    for (key, value) in inserts {
        if !present.contains(key) {
            lines.insert(insertion_at, format!("  {key}: {value}"));
            insertion_at += 1;
        }
    }
    let mut output = lines.join("\n");
    output.push('\n');
    std::fs::write(&path, output).map_err(|error| format!("dsh: 写入 allowBuilds 失败：{error}"))
}

fn record_pending_builds(profile: &Path, output: &str) -> Result<Vec<String>, String> {
    ensure_pnpm_workspace(profile)?;
    let policy = read_build_policy(profile)?;
    let known: Vec<String> = policy.entries.iter().map(|(key, _)| key.clone()).collect();
    let additions: Vec<String> = blocked_build_names(output)
        .into_iter()
        .filter(|name| !known.contains(name))
        .collect();
    if !additions.is_empty() {
        let inserts: Vec<(String, String)> = additions
            .iter()
            .map(|name| (name.clone(), UNDECIDED_BUILD.to_string()))
            .collect();
        write_build_policy(profile, &[], &inserts)?;
    }
    let policy = read_build_policy(profile)?;
    Ok(pending_from_entries(&policy.entries))
}

fn approve_builds(profile: &Path, names: &[String]) -> Result<(), String> {
    if names.is_empty() {
        return Ok(());
    }
    let policy = read_build_policy(profile)?;
    let pending = pending_from_entries(&policy.entries);
    if names.iter().any(|name| !pending.contains(name)) {
        return Err("stale-approval: 待批准的构建脚本已变化，请刷新后重试".to_string());
    }
    let updates: Vec<(String, String)> = names
        .iter()
        .map(|name| (name.clone(), "true".to_string()))
        .collect();
    write_build_policy(profile, &updates, &[])
}

fn ensure_pnpm_workspace(root: &Path) -> Result<(), String> {
    let path = root.join("pnpm-workspace.yaml");
    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
    if text.trim().is_empty() {
        text = "packages:\n  - .\n".to_string();
    }
    if !text.lines().any(|line| line.trim_start().starts_with("packages:")) {
        text = format!("packages:\n  - .\n\n{text}");
    }
    if !text
        .lines()
        .any(|line| line.trim_start().starts_with("nodeLinker:"))
    {
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str("nodeLinker: hoisted\n");
    }
    if !text
        .lines()
        .any(|line| line.trim_start().starts_with("autoInstallPeers:"))
    {
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str("autoInstallPeers: false\n");
    }
    std::fs::write(&path, text).map_err(|error| format!("dsh: 写入 pnpm-workspace.yaml 失败：{error}"))
}

fn pnpm_add(profile: &Path, spec: &str, registry: Option<&str>) -> Result<Output, String> {
    let mut args: Vec<&str> = vec!["add", spec];
    if let Some(registry) = registry {
        args.push("--registry");
        args.push(registry);
    }
    let output = run_pnpm(profile, &args)?;
    // pnpm 可能把安装错误写到 stdout（例如 ERR_PNPM_GIT_DEP_PREPARE_NOT_ALLOWED），
    // 这里合并 stdout/stderr 再匹配，避免只读 stderr 漏掉待批准的构建脚本。
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let pending = if blocked_build_names(&combined).is_empty() {
        Vec::new()
    } else {
        record_pending_builds(profile, &combined)?
    };
    if !pending.is_empty() {
        println!(
            "dsh: pending-builds: {}",
            serde_json::to_string(&pending).unwrap_or_else(|_| "[]".into())
        );
    }
    if output.status.success() {
        return Ok(output);
    }
    let mut message = format!("dsh: pnpm add {spec} failed: {}", combined_output(&output));
    if !pending.is_empty() {
        message.push_str(&format!(
            "\ndsh: 依赖构建脚本待批准：{}；请允许这些脚本后重试",
            pending.join(", ")
        ));
    }
    Err(message)
}

fn installed_name_from_output(
    stdout: &str,
    root: &Path,
    before: &Map<String, Value>,
    after: &Map<String, Value>,
) -> Option<String> {
    let new_keys: Vec<_> = after
        .keys()
        .filter(|key| !before.contains_key(*key))
        .cloned()
        .collect();
    if new_keys.len() == 1 {
        return Some(new_keys[0].clone());
    }
    let mut from_output = None;
    for raw in strip_ansi(stdout).lines() {
        let line = raw.trim();
        let Some(rest) = line.strip_prefix("+ ") else {
            continue;
        };
        let token = rest.split_whitespace().next().unwrap_or("");
        if valid_package_name(token) && root.join("node_modules").join(token).is_dir() {
            from_output = Some(token.to_string());
        }
    }
    from_output
}

fn validate_installed_package(
    root: &Path,
    dependency: &str,
) -> Result<(String, bool, bool, Vec<BundlePluginRow>), String> {
    let directory = package_dir(root, dependency)?;
    let meta = std::fs::symlink_metadata(&directory).map_err(|error| {
        format!(
            "dsh: 已安装的插件目录不可用 {}: {error}",
            directory.display()
        )
    })?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!(
            "dsh: 已安装的插件必须位于 node_modules 的真实目录（不支持符号链接）: {}",
            directory.display()
        ));
    }
    let manifest = read_manifest(&directory.join("package.json"))?;
    let name = manifest
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| "dsh: installed plugin package.json has no name".to_string())?;
    if !valid_package_name(name) {
        return Err(format!(
            "dsh: installed plugin declares invalid package name {name:?}"
        ));
    }
    let has_web = match web_client_export(&manifest) {
        Some(export) => {
            validate_client_export(&directory, export)?;
            true
        }
        None => false,
    };
    let has_bundle = manifest.pointer("/dsh/bundle/patch").is_some();
    if !has_web && !has_bundle {
        return Err(format!(
            "dsh: {name} 不是可安装的 DSH 插件（缺少 dsh.client.platform=web 与 dsh.bundle.patch）"
        ));
    }
    let rows = if has_bundle {
        validate_bundle_package(&directory, &manifest)?
    } else {
        Vec::new()
    };
    Ok((name.to_string(), has_web, has_bundle, rows))
}

fn add_with_pnpm(
    profile: &Profile,
    spec: &str,
    expected_name: Option<&str>,
    operation: &Path,
    registry: Option<&str>,
) -> Result<(), String> {
    let root = profile.root();
    let manifest_path = root.join("package.json");
    let original_text = std::fs::read_to_string(&manifest_path).ok();
    let initial = profile.documents()?;
    let bundled: Vec<(String, Value)> = initial
        .manifest
        .get("dependencies")
        .and_then(Value::as_object)
        .map(|dependencies| {
            dependencies
                .iter()
                .filter(|(_, value)| value.as_str() == Some("bundled"))
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect()
        })
        .unwrap_or_default();
    ensure_pnpm_workspace(root)?;
    let mut temporary = initial.manifest.clone();
    if let Some(dependencies) = temporary
        .get_mut("dependencies")
        .and_then(Value::as_object_mut)
    {
        for (name, _) in &bundled {
            dependencies.remove(name);
        }
    }
    let temporary_text = serde_json::to_string_pretty(&temporary).map_err(|error| error.to_string())?;
    std::fs::write(&manifest_path, temporary_text)
        .map_err(|error| format!("dsh: 准备插件安装失败：{error}"))?;
    let mut newly_installed: Option<String> = None;
    let output = match pnpm_add(root, spec, registry) {
        Ok(output) => output,
        Err(error) => {
            restore_original_manifest(&manifest_path, original_text.as_deref());
            return Err(error);
        }
    };
    let result = (|| {
        let mut documents = profile.documents()?;
        let after_dependencies = documents
            .manifest
            .get("dependencies")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let name = expected_name
            .map(str::to_string)
            .filter(|name| after_dependencies.contains_key(name))
            .or_else(|| {
                let before_dependencies: Map<String, Value> = initial
                    .manifest
                    .get("dependencies")
                    .and_then(Value::as_object)
                    .map(|dependencies| {
                        dependencies
                            .iter()
                            .filter(|(_, value)| value.as_str() != Some("bundled"))
                            .map(|(key, value)| (key.clone(), value.clone()))
                            .collect()
                    })
                    .unwrap_or_default();
                installed_name_from_output(
                    &String::from_utf8_lossy(&output.stdout),
                    root,
                    &before_dependencies,
                    &after_dependencies,
                )
            })
            .ok_or("dsh: pnpm add 完成但无法确定已安装插件名称")?;
        let (package_name, has_web, has_bundle, bundle_rows) =
            validate_installed_package(root, &name)?;
        if has_bundle {
            ensure_node_runtime()?;
        }
        if !initial
            .manifest
            .get("dependencies")
            .and_then(|dependencies| dependencies.get(&package_name))
            .is_some()
        {
            newly_installed = Some(package_name.clone());
        }
        if let Some(dependencies) = documents
            .manifest
            .get_mut("dependencies")
            .and_then(Value::as_object_mut)
        {
            for (bundled_name, value) in bundled {
                dependencies.entry(bundled_name).or_insert(value);
            }
        }
        if has_bundle {
            set_bundle_registered(&mut documents.manifest, &package_name, true)?;
            add_bundle_entries(&mut documents, &package_name, &bundle_rows);
        } else {
            add_entry(&mut documents, &package_name);
        }
        profile.replace_documents(documents)?;
        if has_bundle {
            println!("installed {package_name} (bundle + Web client)");
        } else {
            println!("installed {package_name} (pure Web client)");
        }
        if has_bundle && !has_web {
            println!("dsh: {package_name} has a Node Host bundle without a Web client");
        }
        Ok(())
    })();
    if result.is_err() {
        restore_original_manifest(&manifest_path, original_text.as_deref());
        if let Some(name) = newly_installed {
            let _ = run_pnpm(root, &["remove", &name]);
            restore_original_manifest(&manifest_path, original_text.as_deref());
        }
    }
    let _ = operation;
    result
}

fn restore_original_manifest(path: &Path, original: Option<&str>) {
    if let Some(text) = original {
        let _ = std::fs::write(path, text);
    } else if let Ok(metadata) = std::fs::symlink_metadata(path)
        && metadata.is_file()
    {
        let _ = std::fs::remove_file(path);
    }
}

fn add(profile: &Profile, spec: &str) -> Result<(), String> {
    let spec = spec.trim();
    let source = PluginSource::parse(spec).map_err(|error| format!("dsh: {error}"))?;
    profile.documents()?;
    if let Ok(raw) = std::env::var("DSH_APPROVED_BUILDS") {
        let approved: Vec<String> = serde_json::from_str(&raw)
            .map_err(|error| format!("dsh: 构建脚本批准参数无效：{error}"))?;
        if approved.len() > 64 || approved.iter().any(|name| name.len() > 512 || name.chars().any(char::is_control)) {
            return Err("dsh: 构建脚本批准参数无效".to_string());
        }
        approve_builds(profile.root(), &approved)?;
    }
    let registry = std::env::var("DSH_PLUGIN_REGISTRY")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let operation = profile.operation_dir()?;
    let staging = operation.join("download");
    let result = (|| {
        match &source {
            PluginSource::LocalDir { path } => {
                let (canonical, name, has_web, has_bundle) = inspect_local_source(profile, path)?;
                if has_web && !has_bundle {
                    local_plugin_stage(profile, &canonical, &staging)?;
                    let (name, _) = validate_web_plugin(&staging)?;
                    let documents = update_documents(profile.documents()?, &name, Some(spec))?;
                    profile.replace(documents, Some((&name, Some(&staging))))?;
                    println!("installed {name} (Web client)");
                    return Ok(());
                }
                if has_bundle {
                    ensure_node_runtime()?;
                }
                let pnpm_spec = format!("file:{}", canonical.display());
                return add_with_pnpm(profile, &pnpm_spec, Some(&name), &operation, registry.as_deref());
            }
            PluginSource::Tarball { spec: source_spec, path, .. } => {
                let pnpm_spec = match path {
                    Some(path) => {
                        let meta = std::fs::symlink_metadata(path).map_err(|error| {
                            format!("dsh: 本地 tarball 不存在或无法访问 {}: {error}", path.display())
                        })?;
                        if meta.file_type().is_symlink() || !meta.is_file() {
                            return Err(format!(
                                "dsh: 本地 tarball 必须是普通文件（不支持符号链接）: {}",
                                path.display()
                            ));
                        }
                        let canonical = path.canonicalize().map_err(|error| {
                            format!("dsh: 本地 tarball 无法解析 {}: {error}", path.display())
                        })?;
                        format!("file:{}", canonical.display())
                    }
                    None => source_spec.clone(),
                };
                return add_with_pnpm(profile, &pnpm_spec, None, &operation, registry.as_deref());
            }
            PluginSource::GitHub { spec } => add_with_pnpm(profile, spec, None, &operation, registry.as_deref()),
            PluginSource::Npm { spec, name } => {
                add_with_pnpm(profile, spec, Some(name), &operation, registry.as_deref())
            }
        }
    })();
    if let Err(cleanup) = profile.discard_stage(&operation) {
        if let Err(error) = result {
            return Err(format!("{error}; staging cleanup failed: {cleanup}"));
        }
        eprintln!("dsh: plugin committed; staging cleanup needs retry: {cleanup}");
    }
    result
}

fn missing_remove_dependency_error(manifest: &Value, name: &str) -> Option<String> {
    let dependencies = manifest.get("dependencies").and_then(Value::as_object);
    let empty = dependencies.is_none_or(|dependencies| dependencies.is_empty());
    if empty {
        return Some(format!(
            "[ERR_PNPM_CANNOT_REMOVE_MISSING_DEPS] Cannot remove '{name}': project has no dependencies of any kind"
        ));
    }
    let dependencies = dependencies?;
    if dependencies.contains_key(name) {
        return None;
    }
    let mut available: Vec<&str> = dependencies.keys().map(String::as_str).collect();
    available.sort_unstable();
    Some(format!(
        "[ERR_PNPM_CANNOT_REMOVE_MISSING_DEPS] Cannot remove '{name}': no such dependency found\n\nAvailable dependencies: {}",
        available.join(", ")
    ))
}

fn remove(profile: &Profile, name: &str) -> Result<(), String> {
    let root = profile.root();
    let directory = package_dir(root, name)?;
    let manifest_path = root.join("package.json");
    let original_text = std::fs::read_to_string(&manifest_path).ok();
    let mut documents = profile.documents()?;
    if let Some(error) = missing_remove_dependency_error(&documents.manifest, name) {
        return Err(error);
    }
    let dependency_present = documents
        .manifest
        .get("dependencies")
        .and_then(|dependencies| dependencies.get(name))
        .is_some();
    if dependency_present {
        let bundled: Vec<(String, Value)> = documents
            .manifest
            .get("dependencies")
            .and_then(Value::as_object)
            .map(|dependencies| {
                dependencies
                    .iter()
                    .filter(|(_, value)| value.as_str() == Some("bundled"))
                    .map(|(name, value)| (name.clone(), value.clone()))
                    .collect()
            })
            .unwrap_or_default();
        ensure_pnpm_workspace(root)?;
        let mut temporary = documents.manifest.clone();
        if let Some(dependencies) = temporary
            .get_mut("dependencies")
            .and_then(Value::as_object_mut)
        {
            for (bundled_name, _) in &bundled {
                dependencies.remove(bundled_name);
            }
        }
        let temporary_text = serde_json::to_string_pretty(&temporary).map_err(|error| error.to_string())?;
        std::fs::write(&manifest_path, temporary_text)
            .map_err(|error| format!("dsh: 准备插件卸载失败：{error}"))?;
        let output = match run_pnpm(root, &["remove", name]) {
            Ok(output) if output.status.success() => output,
            Ok(output) => {
                restore_original_manifest(&manifest_path, original_text.as_deref());
                return Err(format!(
                    "dsh: pnpm remove {name} failed: {}",
                    combined_output(&output)
                ));
            }
            Err(error) => {
                restore_original_manifest(&manifest_path, original_text.as_deref());
                return Err(error);
            }
        };
        let _ = output;
        documents = profile.documents()?;
        if let Some(dependencies) = documents
            .manifest
            .get_mut("dependencies")
            .and_then(Value::as_object_mut)
        {
            for (bundled_name, value) in bundled {
                dependencies.entry(bundled_name).or_insert(value);
            }
        }
    }
    let legacy = format!("web:{name}");
    documents.entries.retain(|entry| {
        entry["id"] != name && entry["id"] != legacy && entry["package"] != name
    });
    set_bundle_registered(&mut documents.manifest, name, false)?;
    if let Some(dependencies) = documents
        .manifest
        .get_mut("dependencies")
        .and_then(Value::as_object_mut)
    {
        dependencies.remove(name);
    }
    if std::fs::symlink_metadata(&directory).is_ok() {
        profile.replace(documents, Some((name, None)))?;
    } else {
        profile.replace_documents(documents)?;
    }
    println!("removed {name}");
    Ok(())
}

fn list(profile: &Path) -> Result<(), String> {
    let manifest = read_manifest(&profile.join("package.json"))?;
    let dependencies = manifest
        .get("dependencies")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for (name, spec) in dependencies {
        println!("{name}\t{}", spec.as_str().unwrap_or(""));
    }
    Ok(())
}

pub fn run(profile: &Path, args: &[String]) -> Result<(), String> {
    if args.len() == 1 && args[0] == "list" {
        return list(profile);
    }
    let mut profile = Profile::open(profile)?;
    if let Ok(operation_id) = std::env::var("DSH_PLUGIN_OPERATION_ID") {
        profile.set_operation(dsh_app_boot::plugin_profile::OperationTag {
            operation_id,
            action: args.first().cloned().unwrap_or_default(),
            spec: args.get(1).cloned().unwrap_or_default(),
        })?;
    }
    match args {
        [command, spec] if command == "add" => add(&profile, spec),
        [command, name] if command == "remove" => {
            // Validate before touching the package manager.
            package_dir(profile.root(), name)?;
            remove(&profile, name)
        }
        [command] if command == "list" => list(profile.root()),
        [command] if command == "pending-builds" => {
            let policy = read_build_policy(profile.root())?;
            let pending = pending_from_entries(&policy.entries);
            println!("{}", serde_json::to_string(&pending).unwrap_or_else(|_| "[]".into()));
            Ok(())
        }
        [command] if command == "recover" => {
            profile.restore_last_good()?;
            println!("restored last validated plugin configuration; rejected documents retained");
            Ok(())
        }
        _ => Err("usage: dsh plugin --profile <name> add <npm-spec> | github:owner/repo[#ref] | <absolute-dir> | remove <package> | list | recover".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plugin_upgrade_preserves_disabled_state_and_user_configuration() {
        let documents = Documents {
            manifest: json!({"dependencies":{"demo":"old"},"kept":true}),
            entries: vec![
                json!({"id":"web:demo","name":"demo","disabled":true,"config":{"workspacePanel":"keep"}}),
                json!({"id":"unrelated","name":"unrelated"}),
            ],
        };
        let mut next = documents.clone();
        next.manifest["dependencies"]["demo"] = json!("new");
        add_entry(&mut next, "demo");
        assert_eq!(next.manifest["kept"], true);
        assert_eq!(next.manifest["dependencies"]["demo"], "new");
        let plugin = next
            .entries
            .iter()
            .find(|entry| entry["id"] == "demo")
            .unwrap();
        assert_eq!(plugin["disabled"], true);
        assert_eq!(plugin["config"]["workspacePanel"], "keep");
        assert!(next.entries.iter().any(|entry| entry["id"] == "unrelated"));
    }

    #[test]
    fn blocked_build_names_reads_pnpm_reports() {
        let stderr = "Add the package to \"allowBuilds\" in your project's pnpm-workspace.yaml to allow it to run scripts. For example:\nERR_PNPM_GIT_DEP_PREPARE_NOT_ALLOWED\nallowBuilds:\n  dsh-context@https://codeload.github.com/bowenliang123/dsh-context/tar.gz/abc: true\n";
        assert_eq!(
            blocked_build_names(stderr),
            vec!["dsh-context@https://codeload.github.com/bowenliang123/dsh-context/tar.gz/abc".to_string()]
        );
        let ignored = "Ignored build scripts: esbuild, sharp. Run \"pnpm approve-builds\" to pick which dependencies should be allowed to run scripts.";
        assert_eq!(blocked_build_names(ignored), vec!["esbuild".to_string(), "sharp".to_string()]);
    }

    fn scratch(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "dsh-native-plugin-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn plugin_dir(root: &Path, name: &str, web: bool) {
        std::fs::create_dir_all(root.join("lib")).unwrap();
        let manifest = if web {
            json!({
                "name": name,
                "dsh": {"client": {"platform": "web"}},
                "exports": {"./client": "./lib/client.js"}
            })
        } else {
            json!({"name": name})
        };
        std::fs::write(
            root.join("package.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(root.join("lib/client.js"), "console.log('demo');").unwrap();
    }

    #[test]
    fn add_local_directory_installs_snapshot_and_preserves_state_on_update() {
        let scratch = scratch("local-add");
        let profile_root = scratch.join("profile");
        std::fs::create_dir_all(&profile_root).unwrap();
        std::fs::write(
            profile_root.join("package.json"),
            r#"{"private":true,"dependencies":{}}"#,
        )
        .unwrap();
        let source = scratch.join("demo-plugin");
        plugin_dir(&source, "demo-plugin", true);
        let spec = format!("file:{}", source.display());
        run(&profile_root, &["add".into(), spec.clone()]).unwrap();
        let installed = profile_root.join("node_modules/demo-plugin/lib/client.js");
        assert_eq!(
            std::fs::read_to_string(&installed).unwrap(),
            "console.log('demo');"
        );
        let documents = Profile::open(&profile_root).unwrap().documents().unwrap();
        assert_eq!(
            documents.manifest["dependencies"]["demo-plugin"],
            spec.as_str()
        );
        let mut entries = documents.entries.clone();
        entries[0]["disabled"] = json!(true);
        Profile::open(&profile_root)
            .unwrap()
            .replace(
                Documents {
                    manifest: documents.manifest,
                    entries,
                },
                None,
            )
            .unwrap();
        plugin_dir(&source, "demo-plugin", true);
        std::fs::write(source.join("lib/client.js"), "console.log('v2');").unwrap();
        run(&profile_root, &["add".into(), spec]).unwrap();
        let after = Profile::open(&profile_root).unwrap().documents().unwrap();
        let row = after
            .entries
            .iter()
            .find(|entry| entry["id"] == "demo-plugin")
            .unwrap();
        assert_eq!(row["disabled"], true);
        assert_eq!(
            std::fs::read_to_string(installed).unwrap(),
            "console.log('v2');"
        );
        drop(after);
        std::fs::remove_dir_all(scratch).unwrap();
    }

    #[test]
    fn add_local_directory_rejects_relative_symlink_and_non_web_sources() {
        let scratch = scratch("local-reject");
        let profile_root = scratch.join("profile");
        std::fs::create_dir_all(&profile_root).unwrap();
        std::fs::write(
            profile_root.join("package.json"),
            r#"{"private":true,"dependencies":{}}"#,
        )
        .unwrap();
        let plugin = scratch.join("plugin");
        plugin_dir(&plugin, "demo-plugin", true);
        let error = run(&profile_root, &["add".into(), "./plugin".into()]).unwrap_err();
        assert!(error.contains("绝对路径"), "{error}");
        let missing = scratch.join("missing");
        let error = run(
            &profile_root,
            &["add".into(), missing.to_string_lossy().into_owned()],
        )
        .unwrap_err();
        assert!(error.contains("不存在"), "{error}");
        let inside = profile_root.join("inside");
        plugin_dir(&inside, "inside-plugin", true);
        let error = run(
            &profile_root,
            &["add".into(), inside.to_string_lossy().into_owned()],
        )
        .unwrap_err();
        assert!(error.contains("Profile 目录"), "{error}");
        let host_only = scratch.join("host-only");
        plugin_dir(&host_only, "host-only", false);
        let error = run(
            &profile_root,
            &["add".into(), host_only.to_string_lossy().into_owned()],
        )
        .unwrap_err();
        assert!(
            error.contains("dsh.client.platform=web") && error.contains("dsh.bundle.patch"),
            "{error}"
        );
        #[cfg(unix)]
        {
            let link = scratch.join("link-plugin");
            std::os::unix::fs::symlink(&plugin, &link).unwrap();
            let error = run(
                &profile_root,
                &["add".into(), link.to_string_lossy().into_owned()],
            )
            .unwrap_err();
            assert!(error.contains("符号链接"), "{error}");
        }
        std::fs::remove_dir_all(scratch).unwrap();
    }

    #[test]
    fn remove_missing_dependency_matches_official_pnpm_error() {
        let empty = json!({"private":true,"dependencies":{}});
        assert_eq!(
            missing_remove_dependency_error(&empty, "dsh-context").as_deref(),
            Some("[ERR_PNPM_CANNOT_REMOVE_MISSING_DEPS] Cannot remove 'dsh-context': project has no dependencies of any kind")
        );
        let no_field = json!({"private":true});
        assert_eq!(
            missing_remove_dependency_error(&no_field, "dsh-context").as_deref(),
            Some("[ERR_PNPM_CANNOT_REMOVE_MISSING_DEPS] Cannot remove 'dsh-context': project has no dependencies of any kind")
        );
        let populated = json!({"dependencies":{"zeta":"file:/tmp/z","alpha":"file:/tmp/a"}});
        assert_eq!(
            missing_remove_dependency_error(&populated, "dsh-context").as_deref(),
            Some("[ERR_PNPM_CANNOT_REMOVE_MISSING_DEPS] Cannot remove 'dsh-context': no such dependency found\n\nAvailable dependencies: alpha, zeta")
        );
        assert_eq!(missing_remove_dependency_error(&populated, "alpha"), None);

        let scratch = scratch("remove-missing");
        let profile_root = scratch.join("profile");
        std::fs::create_dir_all(&profile_root).unwrap();
        let manifest = r#"{"private":true,"dependencies":{}}"#;
        std::fs::write(profile_root.join("package.json"), manifest).unwrap();
        let error = run(&profile_root, &["remove".into(), "dsh-context".into()]).unwrap_err();
        assert!(error.contains("project has no dependencies of any kind"), "{error}");
        assert_eq!(
            std::fs::read_to_string(profile_root.join("package.json")).unwrap(),
            manifest
        );
        std::fs::remove_dir_all(scratch).unwrap();
    }
}