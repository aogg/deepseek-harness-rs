//! Durable admission state for the dynamic runtime-context snapshot.
use dsh_llm::{
    ContentBlock, ContextForm, ContextSnapshotSection, MessageSource, ProducerMessageSource,
    UserMessage, create_user_message,
};
use dsh_session::{SessionEvent, is_replacement_surface_event};
use serde_json::{Map, Value};

pub(super) const SOURCE: &str = "runtime-context";
const CLEARED: &str =
    "<system-reminder>\nCurrent runtime context: none. Earlier runtime-context snapshots no longer apply.\n</system-reminder>";

/// Durable state of the last visible runtime-context snapshot.
pub(super) enum Retained {
    /// No snapshot has ever existed.
    Never,
    /// A snapshot existed but none is retained (superseded by a replacement).
    None,
    /// The newest model-visible snapshot and its recorded contributions.
    Snapshot {
        seq: u64,
        sections: Option<Vec<ContextSnapshotSection>>,
    },
}

impl Default for Retained {
    fn default() -> Self {
        Self::Never
    }
}

pub(super) struct ProjectionState {
    retained: Retained,
}

impl ProjectionState {
    pub fn new(retained: Retained) -> Self {
        Self { retained }
    }
    pub fn retained_mut(&mut self) -> &mut Retained {
        &mut self.retained
    }

    /// Record one owned context message as the latest snapshot.
    pub fn observe(&mut self, seq: u64, sections: Option<Vec<ContextSnapshotSection>>) {
        self.retained = Retained::Snapshot { seq, sections };
    }

    /// A replacement event (including compaction) that cites the retained
    /// snapshot removes it from the surface.
    pub fn replace(&mut self, event: &SessionEvent) {
        let Retained::Snapshot { seq, .. } = &self.retained else {
            return;
        };
        let seq = *seq;
        if is_replacement_surface_event(event)
            && event
                .source_event_seqs
                .as_ref()
                .is_some_and(|seqs| seqs.contains(&seq))
        {
            self.retained = Retained::None;
        }
    }
}

/// Whether an event is an owned runtime-context user message, and its
/// recorded snapshot contributions (if the message carried the structured form).
pub(super) fn owned_message(event: &SessionEvent) -> Option<Option<Vec<ContextSnapshotSection>>> {
    if event.type_ != "user/message" {
        return None;
    }
    let message: UserMessage = serde_json::from_value(event.data.clone()).ok()?;
    if message.source.kind() != SOURCE {
        return None;
    }
    let sections = message_sections(&message);
    Some(sections)
}

/// Contributions recorded on a runtime-context snapshot message; older
/// messages may omit the structured form and yield `None`.
pub(super) fn message_sections(message: &UserMessage) -> Option<Vec<ContextSnapshotSection>> {
    match &message.source {
        MessageSource::Producer(source) if source.kind == SOURCE => {
            let form = source.fields.get("form").and_then(Value::as_str);
            if form != Some("snapshot") {
                return None;
            }
            serde_json::from_value::<Vec<ContextSnapshotSection>>(
                source.fields.get("sections")?.clone(),
            )
            .ok()
        }
        MessageSource::Plugin {
            plugin,
            form: Some(ContextForm::Snapshot),
            sections: Some(sections),
            ..
        } if plugin == "@deepseek-ai/dsh-system-prompt" => Some(sections.clone()),
        _ => None,
    }
}

/// Escape closing system-reminder tags in section text so a contribution
/// cannot close the frame; the literal contributions stay unchanged.
fn escape_closing_tags(text: &str) -> String {
    const NEEDLE: &str = "</system-reminder";
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut last = 0usize;
    let mut index = 0usize;
    while index + NEEDLE.len() <= bytes.len() {
        let matched = bytes[index..index + NEEDLE.len()]
            .iter()
            .zip(NEEDLE.as_bytes())
            .all(|(byte, needle)| byte.to_ascii_lowercase() == *needle);
        if !matched {
            index += 1;
            continue;
        }
        let mut end = index + NEEDLE.len();
        while end < bytes.len() && bytes[end].is_ascii_whitespace() {
            end += 1;
        }
        if end < bytes.len() && bytes[end] == b'>' {
            end += 1;
            out.push_str(&text[last..index]);
            out.push('<');
            out.push('\\');
            out.push_str(&text[index + 1..end]);
            last = end;
            index = end;
        } else {
            index += 1;
        }
    }
    out.push_str(&text[last..]);
    out
}

/// Emit a snapshot only when the retained value differs. The first snapshot
/// omits supersession; later snapshots also override facts retained in
/// compaction summaries. Proposals never advance committed state.
pub(super) fn project_snapshot(
    retained: &mut Retained,
    sections: &[ContextSnapshotSection],
) -> Option<UserMessage> {
    let first = matches!(retained, Retained::Never);
    if first && sections.is_empty() {
        return None;
    }
    if let Retained::Snapshot {
        sections: Some(previous),
        ..
    } = retained
    {
        if previous == sections {
            return None;
        }
    }
    let intro = if first {
        "The following information describes your current session:"
    } else {
        "The following information describes your current session. It replaces earlier versions of this context, including any retained in conversation summaries."
    };
    let body = escape_closing_tags(
        &sections
            .iter()
            .map(|section| section.text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n"),
    );
    let snapshot = if sections.is_empty() {
        CLEARED.to_string()
    } else {
        format!("<system-reminder>\n{intro}\n\n{body}\n</system-reminder>")
    };
    let mut fields = Map::new();
    fields.insert("form".into(), Value::String("snapshot".into()));
    fields.insert(
        "sections".into(),
        serde_json::to_value(sections).expect("context sections"),
    );
    Some(create_user_message(
        vec![ContentBlock::Text { text: snapshot }],
        MessageSource::Producer(ProducerMessageSource {
            kind: SOURCE.into(),
            fields,
        }),
    ))
}
