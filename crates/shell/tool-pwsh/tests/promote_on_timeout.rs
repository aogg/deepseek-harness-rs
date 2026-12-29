use std::sync::{Arc, Mutex};
use std::time::Duration;

use cordis::Context;
use dsh_jobs::{JobRegistry, JobStatus, KillOutcome};
use dsh_shell::{
    CollectedOutput, ShellExecRequest, ShellExecSpec, ShellExecutor, ShellProcess, ShellProcessRead,
    ShellProcessStatus, ShellRunResult,
};
use dsh_tools::{ToolExecutionInput, ToolRuntime};
use futures::future::{BoxFuture, Shared};
use futures::FutureExt;
use serde_json::{json, Value};

/// A controllable process: buffered output is readable immediately, and the
/// process settles only when released, killed, or its auto-complete timer
/// fires (promote-on-timeout keeps it running past the tool's wait).
struct FakeProcess {
    state: Mutex<FakeState>,
    buffer: Mutex<String>,
    cursor: std::sync::atomic::AtomicUsize,
    release: Arc<tokio::sync::Notify>,
    done: Shared<BoxFuture<'static, ()>>,
}

#[derive(Clone, Copy)]
struct FakeState {
    status: ShellProcessStatus,
    exit_code: Option<i32>,
    signal: Option<&'static str>,
}

impl FakeProcess {
    /// Hang forever (`complete_after_ms: None`) or self-complete with exit 0.
    fn new(initial_output: &str, complete_after_ms: Option<u64>) -> Arc<Self> {
        let release = Arc::new(tokio::sync::Notify::new());
        let done = {
            let release = release.clone();
            async move {
                match complete_after_ms {
                    Some(delay) => {
                        let _ = tokio::time::timeout(
                            Duration::from_millis(delay),
                            release.notified(),
                        )
                        .await;
                    }
                    None => release.notified().await,
                }
            }
            .boxed()
            .shared()
        };
        // Drive settlement without a consumer (the seam contract).
        tokio::spawn(done.clone());
        Arc::new(Self {
            state: Mutex::new(FakeState {
                status: ShellProcessStatus::Running,
                exit_code: None,
                signal: None,
            }),
            buffer: Mutex::new(initial_output.to_string()),
            cursor: std::sync::atomic::AtomicUsize::new(0),
            release,
            done,
        })
    }

    fn complete(&self, exit_code: i32) {
        {
            let mut state = self.state.lock().unwrap();
            if state.status == ShellProcessStatus::Running {
                state.status = ShellProcessStatus::Completed;
                state.exit_code = Some(exit_code);
            }
        }
        self.release.notify_one();
    }
}

impl ShellProcess for FakeProcess {
    fn status(&self) -> ShellProcessStatus {
        self.state.lock().unwrap().status
    }
    fn exit_code(&self) -> Option<i32> {
        self.state.lock().unwrap().exit_code
    }
    fn signal(&self) -> Option<String> {
        self.state.lock().unwrap().signal.map(str::to_string)
    }
    fn done(&self) -> BoxFuture<'static, ()> {
        self.done.clone().boxed()
    }
    fn sandbox(&self) -> Option<dsh_shell::ShellSandboxInfo> {
        None
    }
    fn read_output(&self) -> ShellProcessRead {
        let mut buffer = self.buffer.lock().unwrap();
        let cursor = self
            .cursor
            .load(std::sync::atomic::Ordering::SeqCst)
            .min(buffer.len());
        let delta = buffer[cursor..].to_string();
        self.cursor
            .store(buffer.len(), std::sync::atomic::Ordering::SeqCst);
        ShellProcessRead {
            delta,
            lossy: false,
            stdout_spill_path: None,
            stderr_spill_path: None,
        }
    }
    fn kill(&self) -> bool {
        {
            let mut state = self.state.lock().unwrap();
            if state.status != ShellProcessStatus::Running {
                return false;
            }
            state.status = ShellProcessStatus::Killed;
            state.signal = Some("SIGKILL");
        }
        self.release.notify_one();
        true
    }
    fn result(self: Arc<Self>) -> BoxFuture<'static, Result<ShellRunResult, String>> {
        Box::pin(async move {
            self.done.clone().await;
            let state = *self.state.lock().unwrap();
            let stdout = self.buffer.lock().unwrap().clone();
            Ok(ShellRunResult {
                execution_context_id: None,
                executable: "fake-pwsh".into(),
                stdout_total_bytes: stdout.len() as u64,
                stderr_total_bytes: 0,
                exit_code: state.exit_code,
                signal: state.signal.map(str::to_string),
                timed_out: false,
                aborted: state.status == ShellProcessStatus::Killed,
                timeout_ms: 0,
                stdout: CollectedOutput {
                    text: stdout,
                    truncated: false,
                    spill_path: None,
                },
                stderr: CollectedOutput {
                    text: String::new(),
                    truncated: false,
                    spill_path: None,
                },
                sandbox: None,
            })
        })
    }
}

#[derive(Clone, Copy)]
enum RunBehavior {
    /// `run` completes immediately with exit 0 and the given output.
    Complete(&'static str),
    /// `run` emulates the executor's on-expiry kill (the foreground default
    /// lifecycle): the deadline cuts the run short with `timedOut`.
    TimeoutKill,
}/// A test shell whose `start` returns controllable processes and whose `run`
/// honors `on_expiry`: `None` waits for the process to settle without any
/// deadline, `Kill` emulates the deadline kill at the spec's timeout.
struct FakeExecutor {
    behavior: RunBehavior,
}

impl ShellExecutor for FakeExecutor {
    fn resolve(&self, request: ShellExecRequest) -> ShellExecSpec {
        ShellExecSpec {
            command: request.command,
            native_argv: request.native_argv,
            shell_path: request.shell_path,
            execution_context_id: request.execution_context_id,
            workdir: request.workdir.unwrap_or_default(),
            timeout_ms: request.timeout_ms.unwrap_or(120_000),
            on_expiry: request.on_expiry.unwrap_or_default(),
            stdout_max_bytes: 64_000,
            signal: request.signal,
            abort_event: request.abort_event,
            stdin: request.stdin,
            env: request.env,
            dsh_env: request.dsh_env,
            sandbox_policy: request.sandbox_policy,
        }
    }
    fn run(&self, spec: ShellExecSpec) -> BoxFuture<'static, Result<ShellRunResult, String>> {
        let behavior = self.behavior;
        Box::pin(async move {
            // The on-expiry-none lifecycle never times out, whatever the
            // configured behavior.
            let timed_out = spec.on_expiry == dsh_shell::ShellExpiry::Kill
                && matches!(behavior, RunBehavior::TimeoutKill);
            let (stdout, exit_code, signal) = match (behavior, timed_out) {
                (RunBehavior::Complete(text), _) => (text, Some(0), None),
                (RunBehavior::TimeoutKill, false) => ("done\n", Some(0), None),
                (RunBehavior::TimeoutKill, true) => ("partial\n", None, Some("SIGKILL")),
            };
            Ok(ShellRunResult {
                execution_context_id: spec.execution_context_id,
                executable: "fake-pwsh".into(),
                stdout_total_bytes: stdout.len() as u64,
                stderr_total_bytes: 0,
                exit_code,
                signal: signal.map(str::to_string),
                timed_out,
                aborted: false,
                timeout_ms: spec.timeout_ms,
                stdout: CollectedOutput {
                    text: stdout.to_string(),
                    truncated: false,
                    spill_path: None,
                },
                stderr: CollectedOutput {
                    text: String::new(),
                    truncated: false,
                    spill_path: None,
                },
                sandbox: None,
            })
        })
    }
    fn start(&self, _spec: ShellExecSpec) -> Arc<dyn ShellProcess> {
        // The promote path's registered process hangs: only the tool's wait
        // bounds it, and only an explicit kill settles it.
        FakeProcess::new("partial\n", None)
    }
}

/// A shell whose registered processes always self-complete quickly (the
/// promote path exercises `start`, never `run`).
struct CompletingExecutor;

impl ShellExecutor for CompletingExecutor {
    fn resolve(&self, request: ShellExecRequest) -> ShellExecSpec {
        ShellExecSpec {
            command: request.command,
            native_argv: request.native_argv,
            shell_path: request.shell_path,
            execution_context_id: request.execution_context_id,
            workdir: request.workdir.unwrap_or_default(),
            timeout_ms: request.timeout_ms.unwrap_or(120_000),
            on_expiry: request.on_expiry.unwrap_or_default(),
            stdout_max_bytes: 64_000,
            signal: request.signal,
            abort_event: request.abort_event,
            stdin: request.stdin,
            env: request.env,
            dsh_env: request.dsh_env,
            sandbox_policy: request.sandbox_policy,
        }
    }
    fn run(&self, _spec: ShellExecSpec) -> BoxFuture<'static, Result<ShellRunResult, String>> {
        panic!("promote path must not use the foreground lifecycle")
    }
    fn start(&self, _spec: ShellExecSpec) -> Arc<dyn ShellProcess> {
        let process = FakeProcess::new("done\n", Some(20));
        process.complete(0);
        process
    }
}

async fn execute(
    tools: &Arc<ToolRuntime>,
    arguments: Value,
) -> Arc<dsh_tools::ToolExecutionResult> {
    tools
        .execute(ToolExecutionInput {
            call_id: dsh_llm::call_id("promote-probe"),
            root_call_id: None,
            name: "pwsh".into(),
            arguments,
            agent: None,
            parent: None,
            signal: Arc::new(|| false),
        })
        .await
}

fn install(
    ctx: &Context,
    shell: Arc<dyn ShellExecutor>,
    attach_controller: bool,
) -> Arc<ToolRuntime> {
    install_with(ctx, shell, attach_controller, true)
}

fn install_with(
    ctx: &Context,
    shell: Arc<dyn ShellExecutor>,
    attach_controller: bool,
    promote_on_timeout: bool,
) -> Arc<ToolRuntime> {
    dsh_system_prompt::SystemPrompt::install(ctx, Default::default()).unwrap();
    let tools = ToolRuntime::install(ctx, Default::default()).unwrap();
    let registry = dsh_jobs_local::LocalJobRegistry::install(ctx, Default::default());
    if attach_controller {
        let _controller = registry.attach_controller(ctx, "promote-test");
    }
    ctx.register_service(shell);
    dsh_tool_pwsh::ToolPwshService::install_with_config(
        ctx,
        dsh_tool_pwsh::ToolPwshConfig {
            promote_on_timeout: Some(promote_on_timeout),
        },
    )
    .unwrap();
    tools
}

fn jobs_of(ctx: &Context) -> Arc<dyn JobRegistry> {
    ctx.get_typed::<Arc<dyn JobRegistry>>("jobs", false)
        .map(|slot| slot.as_ref().clone())
        .unwrap()
}

#[tokio::test]
async fn timeout_with_a_running_process_promotes_to_a_background_job() {
    let ctx = Context::root();
    let tools = install(
        &ctx,
        Arc::new(FakeExecutor {
            behavior: RunBehavior::TimeoutKill,
        }),
        true,
    );
    let registry = jobs_of(&ctx);

    let result = execute(
        &tools,
        json!({"command":"Start-Sleep 600","description":"long probe","timeout_ms":80}),
    )
    .await;
    let value = result.value.as_ref().expect("promoted result carries no error");
    assert_eq!(value["kind"], "promoted");
    assert_eq!(value["timeoutMs"], 80);
    let job_id = value["jobId"].as_str().expect("jobId").to_string();
    assert!(job_id.starts_with("pwsh-"));
    assert_eq!(value["output"], "partial\n");

    // The model-facing render is the official wording, verbatim.
    let rendered = result
        .content
        .iter()
        .filter_map(|block| match block {
            dsh_llm::ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("");
    assert_eq!(
        rendered,
        format!("partial\n[still running after 80ms; moved to background job {job_id}]\nThe command keeps running in the background. You will be notified when it finishes; read newer output with job_output, stop it with job_kill.")
    );

    // The job stays live and visible, exactly like an explicit background job.
    let id = dsh_jobs::job_id(job_id.clone());
    let snapshot = registry.get(&id, None).expect("promoted job is registered");
    assert_eq!(snapshot.status, JobStatus::Running);

    // The embedded read consumed the transcript once: job_output continues
    // after it, so a second read carries no repeated text.
    let read = registry.read(&id, None).expect("job read");
    assert_eq!(read.text, "");
    assert_eq!(read.snapshot.status, JobStatus::Running);

    // The promoted job is killable through the ordinary job path.
    assert_eq!(
        registry
            .kill(&id, None, Some("probe".into()))
            .expect("kill"),
        KillOutcome::Requested
    );
    let settled = registry
        .wait(&id, 5_000, None, None)
        .await
        .expect("wait after kill");
    assert_eq!(settled.status, JobStatus::Killed);
}

#[tokio::test]
async fn promote_disabled_keeps_the_timeout_kill_contract() {
    let ctx = Context::root();
    dsh_system_prompt::SystemPrompt::install(&ctx, Default::default()).unwrap();
    let tools = ToolRuntime::install(&ctx, Default::default()).unwrap();
    let registry = dsh_jobs_local::LocalJobRegistry::install(&ctx, Default::default());
    let _controller = registry.attach_controller(&ctx, "promote-off-test");
    let shell: Arc<dyn ShellExecutor> = Arc::new(FakeExecutor {
        behavior: RunBehavior::TimeoutKill,
    });
    ctx.register_service(shell);
    dsh_tool_pwsh::ToolPwshService::install_with_config(
        &ctx,
        dsh_tool_pwsh::ToolPwshConfig {
            promote_on_timeout: Some(false),
        },
    )
    .unwrap();

    let result = execute(
        &tools,
        json!({"command":"Start-Sleep 600","description":"long probe","timeout_ms":80}),
    )
    .await;
    let error = result.error.as_ref().expect("timeout keeps failing the call");
    let info = error.info.as_ref().expect("coded error");
    assert_eq!(info.code, "SHELL_TIMEOUT");
    assert!(error.message.contains("timed out after 80 ms"));
    // No job was ever registered.
    assert!(registry.list(None).is_empty());

    // A quick command still succeeds in the plain foreground shape (its own
    // composition: cordis allows one shell service per context).
    let ctx = Context::root();
    let tools = install_with(
        &ctx,
        Arc::new(FakeExecutor {
            behavior: RunBehavior::Complete("ok\n"),
        }),
        false,
        false,
    );
    let result = execute(
        &tools,
        json!({"command":"Write-Output ok","description":"quick probe","timeout_ms":1000}),
    )
    .await;
    let value = result.value.as_ref().expect("foreground receipt");
    assert_eq!(value["kind"], "foreground");
    assert_eq!(value["exitCode"], 0);
    assert_eq!(value["completion"], "succeeded");
}

#[tokio::test]
async fn settled_before_timeout_carries_the_foreground_receipt_and_removes_the_job() {
    let ctx = Context::root();
    let tools = install(&ctx, Arc::new(CompletingExecutor), true);
    let registry = jobs_of(&ctx);

    let result = execute(
        &tools,
        json!({"command":"Write-Output done","description":"quick probe","timeout_ms":5_000}),
    )
    .await;
    let value = result.value.as_ref().expect("settled path carries no error");
    assert_eq!(value["kind"], "foreground");
    assert_eq!(value["exitCode"], 0);
    assert_eq!(value["completion"], "succeeded");
    assert!(value["stdout"].as_str().unwrap_or_default().contains("done"));

    // The record the model never saw as a job id left with the call.
    let jobs: Vec<_> = registry
        .list(None)
        .into_iter()
        .filter(|job| job.kind == "pwsh")
        .collect();
    assert!(
        jobs.is_empty(),
        "the settled foreground call must not leak a job record: {jobs:?}"
    );
}

#[tokio::test]
async fn registration_refusal_falls_back_to_the_timeout_kill() {
    let ctx = Context::root();
    // No job controller attached: registrations are refused.
    let tools = install(
        &ctx,
        Arc::new(FakeExecutor {
            behavior: RunBehavior::TimeoutKill,
        }),
        false,
    );

    let result = execute(
        &tools,
        json!({"command":"Start-Sleep 600","description":"long probe","timeout_ms":80}),
    )
    .await;
    let error = result
        .error
        .as_ref()
        .expect("fallback keeps the kill contract");
    let info = error.info.as_ref().expect("coded error");
    assert_eq!(info.code, "SHELL_TIMEOUT");
}
