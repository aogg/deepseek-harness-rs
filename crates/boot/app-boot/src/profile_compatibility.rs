//! Profile-local compatibility permissions readable before any Cordis
//! plugins load. Rust port of
//! `packages/boot/app-boot/src/profile-compatibility.ts`
//! (dsh-v0.2.3-alpha.4): the profile's `compatibility.json` maps exact
//! `package@version` keys onto exact allowed runtime versions.

use std::{collections::BTreeMap, path::Path};

use crate::plugin_compatibility::{is_exact_plugin_version, runtime_version_of};
use semver::Version;

/// Independent profile metadata; neither package manifests nor Cordis
/// patches carry grants (`PROFILE_COMPATIBILITY_FILENAME`).
pub const PROFILE_COMPATIBILITY_FILENAME: &str = "compatibility.json";

/// Published and scoped npm package names, as npm accepts them in a
/// manifest dependency key (`PACKAGE_NAME`).
fn is_package_name(value: &str) -> bool {
    let (scope, local) = match value.split_once('/') {
        Some((scope, local)) => (Some(scope), local),
        None => (None, value),
    };
    if let Some(scope) = scope {
        if !scope.starts_with('@') || scope.len() < 2 {
            return false;
        }
        let scoped = &scope[1..];
        if !is_name_body(scoped) || scoped.starts_with('.') {
            return false;
        }
    }
    is_name_body(local) && !local.starts_with('.')
}

fn is_name_body(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'.' | b'_' | b'-')
            })
}

/// Validate one exemption identity without granting it
/// (`validatePluginVersionExemption`).
pub fn validate_plugin_version_exemption(
    package_version: &str,
    runtime_version: &str,
) -> Result<(), String> {
    let Some((package, version)) = split_package_version(package_version) else {
        return Err(
            "Version exemptions require an exact npm package-name@version and an exact DSH runtime version"
                .to_string(),
        );
    };
    if !is_package_name(&package)
        || !is_exact_plugin_version(&version)
        || !is_exact_plugin_version(runtime_version)
    {
        return Err(
            "Version exemptions require an exact npm package-name@version and an exact DSH runtime version"
                .to_string(),
        );
    }
    Ok(())
}

/// Split `name@version` at the last `@` (scoped names keep their first `@`).
pub fn split_package_version(package_version: &str) -> Option<(String, String)> {
    let separator = package_version.rfind('@')?;
    if separator == 0 {
        return None;
    }
    Some((
        package_version[..separator].to_string(),
        package_version[separator + 1..].to_string(),
    ))
}

/// What one profile's compatibility file currently authorizes, and what is
/// wrong with it (TS `ProfileCompatibility`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileCompatibility {
    /// Accepted exact package-name@version keys mapped to their allowed
    /// DSH versions.
    pub exemptions: BTreeMap<String, Vec<String>>,
    /// Human-readable problems; empty when every record was accepted.
    pub warnings: Vec<String>,
    /// Whether the file holds nothing this reader rejected, so a grant or
    /// revocation may rewrite it.
    pub rewritable: bool,
}

/// Read the profile's independent compatibility file without loading
/// plugins (`readProfileCompatibility`). A missing file authorizes nothing
/// and stays rewritable; an unreadable or unparsable file authorizes
/// nothing and is reported instead of failing; rejected records are
/// skipped while the remaining valid ones still apply.
pub fn read_profile_compatibility(profile_dir: &Path) -> ProfileCompatibility {
    let filename = profile_dir.join(PROFILE_COMPATIBILITY_FILENAME);
    let unreadable = |reason: String| ProfileCompatibility {
        exemptions: BTreeMap::new(),
        warnings: vec![format!(
            "{} {reason}; treating the profile as having no exemptions",
            filename.display()
        )],
        rewritable: false,
    };
    let text = match std::fs::read_to_string(&filename) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return ProfileCompatibility {
                exemptions: BTreeMap::new(),
                warnings: Vec::new(),
                rewritable: true,
            };
        }
        Err(error) => return unreadable(format!("cannot be read ({error})")),
    };
    let value: serde_json::Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(error) => return unreadable(format!("is not valid JSON ({error})")),
    };
    let Some(records) = value.as_object() else {
        return unreadable("must map exact package@version keys to DSH version lists".to_string());
    };
    let mut exemptions = BTreeMap::new();
    let mut warnings = Vec::new();
    for (key, versions) in records {
        let Some((package, version)) = split_package_version(key) else {
            warnings.push(format!(
                "{}: {key:?} is not an exact package-name@version key; the record is ignored",
                filename.display()
            ));
            continue;
        };
        if !is_package_name(&package) || !is_exact_plugin_version(&version) {
            warnings.push(format!(
                "{}: {key:?} is not an exact package-name@version key; the record is ignored",
                filename.display()
            ));
            continue;
        }
        let Some(version_list) = versions.as_array() else {
            warnings.push(format!(
                "{}: {key} must contain a list of exact DSH versions; the record is ignored",
                filename.display()
            ));
            continue;
        };
        let mut accepted = Vec::new();
        let mut valid = true;
        for version in version_list {
            let Some(text) = version.as_str() else {
                valid = false;
                break;
            };
            if !is_exact_plugin_version(text) {
                valid = false;
                break;
            }
            accepted.push(text.to_string());
        }
        if !valid {
            warnings.push(format!(
                "{}: {key} must contain a list of exact DSH versions; the record is ignored",
                filename.display()
            ));
            continue;
        }
        exemptions.insert(key.clone(), accepted);
    }
    let rewritable = warnings.is_empty();
    ProfileCompatibility {
        exemptions,
        warnings,
        rewritable,
    }
}

/// Read only the accepted exemptions of a profile
/// (`readProfileVersionExemptions`).
pub fn read_profile_version_exemptions(
    profile_dir: &Path,
) -> BTreeMap<String, Vec<String>> {
    read_profile_compatibility(profile_dir).exemptions
}

/// Persist one informed grant or revocation under the compatibility file's
/// own lock (`setProfileVersionExemption`). Grants must name the running
/// runtime and require explicit risk acknowledgement; revocations may name
/// historical versions. Existing plugin instances are not reloaded by this
/// operation.
///
/// # Deviation
///
/// The official checker reads its own package.json version because every
/// official package shares the release version. The Rust crates carry
/// per-crate versions, so the composition layer passes the running
/// product version explicitly (`current_runtime`).
pub async fn set_profile_version_exemption(
    profile_dir: &Path,
    package_version: &str,
    runtime_version: &str,
    current_runtime: &str,
    enabled: bool,
    accept_risk: bool,
) -> Result<(), String> {
    validate_plugin_version_exemption(package_version, runtime_version)?;
    runtime_version_of(current_runtime)?;
    if enabled && !accept_risk {
        return Err("Incompatible plugins may cause crashes or data loss. To grant this exact-version exemption, explicitly acknowledge the risk with --accept-risk (acceptRisk: true).".to_string());
    }
    if enabled && runtime_version != current_runtime {
        return Err(format!(
            "Cannot approve DSH {runtime_version}: this application runs DSH {current_runtime}. Use --dsh-version {current_runtime}."
        ));
    }
    let filename = profile_dir.join(PROFILE_COMPATIBILITY_FILENAME);
    let outcome = dsh_atomic_write::with_file_lock(
        &filename,
        rewrite_exemptions(
            profile_dir,
            &filename,
            package_version,
            runtime_version,
            enabled,
        ),
    )
    .await
    .map_err(|error| error.to_string())?;
    // `with_file_lock` yields the locked body's own Result; dropping it made
    // every in-lock refusal (unrewritable compatibility.json) and write
    // failure surface as success. The official checker throws from inside
    // the lock, so the caller must see the same failures.
    outcome?;
    Ok(())
}

/// The locked rewrite body, as its own function so the return type is
/// explicit for the lock helper.
async fn rewrite_exemptions(
    profile_dir: &Path,
    filename: &Path,
    package_version: &str,
    runtime_version: &str,
    enabled: bool,
) -> Result<(), String> {
    let current = read_profile_compatibility(profile_dir);
    if !current.rewritable {
        return Err(format!(
            "{} must be repaired before exemptions change:\n{}",
            PROFILE_COMPATIBILITY_FILENAME,
            current.warnings.join("\n")
        ));
    }
    let mut exemptions = current.exemptions;
    if enabled {
        let versions = exemptions.entry(package_version.to_string()).or_default();
        if !versions.iter().any(|version| version == runtime_version) {
            versions.push(runtime_version.to_string());
            versions.sort();
        }
    } else {
        let retained: Vec<String> = exemptions
            .get(package_version)
            .map(|versions| {
                versions
                    .iter()
                    .filter(|version| version.as_str() != runtime_version)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        if retained.is_empty() {
            exemptions.remove(package_version);
        } else {
            exemptions.insert(package_version.to_string(), retained);
        }
    }
    let mut body =
        serde_json::to_string_pretty(&exemptions).map_err(|error| error.to_string())?;
    body.push('\n');
    dsh_atomic_write::write_file_atomic(
        filename,
        body.as_bytes(),
        dsh_atomic_write::WriteFileAtomicOptions {
            mode: 0o600,
            dir_mode: None,
        },
    )
    .await
    .map_err(|error| error.to_string())
}

/// The runtime version this build carries (the Rust counterpart of
/// `getDshRuntimeVersion`, reading the workspace package version).
pub fn get_dsh_runtime_version() -> Result<Version, String> {
    runtime_version_of(env!("CARGO_PKG_VERSION"))
}

#[cfg(test)]
#[path = "profile_compatibility_tests.rs"]
mod tests;
