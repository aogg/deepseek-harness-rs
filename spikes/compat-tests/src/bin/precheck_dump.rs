//! Read one compatibility case from stdin as JSON
//! `{"runtime": "0.1.3-alpha.38", "manifest": {...}, "exemptions": {...}}`
//! and print the Rust preflight decision as JSON:
//! `{"decision": "pass"|"reject"|"error", "requirements": {...},
//!   "exempted": bool, "error": "..."}`.
//! Used by run_precheck_crosscheck.py to diff the Rust preflight against
//! the official `semver.satisfies(range, {includePrerelease: true})` ground
//! truth for the same manifest.

use std::io::Read;

use dsh_app_boot::plugin_compatibility::evaluate_plugin_compatibility;
use dsh_app_boot::plugin_compatibility::runtime_version_of;

fn main() {
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .expect("read stdin");
    let input: serde_json::Value =
        serde_json::from_str(&text).expect("input must be a JSON object");
    let runtime_text = input
        .get("runtime")
        .and_then(serde_json::Value::as_str)
        .expect("input.runtime must be a string");
    let manifest = input
        .get("manifest")
        .cloned()
        .expect("input.manifest must be an object");
    let exemptions = input.get("exemptions").cloned().unwrap_or(serde_json::json!({}));
    let exemptions: std::collections::BTreeMap<String, Vec<String>> =
        serde_json::from_value(exemptions).expect("input.exemptions must map to version arrays");
    let runtime = runtime_version_of(runtime_text).expect("input.runtime must be a semver");
    let outcome = evaluate_plugin_compatibility(&manifest, &exemptions, &runtime);
    let answer = match outcome {
        Ok(None) => serde_json::json!({"decision": "pass", "requirements": {}, "exempted": false}),
        Ok(Some(issue)) => serde_json::json!({
            "decision": if issue.exempted { "exempted" } else { "reject" },
            "requirements": issue.requirements,
            "exempted": issue.exempted,
            "warning": dsh_app_boot::plugin_compatibility::plugin_compatibility_warning(&issue),
        }),
        Err(error) => serde_json::json!({"decision": "error", "error": error}),
    };
    println!("{}", answer);
}
