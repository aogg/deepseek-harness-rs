//! dsh — command-line entry. Rust port of `apps/cli/src/args.ts` (the
//! launcher parses only what it owns: which profile to boot, which extra
//! patch overlays to apply, and the config dumps; everything after its own
//! flags belongs to the booted tree verbatim).

pub mod acp_stdio;
pub mod headless;
mod history_import;
pub mod native_plugin;
pub mod profile_boot;
pub mod run_profile;
pub mod sdk_stdio;
pub mod web_readiness;
mod web_readiness_publish;
pub mod web_stdio;

pub use run_profile::{
    ProfileInterrupt, ProfileInterruptLatch, ProfileSurface, RunProfileHandle, RunProfileRequest,
    resolve_profile_surface, run_profile, run_profile_with_interrupt,
};

/// Boot a named profile and hand it the invocation's inner arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileInvocation {
    pub profile: String,
    /// Shipped template that replaces the named profile before booting.
    pub from_default_profile: Option<String>,
    /// Extra patch-list overlays applied after the profile's own layer, in
    /// argv order.
    pub patches: Vec<String>,
    /// Everything after the launcher's own flags, verbatim, for injected
    /// app plugins.
    pub args: Vec<String>,
}

/// Print a composed profile tree and exit without booting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DumpConfigInvocation {
    pub profile: String,
    /// Shipped template that replaces the named profile before booting.
    pub from_default_profile: Option<String>,
    /// Omit the profile's user layer and --patch overlays; print bundle
    /// layers only.
    pub default_only: bool,
    pub patches: Vec<String>,
}

/// Print declared profile-entry JSON Schema and exit without booting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DumpConfigSchemaInvocation {
    pub profile: String,
    pub from_default_profile: Option<String>,
    pub patches: Vec<String>,
}

/// Manage a profile's plugins: forward `args` to pnpm inside the profile
/// directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginInvocation {
    pub profile: String,
    /// Raw pnpm arguments, verbatim.
    pub args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginCommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: std::path::PathBuf,
}

pub fn plugin_command_spec(
    invocation: &PluginInvocation,
    home: &std::path::Path,
) -> Result<PluginCommandSpec, String> {
    let cwd = dsh_app_boot::resolve_profile_dir(&invocation.profile, home)?;
    if !cwd.join("package.json").exists() {
        let bundles: Vec<String> =
            match dsh_app_boot::profile_templates().get(invocation.profile.as_str()) {
                Some(template) => template
                    .iter()
                    .map(|bundle| (*bundle).to_string())
                    .collect(),
                None => dsh_app_boot::DEFAULT_PROFILE_BUNDLES
                    .iter()
                    .map(|bundle| (*bundle).to_string())
                    .collect(),
            };
        dsh_app_boot::init_profile(&cwd, &bundles).map_err(|error| {
            format!(
                "dsh: cannot initialize profile {:?}: {error}",
                invocation.profile
            )
        })?;
        eprintln!(
            "dsh: initialized profile {} at {}",
            invocation.profile,
            cwd.display()
        );
    }
    Ok(PluginCommandSpec {
        program: "dsh-native-plugin".to_string(),
        args: invocation.args.clone(),
        cwd,
    })
}

fn ensure_profile_for_plugin(profile: &str, dir: &std::path::Path) -> Result<(), String> {
    if dir.join("package.json").exists() {
        return Ok(());
    }
    let bundles: Vec<String> = match dsh_app_boot::profile_templates().get(profile) {
        Some(template) => template.iter().map(|bundle| (*bundle).to_string()).collect(),
        None => dsh_app_boot::DEFAULT_PROFILE_BUNDLES
            .iter()
            .map(|bundle| (*bundle).to_string())
            .collect(),
    };
    dsh_app_boot::init_profile(dir, &bundles)
        .map_err(|error| format!("dsh: cannot initialize profile {profile:?}: {error}"))?;
    eprintln!("dsh: initialized profile {} at {}", profile, dir.display());
    Ok(())
}

/// Official DSH-owned `dsh plugin` commands (`allow-version`,
/// `revoke-version`, `version-exemptions`); everything else is pnpm input.
fn version_command(profile: &str, dir: &std::path::Path, args: &[String]) -> Result<Option<i32>, String> {
    let Some(command) = args.first().map(String::as_str) else {
        return Ok(None);
    };
    if !matches!(command, "allow-version" | "revoke-version" | "version-exemptions") {
        return Ok(None);
    }
    let rest = &args[1..];
    let mut package_version: Option<String> = None;
    let mut runtime_version: Option<String> = None;
    let mut accept_risk = false;
    let mut index = 0;
    while index < rest.len() {
        let argument = &rest[index];
        if argument == "--accept-risk" && command == "allow-version" && !accept_risk {
            accept_risk = true;
        } else if argument == "--dsh-version" && runtime_version.is_none() {
            index += 1;
            runtime_version = rest.get(index).cloned();
        } else if let Some(value) = argument.strip_prefix("--dsh-version=")
            && runtime_version.is_none()
        {
            runtime_version = Some(value.to_string());
        } else if !argument.starts_with('-') && package_version.is_none() {
            package_version = Some(argument.clone());
        } else {
            return Err(format!("dsh: unexpected argument {}", serde_json::to_string(argument).unwrap_or_default()));
        }
        index += 1;
    }
    if command == "version-exemptions" && !rest.is_empty() {
        return Err("usage: dsh plugin version-exemptions".into());
    }
    let request = if command == "version-exemptions" {
        None
    } else {
        let (Some(package_version), Some(runtime_version)) = (package_version, runtime_version) else {
            return Err(format!(
                "usage: dsh plugin {command} <package@version> --dsh-version <exact>{}",
                if command == "allow-version" { " --accept-risk" } else { "" }
            ));
        };
        Some((package_version, runtime_version))
    };
    if command == "allow-version" {
        eprintln!("dsh: warning: allowing incompatible plugin versions can break the application or corrupt data. Approval applies only to the exact package and DSH versions.");
    }
    ensure_profile_for_plugin(profile, dir)?;
    match request {
        None => {
            let read = dsh_app_boot::profile_compatibility::read_profile_compatibility(dir);
            for warning in read.warnings {
                eprintln!("dsh: warning: {warning}");
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&read.exemptions).unwrap_or_else(|_| "[]".into())
            );
        }
        Some((package_version, runtime_version)) => {
            let current = dsh_app_boot::profile_compatibility::get_dsh_runtime_version()
                .map_err(|error| format!("dsh: {error}"))?
                .to_string();
            futures::executor::block_on(dsh_app_boot::profile_compatibility::set_profile_version_exemption(
                dir,
                &package_version,
                &runtime_version,
                &current,
                command == "allow-version",
                accept_risk,
            ))
            .map_err(|error| format!("dsh: {error}"))?;
            println!(
                "dsh: {} {} for DSH {}",
                if command == "allow-version" { "allowed" } else { "revoked" },
                package_version,
                runtime_version
            );
        }
    }
    Ok(Some(0))
}

/// Run one `dsh plugin` invocation. Official behavior forwards remaining
/// arguments verbatim to pnpm inside the profile directory; the profile-aware
/// `add` / `remove` / `list` / `recover` / `pending-builds` subset is handled
/// natively so manifest, bundle selection and recovery records stay coherent.
/// Returns the process exit code.
pub fn run_plugin_command(
    invocation: &PluginInvocation,
    home: &std::path::Path,
) -> Result<i32, String> {
    let spec = plugin_command_spec(invocation, home)?;
    let profile = invocation.profile.as_str();
    if let Some(code) = version_command(profile, &spec.cwd, &invocation.args)? {
        return Ok(code);
    }
    if spec.cwd.join("package.json").exists() {
        for warning in dsh_app_boot::profile_compatibility::read_profile_compatibility(&spec.cwd).warnings {
            eprintln!("dsh: warning: {warning}");
        }
    }
    let subcommand = invocation.args.first().map(String::as_str);
    let native = match subcommand {
        Some("add") => invocation.args.len() == 2,
        Some("remove") => invocation.args.len() == 2,
        Some("list") | Some("recover") | Some("pending-builds") => invocation.args.len() == 1,
        _ => false,
    };
    if native {
        if let Some("add") = subcommand {
            // Surface the same exact-version hint as the official launcher on failure.
            return match native_plugin::run(&spec.cwd, &invocation.args) {
                Ok(()) => Ok(0),
                Err(error) => {
                    eprintln!("{error}");
                    if invocation.args.iter().any(|argument| {
                        let lower = argument.to_ascii_lowercase();
                        argument.starts_with("git+") || lower.starts_with("github:") || lower.contains(".git")
                    }) {
                        eprintln!(
                            "dsh: git-hosted plugins build on install via their prepare script, which pnpm blocks until allowed — approve the printed allowBuilds key in {} then re-run",
                            spec.cwd.join("pnpm-workspace.yaml").display()
                        );
                    }
                    Ok(1)
                }
            };
        }
        return native_plugin::run(&spec.cwd, &invocation.args).map(|()| 0);
    }
    // The official `dsh plugin` forwards every other argument vector verbatim
    // to pnpm in the profile directory (including `add --help`, `why`, `ls`,
    // `update`, `install`, ...). Inherit stdio so pnpm keeps the terminal.
    let program = if cfg!(windows) { "pnpm.cmd" } else { "pnpm" };
    let status = std::process::Command::new(program)
        .args(&invocation.args)
        .current_dir(&spec.cwd)
        .env("NO_COLOR", "1")
        .status();
    match status {
        Ok(status) => {
            let code = status.code().unwrap_or(1);
            if code == 127 {
                eprintln!("dsh: pnpm was not found; install pnpm and make it available on PATH.");
            }
            Ok(code)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("dsh: pnpm was not found; install pnpm and make it available on PATH.");
            Ok(127)
        }
        Err(error) => Err(format!("dsh: failed to run pnpm: {error}")),
    }
}

/// Read-only legacy-history inspection. It never writes to the source or DSH_HOME.
pub fn inspect_legacy_history(source: &std::path::Path) -> Result<String, String> {
    if !source.exists() {
        return Err(format!(
            "history source does not exist: {}",
            source.display()
        ));
    }
    let mut jsonl = 0usize;
    let mut other = 0usize;
    fn visit(path: &std::path::Path, jsonl: &mut usize, other: &mut usize) -> std::io::Result<()> {
        if path.is_dir() {
            for entry in std::fs::read_dir(path)? {
                visit(&entry?.path(), jsonl, other)?;
            }
        } else if path.extension().and_then(|v| v.to_str()) == Some("jsonl") {
            *jsonl += 1;
        } else {
            *other += 1;
        }
        Ok(())
    }
    visit(source, &mut jsonl, &mut other)
        .map_err(|error| format!("history scan failed: {error}"))?;
    Ok(format!(
        "source={}\njsonl_files={}\nother_files={}\nimport=not_performed\n",
        source.display(),
        jsonl,
        other
    ))
}

pub fn import_legacy_history(
    source: &std::path::Path,
    target_home: &std::path::Path,
) -> Result<usize, String> {
    history_import::import(source, target_home)
}

/// The resolved `dsh` invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DshInvocation {
    Profile(ProfileInvocation),
    DumpConfig(DumpConfigInvocation),
    DumpConfigSchema(DumpConfigSchemaInvocation),
    Plugin(PluginInvocation),
    HistoryInspect(HistoryInspectInvocation),
    HistoryImport(HistoryImportInvocation),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryInspectInvocation {
    pub source: std::path::PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryImportInvocation {
    pub source: std::path::PathBuf,
    pub target_home: std::path::PathBuf,
}

/// The launcher's own help text (official `dsh --help`).
pub const HELP_TEXT: &str = "\
Usage: dsh [--profile] <name> [options] [app-args...]
       dsh plugin --profile <name> <pnpm-args...>

dsh: boot a DeepSeek Harness profile — an ordered stack of plugin-bundle patch
layers under your own overrides.

Arguments:
  args                           arguments for the booted profile's app (see:
                                 dsh --profile <name> --help)

Options:
  -V, --version                  output the version number
  --profile <name>               the profile under $DSH_HOME/profiles to boot
  --from-default-profile <name>  replace a custom profile with a fresh copy of a
                                 shipped profile template
  --patch <path>                 extra patch-list overlay applied after the
                                 profile layer (repeatable)
  --dump-config                  print the composed profile tree and exit
  --dump-config-schema           print JSON Schema for profile entries and
                                 patches without mounting
  --dump-default-config          print the profile tree without its user layer
                                 or --patch overlays and exit

Examples:
  dsh web                                   boot the web profile (same as: dsh --profile web)
  dsh rescue --from-default-profile web
                                            recreate rescue from the shipped web template, then boot it
  dsh headless \"run the tests\"              answer one task, print the result, and exit
  dsh tui --patch ./extra.yml               boot a custom profile with one extra overlay
  dsh tui --resume <session>                arguments after the launcher flags reach the app
  dsh web --help                            the web app's own flags and help
  dsh plugin --profile tui add <package>    install a plugin into the tui profile

";

/// The `dsh plugin` forwarder help text (official `dsh plugin --help`).
pub const PLUGIN_HELP: &str = "\
Usage: dsh plugin [options] [args...]

manage a profile's plugins by forwarding the remaining arguments to pnpm in the
profile directory

Arguments:
  args              pnpm arguments, forwarded verbatim (add <pkg>, remove <pkg>,
                    why <pkg>, ...)

Options:
  --profile <name>  the profile whose plugins to manage (initialized on first
                    use)
  -h, --help        show this help
";

/// Parse failure: the CLI prints the message and exits with a code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DshArgsError {
    pub message: String,
    pub exit_code: i32,
}

impl DshArgsError {
    fn error(message: impl Into<String>) -> Self {
        Self {
            message: format!("error: {}", message.into()),
            exit_code: 1,
        }
    }

    fn exit(message: impl Into<String>, exit_code: i32) -> Self {
        Self {
            message: message.into(),
            exit_code,
        }
    }
}

impl std::fmt::Display for DshArgsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// The launcher flags shared by every profile name.
#[derive(Default)]
struct BootOptions {
    patch: Vec<String>,
    from_default_profile: Option<String>,
    dump_config: bool,
    dump_default_config: bool,
    dump_config_schema: bool,
}

fn reject_electron_profile(profile: &str) -> Result<(), DshArgsError> {
    if profile.eq_ignore_ascii_case("desktop") {
        return Err(DshArgsError::error(
            "profile \"desktop\" is managed exclusively by the Electron application",
        ));
    }
    Ok(())
}

fn option_operand<'a>(
    args: &'a [String],
    index: usize,
    flag: &str,
    attached: Option<&'a str>,
) -> Result<(String, usize), DshArgsError> {
    if let Some(value) = attached {
        return Ok((value.to_string(), index + 1));
    }
    let Some(value) = args.get(index + 1) else {
        return Err(DshArgsError::error(format!(
            "option '{flag}' argument missing"
        )));
    };
    Ok((value.clone(), index + 2))
}

fn split_long_option(token: &str) -> (&str, Option<&str>) {
    match token.split_once('=') {
        Some((name, value)) if name.starts_with("--") => (name, Some(value)),
        _ => (token, None),
    }
}

/// Resolve a boot or dump invocation from the launcher flags and the
/// leftover inner arguments.
fn resolve_boot(
    profile: String,
    options: BootOptions,
    args: Vec<String>,
) -> Result<DshInvocation, DshArgsError> {
    let patches = options.patch;
    if patches.iter().any(|patch| patch.is_empty()) {
        return Err(DshArgsError::error("--patch needs a path"));
    }
    if options.from_default_profile.as_deref() == Some("") {
        return Err(DshArgsError::error("--from-default-profile needs a name"));
    }
    let dumps = [
        options.dump_config,
        options.dump_default_config,
        options.dump_config_schema,
    ]
    .into_iter()
    .filter(|flag| *flag)
    .count();
    if dumps == 0 {
        return Ok(DshInvocation::Profile(ProfileInvocation {
            profile,
            from_default_profile: options.from_default_profile,
            patches,
            args,
        }));
    }
    if dumps > 1 {
        return Err(DshArgsError::error(
            "--dump-config, --dump-default-config, and --dump-config-schema are mutually exclusive",
        ));
    }
    if !args.is_empty() {
        let rendered: Vec<String> = args
            .iter()
            .map(|argument| format!("{argument:?}"))
            .collect();
        return Err(DshArgsError::error(format!(
            "config dumps take no app arguments, got {}",
            rendered.join(" ")
        )));
    }
    if options.dump_config_schema {
        return Ok(DshInvocation::DumpConfigSchema(
            DumpConfigSchemaInvocation {
                profile,
                from_default_profile: options.from_default_profile,
                patches,
            },
        ));
    }
    let default_only = options.dump_default_config;
    if default_only && !patches.is_empty() {
        return Err(DshArgsError::error(
            "--dump-default-config prints the bundle layers and takes no --patch",
        ));
    }
    Ok(DshInvocation::DumpConfig(DumpConfigInvocation {
        profile,
        from_default_profile: options.from_default_profile,
        default_only,
        patches,
    }))
}

/// Parse one profile/dump invocation. Launcher-owned flags end at the first
/// token the launcher does not own; the remainder belongs to the app verbatim.
fn parse_options(args: &[String], version: &str) -> Result<DshInvocation, DshArgsError> {
    let mut options = BootOptions::default();
    let mut profile: Option<String> = None;
    let mut inner: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let token = args[i].as_str();
        let (flag, attached) = split_long_option(token);
        match flag {
            "--profile" => {
                if profile.is_some() {
                    return Err(DshArgsError::error("select a profile only once"));
                }
                let (value, next) = option_operand(args, i, "--profile <name>", attached)?;
                profile = Some(value);
                i = next;
            }
            "--from-default-profile" => {
                let (value, next) =
                    option_operand(args, i, "--from-default-profile <name>", attached)?;
                options.from_default_profile = Some(value);
                i = next;
            }
            "--patch" => {
                let (value, next) = option_operand(args, i, "--patch <path>", attached)?;
                options.patch.push(value);
                i = next;
            }
            "--dump-config" if attached.is_none() => {
                options.dump_config = true;
                i += 1;
            }
            "--dump-default-config" if attached.is_none() => {
                options.dump_default_config = true;
                i += 1;
            }
            "--dump-config-schema" if attached.is_none() => {
                options.dump_config_schema = true;
                i += 1;
            }
            "-V" | "--version" if attached.is_none() => {
                return Err(DshArgsError::exit(format!("{version}\n"), 0));
            }
            "--" => {
                inner.extend_from_slice(&args[i + 1..]);
                break;
            }
            _ => {
                inner.extend_from_slice(&args[i..]);
                break;
            }
        }
    }
    let Some(profile) = profile else {
        if inner
            .iter()
            .any(|argument| argument == "-h" || argument == "--help")
        {
            return Err(DshArgsError::exit(HELP_TEXT, 0));
        }
        return Err(DshArgsError::error("--profile <name> is required"));
    };
    if profile.is_empty() {
        return Err(DshArgsError::error("--profile needs a name"));
    }
    reject_electron_profile(&profile)?;
    resolve_boot(profile, options, inner)
}

fn parse_plugin_args(args: &[String]) -> Result<DshInvocation, DshArgsError> {
    let mut profile: Option<String> = None;
    let mut i = 0;
    let mut forwarded: Vec<String> = Vec::new();
    while i < args.len() {
        let token = args[i].as_str();
        let (flag, attached) = split_long_option(token);
        match flag {
            "--profile" => {
                if profile.is_some() {
                    return Err(DshArgsError::error(
                        "option '--profile <name>' argument is invalid. select a profile only once",
                    ));
                }
                let (value, next) = option_operand(args, i, "--profile <name>", attached)?;
                profile = Some(value);
                i = next;
            }
            "-h" | "--help" if attached.is_none() => {
                return Err(DshArgsError::exit(PLUGIN_HELP, 0));
            }
            "--" => {
                forwarded.extend_from_slice(&args[i + 1..]);
                break;
            }
            _ if token.starts_with('-') => {
                // Unknown option: commander keeps recognizing a later help
                // option before forwarding the remainder to pnpm.
                if args[i..]
                    .iter()
                    .skip(1)
                    .take_while(|arg| arg.as_str() != "--")
                    .any(|arg| arg == "-h" || arg == "--help")
                {
                    return Err(DshArgsError::exit(PLUGIN_HELP, 0));
                }
                forwarded.extend_from_slice(&args[i..]);
                break;
            }
            _ => {
                forwarded.extend_from_slice(&args[i..]);
                break;
            }
        }
    }
    let Some(profile) = profile else {
        return Err(DshArgsError::error(
            "required option '--profile <name>' not specified",
        ));
    };
    if profile.is_empty() {
        return Err(DshArgsError::error("--profile needs a name"));
    }
    reject_electron_profile(&profile)?;
    if forwarded.is_empty() {
        return Err(DshArgsError::error(
            "plugin needs pnpm arguments to forward (e.g. add <package>)",
        ));
    }
    Ok(DshInvocation::Plugin(PluginInvocation {
        profile,
        args: forwarded,
    }))
}

/// Resolve argv into one invocation, or an error for help (exit 0),
/// version (exit 0), or a parse failure (exit 1).
pub fn parse_dsh_args(argv: &[String], version: &str) -> Result<DshInvocation, DshArgsError> {
    // The read-only legacy-history inspector is a Rust extension, intentionally
    // separate from Host boot.
    if argv.first().map(String::as_str) == Some("history") {
        return match argv.get(1).map(String::as_str) {
            Some("inspect") if argv.len() == 3 => {
                Ok(DshInvocation::HistoryInspect(HistoryInspectInvocation {
                    source: argv[2].clone().into(),
                }))
            }
            Some("inspect") => Err(DshArgsError::error(
                "history inspect needs a source directory",
            )),
            Some("import") if argv.len() == 5 && argv[3] == "--to" => {
                Ok(DshInvocation::HistoryImport(HistoryImportInvocation {
                    source: argv[2].clone().into(),
                    target_home: argv[4].clone().into(),
                }))
            }
            Some("import") => Err(DshArgsError::error(
                "history import needs <source> --to <DSH_HOME>",
            )),
            _ => Err(DshArgsError::error("history supports inspect and import")),
        };
    }
    let first = argv.first().map(String::as_str);
    if first == Some("plugin") {
        return parse_plugin_args(&argv[1..]);
    }
    // Official shorthand: a leading non-option profile name (`dsh web ...`)
    // expands to `--profile <name>` without a profile lookup.
    let expanded: Vec<String> = match first {
        Some(name) if !name.starts_with('-') => {
            let mut args = Vec::with_capacity(argv.len() + 1);
            args.push("--profile".to_string());
            args.extend_from_slice(argv);
            args
        }
        _ => argv.to_vec(),
    };
    parse_options(&expanded, version)
}

/// Official `dsh acp --help` text.
pub const ACP_HELP: &str = "\
Usage: dsh --profile acp [options]

Serve automation clients over Agent Client Protocol stdio.

Options:
  -h, --help  show this help

Example:
  dsh --profile acp     serve ACP until the client disconnects

";

/// Official `dsh sdk* --help` text, parameterized by profile name.
pub fn sdk_help(profile: &str) -> String {
    format!(
        "Usage: dsh --profile {profile} [options]\n\nServe DeepSeek Harness SDK clients over stdio JSON-RPC.\n\nOptions:\n  -h, --help  show this help\n\nExample:\n  dsh --profile {profile}     serve one SDK runtime until its client disconnects\n\n"
    )
}

/// Official `dsh cua-mcp --help` text.
pub const CUA_MCP_HELP: &str = "\
Usage: dsh --profile cua-mcp [options]

Serve DeepSeek Harness Computer Use to an MCP client over stdio.

Options:
  -h, --help  display help for command

Examples:
  dsh --profile cua-mcp                          serve one MCP client until it closes stdin
  DSH_CUA_CONSENT=allow dsh --profile cua-mcp    automatically approve app access and system mouse and keyboard control
  DSH_CUA_WORKSPACE=/work dsh --profile cua-mcp  start programs in /work and let them write there

";

/// The profile's own help text for `-h`/`--help` interception before boot.
pub fn profile_help(profile: &str) -> Option<String> {
    match profile {
        "web" => Some(run_profile::WEB_HELP.to_string()),
        "headless" => Some(headless::HELP.to_string()),
        "acp" => Some(ACP_HELP.to_string()),
        "sdk" | "sdk-minimal" | "sdk-preset" => Some(sdk_help(profile)),
        "cua-mcp" => Some(CUA_MCP_HELP.to_string()),
        _ => None,
    }
}

/// Whether the inner app args ask for the profile's own help. Stops at `--`.
pub fn args_request_help(args: &[String]) -> bool {
    let mut skip = false;
    for arg in args {
        if skip {
            skip = false;
            continue;
        }
        if arg == "--" {
            break;
        }
        if arg == "-h" || arg == "--help" {
            return true;
        }
        if matches!(
            arg.as_str(),
            "--session-id" | "--permission-mode" | "--approval-policy" | "--add-dir"
        ) {
            skip = true;
        }
    }
    false
}

/// Create a shipped profile manifest on first use for Rust-native surfaces
/// that run without composing the JS profile tree.
pub fn ensure_shipped_profile_initialized(
    profile: &str,
    home: &std::path::Path,
) -> Result<(), String> {
    let dir = dsh_app_boot::resolve_profile_dir(profile, home)?;
    if dir.join("package.json").exists() {
        return Ok(());
    }
    let bundles: Vec<String> = match dsh_app_boot::profile_templates().get(profile) {
        Some(template) => template
            .iter()
            .map(|bundle| (*bundle).to_string())
            .collect(),
        None => {
            return Err(format!(
                "dsh: profile {profile:?} does not exist; create it with 'dsh plugin --profile {profile} add <package>'"
            ));
        }
    };
    dsh_app_boot::init_profile(&dir, &bundles)
        .map_err(|error| format!("dsh: cannot initialize profile {profile:?}: {error}"))
}

#[cfg(test)]
mod args_tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<DshInvocation, DshArgsError> {
        let argv: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
        parse_dsh_args(&argv, "9.9.9")
    }

    #[test]
    fn shorthand_profile_and_launcher_flags_match_official_args_contract() {
        assert_eq!(
            parse(&["web", "--port", "3080"]).unwrap(),
            DshInvocation::Profile(ProfileInvocation {
                profile: "web".into(),
                from_default_profile: None,
                patches: Vec::new(),
                args: vec!["--port".into(), "3080".into()],
            })
        );
        assert_eq!(
            parse(&[
                "--profile=rescue",
                "--from-default-profile=web",
                "--patch=a.yml",
                "--",
                "--x"
            ])
            .unwrap(),
            DshInvocation::Profile(ProfileInvocation {
                profile: "rescue".into(),
                from_default_profile: Some("web".into()),
                patches: vec!["a.yml".into()],
                args: vec!["--x".into()],
            })
        );
        assert_eq!(
            parse(&["--dump-config", "--profile", "web"]).unwrap(),
            DshInvocation::DumpConfig(DumpConfigInvocation {
                profile: "web".into(),
                from_default_profile: None,
                default_only: false,
                patches: Vec::new(),
            })
        );
        assert_eq!(
            parse(&["--profile", "web", "--dump-default-config"]).unwrap(),
            DshInvocation::DumpConfig(DumpConfigInvocation {
                profile: "web".into(),
                from_default_profile: None,
                default_only: true,
                patches: Vec::new(),
            })
        );
        assert_eq!(
            parse(&["--profile", "web", "--dump-config-schema"]).unwrap(),
            DshInvocation::DumpConfigSchema(DumpConfigSchemaInvocation {
                profile: "web".into(),
                from_default_profile: None,
                patches: Vec::new(),
            })
        );
        // Rust extension `history` keeps precedence over profile shorthand.
        assert!(matches!(
            parse(&["history", "inspect", "/tmp/x"]).unwrap(),
            DshInvocation::HistoryInspect(_)
        ));
    }

    #[test]
    fn launcher_flag_boundaries_follow_official_parser() {
        let invocation = parse(&[
            "--profile",
            "tui",
            "--patch",
            "one.yml",
            "--resume",
            "--patch",
            "not-a-launcher-flag.yml",
        ])
        .unwrap();
        assert_eq!(
            invocation,
            DshInvocation::Profile(ProfileInvocation {
                profile: "tui".into(),
                from_default_profile: None,
                patches: vec!["one.yml".into()],
                args: vec![
                    "--resume".into(),
                    "--patch".into(),
                    "not-a-launcher-flag.yml".into()
                ],
            })
        );
    }

    #[test]
    fn help_version_and_errors_match_official_messages() {
        let help = parse(&["--help"]).unwrap_err();
        assert_eq!(help.exit_code, 0);
        assert_eq!(help.message, HELP_TEXT);
        let version = parse(&["-V"]).unwrap_err();
        assert_eq!(version.exit_code, 0);
        assert_eq!(version.message, "9.9.9\n");
        assert!(parse(&["-h"]).unwrap_err().message.contains("Usage: dsh"));
        // Repeated profile selection and desktop must fail with official text.
        let repeated = parse(&["--profile", "web", "--profile", "headless"]).unwrap_err();
        assert_eq!(repeated.exit_code, 1);
        assert!(
            repeated.message.contains("select a profile only once"),
            "{}",
            repeated.message
        );
        for desktop in ["desktop", "Desktop"] {
            let error = parse(&["--profile", desktop]).unwrap_err();
            assert!(
                error
                    .message
                    .contains("is managed exclusively by the Electron application"),
                "{}",
                error.message
            );
        }
        // Dump flags are mutually exclusive and take no app arguments / patch
        // for dump-default-config.
        assert!(
            parse(&["web", "--dump-config", "--dump-default-config"])
                .unwrap_err()
                .message
                .contains("mutually exclusive")
        );
        assert!(
            parse(&["web", "--dump-config", "--port", "1"])
                .unwrap_err()
                .message
                .contains("take no app arguments")
        );
        assert!(
            parse(&["web", "--dump-default-config", "--patch", "x.yml"])
                .unwrap_err()
                .message
                .contains("takes no --patch")
        );
        let missing = parse(&[]).unwrap_err();
        assert!(
            missing.message.contains("--profile <name> is required"),
            "{}",
            missing.message
        );
        let unknown = parse(&["--bogus"]).unwrap_err();
        assert!(!unknown.message.is_empty());
    }

    #[test]
    fn plugin_forwarding_matches_official_boundaries() {
        assert_eq!(
            parse(&["plugin", "--profile", "tui", "add", "--help"]).unwrap(),
            DshInvocation::Plugin(PluginInvocation {
                profile: "tui".into(),
                args: vec!["add".into(), "--help".into()],
            })
        );
        // Unknown option after plugin ends forwarder option parsing, so a later
        // --profile is forwarded verbatim and --profile is missing.
        assert!(parse(&["plugin", "--filter", "x", "add"]).is_err());
        assert_eq!(
            parse(&["plugin", "--profile", "tui", "--filter", "x", "add"]).unwrap(),
            DshInvocation::Plugin(PluginInvocation {
                profile: "tui".into(),
                args: vec!["--filter".into(), "x".into(), "add".into()],
            })
        );
        let missing = parse(&["plugin", "add", "x"]).unwrap_err();
        assert!(missing.message.contains("--profile"), "{}", missing.message);
        let no_args = parse(&["plugin", "--profile", "tui"]).unwrap_err();
        assert!(
            no_args.message.contains("needs pnpm arguments"),
            "{}",
            no_args.message
        );
        // Forwarder help still wins after an unknown option.
        let help = parse(&[
            "plugin",
            "--profile",
            "tui",
            "--filter",
            "x",
            "add",
            "--help",
            "--hello",
        ])
        .unwrap_err();
        assert_eq!(help.exit_code, 0);
    }

    #[test]
    fn profile_help_detection_matches_each_shipped_profile() {
        assert_eq!(profile_help("web").unwrap(), run_profile::WEB_HELP);
        assert_eq!(profile_help("headless").unwrap(), headless::HELP);
        assert_eq!(profile_help("acp").unwrap(), ACP_HELP);
        assert!(profile_help("sdk").unwrap().contains("sdk"));
        assert!(profile_help("sdk-preset").unwrap().contains("sdk-preset"));
        assert!(profile_help("sdk-minimal").unwrap().contains("sdk-minimal"));
        assert_eq!(profile_help("cua-mcp").unwrap(), CUA_MCP_HELP);
        assert!(profile_help("custom").is_none());
        assert!(args_request_help(&["--port".into(), "--help".into()]));
        assert!(!args_request_help(&["--".into(), "--help".into()]));
        assert!(!args_request_help(&[
            "--session-id".into(),
            "--help".into()
        ]));
    }
}
