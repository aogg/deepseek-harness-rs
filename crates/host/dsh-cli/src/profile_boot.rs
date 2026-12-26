//! Shared profile boot for every `dsh` surface (TS
//! `apps/cli/src/profile-boot.ts`): resolve the profile, stack its patch
//! layers (bundle layers in `dsh.profile.bundles` order, the profile's own
//! `cordis.patch.yml`, the home-level user layer, `--patch` overlays, the
//! telemetry switch), and mount the tree over the profile's empty root
//! config.
//!
//! # Deviations
//!
//! - The shipped agent-preset root overlay is skipped (no
//!   `dsh-agent-presets` crate exists yet).
//! - `DSH_TELEMETRY_DISABLED` is passed in by the caller instead of read
//!   from the process environment (test isolation).
//! - Dynamic JavaScript loader plugins and the concrete HMR filesystem
//!   provider remain outside the static Rust profile surface.

use std::path::{Path, PathBuf};

use dsh_app_boot::{
    PROFILE_PATCH_FILENAME, PatchOptions, Profile, compose_entries, init_profile,
    load_optional_patches, load_overlay_patches, profile_templates, resolve_profile_dir,
};
use indexmap::IndexMap;
use serde_json::Value;

/// The launcher's diagnostic prefix.
pub const NAME: &str = "dsh";

/// Root config filename inside a profile directory.
pub const PROFILE_ROOT_FILENAME: &str = "cordis.yml";

/// The empty root entry list every profile tree patches over.
pub const PROFILE_ROOT_CONFIG: &str = "# dsh profile root — an empty entry list. The tree is composed as patches:\n\
# each bundle in package.json's dsh.profile.bundles, then cordis.patch.yml, then any\n\
# --patch overlays. Edit cordis.patch.yml, not this file.\n\
[]\n";

/// The session-telemetry row id the DSH_TELEMETRY_DISABLED switch targets.
const TELEMETRY_ROW_ID: &str = "session-telemetry-otel";

/// The agent-presets row id the shipped-root overlay targets.
pub const AGENT_PRESETS_ROW_ID: &str = "agent-presets";

/// The shipped preset root beside this app's config (TS
/// `SHIPPED_PRESET_ROOT`, `apps/cli/config/agent-presets` beside the
/// package). Anchored to the manifest, not the process cwd, so profile
/// boots from any working directory resolve the same root.
pub fn shipped_preset_root() -> String {
    let adjacent = std::env::current_exe()
        .ok()
        .and_then(|path| {
            path.parent()
                .map(|parent| parent.join("config/agent-presets"))
        })
        .filter(|path| path.exists());
    adjacent
        .unwrap_or_else(|| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../config/agent-presets")
        })
        .to_string_lossy()
        .into_owned()
}

/// Resolve the shipped preset root into its boot patch (TS
/// `composeProfile`): the SHIPPED root is the part of the roster only this
/// app can resolve, so it rides a top overlay; the writable root the roster
/// appends is `dsh-agent-presets`' own (its `include_user_root`), so a
/// launcher that never reaches this patch still finds a person's presets.
/// The existing row config survives — only `roots` is replaced.
pub fn resolve_agent_presets_patch(row: Option<&Value>) -> Option<PatchOptions> {
    let row = row?;
    let mut config = row
        .get("config")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    config.insert(
        "roots".to_string(),
        serde_json::json!([{ "path": shipped_preset_root(), "trust": "system" }]),
    );
    let mut patch = IndexMap::new();
    patch.insert(
        "id".to_string(),
        Value::String(AGENT_PRESETS_ROW_ID.to_string()),
    );
    patch.insert("config".to_string(), Value::Object(config));
    Some(patch)
}

/// The home-level user patch layer (`$DSH_HOME/cordis.patch.yml`), applied
/// over every profile's own layer (TS `homePatchPath`).
pub fn home_patch_path(home: &Path) -> PathBuf {
    home.join(PROFILE_PATCH_FILENAME)
}

/// Resolve the telemetry opt-out switch into its boot patch (TS
/// `resolveTelemetryPatch`): ANY non-empty value (including `'0'`/`'false'`)
/// disables — a privacy switch prefers off-by-mistake. A composition without
/// the telemetry row exports nothing, so the switch is then trivially
/// satisfied.
pub fn resolve_telemetry_patch(disabled_env: Option<&str>, has_row: bool) -> Option<PatchOptions> {
    let disabled = disabled_env.unwrap_or_default();
    if disabled.is_empty() || !has_row {
        return None;
    }
    let mut patch = IndexMap::new();
    patch.insert(
        "id".to_string(),
        Value::String(TELEMETRY_ROW_ID.to_string()),
    );
    patch.insert("disabled".to_string(), Value::Bool(true));
    Some(patch)
}

/// Replace a custom profile with a fresh copy of one shipped template
/// (TS `initializeProfileFromDefault`). The copy is assembled in a hidden
/// staging directory beside the target; only then is any previous target
/// moved aside and replaced.
pub fn initialize_profile_from_default(
    name: &str,
    from_default: &str,
    home: &Path,
) -> Result<(), String> {
    let dir = resolve_profile_dir(name, home)?;
    let templates = profile_templates();
    let Some(template) = templates.get(from_default) else {
        let mut expected: Vec<String> =
            templates.keys().map(|value| format!("{value:?}")).collect();
        expected.sort();
        return Err(format!(
            "{NAME}: unknown default profile {from_default:?}; expected one of {}",
            expected.join(", ")
        ));
    };
    if let Some(shipped) = templates
        .keys()
        .find(|shipped| shipped.eq_ignore_ascii_case(name))
    {
        return Err(format!(
            "{NAME}: profile {name:?} names shipped profile {shipped:?} and cannot be a custom profile target; omit --from-default-profile to use it"
        ));
    }
    let parent = dir
        .parent()
        .ok_or_else(|| format!("{NAME}: profile directory has no parent: {}", dir.display()))?;
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("{NAME}: cannot create profiles directory: {error}"))?;
    let staging = parent.join(format!(
        ".{name}.staging-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir(&staging)
        .map_err(|error| format!("{NAME}: cannot create profile staging: {error}"))?;
    let previous = staging.join("previous");
    let fresh = staging.join("new").join(name);
    let bundles: Vec<String> = template
        .iter()
        .map(|bundle| (*bundle).to_string())
        .collect();
    let result = (|| -> Result<(), String> {
        init_profile(&fresh, &bundles)
            .map_err(|error| format!("{NAME}: cannot initialize profile {name:?}: {error}"))?;
        let mut moved = false;
        match std::fs::rename(&dir, &previous) {
            Ok(()) => moved = true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "{NAME}: cannot move previous profile aside: {error}"
                ));
            }
        }
        if let Err(error) = std::fs::rename(&fresh, &dir) {
            if dir.exists() {
                let _ = std::fs::remove_dir_all(&previous);
                return Err(format!(
                    "{NAME}: profile {name:?} was recreated concurrently at {}",
                    dir.display()
                ));
            }
            if moved {
                if let Err(restore) = std::fs::rename(&previous, &dir) {
                    return Err(format!(
                        "{NAME}: profile replacement failed and {} could not be restored from {}: {restore}",
                        dir.display(),
                        previous.display()
                    ));
                }
            }
            return Err(format!("{NAME}: cannot install profile {name:?}: {error}"));
        }
        Ok(())
    })();
    if result.is_ok() || !previous.exists() {
        if let Err(error) = std::fs::remove_dir_all(&staging)
            && result.is_ok()
        {
            eprintln!(
                "{NAME}: replaced profile {name:?} but could not remove {}: {error}",
                staging.display()
            );
        }
    }
    result
}

fn not_initialized_message(name: &str) -> String {
    format!(
        "{NAME}: profile {name:?} does not exist; create it with 'dsh plugin --profile {name} add <package>'"
    )
}

/// Load a resolved profile and (re)write the empty root config (TS
/// `prepareProfile`). The root is always rewritten: the whole composition
/// is patch layers, and the loader's tree write-back can bake composed rows
/// into this file — which would duplicate every bundle insert on the next
/// boot. `user_layer` false skips parsing `cordis.patch.yml` (the dump's
/// recovery diagnostic for a broken user layer).
pub fn prepare_profile(name: &str, home: &Path) -> Result<Profile, String> {
    prepare_profile_with_user_layer(name, home, true)
}

fn prepare_with_from_default(
    name: &str,
    home: &Path,
    user_layer: bool,
    from_default: Option<&str>,
) -> Result<Profile, String> {
    if let Some(from_default) = from_default {
        initialize_profile_from_default(name, from_default, home)?;
    }
    prepare_profile_with_user_layer(name, home, user_layer)
}

/// Full Node-compatible profile preparation used by launchers that carry the
/// installed app package.json anchor. It heals the shared module fallback
/// before applying installation-first/profile-second bundle resolution.
pub fn prepare_profile_with_install_anchor(
    name: &str,
    home: &Path,
    user_layer: bool,
    install_anchor: &Path,
) -> Result<Profile, String> {
    dsh_app_boot::heal_profiles_module_fallback(install_anchor, home)?;
    let dir = resolve_profile_dir(name, home)?;
    if !dir.join("package.json").exists() {
        let template = profile_templates()
            .get(name)
            .ok_or_else(|| not_initialized_message(name))?;
        init_profile(
            &dir,
            &template
                .iter()
                .map(|bundle| (*bundle).to_string())
                .collect::<Vec<_>>(),
        )?;
    }
    let profile = dsh_app_boot::load_profile_with_anchors(
        name,
        home,
        user_layer,
        Some(install_anchor),
        NAME,
    )?;
    std::fs::write(profile.dir.join(PROFILE_ROOT_FILENAME), PROFILE_ROOT_CONFIG)
        .map_err(|error| format!("{NAME}: cannot write profile root config: {error}"))?;
    Ok(profile)
}

/// [`prepare_profile`] with the TS `userLayer` switch.
pub fn prepare_profile_with_user_layer(
    name: &str,
    home: &Path,
    user_layer: bool,
) -> Result<Profile, String> {
    let dir = resolve_profile_dir(name, home)?;
    if !dir.join("package.json").exists() {
        let template = profile_templates()
            .get(name)
            .ok_or_else(|| not_initialized_message(name))?;
        let bundles = template
            .iter()
            .map(|bundle| (*bundle).to_string())
            .collect::<Vec<_>>();
        init_profile(&dir, &bundles)
            .map_err(|error| format!("{NAME}: cannot initialize profile {name:?}: {error}"))?;
    }
    let profile = dsh_app_boot::load_profile_with_user_layer(name, home, user_layer)?;
    std::fs::write(profile.dir.join(PROFILE_ROOT_FILENAME), PROFILE_ROOT_CONFIG)
        .map_err(|error| format!("{NAME}: cannot write profile root config: {error}"))?;
    Ok(profile)
}

/// One profile's patch layers (application order) and the row index of its
/// pre-flag composition (TS `ComposedProfile`).
#[derive(Debug)]
pub struct ComposedProfile {
    pub profile: Profile,
    /// Bundle layers concatenated — the part below the user layers on a live
    /// reload.
    pub bundle_patches: Vec<PatchOptions>,
    /// The home-level user layer, applied after the profile's own.
    pub home_patches: Vec<PatchOptions>,
    /// Layers above the user layers on a live reload: `--patch` overlays and
    /// the telemetry switch.
    pub overlays: Vec<PatchOptions>,
    /// id → row of the composed tree (bundles + user layers + overlays).
    pub rows: IndexMap<String, Value>,
}

/// The full patch stack of one composed profile, in application order (TS
/// `allPatches`).
pub fn all_patches(composed: &ComposedProfile) -> Vec<PatchOptions> {
    let mut patches = Vec::new();
    patches.extend(composed.bundle_patches.iter().cloned());
    patches.extend(composed.profile.patches.iter().cloned());
    patches.extend(composed.home_patches.iter().cloned());
    patches.extend(composed.overlays.iter().cloned());
    patches
}

/// Recomposition for the live user layers: bundle layers below, overlays
/// above, so a user edit can never displace them. Both user files are
/// re-read per generation (TS `composeLive`); Rust `IndexMap` clones are
/// deep, so the TS insert-aliasing concern does not apply.
pub fn compose_live(composed: &ComposedProfile, home: &Path) -> Result<Vec<PatchOptions>, String> {
    let mut patches = Vec::new();
    patches.extend(composed.bundle_patches.iter().cloned());
    patches.extend(load_optional_patches(NAME, &composed.profile.patch_path)?.unwrap_or_default());
    patches.extend(load_optional_patches(NAME, &home_patch_path(home))?.unwrap_or_default());
    patches.extend(composed.overlays.iter().cloned());
    Ok(patches)
}

/// Load `name` and compose its effective patch stack (TS `composeProfile`):
/// bundle layers in `dsh.profile.bundles` order, the profile's user layer,
/// the home-level user layer (machine-local, outranks the per-profile
/// layer), `--patch` overlays, then the telemetry switch.
pub fn compose_profile(
    name: &str,
    patch_files: &[String],
    home: &Path,
    telemetry_env: Option<&str>,
) -> Result<ComposedProfile, String> {
    compose_profile_with_from_default(name, None, patch_files, home, telemetry_env)
}

pub fn compose_profile_with_from_default(
    name: &str,
    from_default: Option<&str>,
    patch_files: &[String],
    home: &Path,
    telemetry_env: Option<&str>,
) -> Result<ComposedProfile, String> {
    compose_profile_from_prepared(
        prepare_with_from_default(name, home, true, from_default)?,
        patch_files,
        home,
        telemetry_env,
    )
}

pub fn compose_profile_with_install_anchor(
    name: &str,
    patch_files: &[String],
    home: &Path,
    telemetry_env: Option<&str>,
    install_anchor: &Path,
) -> Result<ComposedProfile, String> {
    compose_profile_with_install_anchor_and_from_default(
        name,
        None,
        patch_files,
        home,
        telemetry_env,
        install_anchor,
    )
}

pub fn compose_profile_with_install_anchor_and_from_default(
    name: &str,
    from_default: Option<&str>,
    patch_files: &[String],
    home: &Path,
    telemetry_env: Option<&str>,
    install_anchor: &Path,
) -> Result<ComposedProfile, String> {
    if let Some(from_default) = from_default {
        initialize_profile_from_default(name, from_default, home)?;
    }
    compose_profile_from_prepared(
        prepare_profile_with_install_anchor(name, home, true, install_anchor)?,
        patch_files,
        home,
        telemetry_env,
    )
}

fn compose_profile_from_prepared(
    profile: Profile,
    patch_files: &[String],
    home: &Path,
    telemetry_env: Option<&str>,
) -> Result<ComposedProfile, String> {
    let home_patches = load_optional_patches(NAME, &home_patch_path(home))?.unwrap_or_default();
    let mut overlays: Vec<PatchOptions> = Vec::new();
    for file in patch_files {
        let absolute = std::path::absolute(Path::new(file))
            .map_err(|error| format!("{NAME}: cannot resolve overlay {file}: {error}"))?;
        overlays.extend(load_overlay_patches(NAME, &absolute)?);
    }
    let bundle_patches: Vec<PatchOptions> = profile
        .layers
        .iter()
        .flat_map(|layer| layer.patches.iter().cloned())
        .collect();
    let rows = compose_entries(&[
        bundle_patches.clone(),
        profile.patches.clone(),
        home_patches.clone(),
        overlays.clone(),
    ])?;
    let mut row_map: IndexMap<String, Value> = IndexMap::new();
    for row in &rows {
        if let Some(id) = row.get("id").and_then(Value::as_str) {
            row_map.insert(id.to_string(), row.clone());
        }
    }
    let mut composed_overlays = overlays;
    // The shipped preset root overlay sits above every user layer (TS
    // composeProfile pushes it after the --patch overlays).
    if let Some(patch) = resolve_agent_presets_patch(row_map.get(AGENT_PRESETS_ROW_ID)) {
        composed_overlays.push(patch);
    }
    if let Some(patch) =
        resolve_telemetry_patch(telemetry_env, row_map.contains_key(TELEMETRY_ROW_ID))
    {
        composed_overlays.push(patch);
    }
    Ok(ComposedProfile {
        profile,
        bundle_patches,
        home_patches,
        overlays: composed_overlays,
        rows: row_map,
    })
}

/// Print a profile composition with comments naming each source file and
/// patch layer (TS `runDumpConfig`): compose the profile's patch layers
/// through the include plugin's patch algorithm without booting or
/// evaluating `!!js`. Returns the rendered YAML document and the skipped-
/// patch warnings (TS writes them to stderr).
pub fn run_dump_config(
    profile_name: &str,
    from_default_profile: Option<&str>,
    default_only: bool,
    patches: &[String],
    home: &Path,
) -> Result<(String, Vec<String>), String> {
    if let Some(from_default) = from_default_profile {
        initialize_profile_from_default(profile_name, from_default, home)?;
    }
    let loaded = prepare_profile_with_user_layer(profile_name, home, !default_only)?;
    let mut layers: Vec<dsh_app_boot::ConfigDumpLayer> = loaded
        .layers
        .iter()
        .map(|layer| dsh_app_boot::ConfigDumpLayer {
            label: layer.package_name.clone(),
            patches: layer.patches.clone(),
        })
        .collect();
    if !default_only {
        if loaded.patch_path.exists() {
            layers.push(dsh_app_boot::ConfigDumpLayer {
                label: loaded.patch_path.display().to_string(),
                patches: loaded.patches.clone(),
            });
        }
        let home_file = home_patch_path(home);
        if let Some(home_patches) = load_optional_patches(NAME, &home_file)? {
            layers.push(dsh_app_boot::ConfigDumpLayer {
                label: home_file.display().to_string(),
                patches: home_patches,
            });
        }
        for file in patches {
            let absolute = std::path::absolute(Path::new(file))
                .map_err(|error| format!("{NAME}: cannot resolve overlay {file}: {error}"))?;
            layers.push(dsh_app_boot::ConfigDumpLayer {
                label: absolute.display().to_string(),
                patches: load_overlay_patches(NAME, &absolute)?,
            });
        }
    }
    let mut warnings: Vec<String> = Vec::new();
    let dump = dsh_app_boot::render_config_dump(
        NAME,
        &loaded.dir.join(PROFILE_ROOT_FILENAME),
        &layers,
        &mut |line| warnings.push(line.to_string()),
    )?;
    Ok((dump, warnings))
}

/// Print profile-entry JSON Schema without mounting the profile (TS
/// `runDumpConfigSchema`). Rust composes the static entry list so the schema
/// reports the profile's current ids/names; plugin-owned config schemas are
/// represented by the permissive `unknownConfig` branch because the static
/// runtime does not evaluate JavaScript schema declarations.
pub fn run_dump_config_schema(
    profile_name: &str,
    from_default_profile: Option<&str>,
    patches: &[String],
    home: &Path,
) -> Result<String, String> {
    let composed =
        compose_profile_with_from_default(profile_name, from_default_profile, patches, home, None)?;
    let entries: Vec<Value> = composed
        .rows
        .values()
        .enumerate()
        .map(|(index, row)| {
            serde_json::json!({
                "path": format!("/{index}"),
                "id": row.get("id").cloned().unwrap_or(Value::Null),
                "name": row.get("name").cloned().unwrap_or(Value::Null),
                "status": "absent",
                "configRef": "#/$defs/unknownConfig"
            })
        })
        .collect();
    let schema = serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": format!("Cordis configuration for profile {profile_name}"),
        "description": "Describes the parsed entry-list YAML printed by --dump-config. Use $defs.patchList for a profile/home/CLI overlay. Expression results, service dependencies, plugin startup checks, and sequence-dependent patch targets still require runtime validation.",
        "$comment": "Bundle, profile, home, and CLI layers apply in that order. A patch config replaces the whole config. Plugin config schemas are not evaluated by the Rust static runtime and accept any config object here.",
        "type": "array",
        "items": { "$ref": "#/$defs/entry" },
        "$defs": {
            "loaderExpression": {
                "type": "object",
                "properties": { "__jsExpr": { "type": "string" } },
                "required": ["__jsExpr"],
                "description": "Inert representation of a YAML !!js scalar from the Cordis entry-list parser."
            },
            "entryMetadata": {
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Entry id." },
                    "name": { "type": "string", "description": "Plugin module specifier." },
                    "config": {},
                    "group": { "type": ["boolean", "null"] },
                    "disabled": {
                        "anyOf": [
                            { "type": ["boolean", "null"] },
                            { "$ref": "#/$defs/loaderExpression" }
                        ]
                    },
                    "inject": { "anyOf": [{ "type": "array", "items": { "type": "string" } }, { "type": "object" }, { "type": "null" }] },
                    "intercept": { "type": ["object", "null"] },
                    "isolate": { "type": ["object", "null"] }
                }
            },
            "entry": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "name": { "type": "string" },
                    "config": {},
                    "group": { "type": ["boolean", "null"] },
                    "disabled": {},
                    "inject": {},
                    "intercept": {},
                    "isolate": {}
                }
            },
            "entryList": { "type": "array", "items": { "$ref": "#/$defs/entry" } },
            "unknownConfig": {},
            "patch": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "name": { "type": "string" },
                    "config": {},
                    "disabled": {},
                    "insert": { "$ref": "#/$defs/entryList" }
                },
                "description": "An insert appends entries, optionally inside the group identified by id. Other patches replace supplied fields; config is replaced wholesale, not deep-merged."
            },
            "patchList": { "type": "array", "items": { "$ref": "#/$defs/patch" } }
        },
        "x-cordis": {
            "profile": profile_name,
            "complete": false,
            "entries": entries,
            "diagnostics": [],
            "patchSchema": "#/$defs/patchList"
        }
    });
    serde_json::to_string_pretty(&schema)
        .map(|text| format!("{text}\n"))
        .map_err(|error| format!("{NAME}: cannot render config schema: {error}"))
}

#[cfg(test)]
mod profile_template_tests {
    use super::*;

    fn temp_home(label: &str) -> PathBuf {
        let home = std::env::temp_dir().join(format!(
            "dsh-profile-boot-{label}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&home).unwrap();
        home
    }

    #[test]
    fn from_default_profile_initializes_with_rc_template_and_replaces_existing() {
        let home = temp_home("from-default");
        initialize_profile_from_default("rescue", "web", &home).unwrap();
        let manifest_path = home.join("profiles/rescue/package.json");
        let manifest: Value =
            serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
        assert_eq!(
            manifest["dsh"]["profile"]["bundles"],
            serde_json::json!(["@deepseek-ai/dsh-base", "@deepseek-ai/dsh-web-app"])
        );
        std::fs::write(home.join("profiles/rescue/stale-marker"), "old").unwrap();
        initialize_profile_from_default("rescue", "sdk-minimal", &home).unwrap();
        let manifest: Value = serde_json::from_str(
            &std::fs::read_to_string(home.join("profiles/rescue/package.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            manifest["dsh"]["profile"]["bundles"],
            serde_json::json!(["@deepseek-ai/dsh-sdk-minimal"])
        );
        assert!(!home.join("profiles/rescue/stale-marker").exists());
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn from_default_profile_errors_match_official_contract() {
        let home = temp_home("errors");
        let unknown = initialize_profile_from_default("rescue", "nope", &home).unwrap_err();
        assert!(unknown.contains("unknown default profile"), "{unknown}");
        let mut keys: Vec<&str> = profile_templates().keys().copied().collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "acp",
                "cua-mcp",
                "headless",
                "sdk",
                "sdk-minimal",
                "sdk-preset",
                "web"
            ]
        );
        assert!(unknown.contains(
            "\"acp\", \"cua-mcp\", \"headless\", \"sdk\", \"sdk-minimal\", \"sdk-preset\", \"web\""
        ), "{unknown}");
        let shipped = initialize_profile_from_default("Web", "web", &home).unwrap_err();
        assert!(
            shipped.contains("names shipped profile")
                && shipped.contains("cannot be a custom profile target"),
            "{shipped}"
        );
        assert!(!home.join("profiles").exists());
        std::fs::remove_dir_all(&home).unwrap();
    }
}
