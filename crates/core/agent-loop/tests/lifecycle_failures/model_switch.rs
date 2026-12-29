use super::support::{harness, message, register_adapter};
use dsh_agent::{Agent, ModelSelection, ModelSelectionRef, install_model_selection};
use dsh_llm::{ChunkStream, ContentBlock, FinishReason, GenerateOptions, LlmAdapter, StreamChunk};
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::Duration;

struct RecordingAdapter(Arc<Mutex<Vec<GenerateOptions>>>);
impl LlmAdapter for RecordingAdapter {
    fn stream(&self, options: &GenerateOptions) -> ChunkStream {
        let mut calls = self.0.lock();
        let fail_once =
            options.model == "model-b" && !calls.iter().any(|call| call.model == "model-b");
        calls.push(options.clone());
        let mut chunks = Vec::new();
        if !fail_once {
            chunks.push(StreamChunk::BlockStart {
                index: 0,
                block_type: "text".into(),
            });
            chunks.push(StreamChunk::BlockEnd {
                index: 0,
                block: ContentBlock::Text {
                    text: "Completed the request.".into(),
                },
            });
        }
        chunks.push(StreamChunk::Finish {
            reason: if fail_once {
                FinishReason::Error {
                    failure: dsh_llm::LlmFailure {
                        offload_images: None,
                        message: "transient stream failure".into(),
                        code: "TRANSPORT".into(),
                        status: None,
                        provider_retry_after_ms: None,
                        request_id: None,
                    },
                }
            } else {
                FinishReason::Stop
            },
            replay_state: Some(
                serde_json::json!({"responseModel":format!("{}-resolved",options.model)}),
            ),
        });
        Box::pin(futures::stream::iter(chunks))
    }
}
#[tokio::test]
async fn model_notice_is_persisted_once_and_reaches_first_switched_request() {
    let harness = harness().await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    register_adapter(&harness, Arc::new(RecordingAdapter(calls.clone())));
    let _retry = harness
        .ctx
        .on(
            "agent/request-error",
            Arc::new(|_, _| {
                Box::pin(async { Some(cordis::arc(Some(dsh_agent::RequestErrorAction::Retry))) })
            }),
            Default::default(),
        )
        .await;
    let selection = Arc::new(Mutex::new(ModelSelectionRef::default()));
    selection.lock().current = Some(ModelSelection {
        provider: "test".into(),
        model: "model".into(),
        reasoning_effort: None,
        execution_mode: Default::default(),
    });
    let _dispose = install_model_selection(harness.agent.ctx(), selection.clone()).await;
    for (index, model) in ["model", "model-b", "model-b"].into_iter().enumerate() {
        selection.lock().current.as_mut().unwrap().model = model.into();
        harness.agent.followup(message(&format!("turn-{index}")));
        tokio::time::timeout(Duration::from_secs(3), harness.agent.when_idle())
            .await
            .unwrap();
    }
    let notices = |messages: &[dsh_llm::Message]| {
        messages
            .iter()
            .filter(|message| message.source.kind() == "model-selection")
            .count()
    };
    let calls = calls.lock();
    assert_eq!(calls.len(), 4);
    assert_eq!(notices(&calls[0].messages), 0);
    assert_eq!(notices(&calls[1].messages), 1);
    assert_eq!(notices(&calls[2].messages), 1);
    assert_eq!(notices(&calls[3].messages), 1);
    assert!(calls.iter().all(|call| !call.model.ends_with("-resolved")));
    let events = harness.agent.session().events();
    let final_message = events
        .iter()
        .rev()
        .find(|event| event.type_ == "assistant/message")
        .unwrap();
    assert_eq!(
        final_message.data["message"]["source"]["model"],
        "model-b-resolved"
    );
    assert_eq!(
        notices(&harness.agent.session().derive_messages().unwrap()),
        1
    );
}

#[tokio::test]
async fn a_prepended_pre_step_listener_injects_text_before_the_user_prompt() {
    use cordis::{NextFn, arc, downcast_arc};
    use dsh_agent::{AgentPreStepPayload, PreStepDecision};
    let harness = harness().await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    register_adapter(&harness, Arc::new(RecordingAdapter(calls.clone())));
    let _listener = harness
        .ctx
        .on(
            "agent/pre-step",
            Arc::new(|_, args| {
                Box::pin(async move {
                    let _payload = downcast_arc::<AgentPreStepPayload>(&args[0])?;
                    let next = downcast_arc::<NextFn>(&args[1])?;
                    let decision_value = next.call().await;
                    let decision = downcast_arc::<PreStepDecision>(&decision_value)?
                        .as_ref()
                        .clone();
                    let PreStepDecision::Enter {
                        mut messages,
                        starts_request_series,
                    } = decision
                    else {
                        return None;
                    };
                    let injected = dsh_llm::create_user_message(
                        vec![dsh_llm::ContentBlock::Text {
                            text: "INJECTED BEFORE THE USER PROMPT".into(),
                        }],
                        dsh_llm::MessageSource::Plugin {
                            plugin: "test-injection".into(),
                            form: None,
                            sections: None,
                            summary: None,
                            compaction_id: None,
                            source_command_id: None,
                        },
                    );
                    messages.insert(0, injected);
                    Some(arc(PreStepDecision::Enter {
                        messages,
                        starts_request_series,
                    }))
                })
            }),
            cordis::EventOptions::default().prepend(true),
        )
        .await;
    harness.agent.followup(message("THE USER PROMPT"));
    tokio::time::timeout(Duration::from_secs(3), harness.agent.when_idle())
        .await
        .unwrap();
    let calls = calls.lock();
    assert_eq!(calls.len(), 1);
    let texts: Vec<_> = calls[0]
        .messages
        .iter()
        .filter_map(|message| match message.content.first() {
            Some(ContentBlock::Text { text }) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    let injected = texts
        .iter()
        .position(|text| *text == "INJECTED BEFORE THE USER PROMPT")
        .expect("injected message reached the request");
    let prompt = texts
        .iter()
        .position(|text| *text == "THE USER PROMPT")
        .expect("user prompt reached the request");
    assert!(
        injected < prompt,
        "pre-step listeners can place context before the user prompt: {texts:?}"
    );
}
