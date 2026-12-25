//! Plugin install-source grammar shared by the CLI and the Host web API.
//!
//! Mirrors the local/Git portion of the official
//! `packages/boot/plugin-manager/src/install-spec.ts` grammar: absolute local
//! directories (optionally prefixed with `file:` or `link:`) and Git specs
//! pinned to a full commit SHA. Registry names, tarballs and unpinned Git
//! specs are refused with an explicit reason until their installers exist.

use std::path::{Path, PathBuf};

/// Longest install spec accepted by the web API and the CLI.
pub const MAX_SPEC_LEN: usize = 400;

/// One install spec read into the source form this runtime can install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginSource {
    /// Absolute local plugin directory (`/abs/dir`, `file:/abs/dir`, `link:/abs/dir`).
    LocalDir { path: PathBuf },
    /// GitHub repository pinned to a full 40-character commit SHA
    /// (`github:owner/repo#<sha>`).
    GitHub { repo: String, commit: String },
}

fn invalid(reason: impl AsRef<str>) -> String {
    reason.as_ref().to_string()
}

fn is_hex_40(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn github_source(spec: &str) -> Result<PluginSource, String> {
    let bad =
        || invalid("GitHub 插件来源或提交 SHA 无效（应为 github:owner/repo#40位完整提交 SHA）");
    let source = spec.strip_prefix("github:").ok_or_else(bad)?;
    let (repo, commit) = source.split_once('#').ok_or_else(bad)?;
    if !is_hex_40(commit) {
        return Err(bad());
    }
    let parts: Vec<_> = repo.split('/').collect();
    if parts.len() != 2
        || parts.iter().any(|part| {
            part.is_empty()
                || !part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        })
    {
        return Err(bad());
    }
    Ok(PluginSource::GitHub {
        repo: repo.to_string(),
        commit: commit.to_string(),
    })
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
        if spec.starts_with("github:") {
            return github_source(spec);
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
            let lower = path.to_ascii_lowercase();
            if lower.ends_with(".tgz") || lower.ends_with(".tar.gz") {
                return Err(invalid(
                    "暂不支持压缩包插件来源，请解压后使用本地目录绝对路径",
                ));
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
        Err(invalid(
            "不支持的插件来源：请使用本地目录绝对路径（可带 file:/link: 前缀）或 github:owner/repo#40位完整提交 SHA",
        ))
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
    fn relative_and_tarball_local_paths_are_refused() {
        for spec in ["./plugin", "../plugin", ".", "..", "file:relative/plugin"] {
            let error = PluginSource::parse(spec).unwrap_err();
            assert!(error.contains("绝对路径"), "{spec}: {error}");
        }
        for spec in ["/tmp/plugin.tgz", "file:/tmp/plugin.tar.gz"] {
            let error = PluginSource::parse(spec).unwrap_err();
            assert!(error.contains("压缩包"), "{spec}: {error}");
        }
    }

    #[test]
    fn github_specs_require_a_full_commit_sha() {
        let commit = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(
            PluginSource::parse(&format!("github:owner/repo#{commit}")).unwrap(),
            PluginSource::GitHub {
                repo: "owner/repo".into(),
                commit: commit.into()
            }
        );
        for bad in [
            "github:owner/repo".to_string(),
            "github:owner/repo#abc123".to_string(),
            "github:owner#".to_string(),
            format!("github:owner/repo/extra#{commit}"),
            format!("github:bad repo/name#{commit}"),
        ] {
            let error = PluginSource::parse(&bad).unwrap_err();
            assert!(error.contains("GitHub"), "{bad}: {error}");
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
        for spec in ["@acme/plugin", "plugin@1.0.0", "https://example.com/p.tgz"] {
            let error = PluginSource::parse(spec).unwrap_err();
            assert!(error.contains("不支持的插件来源"), "{spec}: {error}");
        }
    }
}
