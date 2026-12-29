//! Plugin install-source grammar shared by the CLI and the Host web API.
//!
//! Mirrors the official `packages/boot/plugin-manager/src/install-spec.ts`
//! grammar for the sources this runtime installs through pnpm: absolute local
//! directories (`/abs/dir`, `file:`, `link:`), Git specs (`github:owner/repo`,
//! `github:owner/repo#ref`, `https://github.com/owner/repo[.git][#ref]`,
//! `git+https://...`, `git@host:owner/repo`) and registry specs
//! (`name`, `name@range`, `@scope/name@range`).

use std::path::{Path, PathBuf};

/// Longest install spec accepted by the web API and the CLI.
pub const MAX_SPEC_LEN: usize = 400;

/// One install spec read into the source form this runtime can install.
///
/// Mirrors the official `packages/boot/plugin-manager/src/install-spec.ts`
/// grammar: absolute local directories, local tarballs (`.tgz` / `.tar.gz`),
/// Git specs (`github:`/`gitlab:`/`bitbucket:`/`gist:` shorthands, git URLs
/// and hosted repository URLs) and registry specs (`name`, `name@range`,
/// `@scope/name@range`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginSource {
    /// Absolute local plugin directory (`/abs/dir`, `file:/abs/dir`, `link:/abs/dir`).
    LocalDir { path: PathBuf },
    /// Local tarball (`.tgz` / `.tar.gz`) or HTTP(S) tarball URL.
    Tarball {
        spec: String,
        path: Option<PathBuf>,
        host: Option<String>,
    },
    /// Git-hosted plugin spec passed verbatim to pnpm (`github:owner/repo[#ref]`,
    /// `https://github.com/owner/repo[.git][#ref]`, ...).
    GitHub { spec: String },
    /// npm registry spec (`name`, `name@range`, `@scope/name@range`).
    Npm { spec: String, name: String },
}

fn invalid(reason: impl AsRef<str>) -> String {
    reason.as_ref().to_string()
}

fn valid_repo_segment(segment: &str) -> bool {
    !segment.is_empty()
        && !matches!(segment, "." | "..")
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn valid_ref(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('/')
        && !value.ends_with('/')
        && !value.contains("..")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'/'))
}

/// `.tgz` / `.tar.gz` with an optional `#fragment`, like official `TARBALL_SPEC`.
fn is_tarball(spec: &str) -> bool {
    let lower = spec.to_ascii_lowercase();
    let path = lower.split_once('#').map(|(path, _)| path).unwrap_or(lower.as_str());
    path.ends_with(".tgz") || path.ends_with(".tar.gz")
}

/// `owner/repo[#ref]` for the GitHub/GitLab/Bitbucket/Gist shorthands.
fn git_shorthand(spec: &str) -> Result<Option<PluginSource>, String> {
    let lower = spec.to_ascii_lowercase();
    let prefix_len = ["github:", "gitlab:", "bitbucket:", "gist:"]
        .iter()
        .find(|prefix| lower.starts_with(*prefix))
        .map(|prefix| prefix.len());
    let Some(prefix_len) = prefix_len else {
        return Ok(None);
    };
    let source = &spec[prefix_len..];
    let (repo, reference) = match source.split_once('#') {
        Some((repo, reference)) => (repo, Some(reference)),
        None => (source, None),
    };
    let parts: Vec<_> = repo.split('/').collect();
    let valid = matches!(parts.as_slice(), [owner, name] if valid_repo_segment(owner) && valid_repo_segment(name));
    if !valid || reference.is_some_and(|reference| !valid_ref(reference)) {
        return Err(invalid(
            "Git 插件来源无效（应为 github:owner/repo 或 github:owner/repo#分支/标签/提交）",
        ));
    }
    Ok(Some(PluginSource::GitHub {
        spec: spec.to_string(),
    }))
}

/// `https://github.com/owner/repo[.git][#ref]` and any hosted repository URL
/// (`https://host/owner/repo[.git][#ref]`).
fn hosted_repository_url(spec: &str) -> Option<PluginSource> {
    let rest = spec
        .strip_prefix("https://")
        .or_else(|| spec.strip_prefix("http://"))?;
    let (location, reference) = match rest.split_once('#') {
        Some((location, reference)) => (location, Some(reference)),
        None => (rest, None),
    };
    let mut parts = location.trim_end_matches('/').split('/');
    let host = parts.next()?;
    let owner = parts.next()?;
    let repo = parts.next()?;
    if host.is_empty() || parts.next().is_some() {
        return None;
    }
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    if !valid_repo_segment(owner) || !valid_repo_segment(repo) {
        return None;
    }
    if reference.is_some_and(|reference| !valid_ref(reference)) {
        return None;
    }
    Some(PluginSource::GitHub {
        spec: spec.to_string(),
    })
}

/// scp-like `git@host:owner/repo[.git]` or generic `git+https://host/...`.
fn other_git(spec: &str) -> Option<PluginSource> {
    let lower = spec.to_ascii_lowercase();
    let git_url = lower.starts_with("git://")
        || spec.starts_with("git+")
        || lower.starts_with("git+https://")
        || lower.starts_with("git+http://")
        || lower.starts_with("git+ssh://");
    let scp = spec
        .strip_prefix("git@")
        .and_then(|rest| rest.split_once(':'))
        .is_some_and(|(host, path)| !host.is_empty() && !path.is_empty());
    (git_url || scp).then(|| PluginSource::GitHub {
        spec: spec.to_string(),
    })
}

fn valid_package_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 214 {
        return false;
    }
    let lower_ok = |part: &str| {
        !part.is_empty()
            && !part.starts_with('.')
            && !part.starts_with('_')
            && part.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'.' | b'_' | b'~' | b'-')
            })
    };
    match name.split_once('/') {
        Some((scope, plain)) => {
            scope.starts_with('@')
                && lower_ok(&scope[1..])
                && lower_ok(plain)
        }
        None => lower_ok(name),
    }
}

fn registry_source(spec: &str) -> Result<PluginSource, String> {
    let at = spec.char_indices().skip(1).find_map(|(index, ch)| {
        // Skip the scope separator in `@scope/name`; the version `@` comes after the name.
        (ch == '@' && !spec[..index].ends_with('/')).then_some(index)
    });
    let (name, range) = match at {
        Some(index) => (&spec[..index], Some(&spec[index + 1..])),
        None => (spec, None),
    };
    if !valid_package_name(name) {
        return Err(invalid(
            "不支持的插件来源：请使用本地目录绝对路径（可带 file:/link: 前缀）、本地或 HTTP(S) tarball（.tgz/.tar.gz）、Git 地址（github:owner/repo[#ref] 或 https://github.com/owner/repo）或 npm 包名（如 dsh-context 或 dsh-context@0.101.1）",
        ));
    }
    if let Some(range) = range
        && (range.is_empty()
            || range.len() > 128
            || range.bytes().any(|byte| {
                !(byte.is_ascii_alphanumeric()
                    || matches!(byte, b'.' | b'_' | b'~' | b'-' | b'^' | b'<' | b'>' | b'=' | b'|' | b'*' | b'+'))
            }))
    {
        return Err(invalid("npm 插件版本范围无效"));
    }
    Ok(PluginSource::Npm {
        spec: spec.to_string(),
        name: name.to_string(),
    })
}

fn url_host(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let authority = rest.split('/').next()?;
    let host = authority.rsplit_once('@').map(|(_, host)| host).unwrap_or(authority);
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

impl PluginSource {
    /// Read one spec as typed into its installable source form.
    ///
    /// Local paths must be absolute: a relative path would resolve against the
    /// Host's working directory, which means nothing to a browser, and against
    /// the profile when the CLI is invoked from elsewhere.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let spec = raw.trim();
        if spec.is_empty() {
            return Err(invalid("插件来源不能为空"));
        }
        if spec.len() > MAX_SPEC_LEN {
            return Err(invalid("插件来源过长（最多 400 个字符）"));
        }
        if spec.chars().any(char::is_control) {
            return Err(invalid("插件来源包含非法控制字符"));
        }
        let path = spec
            .strip_prefix("file:")
            .or_else(|| spec.strip_prefix("link:"))
            .unwrap_or(spec);
        let had_prefix = path.len() != spec.len();
        if had_prefix || Path::new(path).is_absolute() {
            if !Path::new(path).is_absolute() {
                return Err(invalid(
                    "本地路径必须是绝对路径（如 /abs/path/to/plugin 或 file:/abs/path/to/plugin）",
                ));
            }
            if is_tarball(path) {
                let clean_path = path.split_once('#').map(|(path, _)| path).unwrap_or(path);
                return Ok(PluginSource::Tarball {
                    spec: spec.to_string(),
                    path: Some(PathBuf::from(clean_path)),
                    host: None,
                });
            }
            return Ok(PluginSource::LocalDir {
                path: PathBuf::from(path),
            });
        }
        if spec.starts_with("./") || spec.starts_with("../") || spec == "." || spec == ".." {
            return Err(invalid(
                "本地路径必须是绝对路径（如 /abs/path/to/plugin 或 file:/abs/path/to/plugin）",
            ));
        }
        if let Some(source) = git_shorthand(spec)? {
            return Ok(source);
        }
        let git_url = {
            let lower = spec.to_ascii_lowercase();
            lower.starts_with("git://")
                || spec.starts_with("git+https://")
                || spec.starts_with("git+http://")
                || spec.starts_with("git+ssh://")
                || lower.starts_with("git@")
        };
        if git_url && !is_tarball(spec) {
            if let Some(source) = other_git(spec) {
                return Ok(source);
            }
        }
        if !is_tarball(spec)
            && let Some(source) = hosted_repository_url(spec)
        {
            return Ok(source);
        }
        if spec.starts_with("https://") || spec.starts_with("http://") {
            if is_tarball(spec) {
                return Ok(PluginSource::Tarball {
                    spec: spec.to_string(),
                    path: None,
                    host: url_host(spec),
                });
            }
            return Err(invalid(
                "不支持的插件来源：URL 必须指向 Git 仓库或 tarball（.tgz/.tar.gz）",
            ));
        }
        if spec.contains("://") {
            return Err(invalid(
                "不支持的插件来源：URL 必须指向 Git 仓库或 tarball（.tgz/.tar.gz）",
            ));
        }
        registry_source(spec)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_and_prefixed_local_paths_are_local_directories() {
        for spec in [
            "/tmp/plugin",
            "file:/tmp/plugin",
            "link:/tmp/plugin",
            "  /tmp/plugin with spaces  ",
        ] {
            let parsed = PluginSource::parse(spec).unwrap();
            assert!(
                matches!(&parsed, PluginSource::LocalDir { path } if path.is_absolute()),
                "{spec} => {parsed:?}"
            );
        }
        assert_eq!(
            PluginSource::parse("file:/tmp/plugin").unwrap(),
            PluginSource::LocalDir {
                path: PathBuf::from("/tmp/plugin")
            }
        );
    }

    #[test]
    fn relative_paths_are_refused_and_tarballs_are_parsed() {
        for spec in ["./plugin", "../plugin", ".", "..", "file:relative/plugin"] {
            let error = PluginSource::parse(spec).unwrap_err();
            assert!(error.contains("绝对路径"), "{spec}: {error}");
        }
        assert_eq!(
            PluginSource::parse("/tmp/plugin.tgz").unwrap(),
            PluginSource::Tarball {
                spec: "/tmp/plugin.tgz".into(),
                path: Some(PathBuf::from("/tmp/plugin.tgz")),
                host: None
            }
        );
        assert_eq!(
            PluginSource::parse("file:/tmp/plugin.tar.gz#main").unwrap(),
            PluginSource::Tarball {
                spec: "file:/tmp/plugin.tar.gz#main".into(),
                path: Some(PathBuf::from("/tmp/plugin.tar.gz")),
                host: None
            }
        );
        assert_eq!(
            PluginSource::parse("https://example.com/pkg.tgz").unwrap(),
            PluginSource::Tarball {
                spec: "https://example.com/pkg.tgz".into(),
                path: None,
                host: Some("example.com".into())
            }
        );
    }

    #[test]
    fn github_shorthands_urls_and_refs_are_git_sources() {
        let commit = "0123456789abcdef0123456789abcdef01234567";
        for spec in [
            "github:owner/repo".to_string(),
            format!("github:owner/repo#{commit}"),
            "github:owner/repo#main".into(),
            "gitlab:owner/repo".into(),
            "bitbucket:owner/repo#v1".into(),
            "gist:owner/abc123".into(),
            "https://github.com/bowenliang123/dsh-context".into(),
            "https://github.com/bowenliang123/dsh-context.git".into(),
            "https://github.com/bowenliang123/dsh-context#v0.101.1".into(),
            "git+https://github.com/owner/repo.git#main".into(),
            "git@github.com:owner/repo.git".into(),
        ] {
            assert_eq!(
                PluginSource::parse(&spec).unwrap(),
                PluginSource::GitHub { spec: spec.clone() },
                "{spec}"
            );
        }
        for bad in [
            "github:owner".to_string(),
            "github:owner/repo#".to_string(),
            "github:owner/repo/extra".to_string(),
            "github:bad repo/name".to_string(),
            "https://github.com/owner".into(),
            "https://example.com/not-git".into(),
        ] {
            assert!(PluginSource::parse(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn registry_package_specs_are_npm_sources() {
        for (spec, name) in [
            ("dsh-context", "dsh-context"),
            ("dsh-context@0.101.1", "dsh-context"),
            ("dsh-context@^0.100.1", "dsh-context"),
            ("@acme/plugin", "@acme/plugin"),
            ("@acme/plugin@1.2.3", "@acme/plugin"),
        ] {
            assert_eq!(
                PluginSource::parse(spec).unwrap(),
                PluginSource::Npm {
                    spec: spec.into(),
                    name: name.into()
                },
                "{spec}"
            );
        }
        for bad in [
            "dsh-context@",
            "dsh-context@1.0.0;rm",
            "BadName",
            "@scope/",
            "plugin with spaces",
        ] {
            assert!(PluginSource::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn empty_oversized_control_and_unsupported_specs_are_refused() {
        assert!(PluginSource::parse("   ").unwrap_err().contains("不能为空"));
        assert!(
            PluginSource::parse(&"a".repeat(MAX_SPEC_LEN + 1))
                .unwrap_err()
                .contains("过长")
        );
        assert!(
            PluginSource::parse("/tmp/plug\nin")
                .unwrap_err()
                .contains("控制字符")
        );
        for spec in ["https://example.com/plugin.zip", "ftp://example.com/a.tgz"] {
            let error = PluginSource::parse(spec).unwrap_err();
            assert!(error.contains("不支持"), "{spec}: {error}");
        }
    }
}
