//! Preflight matrix: reject / admit / exempt. Mirrors the official
//! `plugin-compatibility` test cases plus the range-evaluator table.

use super::*;
use semver::Version;
use serde_json::json;
use std::collections::BTreeMap;

const RUNTIME: &str = "0.2.2-rc.5";

fn runtime() -> Version {
    Version::parse(RUNTIME).expect("runtime version")
}

fn manifest(peers: serde_json::Value, engines: Option<serde_json::Value>) -> serde_json::Value {
    let mut fields = json!({
        "name": "@acme/plugin",
        "version": "1.4.2",
        "peerDependencies": peers,
    });
    if let Some(engines) = engines {
        fields["engines"] = engines;
    }
    fields
}

fn empty() -> BTreeMap<String, Vec<String>> {
    BTreeMap::new()
}

#[test]
fn exact_version_detection_rejects_ranges_and_prefixes() {
    assert!(is_exact_plugin_version("1.4.2"));
    assert!(is_exact_plugin_version("0.2.2-rc.5"));
    assert!(is_exact_plugin_version("1.2.3+build.7"));
    assert!(!is_exact_plugin_version("^1.4.2"));
    assert!(!is_exact_plugin_version(">=1.4.2"));
    assert!(!is_exact_plugin_version("1.4"));
    assert!(!is_exact_plugin_version("1.4.2beta"));
    assert!(!is_exact_plugin_version(" v1.4.2"));
}

#[test]
fn met_peers_admit_the_plugin() {
    let manifest = manifest(
        json!({
            "@deepseek-ai/dsh": "^0.2.0",
            "@deepseek-ai/dsh-client": "0.2.x",
            "other-package": "*",
            "@deepseek-ai/other": "^9.0.0"
        }),
        None,
    );
    assert_eq!(
        evaluate_plugin_compatibility(&manifest, &empty(), &runtime())
            .expect("evaluation succeeds"),
        None,
        "met DSH peers and non-DSH peers are ignored"
    );
}

#[test]
fn unmet_peers_are_listed_and_non_dsh_peers_ignored() {
    let manifest = manifest(
        json!({
            "@deepseek-ai/dsh": "^0.3.0",
            "@deepseek-ai/dsh-client": "workspace:*",
            "other-package": "^0.1.0"
        }),
        None,
    );
    let issue = evaluate_plugin_compatibility(&manifest, &empty(), &runtime())
        .expect("evaluation succeeds")
        .expect("requirements unmet");
    assert_eq!(issue.name, "@acme/plugin");
    assert_eq!(issue.version, "1.4.2");
    assert_eq!(issue.runtime_version, RUNTIME);
    assert_eq!(
        issue.requirements.get("@deepseek-ai/dsh").map(String::as_str),
        Some("^0.3.0")
    );
    // workspace:* on a peer refers to the running version: met.
    assert!(!issue.requirements.contains_key("@deepseek-ai/dsh-client"));
    assert!(!issue.exempted);
}

#[test]
fn engines_dsh_decides_alone_and_ignores_peers() {
    let engines_met = Some(json!({ "dsh": ">=0.2.0" }));
    let manifest_met = manifest(json!({ "@deepseek-ai/dsh": "^9.0.0" }), engines_met);
    assert_eq!(
        evaluate_plugin_compatibility(&manifest_met, &empty(), &runtime()).expect("evaluation"),
        None,
        "engines met → peers ignored"
    );

    let engines_unmet = Some(json!({ "dsh": "^0.3.0" }));
    let manifest_unmet = manifest(json!({ "@deepseek-ai/dsh": "^0.2.0" }), engines_unmet);
    let issue = evaluate_plugin_compatibility(&manifest_unmet, &empty(), &runtime())
        .expect("evaluation")
        .expect("engines unmet");
    assert_eq!(
        issue.requirements.get("engines.dsh").map(String::as_str),
        Some("^0.3.0"),
        "engines.dsh decides alone"
    );
    assert_eq!(issue.requirements.len(), 1);
}

#[test]
fn prerelease_runtime_participates_in_ranges() {
    let runtime = Version::parse("0.2.2-rc.5").expect("runtime");
    // Numeric base inside ^0.2.0: admitted despite the prerelease suffix.
    assert!(satisfies_range(&runtime, "^0.2.0").expect("range"));
    assert!(satisfies_range(&runtime, ">=0.2.1").expect("range"));
    assert!(!satisfies_range(&runtime, "^0.2.3").expect("range"));
    assert!(!satisfies_range(&runtime, ">=0.3.0").expect("range"));
    // Prerelease ordering participates: rc.5 < the release.
    assert!(satisfies_range(&runtime, "<0.2.2").expect("range"));
    assert!(satisfies_range(&runtime, ">=0.2.2-rc.1 <0.2.2").expect("range"));
    assert!(!satisfies_range(&runtime, ">=0.2.2-rc.6").expect("range"));
    // Empty and wildcard ranges.
    assert!(!satisfies_range(&runtime, "").expect("range"));
    assert!(satisfies_range(&runtime, "*").expect("range"));
    assert!(satisfies_range(&runtime, "0.2.x").expect("range"));
    assert!(satisfies_range(&runtime, "~0.2.0").expect("range"));
    assert!(satisfies_range(&runtime, "0.2.1 - 0.2.2").expect("range"));
}

#[test]
fn exact_pair_exemption_admits_the_plugin() {
    let manifest = manifest(json!({ "@deepseek-ai/dsh": "^0.3.0" }), None);
    let mut exemptions = empty();
    exemptions.insert("@acme/plugin@1.4.2".to_string(), vec![RUNTIME.to_string()]);
    let issue = evaluate_plugin_compatibility(&manifest, &exemptions, &runtime())
        .expect("evaluation")
        .expect("requirements still unmet");
    assert!(issue.exempted, "exact package@version → runtime pair is exempt");
    // A different runtime version is not exempt.
    let other = Version::parse("0.2.2-rc.4").expect("other");
    let issue = evaluate_plugin_compatibility(&manifest, &exemptions, &other)
        .expect("evaluation")
        .expect("unmet");
    assert!(!issue.exempted);
}

#[test]
fn missing_identity_is_an_error_when_unmet() {
    let manifest = json!({
        "version": "1.4.2",
        "peerDependencies": { "@deepseek-ai/dsh": "^0.3.0" }
    });
    let error = evaluate_plugin_compatibility(&manifest, &empty(), &runtime())
        .expect_err("identity required");
    assert!(error.contains("name"));

    let malformed = json!({ "name": "x", "version": "1.0.0", "peerDependencies": "broken" });
    assert!(evaluate_plugin_compatibility(&malformed, &empty(), &runtime()).is_err());
}

#[test]
fn warning_names_the_exemption_remedy() {
    let manifest = manifest(json!({ "@deepseek-ai/dsh": "^0.3.0" }), None);
    let issue = evaluate_plugin_compatibility(&manifest, &empty(), &runtime())
        .expect("evaluation")
        .expect("unmet");
    let warning = plugin_compatibility_warning(&issue);
    assert!(warning.contains("@acme/plugin@1.4.2"));
    assert!(warning.contains(RUNTIME));
    assert!(warning.contains("not active"));
    assert!(warning.contains("allow-version"));
}
