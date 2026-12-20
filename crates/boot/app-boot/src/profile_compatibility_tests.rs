//! compatibility.json matrix: missing/unreadable/invalid files, exact
//! version validation, grant/revocation writes, and the rewritable flag.

use super::*;
use std::collections::BTreeMap;

fn temp_profile(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "dsh-profile-compat-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("profile dir");
    dir
}

#[test]
fn missing_file_authorizes_nothing_and_stays_rewritable() {
    let dir = temp_profile("missing");
    let read = read_profile_compatibility(&dir);
    assert!(read.exemptions.is_empty());
    assert!(read.warnings.is_empty());
    assert!(read.rewritable);
}

#[test]
fn invalid_json_is_reported_and_not_rewritable() {
    let dir = temp_profile("broken-json");
    std::fs::write(dir.join(PROFILE_COMPATIBILITY_FILENAME), "{ not json").expect("write");
    let read = read_profile_compatibility(&dir);
    assert!(read.exemptions.is_empty());
    assert_eq!(read.warnings.len(), 1);
    assert!(read.warnings[0].contains("not valid JSON"));
    assert!(!read.rewritable);
}

#[test]
fn rejected_records_are_skipped_but_valid_ones_apply() {
    let dir = temp_profile("mixed");
    std::fs::write(
        dir.join(PROFILE_COMPATIBILITY_FILENAME),
        r#"{
  "@acme/plugin@1.4.2": ["0.2.2-rc.5"],
  "not-a-package": ["0.2.2"],
  "@acme/plugin@^1.0.0": ["0.2.2"],
  "@acme/plugin@2.0.0": "0.2.2",
  "@acme/plugin@2.1.0": ["^0.2.2"]
}"#,
    )
    .expect("write");
    let read = read_profile_compatibility(&dir);
    assert_eq!(
        read.exemptions,
        BTreeMap::from([("@acme/plugin@1.4.2".to_string(), vec!["0.2.2-rc.5".to_string()])]),
        "only the exact-key + exact-version record survives"
    );
    assert_eq!(read.warnings.len(), 4);
    assert!(!read.rewritable);
}

#[test]
fn identity_validation_rejects_ranges_and_ambiguity() {
    assert!(validate_plugin_version_exemption("@acme/plugin@1.4.2", "0.2.2-rc.5").is_ok());
    assert!(validate_plugin_version_exemption("dsh-plugin@1.0.0+build.1", "0.1.3-alpha.38").is_ok());
    assert!(validate_plugin_version_exemption("^1.4.2", "0.2.2").is_err());
    assert!(validate_plugin_version_exemption("1.4.2", "0.2.2").is_err(), "missing package name");
    assert!(validate_plugin_version_exemption("@acme/plugin@1.4", "0.2.2").is_err());
    assert!(validate_plugin_version_exemption("@acme/plugin@1.4.2", ">=0.2.2").is_err());
}

#[tokio::test]
async fn grants_require_risk_acknowledgement_and_the_running_runtime() {
    const RUNNING: &str = "0.1.3-alpha.38";
    let dir = temp_profile("grants");
    let error =
        set_profile_version_exemption(&dir, "@acme/plugin@1.4.2", "0.2.2-rc.5", RUNNING, true, false)
            .await
            .expect_err("risk acknowledgement required");
    assert!(error.contains("--accept-risk") || error.contains("acceptRisk"));

    let error = set_profile_version_exemption(&dir, "@acme/plugin@1.4.2", "9.9.9", RUNNING, true, true)
        .await
        .expect_err("stale runtime refused");
    assert!(error.contains("9.9.9") && error.contains(RUNNING));

    set_profile_version_exemption(&dir, "@acme/plugin@1.4.2", RUNNING, RUNNING, true, true)
        .await
        .expect("grant for the running runtime");
    let read = read_profile_compatibility(&dir);
    assert_eq!(
        read.exemptions.get("@acme/plugin@1.4.2").map(Vec::as_slice),
        Some(&[RUNNING.to_string()][..])
    );
    assert!(read.rewritable);

    // A second grant dedupes; a revocation removes the exact entry.
    set_profile_version_exemption(&dir, "@acme/plugin@1.4.2", RUNNING, RUNNING, true, true)
        .await
        .expect("idempotent grant");
    let read = read_profile_compatibility(&dir);
    assert_eq!(read.exemptions["@acme/plugin@1.4.2"].len(), 1);

    set_profile_version_exemption(&dir, "@acme/plugin@1.4.2", RUNNING, RUNNING, false, false)
        .await
        .expect("revocation needs no risk flag");
    let read = read_profile_compatibility(&dir);
    assert!(read.exemptions.is_empty(), "empty list drops the key");
}

#[test]
fn runtime_version_carries_the_package_semver() {
    let version = get_dsh_runtime_version().expect("package version parses");
    assert!(version.major >= 0);
}
