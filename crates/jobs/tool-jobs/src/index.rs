//! Model-facing `job_output`, `job_list`, and `job_kill` tools over
//! `ctx.jobs`. Loading the plugin attaches the controller required by
//! producers. It also delivers unreported completions to the owning agent:
//! injected into a busy owner's next step, or opening a turn on an idle one
//! under the default `wakeup` delivery, bounded per owner. Rust port of
//! `packages/jobs/tool-jobs/src/index.ts`.
//!
//! # Deviations
//!
//! - The TS synchronous `apply` is an async `apply` (the claimed-listener
//!   registration goes through the async `ctx.on`); the plugin body awaits
//!   it.
//! - `maxConsecutiveWakes` is a `u64`: JS `Infinity` is not representable
//!   in the JSON config space; fractional budgets are rejected while the
//!   config JSON is decoded.
//! - `JobRegistry::on_job_done`/`on_jobs_changed`/`attach_controller` take
//!   an explicit caller `Context` (the TS Proxy rebinding collapse), so the
//!   listener/controller scope and fiber follow the mounting composition.

use std::collections::HashMap;
use std::sync::Arc;

use cordis::{
    ArcValue, Context, EventOptions, InjectSpec, Listener, NextFn, Plugin, PluginError,
    ValidationError, arc, downcast, downcast_arc,
};
use dsh_agent::{Agent, AgentStatus};
use dsh_jobs::{JobId, JobRegistry, JobSnapshot, KillOutcome, job_id};
use dsh_llm::{
    ContentBlock, ContextForm, MessageSource, bound_context_summary, create_user_message,
};
use dsh_output_retention::{TextRetainer, TextRetentionStrategy};
use dsh_schemastery::{Data, Schema};
use dsh_system_prompt::{PromptSection, SystemPrompt};
use dsh_tools::{
    ToolBodyError, ToolCallKind, ToolCallView, ToolDefinition, ToolExecution, ToolExecutionResult,
    ToolOutputDefinition, ToolRunContext, ToolRuntime,
};

/// Cordis plugin name (TS `name`).
pub const NAME: &str = "tool-jobs";

/// Services required before the plugin can attach tools and notices.
pub const INJECT: [&str; 3] = ["tools", "jobs", "systemPrompt"];

/// How an unreported completion reaches an owner that is already idle:
/// `wakeup` opens a turn for it, `quiet` leaves it pending until something
/// else wakes the owner. A busy owner is injected either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompletionDelivery {
    Quiet,
    Wakeup,
}

/// Configures bounded `job_output` waits and completion-notice delivery
/// (the TS `Config` interface; optionals default like the schema).
#[derive(Debug, Clone, Default)]
pub struct Config {
    /// Wait duration applied when `job_output` sets `wait` without
    /// `timeout_ms` (default 30s).
    pub wait_timeout_ms: Option<u64>,
    /// Hard cap on any single wait; a larger model-supplied `timeout_ms` is
    /// clamped down to it (default 10min).
    pub max_wait_timeout_ms: Option<u64>,
    /// Whether a completion opens a turn on an idle owner (default
    /// `wakeup`).
    pub completion_delivery: Option<CompletionDelivery>,
    /// Turns one owner may have opened by completion wakes before the next
    /// notice degrades to injection, reset by any user-authored input
    /// (default 3).
    pub max_consecutive_wakes: Option<u64>,
    /// Largest complete completion notice, in UTF-8 bytes, that carries the
    /// job's output and final result inline (default 2048); a larger one, or
    /// one over the producer's `outputLimitBytes`, leaves them for
    /// `job_output`. 0 never inlines.
    pub inline_output_bytes: Option<u64>,
}

/// The schema-defaulted configuration (TS `static Config`).
#[derive(Debug, Clone, Copy)]
pub struct ResolvedConfig {
    pub wait_timeout_ms: u64,
    pub max_wait_timeout_ms: u64,
    pub completion_delivery: CompletionDelivery,
    pub max_consecutive_wakes: u64,
    pub inline_output_bytes: u64,
}

impl Config {
    /// Apply the `??` fallbacks and the apply-time cross-field check (TS
    /// `apply`).
    pub fn resolve(&self) -> Result<ResolvedConfig, String> {
        let wait_timeout_ms = self.wait_timeout_ms.unwrap_or(30_000);
        let max_wait_timeout_ms = self.max_wait_timeout_ms.unwrap_or(600_000);
        if wait_timeout_ms > max_wait_timeout_ms {
            return Err(format!(
                "tool-jobs: waitTimeoutMs ({wait_timeout_ms}) exceeds maxWaitTimeoutMs ({max_wait_timeout_ms})"
            ));
        }
        Ok(ResolvedConfig {
            wait_timeout_ms,
            max_wait_timeout_ms,
            completion_delivery: self
                .completion_delivery
                .unwrap_or(CompletionDelivery::Wakeup),
            max_consecutive_wakes: self.max_consecutive_wakes.unwrap_or(3),
            inline_output_bytes: self.inline_output_bytes.unwrap_or(2048),
        })
    }
}

/// Task state safe for model-authored programs; ownership/bookkeeping
/// fields are omitted.
fn public_job(snapshot: &JobSnapshot) -> serde_json::Value {
    let mut job = serde_json::json!({
        "id": snapshot.id.as_str(),
        "kind": snapshot.kind,
        "label": snapshot.label,
        "status": snapshot.status.as_str(),
        "startedAt": snapshot.started_at,
    });
    if let Some(detail) = &snapshot.detail {
        job["detail"] = serde_json::json!(detail);
    }
    if let Some(finished_at) = snapshot.finished_at {
        job["finishedAt"] = serde_json::json!(finished_at);
    }
    job
}

/// Shared wire schema for job-control outputs (the status enum mirrors
/// [`dsh_jobs::JobStatus::as_str`]; the TS property-level `required: true`
/// annotations collapse into the standard root-level `required` array).
fn public_task_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "id": { "type": "string" },
            "kind": { "type": "string" },
            "label": { "type": "string" },
            "status": {
                "type": "string",
                "enum": ["running", "stopping", "completed", "killed", "failed"],
            },
            "detail": { "type": "string" },
            "startedAt": { "type": "integer" },
            "finishedAt": { "type": "integer" },
        },
        "required": ["id", "kind", "label", "status", "startedAt"],
    })
}

/// Render generic status with optional producer detail (TS `statusLine`).
pub fn status_line(snapshot: &JobSnapshot) -> String {
    match &snapshot.detail {
        Some(detail) => format!("[status: {}, {detail}]", snapshot.status.as_str()),
        None => format!("[status: {}]", snapshot.status.as_str()),
    }
}

/// The JSON-value form used while finalizing canonical output.
fn status_line_json(job: &serde_json::Value) -> String {
    match job.get("detail").and_then(|detail| detail.as_str()) {
        Some(detail) => format!(
            "[status: {}, {detail}]",
            job["status"].as_str().unwrap_or_default()
        ),
        None => format!("[status: {}]", job["status"].as_str().unwrap_or_default()),
    }
}

fn retain_tail(text: &str, max_bytes: u64) -> String {
    let mut retainer = TextRetainer::new(TextRetentionStrategy::Tail {
        max_bytes: max_bytes as usize,
    });
    retainer.push(text.as_bytes());
    retainer.finish().text
}

fn retain_head(text: &str, max_bytes: u64) -> String {
    let mut retainer = TextRetainer::new(TextRetentionStrategy::Head {
        max_bytes: max_bytes as usize,
    });
    retainer.push(text.as_bytes());
    retainer.finish().text
}

fn fit_with_suffix(content: &str, suffix: &str, max_bytes: Option<u64>, omitted: &str) -> String {
    let complete = format!("{content}{suffix}");
    if max_bytes.is_none_or(|max| complete.as_bytes().len() as u64 <= max) {
        return complete;
    }
    let max = max_bytes.expect("checked above");
    let fixed = format!(
        "{}{suffix}",
        if content.ends_with(omitted.trim_start()) {
            ""
        } else {
            omitted
        }
    );
    let fixed_bytes = fixed.as_bytes().len() as u64;
    if fixed_bytes >= max {
        return retain_tail(&fixed, max);
    }
    format!("{}{fixed}", retain_tail(content, max - fixed_bytes))
}

/// One-line account of a settled job for the `notice` form's collapsed row.
fn completion_summary(snapshot: &JobSnapshot) -> String {
    bound_context_summary(&format!(
        "{} {} {}",
        snapshot.kind,
        snapshot.label,
        status_line(snapshot)
    ))
}

/// The job's detail as a notice names it (the TS `noticeDetail`).
fn notice_detail(snapshot: &JobSnapshot) -> String {
    let detail = format!(
        " ({}: {}) finished {}",
        snapshot.kind,
        snapshot.label,
        status_line(snapshot)
    );
    if snapshot.kind == "pty-send" {
        format!(
            "{detail}; terminal wait ended, command completion is unknown without an observed command exit"
        )
    } else {
        detail
    }
}

/// The notice that carries the job's output and final result, when the
/// complete text fits the inline bound and the producer's cap (the TS
/// `inlineCompletionNotice`).
fn inline_completion_notice(
    snapshot: &JobSnapshot,
    output: &str,
    inline_bytes: u64,
) -> Option<String> {
    let head = format!("background job {}{}", snapshot.id.as_str(), notice_detail(snapshot));
    let text = if output.is_empty() {
        format!("{head}. No new output.")
    } else {
        format!("{head}. Output:\n{}", output.trim_end_matches('\n'))
    };
    let bytes = text.as_bytes().len() as u64;
    let max_bytes = snapshot.output_limit_bytes.unwrap_or(u64::MAX).min(inline_bytes);
    (bytes <= max_bytes).then_some(text)
}

/// The completion notice, bounded by the producer's output budget while
/// preserving the job id and the collection action.
fn fit_completion_notice(snapshot: &JobSnapshot) -> String {
    let prefix = format!("background job {}", snapshot.id.as_str());
    let detail = notice_detail(snapshot);
    let action = "\nDone; job_output.";
    let complete = format!("{prefix}{detail}. Read its output with job_output.");
    let Some(max_bytes) = snapshot.output_limit_bytes else {
        return complete;
    };
    if complete.as_bytes().len() as u64 <= max_bytes {
        return complete;
    }
    let omitted = "\n[notice truncated]";
    let fixed = format!("{prefix}{omitted}{action}");
    let fixed_bytes = fixed.as_bytes().len() as u64;
    if fixed_bytes <= max_bytes {
        return if fixed_bytes == max_bytes {
            fixed
        } else {
            format!(
                "{prefix}{}{omitted}{action}",
                retain_head(&detail, max_bytes - fixed_bytes)
            )
        };
    }
    let compact = format!("{prefix}{action}");
    let compact_bytes = compact.as_bytes().len() as u64;
    if compact_bytes <= max_bytes {
        return compact;
    }
    let action_bytes = action.as_bytes().len() as u64;
    if action_bytes >= max_bytes {
        return retain_tail(action, max_bytes);
    }
    format!("{}{action}", retain_head(&prefix, max_bytes - action_bytes))
}

fn raw_single_text(content: &[ContentBlock]) -> Option<&str> {
    match content {
        [ContentBlock::Text { text }] => Some(text),
        _ => None,
    }
}

fn bound_single_text(content: &[ContentBlock], max_bytes: u64) -> Option<Vec<ContentBlock>> {
    let text = raw_single_text(content)?;
    Some(vec![ContentBlock::Text {
        text: fit_with_suffix(text, "", Some(max_bytes), "\n[result truncated]"),
    }])
}

/// Validate the non-empty constraint that the JSON Schema subset cannot
/// express.
fn validate_job_id(value: Option<&str>) -> Result<JobId, ToolBodyError> {
    let value = value.ok_or_else(|| ToolBodyError::plain("invalid job_id: expected a string"))?;
    if value.is_empty() {
        return Err(ToolBodyError::plain(format!(
            "invalid job_id: expected a non-empty string, got {value:?}"
        )));
    }
    Ok(job_id(value))
}

/// Pending presentation shared by the three generic job controls.
fn present_task_call(
    title: String,
    kind: ToolCallKind,
    raw_input: Option<serde_json::Value>,
) -> Option<ToolCallView> {
    Some(ToolCallView::Generic {
        title,
        kind: Some(kind),
        raw_input,
        content: None,
        locations: None,
    })
}

/// Each completion notice until the model receives its output (the TS
/// `pending` map). A notice whose job wrote at most `inlineOutputBytes` took
/// the consuming read at settlement; `job_output` withdraws a still-pending
/// notice, which would only repeat its result.
#[derive(Debug, Clone)]
struct PendingNotice {
    /// Owner session the notice was delivered to.
    owner_session: Option<dsh_session::SessionId>,
    /// Inbox message id, so `job_output` can withdraw the pending notice.
    message_id: dsh_llm::MessageId,
    /// True when the notice text already carries the held read.
    inline: bool,
    /// The consuming read taken at settlement, carried inline or merged by
    /// the withdrawing `job_output` result.
    held: Option<String>,
}

/// The mounted service: tools, controller, and completion delivery.
pub struct ToolJobsService {
    ctx: Context,
    jobs: Arc<dyn JobRegistry>,
    config: ResolvedConfig,
    /// Per-execution output caps keyed by the registry execution token (the
    /// TS `WeakMap<ToolExecution, number>` identity collapse).
    output_limits: Arc<parking_lot::Mutex<HashMap<u64, u64>>>,
    /// Turns this plugin opened per exact owner since that owner last
    /// consumed human input (the TS `WeakMap<Agent, number>` collapse).
    spent_wakes: Arc<parking_lot::Mutex<HashMap<usize, u64>>>,
    /// Undelivered/uncollected completion notices keyed by job id.
    pending: Arc<parking_lot::Mutex<HashMap<String, PendingNotice>>>,
}

impl ToolJobsService {
    /// Mount the tools, controller, and listeners (TS `apply`).
    pub async fn install(ctx: &Context, config: Config) -> Result<Arc<Self>, String> {
        let resolved = config.resolve()?;
        let jobs = ctx
            .get_typed::<Arc<dyn JobRegistry>>("jobs", false)
            .map(|slot| slot.as_ref().clone())
            .ok_or_else(|| "dsh-tool-jobs requires the jobs service".to_string())?;
        let tools = ctx
            .get_typed::<Arc<ToolRuntime>>("tools", false)
            .map(|slot| slot.as_ref().clone())
            .ok_or_else(|| "dsh-tool-jobs requires the tools service".to_string())?;
        let prompt = ctx
            .get_typed::<Arc<SystemPrompt>>("systemPrompt", false)
            .map(|slot| slot.as_ref().clone())
            .ok_or_else(|| "dsh-tool-jobs requires the systemPrompt service".to_string())?;

        let service = Arc::new(Self {
            ctx: ctx.clone(),
            jobs,
            config: resolved,
            output_limits: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            spent_wakes: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            pending: Arc::new(parking_lot::Mutex::new(HashMap::new())),
        });

        // Claiming is the point the human's input actually enters a step; a
        // notice this plugin itself queued must not refill the budget it
        // just spent.
        if resolved.completion_delivery == CompletionDelivery::Wakeup {
            let spent_wakes = service.spent_wakes.clone();
            let claimed: Arc<Listener> = Arc::new(move |_ctx, args| {
                let spent_wakes = spent_wakes.clone();
                Box::pin(async move {
                    if let Some(payload) = args
                        .first()
                        .and_then(|value| downcast::<dsh_agent::AgentInboxClaimedPayload>(value))
                    {
                        if matches!(payload.message.source, MessageSource::User { .. }) {
                            let key = Arc::as_ptr(&payload.agent).cast::<()>() as usize;
                            spent_wakes.lock().remove(&key);
                        }
                    }
                    None
                })
            });
            ctx.on("agent/inbox/claimed", claimed, Default::default())
                .await;
        }

        // Capture the producer output cap before policy runs, so every
        // policy stage's content is bounded.
        let pre_execute_service = service.clone();
        let pre_execute: Arc<Listener> = Arc::new(move |_ctx, args| {
            let service = pre_execute_service.clone();
            Box::pin(async move {
                if let Some(exec) = args
                    .first()
                    .and_then(|value| downcast_arc::<Arc<ToolExecution>>(value))
                    .map(|slot| slot.as_ref().clone())
                {
                    if let Some(max_bytes) = service.visible_output_limit(&exec) {
                        service.output_limits.lock().insert(exec.token, max_bytes);
                    }
                }
                let Some(next) = args.last().and_then(|value| downcast_arc::<NextFn>(value)) else {
                    return Some(arc(()));
                };
                let value = next.call().await;
                Some(value)
            })
        });
        ctx.on(
            "tools/pre-execute",
            pre_execute,
            EventOptions::default().prepend(true),
        )
        .await;

        // Producers may start work only while a controller is attached.
        let controller = service.jobs.attach_controller(ctx, "tool-jobs");
        let controller_for_effect = controller.clone();
        let _ = ctx.effect(
            "tool-jobs.controller()",
            Box::pin(async move { Some(controller_for_effect) }),
        );

        // Cross-call guidance follows the bash section and precedes product
        // sections.
        prompt.section(
            ctx,
            PromptSection {
                name: "tool:jobs".to_string(),
                order: 106.0,
                text: dsh_tools::scoped_tool_guidance(ctx, &["job_output", "job_kill"],
                    "Track every background job id you start. You are notified in-session when a job finishes — do not busy-poll or sleep on one; keep working on independent steps and do not duplicate a running job's work. Before giving a final answer, collect every still-relevant job with job_output (set wait: true only when you are genuinely blocked on it), and job_kill jobs that stopped mattering.".to_string(),
                ),
                complete: None,
            },
        );

        // Deliver unreported completions to the exact lifecycle owner. A
        // notice whose job wrote at most `inline_output_bytes` takes the
        // consuming read at settlement and carries it inline (the TS
        // `deliverSettlement`); the pending entry lets `job_output` withdraw
        // the notice and merge the read it held.
        let done_service = service.clone();
        let done_listener: dsh_jobs::JobDoneListener = Arc::new(
            move |snapshot: JobSnapshot, owner: Option<Arc<dyn Agent>>| {
                if snapshot.reported {
                    return;
                }
                let Some(owner) = owner else {
                    return;
                };
                // A stream longer than the bound cannot fit, so the read
                // stays in the registry. The size decision uses the
                // non-consuming view (the TS `output.total` gate), so an
                // oversized output is never consumed away from `job_output`.
                let held = if done_service.config.inline_output_bytes > 0 {
                    let fits = done_service
                        .jobs
                        .read_view(&snapshot.id, Some(&owner), None)
                        .map(|view| {
                            !view.truncated
                                && view.text.as_bytes().len() as u64
                                    <= done_service.config.inline_output_bytes
                        })
                        .unwrap_or(false);
                    if fits {
                        done_service
                            .jobs
                            .read(&snapshot.id, Some(&owner))
                            .ok()
                            .map(|read| read.text)
                    } else {
                        None
                    }
                } else {
                    None
                };
                let inline = held
                    .as_deref()
                    .and_then(|output| {
                        inline_completion_notice(&snapshot, output, done_service.config.inline_output_bytes)
                    });
                let message = create_user_message(
                    vec![ContentBlock::Text {
                        text: inline.clone().unwrap_or_else(|| fit_completion_notice(&snapshot)),
                    }],
                    MessageSource::Plugin {
                        plugin: NAME.to_string(),
                        form: Some(ContextForm::Notice),
                        sections: None,
                        summary: Some(completion_summary(&snapshot)),
                        compaction_id: None,
                        source_command_id: None,
                    },
                );
                done_service.pending.lock().insert(
                    snapshot.id.as_str().to_string(),
                    PendingNotice {
                        owner_session: snapshot.owner_session.clone(),
                        message_id: message.id.clone(),
                        inline: inline.is_some(),
                        held,
                    },
                );
                let key = Arc::as_ptr(&owner).cast::<()>() as usize;
                let spent = done_service
                    .spent_wakes
                    .lock()
                    .get(&key)
                    .copied()
                    .unwrap_or(0);
                if done_service.config.completion_delivery == CompletionDelivery::Wakeup
                    && owner.status() == AgentStatus::Idle
                    && spent < done_service.config.max_consecutive_wakes
                {
                    done_service.spent_wakes.lock().insert(key, spent + 1);
                    owner.followup(message);
                    return;
                }
                owner.inject(message);
            },
        );
        service.jobs.on_job_done(ctx, done_listener);

        // A logged notice has reached the model: an inline notice was fully
        // consumed, while a non-inline notice keeps only a read it did not
        // carry, for `job_output` (the TS `user/message` listener).
        let logged_service = service.clone();
        let logged_listener: Arc<Listener> = Arc::new(move |_ctx, args| {
            let logged_service = logged_service.clone();
            Box::pin(async move {
                if let (Some(session), Some(event)) = (
                    args.first().and_then(|value| downcast::<dsh_session::Session>(value)),
                    args.get(1).and_then(|value| downcast::<dsh_session::SessionEvent>(value)),
                ) {
                    if event.type_ != "user/message" {
                        return None;
                    }
                    // The plugin notice's durable source kind is the plugin
                    // name itself (the TS `source.kind === 'tool-jobs'`).
                    if event.data["source"]["kind"].as_str() != Some(NAME) {
                        return None;
                    }
                    let message_id = event.data["id"].as_str().map(str::to_string);
                    let mut pending = logged_service.pending.lock();
                    pending.retain(|_id, notice| {
                        if notice.message_id.as_str() != message_id.as_deref().unwrap_or("") {
                            return true;
                        }
                        if notice.owner_session.as_ref() != Some(session.id()) {
                            return true;
                        }
                        // A logged notice keeps only a read it did not carry,
                        // for `job_output`.
                        !(notice.inline || notice.held.is_none())
                    });
                }
                None
            })
        });
        ctx.on(
            "session/event",
            logged_listener,
            EventOptions::default().global(true),
        )
        .await;

        tools.register(ctx, job_output_definition(service.clone()))?;
        tools.register(ctx, job_list_definition(service.clone()))?;
        tools.register(ctx, job_kill_definition(service.clone()))?;
        Ok(service)
    }

    /// The producer cap that applies to one pending control call.
    fn visible_output_limit(&self, exec: &ToolExecution) -> Option<u64> {
        if exec.name != "job_output" && exec.name != "job_kill" {
            return None;
        }
        let job_id = exec.arguments.get("job_id")?.as_str()?;
        if job_id.is_empty() {
            return None;
        }
        self.jobs
            .list(exec.agent.as_ref())
            .into_iter()
            .find(|snapshot| snapshot.id.as_str() == job_id)
            .and_then(|snapshot| snapshot.output_limit_bytes)
    }

    /// The definition-owned last-mile content transform.
    fn finalize_task_content(
        &self,
        exec: &ToolExecution,
        result: &ToolExecutionResult,
    ) -> Option<Vec<ContentBlock>> {
        let max_bytes = {
            let mut limits = self.output_limits.lock();
            limits
                .remove(&exec.token)
                .or_else(|| self.visible_output_limit(exec))
        };
        let Some(max_bytes) = max_bytes else {
            return None;
        };
        if exec.name == "job_output" && !result.is_error {
            // This definition owns and schema-validates the canonical value.
            // Preserve its output/status split only while policy left the
            // default rendering intact.
            let value = result.value.as_ref()?;
            let text = value.get("text")?.as_str()?;
            let job = &value["job"];
            let body = if text.is_empty() {
                "(no new output)"
            } else {
                text
            };
            let content = body.strip_suffix('\n').unwrap_or(body);
            let suffix = format!("\n{}", status_line_json(job));
            if raw_single_text(&result.content) == Some(format!("{content}{suffix}").as_str()) {
                return Some(vec![ContentBlock::Text {
                    text: fit_with_suffix(
                        content,
                        &suffix,
                        Some(max_bytes),
                        "\n[output truncated]",
                    ),
                }]);
            }
        }
        bound_single_text(&result.content, max_bytes)
    }
}

fn job_output_definition(service: Arc<ToolJobsService>) -> ToolDefinition {
    let execute_service = service.clone();
    let finalize_service = service.clone();
    ToolDefinition {
        name: "job_output".to_string(),
        description: "Read a background job. Stream jobs return only output since the previous read; final-output jobs return their result after settlement. Every response ends with `[status: ...]`. Reads are non-blocking unless `wait: true`, which waits up to the configured cap."
            .to_string(),
        parameters: serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "job_id": { "type": "string", "description": "Job id returned by the tool that started the background work." },
                "wait": { "type": "boolean", "description": "Block until the job reaches a terminal status or the timeout expires. A timed-out wait returns [status: running] and leaves the job alive." },
                "timeout_ms": { "type": "number", "description": "Max wait in milliseconds (only meaningful with wait: true). Defaults to the configured wait timeout; capped by the configured maximum." },
            },
            "required": ["job_id"],
        }),
        output: ToolOutputDefinition {
            schema: serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "text": { "type": "string" },
                    "job": {
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "id": { "type": "string" },
                            "kind": { "type": "string" },
                            "label": { "type": "string" },
                            "status": { "type": "string", "enum": ["running", "stopping", "completed", "killed", "failed"] },
                            "detail": { "type": "string" },
                            "startedAt": { "type": "integer" },
                            "finishedAt": { "type": "integer" },
                        },
                        "required": ["id", "kind", "label", "status", "startedAt"],
                    },
                },
                "required": ["text", "job"],
            }),
            render: Arc::new(|_args, value| {
                let body = value["text"].as_str().unwrap_or_default();
                let body = if body.is_empty() { "(no new output)" } else { body };
                let separator = if body.ends_with('\n') { "" } else { "\n" };
                Ok(vec![ContentBlock::Text {
                    text: format!("{body}{separator}{}", status_line_json(&value["job"])),
                }])
            }),
            presentation_meta: None,
        },
        // A timed-out wait returns job state rather than a TOOL_TIMEOUT
        // error, so this tool owns its deadline instead of using
        // ToolDefinition.timeoutMs.
        timeout_ms: None,
        is_concurrency_safe: None,
        execute: Arc::new(move |args: &serde_json::Value, ctx: &ToolRunContext| {
            let service = execute_service.clone();
            let agent = ctx.execution.agent.clone();
            let signal = ctx.execution.signal.lock().clone();
            let args = args.clone();
            Box::pin(async move {
                let id = validate_job_id(args.get("job_id").and_then(|v| v.as_str()))?;
                if args.get("wait") == Some(&serde_json::Value::Bool(true)) {
                    let timeout = args
                        .get("timeout_ms")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(service.config.wait_timeout_ms)
                        .min(service.config.max_wait_timeout_ms);
                    service
                        .jobs
                        .wait(&id, timeout, agent.as_ref(), Some(signal))
                        .await
                        .map_err(ToolBodyError::plain)?;
                }
                let read = service
                    .jobs
                    .read(&id, agent.as_ref())
                    .map_err(ToolBodyError::plain)?;
                let mut text = read.text;
                // This result covers everything a pending notice reports:
                // withdraw it from the owner's inbox and merge the read it
                // held (the TS `job_output` pending-notice withdrawal).
                if let Some(notice) = service.pending.lock().remove(id.as_str())
                    && notice.owner_session == agent.as_ref().map(|owner| owner.id().clone())
                {
                    let target = agent
                        .as_ref()
                        .and_then(|owner| {
                            service
                                .ctx
                                .get_typed::<Arc<dsh_agent::AgentRegistry>>("agents", false)
                                .and_then(|registry| registry.get(owner.id()))
                        })
                        .or_else(|| agent.clone());
                    if let Some(owner) = target {
                        let _ = owner.inbox().remove(&notice.message_id);
                    }
                    if let Some(held) = notice.held {
                        text = format!("{held}{text}");
                    }
                }
                Ok(serde_json::json!({
                    "text": text,
                    "job": public_job(&read.snapshot),
                }))
            })
        }),
        finalize_content: Some(Arc::new(move |exec, result| {
            finalize_service.finalize_task_content(exec, result)
        })),
        present_call: Some(Arc::new(|args| {
            let job_id = args.get("job_id").and_then(|v| v.as_str()).unwrap_or_default();
            present_task_call(
                format!("Read output from background job {job_id}"),
                ToolCallKind::Read,
                args.get("job_id").cloned(),
            )
        })),
        present_result: None,
    }
}

fn job_list_definition(service: Arc<ToolJobsService>) -> ToolDefinition {
    let list_service = service;
    ToolDefinition {
        name: "job_list".to_string(),
        description:
            "List your background jobs (running and finished) with their ids, kinds, and statuses."
                .to_string(),
        parameters: serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {},
        }),
        output: ToolOutputDefinition {
            schema: serde_json::json!({ "type": "array", "items": public_task_schema() }),
            render: Arc::new(|_args, jobs| {
                let jobs = jobs.as_array().cloned().unwrap_or_default();
                if jobs.is_empty() {
                    return Ok(vec![ContentBlock::Text {
                        text: "(no background jobs)".to_string(),
                    }]);
                }
                let lines: Vec<String> = jobs
                    .iter()
                    .map(|job| {
                        format!(
                            "{} [{}] {} — {}",
                            job["id"].as_str().unwrap_or_default(),
                            job["kind"].as_str().unwrap_or_default(),
                            job["status"].as_str().unwrap_or_default(),
                            job["label"].as_str().unwrap_or_default(),
                        )
                    })
                    .collect();
                Ok(vec![ContentBlock::Text {
                    text: lines.join("\n"),
                }])
            }),
            presentation_meta: None,
        },
        timeout_ms: None,
        is_concurrency_safe: None,
        execute: Arc::new(move |_args: &serde_json::Value, ctx: &ToolRunContext| {
            let service = list_service.clone();
            let agent = ctx.execution.agent.clone();
            Box::pin(async move {
                let jobs = service
                    .jobs
                    .list(agent.as_ref())
                    .iter()
                    .map(public_job)
                    .collect::<Vec<_>>();
                Ok(serde_json::Value::Array(jobs))
            })
        }),
        finalize_content: None,
        present_call: Some(Arc::new(|_args| {
            present_task_call("List background jobs".to_string(), ToolCallKind::Read, None)
        })),
        present_result: None,
    }
}

fn job_kill_definition(service: Arc<ToolJobsService>) -> ToolDefinition {
    let kill_service = service.clone();
    let finalize_service = service;
    ToolDefinition {
        name: "job_kill".to_string(),
        description: "Request cancellation of a running background job by job id. Returns immediately; the job settles as killed once its work actually stops."
            .to_string(),
        parameters: serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "job_id": { "type": "string", "description": "Job id returned by the tool that started the background work." },
                "reason": { "type": "string", "description": "Optional short reason, recorded in the log and forwarded to the job." },
            },
            "required": ["job_id"],
        }),
        output: ToolOutputDefinition {
            schema: serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "outcome": { "type": "string", "enum": ["cancellation-requested", "already-finished"] },
                    "job": {
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "id": { "type": "string" },
                            "kind": { "type": "string" },
                            "label": { "type": "string" },
                            "status": { "type": "string", "enum": ["running", "stopping", "completed", "killed", "failed"] },
                            "detail": { "type": "string" },
                            "startedAt": { "type": "integer" },
                            "finishedAt": { "type": "integer" },
                        },
                        "required": ["id", "kind", "label", "status", "startedAt"],
                    },
                },
                "required": ["outcome", "job"],
            }),
            render: Arc::new(|_args, value| {
                let job = &value["job"];
                let text = if value["outcome"] == "already-finished" {
                    format!(
                        "job {} had already finished {}",
                        job["id"].as_str().unwrap_or_default(),
                        status_line_json(job)
                    )
                } else {
                    format!(
                        "requested cancellation of job {}",
                        job["id"].as_str().unwrap_or_default()
                    )
                };
                Ok(vec![ContentBlock::Text { text }])
            }),
            presentation_meta: None,
        },
        timeout_ms: None,
        is_concurrency_safe: None,
        execute: Arc::new(move |args: &serde_json::Value, ctx: &ToolRunContext| {
            let service = kill_service.clone();
            let agent = ctx.execution.agent.clone();
            let args = args.clone();
            Box::pin(async move {
                let id = validate_job_id(args.get("job_id").and_then(|v| v.as_str()))?;
                let reason = args
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .map(|reason| reason.to_string());
                let outcome = service
                    .jobs
                    .kill(&id, agent.as_ref(), reason)
                    .map_err(ToolBodyError::plain)?;
                // A snapshot describes current state without consuming
                // pending output.
                let snapshot = service
                    .jobs
                    .get(&id, agent.as_ref())
                    .map_err(ToolBodyError::plain)?;
                Ok(serde_json::json!({
                    "outcome": match outcome {
                        KillOutcome::AlreadyFinished => "already-finished",
                        KillOutcome::Requested => "cancellation-requested",
                    },
                    "job": public_job(&snapshot),
                }))
            })
        }),
        finalize_content: Some(Arc::new(move |exec, result| {
            finalize_service.finalize_task_content(exec, result)
        })),
        present_call: Some(Arc::new(|args| {
            let job_id = args.get("job_id").and_then(|v| v.as_str()).unwrap_or_default();
            present_task_call(
                format!("Kill background job {job_id}"),
                ToolCallKind::Execute,
                args.get("job_id").cloned(),
            )
        })),
        present_result: None,
    }
}

/// Mount the tools, controller, and listeners (TS `apply`).
pub async fn apply(ctx: &Context, config: Config) -> Result<(), String> {
    ToolJobsService::install(ctx, config).await.map(|_| ())
}

/// The Cordis plugin form (TS mounts the module with its schema; the config
/// arrives as the validated JSON value).
pub struct ToolJobsPlugin;

impl ToolJobsPlugin {
    pub fn new() -> Self {
        Self
    }
}

/// Read a whole-number config field (schema defaults arrive as `f64` JSON
/// numbers; `as_u64` alone would reject `30000.0`). The bound mirrors the TS
/// `Number.isSafeInteger` checks these budgets exist to bound.
fn whole_number(value: &serde_json::Value) -> Option<u64> {
    if let Some(integer) = value.as_u64() {
        return Some(integer);
    }
    let number = value.as_f64()?;
    if !number.is_finite() || number.fract() != 0.0 || number < 0.0 {
        return None;
    }
    if number > 9_007_199_254_740_991.0 {
        return None;
    }
    Some(number as u64)
}

/// Decode one plugin config from its validated JSON value.
fn config_from_value(config: &ArcValue) -> Result<Config, String> {
    let Some(value) = downcast::<serde_json::Value>(config) else {
        return Ok(Config::default());
    };
    let wait_timeout_ms = value
        .get("waitTimeoutMs")
        .map(|v| {
            whole_number(v).ok_or_else(|| {
                "tool-jobs: waitTimeoutMs must be a whole number of milliseconds".to_string()
            })
        })
        .transpose()?;
    let max_wait_timeout_ms = value
        .get("maxWaitTimeoutMs")
        .map(|v| {
            whole_number(v).ok_or_else(|| {
                "tool-jobs: maxWaitTimeoutMs must be a whole number of milliseconds".to_string()
            })
        })
        .transpose()?;
    let completion_delivery = value
        .get("completionDelivery")
        .map(|v| match v.as_str() {
            Some("quiet") => Ok(CompletionDelivery::Quiet),
            Some("wakeup") => Ok(CompletionDelivery::Wakeup),
            _ => Err("tool-jobs: completionDelivery must be \"quiet\" or \"wakeup\"".to_string()),
        })
        .transpose()?;
    let max_consecutive_wakes = value
        .get("maxConsecutiveWakes")
        .map(|v| {
            whole_number(v).ok_or_else(|| {
                "tool-jobs: maxConsecutiveWakes must be a whole number of turns".to_string()
            })
        })
        .transpose()?;
    let inline_output_bytes = value
        .get("inlineOutputBytes")
        .map(|v| {
            whole_number(v).ok_or_else(|| {
                "tool-jobs: inlineOutputBytes must be a whole number of bytes".to_string()
            })
        })
        .transpose()?;
    Ok(Config {
        wait_timeout_ms,
        max_wait_timeout_ms,
        completion_delivery,
        max_consecutive_wakes,
        inline_output_bytes,
    })
}

/// The plugin-config schema (TS `static Config`).
fn config_schema() -> Schema {
    Schema::object(indexmap::IndexMap::from([
        (
            "waitTimeoutMs".to_string(),
            Schema::number().min(1.0).default(Data::Number(30_000.0)),
        ),
        (
            "maxWaitTimeoutMs".to_string(),
            Schema::number().min(1.0).default(Data::Number(600_000.0)),
        ),
        (
            "completionDelivery".to_string(),
            Schema::union(vec![
                Schema::constant(Data::String("quiet".to_string())),
                Schema::constant(Data::String("wakeup".to_string())),
            ])
            .default(Data::String("wakeup".to_string())),
        ),
        (
            "maxConsecutiveWakes".to_string(),
            Schema::number().min(1.0).default(Data::Number(3.0)),
        ),
        (
            "inlineOutputBytes".to_string(),
            Schema::number().min(0.0).default(Data::Number(2048.0)),
        ),
    ]))
}

fn data_from_json(value: &serde_json::Value) -> Data {
    match value {
        serde_json::Value::Null => Data::Null,
        serde_json::Value::Bool(value) => Data::Bool(*value),
        serde_json::Value::Number(value) => Data::Number(value.as_f64().unwrap_or(f64::NAN)),
        serde_json::Value::String(value) => Data::String(value.clone()),
        serde_json::Value::Array(items) => Data::Array(items.iter().map(data_from_json).collect()),
        serde_json::Value::Object(map) => Data::Object(
            map.iter()
                .map(|(key, value)| (key.clone(), data_from_json(value)))
                .collect(),
        ),
    }
}

#[async_trait::async_trait]
impl Plugin for ToolJobsPlugin {
    fn name(&self) -> Option<&'static str> {
        Some(NAME)
    }

    fn inject(&self) -> InjectSpec {
        InjectSpec::new(INJECT)
    }

    fn validate(&self, config: ArcValue) -> Result<ArcValue, ValidationError> {
        let Some(value) = downcast::<serde_json::Value>(&config) else {
            return Ok(config);
        };
        let data = data_from_json(value);
        let validated = Schema::validate(&config_schema(), data)
            .map_err(|error| ValidationError::new([error.to_string()]))?;
        let json = validated
            .to_json()
            .unwrap_or_else(|| serde_json::Value::Null);
        Ok(arc(json))
    }

    async fn apply(&self, ctx: &Context, config: ArcValue) -> Result<(), PluginError> {
        let config = config_from_value(&config)
            .map_err(|message| PluginError::from(anyhow::anyhow!(message)))?;
        apply(ctx, config)
            .await
            .map_err(|message| PluginError::from(anyhow::anyhow!(message)))
    }
}

#[cfg(test)]
mod notice_tests {
    use super::*;
    use dsh_agent::{
        AgentCancelCause, AgentOptions, AgentRegistry, AgentStatus, CancelOptions, Inbox,
        InboxNotifications, InboxTarget,
    };
    use dsh_jobs::{JobHooks, JobOutcome, JobOutcomeStatus, JobStart};
    use dsh_jobs_local::LocalJobRegistry;
    use dsh_llm::UserMessage;
    use dsh_scope::ScopeKey;
    use dsh_session::{Session, SessionStore, session_id};
    use dsh_tools::ToolExecutionInput;
    use futures::future::BoxFuture;
    use std::collections::VecDeque;

    /// An owner whose inbox accepts the plugin's notices, so withdrawal and
    /// merge behavior are observable end to end.
    struct NoticeAgent {
        id: dsh_session::SessionId,
        options: AgentOptions,
        session: Session,
        inbox: Inbox,
        ctx: Context,
        scope_key: ScopeKey,
    }

    impl Agent for NoticeAgent {
        fn id(&self) -> &dsh_session::SessionId {
            &self.id
        }
        fn options(&self) -> &AgentOptions {
            &self.options
        }
        fn session(&self) -> &Session {
            &self.session
        }
        fn inbox(&self) -> &Inbox {
            &self.inbox
        }
        fn status(&self) -> AgentStatus {
            AgentStatus::Running
        }
        fn ctx(&self) -> &Context {
            &self.ctx
        }
        fn scope_key(&self) -> &ScopeKey {
            &self.scope_key
        }
        fn cancel(&self, _cause: AgentCancelCause, _options: Option<&CancelOptions>) {}
        fn when_idle(&self) -> BoxFuture<'static, ()> {
            Box::pin(async {})
        }
        fn run_maintenance(
            &self,
            _task: Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>,
        ) -> BoxFuture<'static, ()> {
            Box::pin(async {})
        }
        fn send(&self, _message: UserMessage, _target: InboxTarget, _wakeup: bool) {}
        fn followup(&self, message: UserMessage) {
            let _ = self.inbox.append(InboxTarget::NextTurn, message);
        }
        fn steer(&self, _message: UserMessage) {}
        fn inject(&self, message: UserMessage) {
            let _ = self.inbox.append(InboxTarget::NextStep, message);
        }
    }

    /// Final-output hooks: `done` carries the terminal output.
    struct FinalHooks {
        output: String,
    }
    impl JobHooks for FinalHooks {
        fn cancel(&self, _reason: Option<String>) {}
        fn done(&self) -> BoxFuture<'static, JobOutcome> {
            let output = self.output.clone();
            Box::pin(async move {
                JobOutcome {
                    status: JobOutcomeStatus::Completed,
                    detail: None,
                    output: Some(output),
                }
            })
        }
        fn read_output(&self) -> Option<String> {
            None
        }
    }

    /// Stream hooks: `read_output` carries queued deltas. `done` polls a
    /// flag, so finishing before the registry awaits `done` cannot miss.
    struct StreamHooks {
        queue: parking_lot::Mutex<VecDeque<String>>,
        finished: Arc<std::sync::atomic::AtomicBool>,
    }
    impl StreamHooks {
        fn finish(&self) {
            self.finished
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    impl JobHooks for StreamHooks {
        fn cancel(&self, _reason: Option<String>) {}
        fn done(&self) -> BoxFuture<'static, JobOutcome> {
            let finished = self.finished.clone();
            Box::pin(async move {
                while !finished.load(std::sync::atomic::Ordering::SeqCst) {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                JobOutcome {
                    status: JobOutcomeStatus::Completed,
                    detail: None,
                    output: None,
                }
            })
        }
        fn read_output(&self) -> Option<String> {
            Some(self.queue.lock().pop_front().unwrap_or_default())
        }
    }

    async fn owner_agent(ctx: &Context, agents: &Arc<AgentRegistry>, name: &str) -> Arc<NoticeAgent> {
        let sessions = ctx
            .get_typed::<Arc<SessionStore>>("sessions", false)
            .map(|slot| slot.as_ref().clone())
            .unwrap_or_else(|| SessionStore::install(ctx));
        let id = session_id(name);
        let session = sessions
            .create(ctx, Some(id.clone()), None)
            .await
            .expect("create test session");
        let inbox = Inbox::new(&session, InboxNotifications::default()).expect("create inbox");
        let owner = Arc::new(NoticeAgent {
            id,
            options: AgentOptions::default(),
            session,
            inbox,
            ctx: ctx.clone(),
            scope_key: ScopeKey::new(),
        });
        let _entry = agents.enter(owner.clone(), None).expect("register owner");
        owner
    }

    async fn setup() -> (
        Context,
        Arc<NoticeAgent>,
        Arc<ToolJobsService>,
        Arc<ToolRuntime>,
        Arc<LocalJobRegistry>,
    ) {
        let ctx = Context::root();
        SessionStore::install(&ctx);
        let agents = AgentRegistry::install(&ctx);
        let registry = LocalJobRegistry::install(&ctx, dsh_jobs_local::Config::default());
        let _controller = registry.attach_controller(&ctx, "notice-tests");
        dsh_system_prompt::SystemPrompt::install(&ctx, dsh_system_prompt::Config::default())
            .expect("system prompt");
        let tools = ToolRuntime::install(&ctx, dsh_tools::Config::default()).expect("tools");
        let service = ToolJobsService::install(&ctx, Config::default())
            .await
            .expect("tool-jobs service");
        let owner = owner_agent(&ctx, &agents, "notice-owner").await;
        (ctx, owner, service, tools, registry)
    }

    async fn wait_for_pending(service: &ToolJobsService, job: &JobId) {
        for _ in 0..200 {
            if service.pending.lock().contains_key(job.as_str()) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("settlement never produced a pending notice for {job}");
    }

    async fn run_job_output(
        tools: &Arc<ToolRuntime>,
        owner: &Arc<NoticeAgent>,
        job: &JobId,
    ) -> serde_json::Value {
        let result = tools
            .execute(ToolExecutionInput {
                call_id: dsh_llm::call_id(format!("read-{job}")),
                root_call_id: None,
                name: "job_output".to_string(),
                arguments: serde_json::json!({"job_id": job.as_str()}),
                agent: Some(owner.clone()),
                parent: None,
                signal: Arc::new(|| false),
            })
            .await;
        assert!(!result.is_error, "job_output failed: {:?}", result.error);
        result.value.clone().expect("job_output value")
    }

    #[tokio::test]
    async fn small_stream_output_is_inlined_and_withdrawn_by_job_output() {
        let (_ctx, owner, service, tools, registry) = setup().await;
        let hooks = Arc::new(StreamHooks {
            queue: parking_lot::Mutex::new(VecDeque::from(["hello stream".to_string()])),
            finished: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
        let hooks_for_run = hooks.clone();
        let job = registry
            .start(JobStart {
                kind: "fixture".to_string(),
                label: "fixture label".to_string(),
                output_limit_bytes: None,
                owner: Some(owner.clone()),
                run: Arc::new(move || hooks_for_run.clone()),
            })
            .expect("start job");
        hooks.finish();
        wait_for_pending(&service, &job).await;

        // The notice carries the consuming read inline and stays pending.
        let notice = owner.inbox().next_step().last().cloned().expect("notice");
        let expected = format!(
            "background job {} (fixture: fixture label) finished [status: completed]. Output:\nhello stream",
            job.as_str()
        );
        assert_eq!(notice.content, vec![ContentBlock::Text { text: expected }]);
        {
            let pending = service.pending.lock();
            let entry = pending.get(job.as_str()).expect("pending entry");
            assert!(entry.inline);
            assert_eq!(entry.held.as_deref(), Some("hello stream"));
        }

        // job_output withdraws the pending notice and merges the held read.
        let value = run_job_output(&tools, &owner, &job).await;
        assert_eq!(value["text"], serde_json::json!("hello stream"));
        assert_eq!(value["job"]["status"], serde_json::json!("completed"));
        assert!(
            service.pending.lock().get(job.as_str()).is_none(),
            "withdrawn notice must leave the pending map"
        );
        assert!(
            owner
                .inbox()
                .next_step()
                .iter()
                .all(|message| message.id != notice.id),
            "pending notice must be removed from the owner inbox"
        );
    }

    #[tokio::test]
    async fn large_output_stays_unread_for_job_output() {
        let (_ctx, owner, service, tools, registry) = setup().await;
        let output = "x".repeat(5000);
        let hooks = Arc::new(FinalHooks {
            output: output.clone(),
        });
        let job = registry
            .start(JobStart {
                kind: "fixture".to_string(),
                label: "large fixture".to_string(),
                output_limit_bytes: None,
                owner: Some(owner.clone()),
                run: Arc::new(move || hooks.clone()),
            })
            .expect("start job");
        wait_for_pending(&service, &job).await;

        let notice = owner.inbox().next_step().last().cloned().expect("notice");
        let text = match notice.content.first() {
            Some(ContentBlock::Text { text }) => text.clone(),
            other => panic!("expected a text notice, got {other:?}"),
        };
        assert!(
            !text.contains("Output:"),
            "oversized output must not inline: {text}"
        );
        assert!(text.contains("Read its output with job_output."));
        {
            let pending = service.pending.lock();
            let entry = pending.get(job.as_str()).expect("pending entry");
            assert!(!entry.inline);
            assert_eq!(entry.held, None);
        }
        let value = run_job_output(&tools, &owner, &job).await;
        assert_eq!(value["text"], serde_json::json!(output));
    }

    #[tokio::test]
    async fn logged_inline_notice_leaves_the_pending_map() {
        let (_ctx, owner, service, _tools, registry) = setup().await;
        let hooks = Arc::new(StreamHooks {
            queue: parking_lot::Mutex::new(VecDeque::from(["logged output".to_string()])),
            finished: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
        let hooks_for_run = hooks.clone();
        let job = registry
            .start(JobStart {
                kind: "fixture".to_string(),
                label: "logged fixture".to_string(),
                output_limit_bytes: None,
                owner: Some(owner.clone()),
                run: Arc::new(move || hooks_for_run.clone()),
            })
            .expect("start job");
        hooks.finish();
        wait_for_pending(&service, &job).await;
        let notice = owner.inbox().next_step().last().cloned().expect("notice");

        // The model receiving the notice logs it as a user/message; the
        // inline notice then leaves the pending map entirely.
        owner
            .session()
            .append(
                "user/message",
                serde_json::to_value(&notice).expect("serialize notice"),
                Some(dsh_session::SurfaceIntent {
                    surface_op: dsh_session::SurfaceOp::Append,
                    source_event_seqs: None,
                }),
            )
            .expect("log notice");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(
            service.pending.lock().get(job.as_str()).is_none(),
            "a logged inline notice must leave the pending map"
        );
    }
}
