//! Find an actual Python installation, skipping Windows App Execution Aliases.
use std::path::{Path, PathBuf};

fn select(
    candidates: impl IntoIterator<Item = PathBuf>,
    profile: Option<&Path>,
) -> Option<PathBuf> {
    candidates
        .into_iter()
        .filter(|root| root.is_absolute())
        .filter(|root| dsh_shell::powershell::automatic_candidate_allowed(&root.join("python.exe")))
        .filter_map(|root| std::fs::canonicalize(root).ok())
        .find_map(|root| {
            if profile
                .and_then(|path| std::fs::canonicalize(path).ok())
                .is_some_and(|path| path == root)
            {
                return None;
            }
            let executable = root.join("python.exe");
            if !dsh_shell::powershell::automatic_candidate_allowed(&executable) {
                return None;
            }
            let dll = std::fs::read_dir(&root)
                .ok()?
                .filter_map(Result::ok)
                .any(|entry| {
                    let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                    name.starts_with("python") && name.ends_with(".dll") && entry.path().is_file()
                });
            (executable.is_file() && root.join("Lib").join("os.py").is_file() && dll).then(|| {
                PathBuf::from(crate::display_workspace_path(&executable.to_string_lossy()))
            })
        })
}
#[cfg(windows)]
pub(super) fn command(environment: &Path) -> Option<PathBuf> {
    let mut candidates = vec![environment.join("python"), environment.to_path_buf()];
    candidates.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let profile = std::env::var_os("USERPROFILE").map(PathBuf::from);
    select(candidates, profile.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn skips_aliases_and_profile_root_without_executing_any_candidate() {
        let root =
            std::env::temp_dir().join(format!("dsh-python-discovery-{}", uuid::Uuid::new_v4()));
        let alias = root.join("alias");
        let foreign = root.join(".codex/private-runtime");
        let install = root.join("python");
        std::fs::create_dir_all(&alias).unwrap();
        std::fs::write(alias.join("python.exe"), b"alias").unwrap();
        for directory in [&foreign, &install] {
            std::fs::create_dir_all(directory.join("Lib")).unwrap();
            for name in ["python.exe", "python312.dll", "Lib/os.py"] {
                std::fs::write(directory.join(name), b"fixture").unwrap();
            }
        }
        assert_eq!(
            select([alias.clone(), foreign.clone(), install.clone()], None),
            Some(PathBuf::from(crate::display_workspace_path(
                &std::fs::canonicalize(&install)
                    .unwrap()
                    .join("python.exe")
                    .to_string_lossy()
            )))
        );
        assert!(select([foreign], None).is_none());
        assert!(select([alias, install.clone()], Some(&install)).is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    fn python_install(directory: &Path) {
        std::fs::create_dir_all(directory.join("Lib")).unwrap();
        for name in ["python.exe", "python312.dll", "Lib/os.py"] {
            std::fs::write(directory.join(name), b"fixture").unwrap();
        }
    }

    #[test]
    fn relative_and_missing_candidates_fall_back_to_a_later_valid_install() {
        let root =
            std::env::temp_dir().join(format!("dsh-python-fallback-{}", uuid::Uuid::new_v4()));
        let install = root.join("D-drive").join("Python312");
        python_install(&install);
        // Relative entries (for example "." on PATH) and directories that do not
        // exist are skipped; discovery still reaches the valid absolute install.
        let relative = PathBuf::from("relative-python");
        let missing = root.join("E-drive").join("not-installed");
        assert_eq!(
            select([relative, missing, install.clone()], None),
            select([install], None)
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_install_is_canonicalized_to_its_target() {
        let root =
            std::env::temp_dir().join(format!("dsh-python-symlink-{}", uuid::Uuid::new_v4()));
        let install = root.join("Python312");
        python_install(&install);
        let link = root.join("python-link");
        std::os::unix::fs::symlink(&install, &link).unwrap();
        let resolved = select([link.clone()], None).expect("symlinked install is usable");
        let canonical = std::fs::canonicalize(&install).unwrap().join("python.exe");
        assert_eq!(
            resolved,
            PathBuf::from(crate::display_workspace_path(&canonical.to_string_lossy()))
        );
        assert_eq!(
            select([link.clone()], None),
            select([install.clone()], None)
        );
        // A symlink to a missing directory is ignored instead of crashing discovery.
        let dangling = root.join("dangling");
        std::os::unix::fs::symlink(root.join("gone"), &dangling).unwrap();
        assert!(select([dangling], None).is_none());
        std::fs::remove_dir_all(root).unwrap();
    }
}
