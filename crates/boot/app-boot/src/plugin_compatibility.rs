//! Plugin dsh-requirement preflight: evaluate `engines.dsh`, else the
//! `@deepseek-ai/dsh*` peer ranges, without loading any plugin code. Rust
//! port of `packages/boot/app-boot/src/plugin-compatibility.ts`
//! (dsh-v0.2.3-alpha.4), with the npm-range evaluator it needs.
//!
//! # Range semantics (official: `semver.satisfies(range, { includePrerelease: true })`)
//!
//! - `engines.dsh`, when present, decides alone and peers are ignored.
//! - Otherwise every `@deepseek-ai/dsh` / `@deepseek-ai/dsh-*` peer must
//!   match; `workspace:^` / `workspace:~` / `workspace:*` refer to the
//!   running version for peers only.
//! - Prerelease runtime versions participate in ranges (the official
//!   checker passes `includePrerelease: true`), meaning plain numeric +
//!   prerelease-identifier comparison with no extra exclusion rule.
//! - Supported range grammar: `||` alternatives, hyphen ranges
//!   (`a - b`), operators `>= > <= < = ^ ~ !=`, and x-ranges
//!   (`1.2.x` / `1.x` / `*` / partials like `1.2`).

use semver::{Prerelease, Version};

/// Unmet dsh requirements and the exact plugin/runtime exemption decision
/// (TS `PluginCompatibility`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginCompatibility {
    pub name: String,
    pub version: String,
    pub runtime_version: String,
    /// Only requirements the running version does not satisfy, keyed
    /// `engines.dsh` or by DSH peer package name.
    pub requirements: std::collections::BTreeMap<String, String>,
    pub exempted: bool,
}

/// The runtime's own semantic version. The Rust Host carries it in
/// `env!("CARGO_PKG_VERSION")` shape; callers pass the composed value so
/// tests can pin behaviors without rebuilding.
pub fn runtime_version_of(value: &str) -> Result<Version, String> {
    Version::parse(value).map_err(|error| format!("Invalid dsh runtime version: {value:?}; expected a semantic version ({error})"))
}

/// Whether a decoded record names a canonical exact SemVer, including build
/// metadata (`isExactPluginVersion`).
pub fn is_exact_plugin_version(value: &str) -> bool {
    match Version::parse(value) {
        Ok(parsed) => value == parsed.to_string(),
        Err(_) => false,
    }
}

// ---------------------------------------------------------------------------
// Range evaluator
// ---------------------------------------------------------------------------

/// One desugared bound: a version triple plus its prerelease identifiers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Bound {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Vec<PreId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PreId {
    Num(u64),
    Text(String),
}

impl Bound {
    fn of(version: &Version) -> Self {
        Self {
            major: version.major,
            minor: version.minor,
            patch: version.patch,
            pre: parse_pre(&version.pre),
        }
    }
}

fn parse_pre(pre: &Prerelease) -> Vec<PreId> {
    if pre.is_empty() {
        return Vec::new();
    }
    pre.as_str()
        .split('.')
        .map(|identifier| match identifier.parse::<u64>() {
            Ok(number) => PreId::Num(number),
            Err(_) => PreId::Text(identifier.to_string()),
        })
        .collect()
}

/// The semver precedence total order (numeric identifiers compare
/// numerically and precede alphanumeric ones; a release outranks every
/// prerelease).
fn compare_pre(left: &[PreId], right: &[PreId]) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (left.is_empty(), right.is_empty()) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Greater,
        (false, true) => return Ordering::Less,
        (false, false) => {}
    }
    for (l, r) in left.iter().zip(right.iter()) {
        if l != r {
            return match (l, r) {
                (PreId::Num(a), PreId::Num(b)) => a.cmp(b),
                (PreId::Text(a), PreId::Text(b)) => a.cmp(b),
                (PreId::Num(_), PreId::Text(_)) => Ordering::Less,
                (PreId::Text(_), PreId::Num(_)) => Ordering::Greater,
            };
        }
    }
    left.len().cmp(&right.len())
}

fn compare_bounds(left: &Bound, right: &Bound) -> std::cmp::Ordering {
    (
        left.major,
        left.minor,
        left.patch,
    )
        .cmp(&(
            right.major,
            right.minor,
            right.patch,
        ))
        .then_with(|| compare_pre(&left.pre, &right.pre))
}

/// One comparator after x-range desugaring: `(op, bound)` where an absent
/// side means "unbounded".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RangeOp {
    Exact,
    Gt,
    GtEq,
    Lt,
    LtEq,
}

#[derive(Debug, Clone)]
pub(crate) struct RangeComparator {
    op: RangeOp,
    bound: Option<Bound>,
}

/// Parse one npm range into desugared comparator groups (`||`-separated
/// AND groups).
pub(crate) fn parse_range(range: &str) -> Result<Vec<Vec<RangeComparator>>, String> {
    range
        .split("||")
        .map(parse_and_group)
        .collect()
}

fn parse_and_group(group: &str) -> Result<Vec<RangeComparator>, String> {
    let mut comparators = Vec::new();
    // Hyphen ranges: `1.2.3 - 2.3.4`, desugared exactly like the official
    // `hyphenReplace` with `includePrerelease`:
    // from `>=A-0` (plain full), `>=A` (full with a prerelease),
    // `>=M.0.0-0` / `>=M.m.0-0` (partials); to partials and plain fulls
    // become `<next-0`, fulls with a prerelease stay inclusive.
    if let Some((lower, upper)) = group.split_once(" - ") {
        let (bound, wildcard) = parse_partial(lower.trim())?;
        let lower = match (bound, wildcard) {
            (None, _) | (Some(_), WildcardLevel::Any) => None,
            // Partials and plain fulls get `-0` (the lowest prerelease).
            (Some(bound), WildcardLevel::Minor)
            | (Some(bound), WildcardLevel::Patch) => Some(RangeComparator {
                op: RangeOp::GtEq,
                bound: Some(with_zero_pre(bound)),
            }),
            (Some(bound), WildcardLevel::None) if bound.pre.is_empty() => {
                Some(RangeComparator {
                    op: RangeOp::GtEq,
                    bound: Some(with_zero_pre(bound)),
                })
            }
            // A full bound carrying its own prerelease stays plain.
            (Some(bound), WildcardLevel::None) => Some(RangeComparator {
                op: RangeOp::GtEq,
                bound: Some(bound),
            }),
        };
        comparators.extend(lower);
        let (bound, wildcard) = parse_partial(upper.trim())?;
        // (Some(_), WildcardLevel::Any) is unreachable from `parse_partial`
        // (`*`/`x` always map to None); `None` arms make both matches total.
        let upper = match (bound, wildcard) {
            (None, _) | (Some(_), WildcardLevel::Any) => None,
            (Some(bound), WildcardLevel::Minor) => Some(RangeComparator {
                op: RangeOp::Lt,
                bound: Some(with_zero_pre(Bound {
                    major: bound.major + 1,
                    minor: 0,
                    patch: 0,
                    pre: Vec::new(),
                })),
            }),
            (Some(bound), WildcardLevel::Patch) => Some(RangeComparator {
                op: RangeOp::Lt,
                bound: Some(with_zero_pre(Bound {
                    major: bound.major,
                    minor: bound.minor + 1,
                    patch: 0,
                    pre: Vec::new(),
                })),
            }),
            (Some(bound), WildcardLevel::None)
                if bound.pre.is_empty() =>
            {
                Some(RangeComparator {
                    op: RangeOp::Lt,
                    bound: Some(with_zero_pre(Bound {
                        patch: bound.patch + 1,
                        ..bound
                    })),
                })
            }
            (Some(bound), WildcardLevel::None) => Some(RangeComparator {
                op: RangeOp::LtEq,
                bound: Some(bound),
            }),
        };
        comparators.extend(upper);
        return Ok(comparators);
    }
    for token in group.split_whitespace() {
        comparators.extend(parse_comparator(token)?);
    }
    Ok(comparators)
}

/// `bound-0`: the lowest prerelease of the same release, the shape the
/// official desugar gives every wildcard-implied bound under
/// `includePrerelease` (semver 7.8.5 `includePrerelease` rewiring).
fn with_zero_pre(mut bound: Bound) -> Bound {
    bound.pre = vec![PreId::Num(0)];
    bound
}

type Partial = (Option<Bound>, WildcardLevel);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WildcardLevel {
    None,
    Patch,
    Minor,
    Any,
}

/// Parse one bare (operator-less) version core with wildcards.
fn parse_partial(token: &str) -> Result<Partial, String> {
    let token = token.strip_prefix('v').unwrap_or(token);
    if token == "*" || token == "x" || token == "X" || token.is_empty() {
        return Ok((None, WildcardLevel::Any));
    }
    let mut parts = token.splitn(2, '-');
    let core = parts.next().unwrap_or_default();
    let pre_text = parts.next();
    let mut numbers = core.split('.');
    let major = numbers.next().unwrap_or_default();
    if major.eq_ignore_ascii_case("x") || major == "*" {
        return Ok((None, WildcardLevel::Any));
    }
    let major: u64 = major
        .parse()
        .map_err(|_| format!("invalid range comparator: {token:?}"))?;
    let minor_text = numbers.next().unwrap_or_default();
    let minor_text = normalize_wildcard(minor_text);
    let patch_text = numbers.next().unwrap_or_default();
    let patch_text = normalize_wildcard(patch_text);
    let (minor, patch, level) = match (minor_text, patch_text) {
        (None, _) => (0, 0, WildcardLevel::Minor),
        (Some(minor), None) => (
            minor.parse().map_err(|_| format!("invalid range comparator: {token:?}"))?,
            0,
            WildcardLevel::Patch,
        ),
        (Some(minor), Some(patch)) if patch.eq_ignore_ascii_case("x") => (
            minor.parse().map_err(|_| format!("invalid range comparator: {token:?}"))?,
            0,
            WildcardLevel::Patch,
        ),
        (Some(minor), Some(patch)) => (
            minor.parse().map_err(|_| format!("invalid range comparator: {token:?}"))?,
            patch.parse().map_err(|_| format!("invalid range comparator: {token:?}"))?,
            WildcardLevel::None,
        ),
    };
    let pre = match (level, pre_text) {
        (WildcardLevel::None, Some(pre)) if !pre.is_empty() => parse_pre(&Prerelease::new(pre).map_err(|_| format!("invalid prerelease in {token:?}"))?),
        _ => Vec::new(),
    };
    let bound = Bound {
        major,
        minor,
        patch,
        pre,
    };
    Ok((Some(bound), level))
}

fn normalize_wildcard(text: &str) -> Option<&str> {
    if text.is_empty() || text.eq_ignore_ascii_case("x") || text == "*" {
        None
    } else {
        Some(text)
    }
}

/// Desugar one operator token into comparators, mirroring the official
/// semver 7.8.5 desugar under `includePrerelease: true` (verified against
/// the installed package the official checker uses):
///
/// - wildcard-implied bounds carry the `-0` prerelease marker
///   (`with_zero_pre`), so a prerelease of the next version is excluded
///   exactly like npm (`0.1.x` admits `0.1.0-beta` but not `0.2.0-rc.1`);
/// - caret/tilde upper bounds become `<next-0`;
/// - operators over wildcards rewrite like the official `replaceXRange`
///   (`>1.2` -> `>=1.3.0-0`, `<1.2` -> `<1.2.0-0`, `<=1.2` -> `<1.3.0-0`);
/// - `!=` is not npm range grammar: the official `semver.satisfies` fails
///   closed on it, so it is a parse error here too (recorded as unmet).
fn parse_comparator(token: &str) -> Result<Vec<RangeComparator>, String> {
    let (op_text, rest) = if let Some(rest) = token.strip_prefix(">=") {
        (">=", rest)
    } else if let Some(rest) = token.strip_prefix("<=") {
        ("<=", rest)
    } else if let Some(rest) = token.strip_prefix('>') {
        (">", rest)
    } else if let Some(rest) = token.strip_prefix('<') {
        ("<", rest)
    } else if let Some(rest) = token.strip_prefix('^') {
        ("^", rest)
    } else if let Some(rest) = token.strip_prefix('~') {
        ("~", rest)
    } else if let Some(rest) = token.strip_prefix('=') {
        ("=", rest)
    } else if token.starts_with("!=") {
        return Err(format!(
            "invalid range comparator: {token:?} (npm range grammar has no != operator)"
        ));
    } else {
        ("", token)
    };
    let (bound, wildcard) = parse_partial(rest)?;
    match op_text {
        "^" => return Ok(caret_comparators(bound, wildcard)),
        "~" => return Ok(tilde_comparators(bound, wildcard)),
        _ => {}
    }
    match (op_text, bound, wildcard) {
        // Bare `*` / `=*` admit everything.
        ("", None, _) | ("=", None, _) => Ok(Vec::new()),
        // Bare exact with wildcards = x-range bounds (official desugar:
        // both sides carry the `-0` prerelease marker).
        ("", Some(bound), WildcardLevel::None) | ("=", Some(bound), WildcardLevel::None) => Ok(
            vec![RangeComparator {
                op: RangeOp::Exact,
                bound: Some(bound),
            }],
        ),
        ("", Some(bound), level) | ("=", Some(bound), level) => Ok(vec![
            RangeComparator {
                op: RangeOp::GtEq,
                bound: Some(with_zero_pre(bound.clone())),
            },
            RangeComparator {
                op: RangeOp::Lt,
                bound: Some(with_zero_pre(exclusive_next(bound, level))),
            },
        ]),
        // Operators over wildcards rewrite per official `replaceXRange`:
        // `>1.2` -> `>=1.3.0-0`, `<=1.2` -> `<1.3.0-0`, `<1.2` -> `<1.2.0-0`,
        // `>=1.2` -> `>=1.2.0-0`. (`parse_partial` never yields
        // (Some(_), Any); those arms exist for exhaustiveness.)
        (">=", Some(bound), WildcardLevel::Minor)
        | (">=", Some(bound), WildcardLevel::Patch) => Ok(vec![RangeComparator {
            op: RangeOp::GtEq,
            bound: Some(with_zero_pre(bound)),
        }]),
        (">=", Some(_), WildcardLevel::Any) => Ok(Vec::new()),
        (">", Some(bound), WildcardLevel::Minor) => Ok(vec![RangeComparator {
            op: RangeOp::GtEq,
            bound: Some(with_zero_pre(exclusive_next(bound, WildcardLevel::Minor))),
        }]),
        (">", Some(bound), WildcardLevel::Patch) => Ok(vec![RangeComparator {
            op: RangeOp::GtEq,
            bound: Some(with_zero_pre(exclusive_next(bound, WildcardLevel::Patch))),
        }]),
        (">", Some(_), WildcardLevel::Any) => Ok(Vec::new()),
        ("<", Some(bound), WildcardLevel::Minor) | ("<", Some(bound), WildcardLevel::Patch) => {
            Ok(vec![RangeComparator {
                op: RangeOp::Lt,
                bound: Some(with_zero_pre(bound)),
            }])
        }
        ("<", Some(_), WildcardLevel::Any) => Ok(Vec::new()),
        ("<=", Some(bound), WildcardLevel::Minor) => Ok(vec![RangeComparator {
            op: RangeOp::Lt,
            bound: Some(with_zero_pre(exclusive_next(bound, WildcardLevel::Minor))),
        }]),
        ("<=", Some(bound), WildcardLevel::Patch) => Ok(vec![RangeComparator {
            op: RangeOp::Lt,
            bound: Some(with_zero_pre(exclusive_next(bound, WildcardLevel::Patch))),
        }]),
        ("<=", Some(_), WildcardLevel::Any) => Ok(Vec::new()),
        // Operators over full versions stay plain comparators.
        (">=", bound, _) => Ok(vec![RangeComparator {
            op: RangeOp::GtEq,
            bound,
        }]),
        (">", bound, _) => Ok(vec![RangeComparator {
            op: RangeOp::Gt,
            bound,
        }]),
        ("<=", bound, _) => Ok(vec![RangeComparator {
            op: RangeOp::LtEq,
            bound,
        }]),
        ("<", bound, _) => Ok(vec![RangeComparator {
            op: RangeOp::Lt,
            bound,
        }]),
        (other, _, _) => Err(format!("unsupported range operator: {other:?}")),
    }
}

/// The exclusive bound one wildcard level above `bound`.
fn exclusive_next(bound: Bound, level: WildcardLevel) -> Bound {
    match level {
        WildcardLevel::Patch => Bound {
            major: bound.major,
            minor: bound.minor + 1,
            patch: 0,
            pre: Vec::new(),
        },
        WildcardLevel::Minor | WildcardLevel::Any => Bound {
            major: bound.major + 1,
            minor: 0,
            patch: 0,
            pre: Vec::new(),
        },
        WildcardLevel::None => Bound {
            patch: bound.patch + 1,
            ..bound
        },
    }
}

/// npm caret desugaring (`^M.m.p`) under `includePrerelease`: the lower
/// bound is plain for full versions (`>=M.m.p`, prereleases of the floor
/// included via the plain compare) and `-0`-marked for partials
/// (`>=M.m.0-0`); every upper bound is the next version's release with the
/// `-0` marker (`<next-0`), so prereleases of the NEXT version are
/// excluded while prereleases of the floor/inside versions participate.
fn caret_comparators(bound: Option<Bound>, wildcard: WildcardLevel) -> Vec<RangeComparator> {
    let Some(bound) = bound else {
        return Vec::new();
    };
    let upper = match (wildcard, bound.major, bound.minor) {
        (WildcardLevel::Minor, 0, _) => Bound { major: 1, minor: 0, patch: 0, pre: Vec::new() },
        (WildcardLevel::Minor, major, _) => Bound { major: major + 1, minor: 0, patch: 0, pre: Vec::new() },
        (WildcardLevel::Patch, 0, minor) => Bound { major: 0, minor: minor + 1, patch: 0, pre: Vec::new() },
        (WildcardLevel::Patch, major, _) => Bound { major: major + 1, minor: 0, patch: 0, pre: Vec::new() },
        (WildcardLevel::None, 0, 0) => Bound { major: 0, minor: 0, patch: bound.patch + 1, pre: Vec::new() },
        (WildcardLevel::None, 0, minor) => Bound { major: 0, minor: minor + 1, patch: 0, pre: Vec::new() },
        (WildcardLevel::None, major, _) => Bound { major: major + 1, minor: 0, patch: 0, pre: Vec::new() },
        (WildcardLevel::Any, _, _) => return Vec::new(),
    };
    let lower = if matches!(wildcard, WildcardLevel::None) {
        bound
    } else {
        // Partial caret floors carry `-0` (official `>=${M}.${m}.0${z}`).
        with_zero_pre(bound)
    };
    vec![
        RangeComparator {
            op: RangeOp::GtEq,
            bound: Some(lower),
        },
        RangeComparator {
            op: RangeOp::Lt,
            bound: Some(with_zero_pre(upper)),
        },
    ]
}

/// npm tilde desugaring (`~M.m.p`) under `includePrerelease`: same
/// `-0` discipline as the caret (`~1.2.3` -> `>=1.2.3 <1.3.0-0`,
/// `~1.2` -> `>=1.2.0-0 <1.3.0-0`, `~1` -> `>=1.0.0-0 <2.0.0-0`).
fn tilde_comparators(bound: Option<Bound>, wildcard: WildcardLevel) -> Vec<RangeComparator> {
    let Some(bound) = bound else {
        return Vec::new();
    };
    let upper = match wildcard {
        WildcardLevel::Patch | WildcardLevel::None => Bound {
            minor: bound.minor + 1,
            patch: 0,
            pre: Vec::new(),
            ..bound.clone()
        },
        WildcardLevel::Minor | WildcardLevel::Any => Bound {
            major: bound.major + 1,
            minor: 0,
            patch: 0,
            pre: Vec::new(),
        },
    };
    let lower = if matches!(wildcard, WildcardLevel::None) {
        bound
    } else {
        with_zero_pre(bound)
    };
    vec![
        RangeComparator {
            op: RangeOp::GtEq,
            bound: Some(lower),
        },
        RangeComparator {
            op: RangeOp::Lt,
            bound: Some(with_zero_pre(upper)),
        },
    ]
}

/// npm `satisfies(version, range, { includePrerelease: true })`: prerelease
/// runtime versions participate through the ordinary precedence compare,
/// with no extra exclusion rule.
///
/// Ranges outside the supported npm grammar fail closed (`Ok(false)`,
/// unmet) exactly like `semver.satisfies`, which returns `false` for
/// ranges it cannot parse — it never throws. The official spec pins this
/// as "fails closed for an incompatible or malformed range"; erroring the
/// whole preflight would diverge (verified against the official semver
/// 7.8.5 on `broken`, `workspace:*`, `file:`, `npm:` forms).
pub fn satisfies_range(runtime: &Version, range: &str) -> Result<bool, String> {
    let trimmed = range.trim();
    if trimmed.is_empty() {
        // The official checker treats an empty range as unmet.
        return Ok(false);
    }
    let Ok(groups) = parse_range(trimmed) else {
        return Ok(false);
    };
    let version = Bound::of(runtime);
    Ok(groups.iter().any(|group| {
        group
            .iter()
            .all(|comparator| comparator_satisfies(comparator, &version))
    }))
}

fn comparator_satisfies(comparator: &RangeComparator, version: &Bound) -> bool {
    let Some(bound) = &comparator.bound else {
        // Wildcard comparator bounds (e.g. `>=*`) admit everything.
        return !matches!(comparator.op, RangeOp::Lt | RangeOp::LtEq);
    };
    let ordering = compare_bounds(version, bound);
    match comparator.op {
        RangeOp::Exact => ordering == std::cmp::Ordering::Equal,
        RangeOp::Gt => ordering == std::cmp::Ordering::Greater,
        RangeOp::GtEq => ordering != std::cmp::Ordering::Less,
        RangeOp::Lt => ordering == std::cmp::Ordering::Less,
        RangeOp::LtEq => ordering != std::cmp::Ordering::Greater,
    }
}

// ---------------------------------------------------------------------------
// Official surface
// ---------------------------------------------------------------------------

/// The peer package names the preflight consults.
fn is_dsh_peer(name: &str) -> bool {
    name == "@deepseek-ai/dsh" || name.starts_with("@deepseek-ai/dsh-")
}

/// `engines.dsh` when present, else the unmet DSH peers.
fn unmet_requirements(
    manifest: &serde_json::Value,
    runtime_version: &Version,
) -> Result<std::collections::BTreeMap<String, String>, String> {
    let fields = manifest
        .as_object()
        .ok_or_else(|| "Plugin manifest must be an object".to_string())?;
    if let Some(engines) = fields.get("engines") {
        let engines = engines
            .as_object()
            .ok_or_else(|| "Plugin manifest engines must be an object".to_string())?;
        if let Some(range) = engines.get("dsh") {
            let range = range
                .as_str()
                .ok_or_else(|| "Plugin manifest engines.dsh must be a string".to_string())?;
            return Ok(if satisfies_range(runtime_version, range)? {
                Default::default()
            } else {
                [("engines.dsh".to_string(), range.to_string())].into()
            });
        }
    }
    let Some(peers) = fields.get("peerDependencies") else {
        return Ok(Default::default());
    };
    let peers = peers
        .as_object()
        .ok_or_else(|| "Plugin manifest peerDependencies must be an object".to_string())?;
    let mut unmet = std::collections::BTreeMap::new();
    for (name, range) in peers {
        let range = range
            .as_str()
            .ok_or_else(|| format!("Plugin manifest peerDependencies[{name:?}] must be a string"))?;
        if !is_dsh_peer(name) {
            continue;
        }
        let requirement = match range {
            "workspace:^" | "workspace:~" | "workspace:*" => runtime_version.to_string(),
            other => other.to_string(),
        };
        if !satisfies_range(runtime_version, &requirement)? {
            unmet.insert(name.clone(), range.to_string());
        }
    }
    Ok(unmet)
}

/// Check the plugin's dsh requirements against the runtime (TS
/// `evaluatePluginCompatibility`): `None` when every requirement is met.
pub fn evaluate_plugin_compatibility(
    manifest: &serde_json::Value,
    exemptions: &std::collections::BTreeMap<String, Vec<String>>,
    runtime_version: &Version,
) -> Result<Option<PluginCompatibility>, String> {
    let requirements = unmet_requirements(manifest, runtime_version)?;
    if requirements.is_empty() {
        return Ok(None);
    }
    let fields = manifest
        .as_object()
        .ok_or_else(|| "Plugin manifest must be an object".to_string())?;
    let identity = |field: &str| -> Result<String, String> {
        fields
            .get(field)
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| {
                format!("Plugin manifest {field} must be a non-empty string when dsh requirements are unmet")
            })
    };
    let name = identity("name")?;
    let version = identity("version")?;
    let key = format!("{name}@{version}");
    let runtime_text = runtime_version.to_string();
    let exempted = exemptions
        .get(&key)
        .is_some_and(|versions| versions.iter().any(|version| *version == runtime_text));
    Ok(Some(PluginCompatibility {
        name,
        version,
        runtime_version: runtime_text,
        requirements,
        exempted,
    }))
}

/// Describe unmet requirements, their risk, and the exact-version remedy
/// (TS `pluginCompatibilityWarning`).
pub fn plugin_compatibility_warning(issue: &PluginCompatibility) -> String {
    let key = format!("{}@{}", issue.name, issue.version);
    format!(
        "Plugin {key} is incompatible with dsh {}: requirements {}. Running it may cause crashes or data loss. Update the plugin or install a plugin version compatible with this dsh runtime. To accept this risk explicitly, grant the exact-version exemption for {key} on dsh {} with `dsh plugin allow-version` or the plugin manager, then retry the installation or restart dsh. Exact-version exemption: {}.",
        issue.runtime_version,
        serde_json::to_string(&issue.requirements).unwrap_or_else(|_| "{}".to_string()),
        issue.runtime_version,
        if issue.exempted { "active" } else { "not active" },
    )
}

/// Parse one manifest's identity for callers that pre-validate (helper for
/// the plugin manager's incompatible list).
pub fn manifest_identity(manifest: &serde_json::Value) -> Option<(String, String)> {
    let fields = manifest.as_object()?;
    Some((
        fields.get("name")?.as_str()?.to_string(),
        fields.get("version")?.as_str()?.to_string(),
    ))
}

#[cfg(test)]
#[path = "plugin_compatibility_tests.rs"]
mod tests;
