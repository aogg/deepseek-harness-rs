//! Model-facing ripgrep-backed `glob` and `grep` tools.

use cordis::{ArcValue, Context, InjectSpec, Plugin, PluginError, downcast};
use dsh_subprocess::{
    SubprocessAbort, SubprocessCollect, SubprocessOutputMode, SubprocessRuntime,
    SubprocessSpawnSpec, SubprocessStdinMode, SubprocessStdio,
};
use dsh_system_prompt::{PromptSection, SystemPrompt};
use dsh_tools::{ToolBodyError, ToolCallKind, ToolCallView, ToolDefinition, ToolOutputDefinition};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

pub const NAME: &str = "tool-fs-search";
pub const INJECT: [&str; 3] = ["tools", "systemPrompt", "subprocess"];
const VCS: [&str; 6] = [".git", ".svn", ".hg", ".bzr", ".jj", ".sl"];

#[derive(Clone)]
struct Config {
    sample: bool,
    glob_max: usize,
    grep_max: usize,
    line_max: usize,
    raw_max: u64,
    grace_ms: u64,
    stderr_max: u64,
    timeout_ms: u64,
}
impl Config {
    fn parse(value: &ArcValue) -> Result<Self, String> {
        let v = downcast::<serde_json::Value>(value)
            .cloned()
            .unwrap_or_default();
        let sample = v
            .get("sampleOverCapGlobResults")
            .and_then(|v| v.as_bool())
            .ok_or("tool-fs-search: sampleOverCapGlobResults is required")?;
        let positive = |name: &str, default: u64| -> Result<u64, String> {
            match v.get(name) {
                None => Ok(default),
                Some(x) => x
                    .as_u64()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| format!("tool-fs-search: {name} must be a positive integer")),
            }
        };
        Ok(Self {
            sample,
            glob_max: positive("globMaxResults", 100)? as usize,
            grep_max: positive("grepMaxMatches", 1000)? as usize,
            line_max: positive("grepMaxLineBytes", 2000)? as usize,
            raw_max: positive("rawOutputMaxBytes", 20_000_000)?,
            grace_ms: positive("graceMs", 3000)?,
            stderr_max: positive("stderrMaxBytes", 65536)?,
            timeout_ms: positive("timeoutMs", 30000)?,
        })
    }
}

fn output(
    render: impl Fn(
        &serde_json::Value,
        &serde_json::Value,
    ) -> Result<Vec<dsh_llm::ContentBlock>, String>
    + Send
    + Sync
    + 'static,
    schema: serde_json::Value,
) -> ToolOutputDefinition {
    ToolOutputDefinition {
        schema,
        render: Arc::new(render),
        presentation_meta: None,
    }
}
fn err(message: impl Into<String>, code: &str) -> ToolBodyError {
    ToolBodyError {
        receipt: None,
        message: message.into(),
        info: Some(dsh_tools::ToolErrorInfo {
            name: "SearchError".into(),
            code: code.into(),
        }),
    }
}
fn cwd(exec: &dsh_tools::ToolExecution) -> String {
    exec.agent
        .as_ref()
        .and_then(|a| a.session().header().cwd.clone())
        .unwrap_or_else(|| {
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .to_string_lossy()
                .into_owned()
        })
}
fn display(path: &str, workdir: &str) -> String {
    let p = Path::new(path);
    if p.is_absolute() {
        if let Ok(rel) = p.strip_prefix(workdir) {
            return if rel.as_os_str().is_empty() {
                ".".into()
            } else {
                rel.to_string_lossy().into_owned()
            };
        }
    }
    path.to_string()
}

/// Cap on the argv bytes added for traversal pruning; beyond it the original
/// full traversal is kept, since even linear growth can exceed command-line
/// limits (upstream `buildGlobCommand` 8 KiB budget).
const GLOB_PRUNE_ARGV_BUDGET: usize = 8 * 1024;

/// Whether a pattern directory segment is a safe literal name: ASCII word
/// characters, space, dot, or hyphen (upstream `^[\w .-]+$`).
fn is_literal_directory_name(dir: &str) -> bool {
    !dir.is_empty()
        && dir
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ' ' || c == '.' || c == '-')
}

/// Traversal-pruning globs for a glob pattern whose directory segments are
/// all safe literal names (upstream DSH v0.2.2-rc.1 `buildGlobCommand`,
/// commits `ef284800b9`→`f9ef03834a`). Equivalent semantics without handing
/// the pattern itself to ripgrep: `!**` excludes everything first, the
/// trailing-slash glob re-admits the named directories only (never files
/// with the same names) so unrelated subtrees are pruned during traversal,
/// and the contents glob re-admits everything beneath them so their files
/// survive the whitelist-only walk mode. Later globs win, so the VCS
/// exclusion globs appended after these stay airtight.
///
/// Returns `None` — keep the original traversal — when the pattern has no
/// directory prefix, any segment is a wildcard/`.`/`..`/VCS name, or the
/// added argv exceeds the budget. Callers must also skip pruning when an
/// explicit `path` search root is given.
fn glob_prune_globs(pattern: &str) -> Option<Vec<String>> {
    let segments: Vec<&str> = pattern.split('/').collect();
    let directories = &segments[..segments.len().saturating_sub(1)];
    if directories.is_empty() {
        return None;
    }
    let mut unique: Vec<&str> = Vec::new();
    for &dir in directories {
        if dir == "." || dir == ".." || VCS.contains(&dir) || !is_literal_directory_name(dir) {
            return None;
        }
        if !unique.contains(&dir) {
            unique.push(dir);
        }
    }
    let added = vec![
        "--glob=!**".to_string(),
        format!("--glob={{{}}}/", unique.join(",")),
        format!("--glob={{{}}}/**", unique.join(",")),
    ];
    let bytes: usize = added.iter().map(|arg| arg.len() + 1).sum();
    if bytes > GLOB_PRUNE_ARGV_BUDGET {
        return None;
    }
    Some(added)
}

async fn run(
    runtime: &Arc<dyn SubprocessRuntime>,
    tool: &str,
    args: Vec<String>,
    workdir: String,
    signal: SubprocessAbort,
    cfg: &Config,
) -> Result<(String, bool), ToolBodyError> {
    let started = std::time::Instant::now();
    let budget = std::time::Duration::from_millis(cfg.timeout_ms);
    let external = signal.clone();
    let bounded: SubprocessAbort = Arc::new(move || external() || started.elapsed() >= budget);
    let operation = run_command(runtime, tool, args, workdir, bounded, cfg);
    tokio::pin!(operation);
    loop {
        if signal() {
            return Err(err(format!("{tool} search cancelled"), "CANCELLED"));
        }
        if started.elapsed() >= budget {
            return Err(err(
                format!("{tool} search exceeded {} ms", cfg.timeout_ms),
                "SEARCH_TIMEOUT",
            ));
        }
        tokio::select! {
            result = &mut operation => return result,
            _ = tokio::time::sleep(std::time::Duration::from_millis(10)) => {}
        }
    }
}

async fn run_command(
    runtime: &Arc<dyn SubprocessRuntime>,
    tool: &str,
    args: Vec<String>,
    workdir: String,
    signal: SubprocessAbort,
    cfg: &Config,
) -> Result<(String, bool), ToolBodyError> {
    let rg = runtime
        .resolve_executable("rg", None, Some(signal.clone()))
        .await
        .map_err(|error| {
            err(
                format!("{tool} could not resolve ripgrep: {error}. Repair the installation if runtime/search/rg is missing."),
                "SEARCH_FAILED",
            )
        })?;
    let handle = runtime
        .spawn(SubprocessSpawnSpec {
            argv: std::iter::once(rg)
                .chain(std::iter::once("--no-config".into()))
                .chain(args)
                .collect(),
            cwd: workdir,
            stdio: SubprocessStdio {
                stdin: SubprocessStdinMode::Ignore,
                stdout: SubprocessOutputMode::Collect(SubprocessCollect {
                    max_bytes: cfg.raw_max,
                    spill: None,
                }),
                stderr: SubprocessOutputMode::Collect(SubprocessCollect {
                    max_bytes: cfg.stderr_max,
                    spill: None,
                }),
            },
            grace_ms: cfg.grace_ms,
            signal: Some(signal),
            abort_event: None,
            env: None,
        })
        .map_err(|error| {
            err(
                format!("{tool} could not spawn ripgrep: {error}"),
                "SEARCH_FAILED",
            )
        })?;
    let outcome = handle.done().await.map_err(|error| {
        err(
            format!("{tool} ripgrep execution failed: {error}"),
            "SEARCH_FAILED",
        )
    })?;
    let collected = handle.collected();
    let stdout = collected
        .stdout
        .ok_or_else(|| {
            err(
                format!("{tool} search command produced no collected output streams"),
                "SEARCH_FAILED",
            )
        })?
        .read_from(0);
    let stderr = collected
        .stderr
        .ok_or_else(|| {
            err(
                format!("{tool} search command produced no collected output streams"),
                "SEARCH_FAILED",
            )
        })?
        .read_from(0);
    if stdout.lossy {
        return Err(err(
            format!(
                "{tool} produced more raw output than retained within the {}-byte cap; narrow pattern, path, or include and retry",
                cfg.raw_max
            ),
            "SEARCH_RAW_OUTPUT_OVERFLOW",
        ));
    }
    match outcome.exit_code {
        Some(0) => Ok((stdout.text, false)),
        Some(1) => Ok((stdout.text, true)),
        Some(code) => {
            let e = stderr.text.trim();
            let invalid = e.contains("regex parse error") || e.contains("error parsing glob");
            Err(err(
                if invalid {
                    format!("{tool} pattern rejected by ripgrep: {e}")
                } else {
                    format!(
                        "{tool} search failed (exit {code}){}",
                        if e.is_empty() {
                            String::new()
                        } else {
                            format!(": {e}")
                        }
                    )
                },
                if invalid {
                    "SEARCH_INVALID_PATTERN"
                } else {
                    "SEARCH_FAILED"
                },
            ))
        }
        None => Err(err(
            format!(
                "{tool} search command was killed by signal {}",
                outcome.signal.unwrap_or_else(|| "(unknown)".into())
            ),
            "SEARCH_FAILED",
        )),
    }
}

struct Service {
    runtime: Arc<dyn SubprocessRuntime>,
    cfg: Config,
    fs: Option<Arc<dyn dsh_fs::FileSystem>>,
}
impl Service {
    async fn search_fs(
        &self,
        execution: &dsh_tools::ToolExecution,
        path: Option<&str>,
        workdir: &str,
    ) -> Result<Option<(Arc<dyn dsh_fs::FileSystem>, String)>, ToolBodyError> {
        let Some(fs) = &self.fs else {
            return Ok(None);
        };
        let owner = execution.agent.as_ref().map(|a| a.id().as_str().to_owned());
        let fs = fs.for_tool(owner.as_deref()).unwrap_or_else(|| fs.clone());
        let signal = execution.signal.lock().clone();
        let root = fs
            .resolve(
                path.unwrap_or("."),
                Some(&dsh_fs::ResolveOptions {
                    cwd: Some(workdir.into()),
                    signal: Some(signal),
                }),
            )
            .await
            .map_err(|e| err(e.to_string(), e.code.as_str()))?;
        fs.authorize_search(&root)
            .await
            .map_err(|e| err(e.to_string(), e.code.as_str()))?;
        let path = fs.process_path(&root);
        Ok(Some((fs, path)))
    }
    async fn visible(
        fs: &Option<(Arc<dyn dsh_fs::FileSystem>, String)>,
        path: &str,
        workdir: &str,
    ) -> Result<bool, ToolBodyError> {
        let Some((fs, _)) = fs else {
            return Ok(true);
        };
        match fs
            .resolve(
                path,
                Some(&dsh_fs::ResolveOptions {
                    cwd: Some(workdir.into()),
                    signal: None,
                }),
            )
            .await
        {
            Ok(_) => Ok(true),
            Err(error) if error.code == dsh_fs::FsErrorCode::FsSandboxDenied => Ok(false),
            Err(error) => Err(err(error.to_string(), error.code.as_str())),
        }
    }
    /// One `glob` tool call. `prune=false` keeps the original full traversal
    /// and exists so tests can prove pruned results are identical.
    async fn run_glob(
        &self,
        execution: &dsh_tools::ToolExecution,
        args: &serde_json::Value,
        prune: bool,
    ) -> Result<serde_json::Value, ToolBodyError> {
        let pattern = args["pattern"]
            .as_str()
            .ok_or_else(|| ToolBodyError::plain("pattern is required"))?;
        if pattern.trim().is_empty() {
            return Err(ToolBodyError::plain("pattern must be a non-empty string"));
        }
        let path = args.get("path").and_then(|v| v.as_str());
        if path.is_some_and(|p| p.trim().is_empty()) {
            return Err(ToolBodyError::plain(
                "path must be a non-empty string when given",
            ));
        }
        let pattern = pattern.replace('\\', "/");
        let include_ignored = args["include_ignored"] == true;
        let matcher = globset::GlobBuilder::new(&pattern)
            .literal_separator(true)
            .build()
            .map_err(|error| {
                err(
                    format!("invalid glob pattern: {error}"),
                    "TOOL_INPUT_INVALID",
                )
            })?
            .compile_matcher();
        let basename_only = !pattern.contains('/');
        let mut argv = vec![
            "--files".into(),
            "--sort=modified".into(),
            "--no-require-git".into(),
            "--hidden".into(),
        ];
        if include_ignored {
            argv.push("--no-ignore".into());
            if prune && path.is_none() {
                // Whitelist override globs take precedence over ignore files
                // inside ripgrep's walker, so pruning on the default
                // ignore-respecting path would re-admit ignored files and
                // change results; prune only where `--no-ignore` already
                // searches everything and the traversal is unbounded
                // (upstream always runs `--no-ignore`, so its pruning was
                // unconditional). Explicit `path` roots never prune either
                // (upstream: `path` present keeps the original traversal).
                argv.extend(glob_prune_globs(&pattern).into_iter().flatten());
            }
        }
        for name in VCS {
            argv.push(format!("--glob=!**/{name}"));
            argv.push(format!("--glob=!**/{name}/**"));
        }
        let workdir = cwd(execution);
        let fs = self.search_fs(execution, path, &workdir).await?;
        if let Some((_, root)) = &fs {
            argv.extend(["--".into(), root.clone()]);
        } else if let Some(path) = path {
            argv.extend(["--".into(), path.into()]);
        }
        let search_root = fs
            .as_ref()
            .map(|(_, root)| PathBuf::from(root))
            .unwrap_or_else(|| {
                std::path::Path::new(&workdir).join(path.unwrap_or("."))
            });
        let paths: Vec<String> = match run(
            &self.runtime,
            "glob",
            argv,
            workdir.clone(),
            {
                let signal = execution.signal.lock().clone();
                signal
            },
            &self.cfg,
        )
        .await
        {
            Ok((out, no)) => {
                if no {
                    vec![]
                } else {
                    out.lines()
                        .filter(|x| !x.is_empty())
                        .filter(|value| {
                            let full = std::path::Path::new(&workdir).join(value);
                            let relative = full.strip_prefix(&search_root).unwrap_or(&full);
                            if basename_only {
                                relative
                                    .file_name()
                                    .is_some_and(|name| matcher.is_match(name))
                            } else {
                                matcher.is_match(relative)
                            }
                        })
                        .map(|x| display(x, &workdir))
                        .collect()
                }
            }
            Err(error) => return Err(error),
        };
        let mut visible = Vec::new();
        for path in paths {
            if Self::visible(&fs, &path, &workdir).await? {
                visible.push(path);
            }
        }
        Ok(serde_json::json!({"root":path.unwrap_or("."),"paths":visible}))
    }
    fn install(ctx: &Context, cfg: Config) -> Result<Arc<Self>, String> {
        let tools = ctx
            .get_typed::<Arc<dsh_tools::ToolRuntime>>("tools", false)
            .map(|v| v.as_ref().clone())
            .ok_or("dsh-tool-fs-search requires tools")?;
        let prompt = ctx
            .get_typed::<Arc<SystemPrompt>>("systemPrompt", false)
            .map(|v| v.as_ref().clone())
            .ok_or("dsh-tool-fs-search requires systemPrompt")?;
        let runtime = ctx
            .get_typed::<Arc<dyn SubprocessRuntime>>("subprocess", false)
            .map(|v| v.as_ref().clone())
            .ok_or("dsh-tool-fs-search requires subprocess")?;
        let fs = ctx
            .get_typed::<Arc<dyn dsh_fs::FileSystem>>("fs", false)
            .map(|v| v.as_ref().clone());
        let s = Arc::new(Self { runtime, cfg, fs });
        prompt.section(
            ctx,
            PromptSection {
                name: "tool:glob".into(),
                order: 103.0,
                text: dsh_tools::scoped_tool_guidance(
                    ctx,
                    &["glob"],
                    "Use the glob tool — not shell find — to discover files by path pattern.",
                ),
                complete: None,
            },
        );
        prompt.section(
            ctx,
            PromptSection {
                name: "tool:grep".into(),
                order: 104.0,
                text: dsh_tools::scoped_tool_guidance(
                    ctx,
                    &["grep"],
                    "Use the grep tool — not shell grep or rg — to search file contents.",
                ),
                complete: None,
            },
        );
        tools.register(ctx, s.glob())?;
        tools.register(ctx, s.grep())?;
        Ok(s)
    }
    fn glob(self: &Arc<Self>) -> ToolDefinition {
        let s = self.clone();
        let max = s.cfg.glob_max;
        ToolDefinition {
            name: "glob".into(),
            description: format!(
                "Find files whose paths match a glob pattern. Respects ignore files by default; set include_ignored to true when deliberately searching generated or ignored files. Returns at most {max} paths inline."
            ),
            parameters: serde_json::json!({"type":"object","additionalProperties":false,"properties":{"pattern":{"type":"string"},"path":{"type":"string"},"include_ignored":{"type":"boolean","description":"Include ignored build outputs and dependencies; defaults to false. Prefer a narrow path for large directories."}},"required":["pattern"]}),
            output: output(
                move |_, v| {
                    let paths = v["paths"].as_array().unwrap();
                    Ok(vec![dsh_llm::ContentBlock::Text {
                        text: if paths.is_empty() {
                            "No files found".into()
                        } else {
                            let shown = paths
                                .iter()
                                .take(max)
                                .filter_map(|v| v.as_str())
                                .collect::<Vec<_>>()
                                .join("\n");
                            if paths.len() > max {
                                format!(
                                    "{shown}\n\n(Showing {max} of {} paths. The complete result could not be saved; narrow pattern or path to see more.)",
                                    paths.len()
                                )
                            } else {
                                shown
                            }
                        },
                    }])
                },
                serde_json::json!({"type":"object","additionalProperties":false,"properties":{"root":{"type":"string"},"paths":{"type":"array","items":{"type":"string"}}},"required":["root","paths"]}),
            ),
            timeout_ms: Some(s.cfg.timeout_ms),
            is_concurrency_safe: None,
            execute: Arc::new(move |a, r| {
                let s = s.clone();
                let a = a.clone();
                let e = r.execution.clone();
                Box::pin(async move { s.run_glob(&e, &a, true).await })
            }),
            finalize_content: None,
            present_call: Some(Arc::new(|a| {
                Some(ToolCallView::Generic {
                    title: format!(
                        "Glob {}{}",
                        a["pattern"].as_str().unwrap_or(""),
                        a.get("path")
                            .and_then(|v| v.as_str())
                            .map(|p| format!(" in {p}"))
                            .unwrap_or_default()
                    ),
                    kind: Some(ToolCallKind::Search),
                    raw_input: a.get("pattern").cloned(),
                    content: None,
                    locations: None,
                })
            })),
            present_result: None,
        }
    }
    fn grep(self: &Arc<Self>) -> ToolDefinition {
        let s = self.clone();
        let max = s.cfg.grep_max;
        let line_max = s.cfg.line_max;
        ToolDefinition {
            name: "grep".into(),
            description: format!(
                "Search file contents with a ripgrep regular expression. Returns the first {max} matches inline."
            ),
            parameters: serde_json::json!({"type":"object","additionalProperties":false,"properties":{"pattern":{"type":"string"},"path":{"type":"string"},"include":{"type":"string"}},"required":["pattern"]}),
            output: output(
                move |_, v| {
                    let m = v["matches"].as_array().unwrap();
                    if m.is_empty() {
                        return Ok(vec![dsh_llm::ContentBlock::Text {
                            text: "No matches found".into(),
                        }]);
                    }
                    let kept = &m[..m.len().min(max)];
                    let mut groups: BTreeMap<&str, Vec<String>> = BTreeMap::new();
                    for x in kept {
                        let mut line = x["line"].as_str().unwrap_or("").to_string();
                        if line.len() > line_max {
                            while !line.is_char_boundary(line_max) {
                                line.pop();
                            }
                            line.truncate(line_max);
                            line.push_str(" (line truncated)");
                        }
                        groups
                            .entry(x["path"].as_str().unwrap_or(""))
                            .or_default()
                            .push(format!("Line {}: {line}", x["lineNumber"]));
                    }
                    let body = groups
                        .into_iter()
                        .map(|(p, rows)| format!("{p}\n{}", rows.join("\n")))
                        .collect::<Vec<_>>()
                        .join("\n\n");
                    let header = if m.len() > max {
                        format!("Found {max} of {} matches", m.len())
                    } else {
                        format!(
                            "Found {} {}",
                            m.len(),
                            if m.len() == 1 { "match" } else { "matches" }
                        )
                    };
                    let footer = if m.len() > max {
                        "\n\n(The complete result could not be saved; narrow pattern, path, or include to see more.)"
                    } else {
                        ""
                    };
                    Ok(vec![dsh_llm::ContentBlock::Text {
                        text: format!("{header}\n\n{body}{footer}"),
                    }])
                },
                serde_json::json!({"type":"object","additionalProperties":false,"properties":{"matches":{"type":"array","items":{"type":"object","additionalProperties":false,"properties":{"path":{"type":"string"},"lineNumber":{"type":"integer"},"line":{"type":"string"}},"required":["path","lineNumber","line"]}}},"required":["matches"]}),
            ),
            timeout_ms: Some(s.cfg.timeout_ms),
            is_concurrency_safe: None,
            execute: Arc::new(move |a, r| {
                let s = s.clone();
                let a = a.clone();
                let e = r.execution.clone();
                Box::pin(async move {
                    let pattern = a["pattern"]
                        .as_str()
                        .ok_or_else(|| ToolBodyError::plain("pattern is required"))?;
                    if pattern.is_empty() {
                        return Err(ToolBodyError::plain("pattern must be a non-empty string"));
                    }
                    let path = a.get("path").and_then(|v| v.as_str());
                    let include = a.get("include").and_then(|v| v.as_str());
                    if path.is_some_and(|p| p.trim().is_empty()) {
                        return Err(ToolBodyError::plain("path must be a non-empty string"));
                    }
                    if include.is_some_and(|p| p.trim().is_empty()) {
                        return Err(ToolBodyError::plain("include must be a non-empty glob"));
                    }
                    let mut argv = vec!["--json".into(), format!("--regexp={pattern}")];
                    if let Some(i) = include {
                        argv.push(format!("--glob={i}"));
                    }
                    let workdir = cwd(&e);
                    let fs = s.search_fs(&e, path, &workdir).await?;
                    if let Some((_, root)) = &fs {
                        argv.extend(["--".into(), root.clone()]);
                    } else if let Some(p) = path {
                        argv.extend(["--".into(), p.into()]);
                    }
                    let run_result = run(
                        &s.runtime,
                        "grep",
                        argv,
                        workdir.clone(),
                        {
                            let signal = e.signal.lock().clone();
                            signal
                        },
                        &s.cfg,
                    )
                    .await;
                    let matches = match run_result {
                        Ok((_, true)) => Vec::new(),
                        Err(error) => return Err(error),
                        Ok((out, false)) => {
                            let mut parsed = Vec::new();
                            for line in out.lines() {
                                let v:serde_json::Value=serde_json::from_str(line).map_err(|_|err("grep received malformed ripgrep --json output (a line is not JSON)","SEARCH_FAILED"))?;
                                if v["type"] != "match" {
                                    continue;
                                }
                                let d = &v["data"];
                                let path=d["path"]["text"].as_str().ok_or_else(||err("grep received malformed ripgrep --json output (a match record has no path text)","SEARCH_FAILED"))?;
                                if !Self::visible(&fs, path, &workdir).await? {
                                    continue;
                                }
                                let number=d["line_number"].as_u64().ok_or_else(||err("grep received malformed ripgrep --json output (a match record has no line number)","SEARCH_FAILED"))?;
                                let text = d["lines"]["text"]
                                    .as_str()
                                    .map(|x| x.trim_end_matches(['\r', '\n']).to_string())
                                    .unwrap_or_else(|| "(line is not valid UTF-8)".into());
                                parsed.push(serde_json::json!({"path":display(path,&workdir),"lineNumber":number,"line":text}));
                            }
                            parsed
                        }
                    };
                    Ok(serde_json::json!({"matches":matches}))
                })
            }),
            finalize_content: None,
            present_call: Some(Arc::new(|a| {
                Some(ToolCallView::Generic {
                    title: format!("Grep {}", a["pattern"].as_str().unwrap_or("")),
                    kind: Some(ToolCallKind::Search),
                    raw_input: a.get("pattern").cloned(),
                    content: None,
                    locations: None,
                })
            })),
            present_result: None,
        }
    }
}

pub struct ToolFsSearchPlugin;

#[cfg(test)]
mod cancellation_tests {
    use super::*;
    use std::{
        future::Future,
        pin::Pin,
        sync::atomic::{AtomicBool, Ordering},
        time::{Duration, Instant},
    };
    type Fut<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;
    struct HungResolver;
    impl SubprocessRuntime for HungResolver {
        fn resolve_executable(
            &self,
            _: &str,
            _: Option<&[(String, String)]>,
            _: Option<SubprocessAbort>,
        ) -> Fut<Result<String, String>> {
            Box::pin(std::future::pending())
        }
        fn spawn(
            &self,
            _: SubprocessSpawnSpec,
        ) -> Result<Arc<dyn dsh_subprocess::SubprocessHandle>, String> {
            panic!("cancelled resolution must not spawn")
        }
        fn spawn_terminal(
            &self,
            _: dsh_subprocess::SubprocessTerminalSpawnSpec,
        ) -> Fut<Result<Arc<dyn dsh_subprocess::SubprocessTerminalHandle>, String>> {
            panic!("search never opens a terminal")
        }
    }
    fn config(timeout_ms: u64) -> Config {
        Config {
            sample: false,
            glob_max: 100,
            grep_max: 100,
            line_max: 2000,
            raw_max: 10000,
            grace_ms: 100,
            stderr_max: 10000,
            timeout_ms,
        }
    }
    #[tokio::test]
    async fn glob_respects_ignored_outputs_unless_explicitly_requested() {
        let _lock = crate::glob_prune_tests::CORPUS_LOCK.lock();
        let ctx = Context::root();
        let _runtime = dsh_subprocess_local::LocalSubprocessRuntime::install(&ctx);
        dsh_system_prompt::SystemPrompt::install(&ctx, dsh_system_prompt::Config::default())
            .unwrap();
        let tools = dsh_tools::ToolRuntime::install(&ctx, dsh_tools::Config::default()).unwrap();
        let _service = Service::install(&ctx, config(10000)).unwrap();
        let dir = std::env::temp_dir().join(format!("glob-ignore-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("target")).unwrap();
        std::fs::write(dir.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(dir.join("src/proof.txt"), "source").unwrap();
        std::fs::write(dir.join("target/proof.txt"), "generated").unwrap();
        for (pattern, ignored, expected) in [
            ("*.txt", false, 1),
            ("*.txt", true, 2),
            ("src/*.txt", false, 1),
        ] {
            let result = tools.execute(dsh_tools::ToolExecutionInput {
                call_id: dsh_llm::call_id(uuid::Uuid::new_v4().to_string()), root_call_id: None,
                name: "glob".into(), arguments: serde_json::json!({"pattern":pattern,"path":dir,"include_ignored":ignored}),
                agent: None, parent: None, signal: Arc::new(|| false),
            }).await;
            assert!(!result.is_error, "{:?}", result.error);
            assert_eq!(
                result.value.as_ref().unwrap()["paths"]
                    .as_array()
                    .unwrap()
                    .len(),
                expected
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[tokio::test]
    async fn hung_executable_resolution_is_cancelled_promptly() {
        let runtime: Arc<dyn SubprocessRuntime> = Arc::new(HungResolver);
        let flag = Arc::new(AtomicBool::new(false));
        let setter = flag.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(25)).await;
            setter.store(true, Ordering::SeqCst);
        });
        let started = Instant::now();
        let error = run(
            &runtime,
            "grep",
            vec![],
            ".".into(),
            Arc::new(move || flag.load(Ordering::SeqCst)),
            &config(5000),
        )
        .await
        .unwrap_err();
        assert_eq!(error.info.unwrap().code, "CANCELLED");
        assert!(started.elapsed() < Duration::from_secs(1));
    }
    #[tokio::test]
    async fn hung_executable_resolution_has_a_total_deadline() {
        let runtime: Arc<dyn SubprocessRuntime> = Arc::new(HungResolver);
        let error = run(
            &runtime,
            "glob",
            vec![],
            ".".into(),
            Arc::new(|| false),
            &config(30),
        )
        .await
        .unwrap_err();
        assert_eq!(error.info.unwrap().code, "SEARCH_TIMEOUT");
    }
}

#[cfg(test)]
mod glob_prune_tests {
    use super::*;
    use dsh_subprocess::{
        SubprocessCollectedOutputs, SubprocessHandle, SubprocessOutcome, SubprocessOutputRead,
        SubprocessOutputReader,
    };
    use std::future::Future;
    use std::pin::Pin;
    type Fut<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

    fn test_config() -> Config {
        Config {
            sample: false,
            glob_max: 100,
            grep_max: 1000,
            line_max: 2000,
            raw_max: 10_000_000,
            grace_ms: 300,
            stderr_max: 10_000,
            timeout_ms: 10_000,
        }
    }

    /// The glob search root is the process cwd and cargo runs test threads in
    /// parallel inside one process, so every test that reads, changes, or
    /// tears down around the cwd holds this lock for its whole run: a workdir
    /// captured mid-window must never be deleted under a concurrent spawn.
    pub(crate) static CORPUS_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

    /// Spawning runtime that records every argv and then runs the real
    /// command, so argv shape and end-to-end behavior are both observable
    /// (mirrors the upstream tests' `ctx.subprocess.spawn` spy).
    struct ArgvSpy {
        argv: std::sync::Mutex<Vec<Vec<String>>>,
    }
    impl ArgvSpy {
        fn install(ctx: &Context) -> Arc<Self> {
            let spy = Arc::new(Self {
                argv: std::sync::Mutex::new(Vec::new()),
            });
            let erased: Arc<dyn SubprocessRuntime> = spy.clone();
            ctx.register_service(erased);
            spy
        }
        fn recorded(&self) -> Vec<Vec<String>> {
            self.argv.lock().unwrap().clone()
        }
    }
    impl SubprocessRuntime for ArgvSpy {
        fn resolve_executable(
            &self,
            command: &str,
            _: Option<&[(String, String)]>,
            _: Option<SubprocessAbort>,
        ) -> Fut<Result<String, String>> {
            let command = command.to_string();
            let found = std::env::var_os("PATH").map(|paths| {
                std::env::split_paths(&paths)
                    .map(|dir| dir.join(&command))
                    .find(|candidate| candidate.is_file())
                    .map(|candidate| candidate.to_string_lossy().into_owned())
            });
            Box::pin(async move {
                found
                    .flatten()
                    .ok_or_else(|| format!("{command} not found on PATH (tests need ripgrep)"))
            })
        }
        fn spawn(&self, spec: SubprocessSpawnSpec) -> Result<Arc<dyn SubprocessHandle>, String> {
            self.argv.lock().unwrap().push(spec.argv.clone());
            let mut command = std::process::Command::new(&spec.argv[0]);
            command
                .args(&spec.argv[1..])
                .current_dir(&spec.cwd)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            let mut child = command.spawn().map_err(|error| error.to_string())?;
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            if let Some(stream) = child.stdout.as_mut() {
                std::io::Read::read_to_end(stream, &mut stdout)
                    .map_err(|error| error.to_string())?;
            }
            if let Some(stream) = child.stderr.as_mut() {
                std::io::Read::read_to_end(stream, &mut stderr)
                    .map_err(|error| error.to_string())?;
            }
            let outcome = child.wait().map_err(|error| error.to_string())?;
            Ok(Arc::new(SpyHandle {
                stdout: Arc::new(CollectedStream(stdout)),
                stderr: Arc::new(CollectedStream(stderr)),
                exit_code: outcome.code(),
            }))
        }
        fn spawn_terminal(
            &self,
            _: dsh_subprocess::SubprocessTerminalSpawnSpec,
        ) -> Fut<Result<Arc<dyn dsh_subprocess::SubprocessTerminalHandle>, String>> {
            panic!("glob never opens a terminal")
        }
    }

    struct CollectedStream(Vec<u8>);
    impl SubprocessOutputReader for CollectedStream {
        fn read_from(&self, _: u64) -> SubprocessOutputRead {
            SubprocessOutputRead {
                text: String::from_utf8_lossy(&self.0).into_owned(),
                next_offset: self.0.len() as u64,
                lossy: false,
                spill_path: None,
            }
        }
    }

    struct SpyHandle {
        stdout: Arc<CollectedStream>,
        stderr: Arc<CollectedStream>,
        exit_code: Option<i32>,
    }
    impl SubprocessHandle for SpyHandle {
        fn stdin(&self) -> Option<Box<dyn tokio::io::AsyncWrite + Unpin + Send>> {
            None
        }
        fn stdout(&self) -> Option<Box<dyn tokio::io::AsyncRead + Unpin + Send>> {
            None
        }
        fn stderr(&self) -> Option<Box<dyn tokio::io::AsyncRead + Unpin + Send>> {
            None
        }
        fn collected(&self) -> SubprocessCollectedOutputs {
            SubprocessCollectedOutputs {
                stdout: Some(self.stdout.clone()),
                stderr: Some(self.stderr.clone()),
            }
        }
        fn done(&self) -> Fut<Result<SubprocessOutcome, String>> {
            let outcome = SubprocessOutcome {
                exit_code: self.exit_code,
                signal: None,
            };
            Box::pin(async move { Ok(outcome) })
        }
        fn terminate(&self) {}
        fn wait_for_exit(&self, _: Option<SubprocessAbort>) -> Fut<bool> {
            Box::pin(async move { true })
        }
    }

    fn service_with_spy(spy: Arc<ArgvSpy>) -> Arc<Service> {
        Arc::new(Service {
            runtime: spy,
            cfg: test_config(),
            fs: None,
        })
    }

    fn execution(arguments: serde_json::Value) -> dsh_tools::ToolExecution {
        let call_id = dsh_llm::call_id(uuid::Uuid::new_v4().to_string());
        dsh_tools::ToolExecution {
            schema: None,
            permission_preset: None,
            token: 0,
            call_id: call_id.clone(),
            root_call_id: call_id,
            name: "glob".into(),
            arguments,
            agent: None,
            parent: None,
            signal: parking_lot::Mutex::new(Arc::new(|| false) as dsh_tools::AbortPredicate),
        }
    }

    #[test]
    fn prune_glob_construction_follows_upstream_boundaries() {
        // No directory prefix at all keeps the original traversal.
        assert_eq!(glob_prune_globs("*.ts"), None);
        assert_eq!(glob_prune_globs("file.txt"), None);
        // Wildcard, dot, dot-dot, VCS, and non-literal segments keep the
        // original traversal (the two upstream semantic regressions).
        for pattern in [
            "**/*.ts",
            "src/**/*.ts",
            "!src/*.ts",
            "./src/*.ts",
            "src/../src/*.ts",
            ".git/*.ts",
            ".svn/*.ts",
            ".jj/x.md",
            "src//x.ts",
            "/src/x.ts",
            "src!/x.ts",
            "你好/x.ts",
            "a,b/x.ts",
            "{a}/x.ts",
        ] {
            assert_eq!(glob_prune_globs(pattern), None, "pattern {pattern} must not prune");
        }
        // Literal prefixes prune; duplicates collapse; order is preserved.
        assert_eq!(
            glob_prune_globs("src/*.ts").unwrap(),
            ["--glob=!**", "--glob={src}/", "--glob={src}/**"]
        );
        assert_eq!(
            glob_prune_globs("packages/core/src/*.ts").unwrap(),
            [
                "--glob=!**",
                "--glob={packages,core,src}/",
                "--glob={packages,core,src}/**"
            ]
        );
        assert_eq!(
            glob_prune_globs("src/src/x.rs").unwrap(),
            ["--glob=!**", "--glob={src}/", "--glob={src}/**"]
        );
        assert_eq!(
            glob_prune_globs("docs dir/spaced/*.md").unwrap(),
            [
                "--glob=!**",
                "--glob={docs dir,spaced}/",
                "--glob={docs dir,spaced}/**"
            ]
        );
        assert_eq!(
            glob_prune_globs("-/*.ts").unwrap(),
            ["--glob=!**", "--glob={-}/", "--glob={-}/**"]
        );
        // A literal prefix naming a missing directory still prunes: the walk
        // yields nothing, exactly like the unpruned post-filter result.
        assert!(glob_prune_globs("missing/*.ts").is_some());
        // The 8 KiB argv budget falls back to the original traversal. The
        // segments must be distinct: duplicates collapse into one whitelist
        // name, exactly like the upstream Set.
        let long = "a".repeat(90);
        let deep = (0..100)
            .map(|index| format!("{long}{index}"))
            .collect::<Vec<_>>()
            .join("/");
        assert!(glob_prune_globs(&format!("{deep}/*.ts")).is_none());
        let short = "d".repeat(3);
        let shallow = (0..10).map(|_| short.as_str()).collect::<Vec<_>>().join("/");
        assert!(glob_prune_globs(&format!("{shallow}/*.ts")).is_some());
    }

    /// Process-global cwd guard: the search root is the session cwd and the
    /// test has no agent, so pruning-eligible calls (no `path`) run against
    /// this directory.
    struct CwdGuard(std::path::PathBuf);
    impl CwdGuard {
        fn enter(path: &Path) -> Self {
            let previous = std::env::current_dir().unwrap();
            std::env::set_current_dir(path).unwrap();
            CwdGuard(previous)
        }
    }
    impl Drop for CwdGuard {
        fn drop(&mut self) {
            std::env::set_current_dir(&self.0).unwrap();
        }
    }

    fn corpus() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("glob-prune-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("src/nested")).unwrap();
        std::fs::create_dir_all(dir.join("src/.git")).unwrap();
        std::fs::create_dir_all(dir.join("junk1")).unwrap();
        std::fs::create_dir_all(dir.join("junk2/deep")).unwrap();
        std::fs::write(dir.join(".gitignore"), "gen.ts\n").unwrap();
        std::fs::write(dir.join("src/old.ts"), "old").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(60));
        std::fs::write(dir.join("src/.hidden.ts"), "hidden").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(60));
        std::fs::write(dir.join("src/gen.ts"), "generated").unwrap();
        std::fs::write(dir.join("src/nested/deep.ts"), "deep").unwrap();
        std::fs::write(dir.join("src/.git/keep.ts"), "vcs").unwrap();
        std::fs::write(dir.join("src/other.txt"), "txt").unwrap();
        std::fs::write(dir.join("junk1/match.ts"), "junk").unwrap();
        std::fs::write(dir.join("junk2/deep/match.ts"), "junk").unwrap();
        dir
    }

    async fn prune_calls(
        corpus_dir: &Path,
        pattern: &str,
        include_ignored: bool,
    ) -> (Vec<String>, Vec<String>) {
        let _lock = CORPUS_LOCK.lock();
        let _guard = CwdGuard::enter(corpus_dir);
        let ctx = Context::root();
        let spy = ArgvSpy::install(&ctx);
        let service = service_with_spy(spy.clone());
        let mut args = serde_json::json!({"pattern": pattern});
        if include_ignored {
            args["include_ignored"] = serde_json::json!(true);
        }
        let execution = execution(args.clone());
        let pruned = service
            .run_glob(&execution, &args, true)
            .await
            .expect("pruned glob must succeed");
        let original = service
            .run_glob(&execution, &args, false)
            .await
            .expect("unpruned glob must succeed");
        let argv = spy.recorded();
        assert_eq!(argv.len(), 2, "both calls must have spawned ripgrep");
        let pruned_paths = pruned["paths"].as_array().unwrap().to_vec();
        let original_paths = original["paths"].as_array().unwrap().to_vec();
        let stringify = |values: &[serde_json::Value]| {
            values
                .iter()
                .map(|value| value.as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };
        (
            stringify(&pruned_paths),
            stringify(&original_paths),
        )
    }

    #[tokio::test]
    async fn pruned_no_ignore_results_match_unpruned_and_keep_mtime_sort() {
        let dir = corpus();
        // Pruning only engages on the --no-ignore path: with ignore files in
        // play the whitelist override would re-admit ignored files (rg
        // override globs beat ignore files), so the default path must stay
        // untouched.
        let (pruned, original) = prune_calls(&dir, "src/*.ts", true).await;
        assert_eq!(pruned, original, "pruning must not change results");
        assert_eq!(
            pruned,
            ["src/old.ts", "src/.hidden.ts", "src/gen.ts"],
            "--sort=modified order must survive pruning (oldest first); the gitignored but matching gen.ts is searched on the --no-ignore path"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn pruned_vcs_exclusions_stay_airtight_under_whitelisted_prefixes() {
        let dir = corpus();
        // `src/*/*.ts` has a single literal prefix dir, so pruning engages;
        // `src/.git/keep.ts` matches the pattern only if the VCS exclusion
        // globs stop winning after the whitelist re-admission.
        let (pruned, original) = prune_calls(&dir, "src/*/*.ts", true).await;
        assert_eq!(pruned, original, "pruning must not change results");
        assert_eq!(pruned, ["src/nested/deep.ts"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn default_ignore_respecting_path_is_never_pruned() {
        let dir = corpus();
        // Default include_ignored=false: pruning must not apply, and the
        // gitignored gen.txt stays excluded in both calls.
        let (pruned, original) = prune_calls(&dir, "src/*.ts", false).await;
        assert_eq!(pruned, original);
        assert_eq!(pruned, ["src/old.ts", "src/.hidden.ts"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn argv_carries_pruning_only_for_eligible_calls() {
        let _lock = CORPUS_LOCK.lock();
        let dir = corpus();
        let _guard = CwdGuard::enter(&dir);
        let ctx = Context::root();
        let spy = ArgvSpy::install(&ctx);
        dsh_system_prompt::SystemPrompt::install(&ctx, dsh_system_prompt::Config::default())
            .unwrap();
        let _tools = dsh_tools::ToolRuntime::install(&ctx, dsh_tools::Config::default()).unwrap();
        let service = service_with_spy(spy.clone());
        let eligible = execution(serde_json::json!({"pattern": "src/*.ts", "include_ignored": true}));
        service
            .run_glob(&eligible, &eligible.arguments, true)
            .await
            .unwrap();
        let kept = execution(serde_json::json!({"pattern": "**/*.ts", "include_ignored": true}));
        service
            .run_glob(&kept, &kept.arguments, true)
            .await
            .unwrap();
        let rooted = execution(serde_json::json!({"pattern": "src/*.ts", "path": ".", "include_ignored": true}));
        service
            .run_glob(&rooted, &rooted.arguments, true)
            .await
            .unwrap();
        let argv = spy.recorded();
        assert_eq!(argv.len(), 3);
        assert!(
            argv[0].contains(&"--glob=!**".to_string())
                && argv[0].contains(&"--glob={src}/".to_string())
                && argv[0].contains(&"--glob={src}/**".to_string()),
            "eligible call must prune: {:?}",
            argv[0]
        );
        assert!(
            argv[1]
                .iter()
                .all(|arg| arg != "--glob=!**" && !arg.starts_with("--glob={")),
            "wildcard prefix keeps the original traversal: {:?}",
            argv[1]
        );
        assert!(
            argv[2]
                .iter()
                .all(|arg| arg != "--glob=!**" && !arg.starts_with("--glob={")),
            "explicit path never prunes: {:?}",
            argv[2]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[async_trait::async_trait]
impl Plugin for ToolFsSearchPlugin {
    fn name(&self) -> Option<&'static str> {
        Some(NAME)
    }
    fn inject(&self) -> InjectSpec {
        InjectSpec::new(INJECT)
    }
    async fn apply(&self, ctx: &Context, value: ArcValue) -> Result<(), PluginError> {
        let cfg = Config::parse(&value).map_err(|e| PluginError::from(anyhow::anyhow!(e)))?;
        Service::install(ctx, cfg)
            .map(|_| ())
            .map_err(|e| PluginError::from(anyhow::anyhow!(e)))
    }
}
