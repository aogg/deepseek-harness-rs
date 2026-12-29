//! Durable admission state for the dynamic runtime-context snapshot.
use cordis::{Context, EventOptions, downcast_arc};
use dsh_llm::ContextSnapshotSection;
use dsh_session::{Session, SessionEvent};
use parking_lot::Mutex;
use std::sync::Arc;

#[path = "runtime_context_state.rs"]
mod state;
use state::{ProjectionState, Retained, owned_message, project_snapshot};

/// Tracks the last retained runtime-context snapshot without owning its commit.
pub struct RuntimeContextProjection {
    retained: Arc<Mutex<ProjectionState>>,
}
impl RuntimeContextProjection {
    pub fn new(ctx: &Context, session: &Session) -> Self {
        let projection = Self::restore(session).expect("runtime context restoration");
        projection.attach(ctx, session);
        projection
    }
    pub(crate) fn restore(session: &Session) -> Result<Self, String> {
        let surface = session.surface()?.nodes;
        let visible: std::collections::HashSet<u64> = surface.iter().copied().collect();
        let mut events: Vec<SessionEvent> = Vec::new();
        session.visit_events(0, None, |event| {
            events.push(event.clone());
            Ok(true)
        })?;
        let mut retained = Retained::Never;
        for event in events.into_iter().rev() {
            if event.type_ != "user/message" {
                continue;
            }
            let Some(sections) = owned_message(&event) else {
                continue;
            };
            if matches!(retained, Retained::Never) {
                retained = Retained::None;
            }
            if visible.contains(&event.seq.get()) {
                retained = Retained::Snapshot {
                    seq: event.seq.get(),
                    sections,
                };
                break;
            }
        }
        Ok(Self {
            retained: Arc::new(Mutex::new(ProjectionState::new(retained))),
        })
    }
    pub(crate) fn attach(&self, ctx: &Context, session: &Session) {
        let identity = session.identity();
        let retained = self.retained.clone();
        let listener: Arc<cordis::Listener> = Arc::new(move |_, args| {
            let subject = downcast_arc::<Session>(&args[0]);
            let event = downcast_arc::<SessionEvent>(&args[1]);
            let retained = retained.clone();
            Box::pin(async move {
                let (Some(subject), Some(event)) = (subject, event) else {
                    return None;
                };
                if subject.identity() != identity {
                    return None;
                }
                let mut projection = retained.lock();
                if let Some(sections) = owned_message(&event) {
                    projection.observe(event.seq.get(), sections);
                } else {
                    projection.replace(&event);
                }
                None
            })
        });
        let context = ctx.clone();
        std::thread::spawn(move || {
            futures::executor::block_on(context.on(
                "session/event",
                listener,
                EventOptions::default().global(true),
            ))
        })
        .join()
        .expect("session/event listener registration");
    }
    /// Emit an uncommitted reminder only when the retained value differs.
    /// The first snapshot omits supersession; later snapshots also override
    /// facts retained in compaction summaries. Proposals never advance state.
    pub fn project(&self, sections: &[ContextSnapshotSection]) -> Option<dsh_llm::UserMessage> {
        let mut state = self.retained.lock();
        project_snapshot(state.retained_mut(), sections)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsh_llm::{ContentBlock, MessageSource, create_user_message};
    use dsh_session::{SurfaceIntent, SurfaceOp};

    const INITIAL: &str = "<system-reminder>\nThe following information describes your current session:\n\nretained\n</system-reminder>";
    const UPDATED: &str = "<system-reminder>\nThe following information describes your current session. It replaces earlier versions of this context, including any retained in conversation summaries.\n\nnext\n</system-reminder>";
    const CLEARED: &str = "<system-reminder>\nCurrent runtime context: none. Earlier runtime-context snapshots no longer apply.\n</system-reminder>";

    fn sections(text: &str) -> Vec<ContextSnapshotSection> {
        vec![ContextSnapshotSection {
            name: "sandbox:policy".into(),
            text: text.into(),
        }]
    }
    fn text_of(message: &dsh_llm::UserMessage) -> &str {
        message.content[0].as_text().unwrap()
    }
    fn append(session: &Session, message: &dsh_llm::UserMessage) -> u64 {
        session
            .append(
                "user/message",
                serde_json::to_value(message).unwrap(),
                Some(SurfaceIntent {
                    surface_op: SurfaceOp::Append,
                    source_event_seqs: None,
                }),
            )
            .unwrap()
            .seq
            .get()
    }
    fn archive(session: &Session) -> Session {
        let mut builder =
            dsh_session::event_archive::EventArchiveBuilder::new(&std::env::temp_dir()).unwrap();
        session
            .visit_events(0, None, |event| {
                builder.push(event)?;
                Ok(true)
            })
            .unwrap();
        Session::from_event_archive(
            session.id().clone(),
            builder.finish().unwrap(),
            session.header(),
            session.inherited_event_count(),
            vec![],
        )
        .unwrap()
    }
    async fn harness() -> (Context, Session) {
        let ctx = Context::root();
        let store = dsh_session::SessionStore::install(&ctx);
        let session = store.create(&ctx, None, None).await.unwrap();
        (ctx, session)
    }

    #[tokio::test]
    async fn omits_supersession_until_a_snapshot_commits_and_deduplicates() {
        let (ctx, session) = harness().await;
        let projection = RuntimeContextProjection::new(&ctx, &session);
        assert!(projection.project(&[]).is_none());
        let first = projection.project(&sections("retained")).unwrap();
        assert_eq!(text_of(&first), INITIAL);
        let first_again = projection.project(&sections("retained")).unwrap();
        assert_eq!(text_of(&first_again), INITIAL);
        append(&session, &first);
        assert!(projection.project(&sections("retained")).is_none());

        let next = projection.project(&sections("next")).unwrap();
        assert_eq!(text_of(&next), UPDATED);
        append(&session, &next);
        assert!(projection.project(&sections("next")).is_none());
        assert!(
            RuntimeContextProjection::restore(&archive(&session))
                .unwrap()
                .project(&sections("next"))
                .is_none()
        );

        let cleared = projection.project(&[]).unwrap();
        assert_eq!(text_of(&cleared), CLEARED);
        append(&session, &cleared);
        assert!(projection.project(&[]).is_none());
        assert_eq!(text_of(&projection.project(&sections("next")).unwrap()), UPDATED);
        let source = serde_json::to_value(&cleared.source).unwrap();
        assert_eq!(source["kind"], "runtime-context");
        assert_eq!(source["form"], "snapshot");
        assert_eq!(source["sections"], serde_json::json!([]));
    }

    #[tokio::test]
    async fn restores_the_latest_visible_snapshot_and_ignores_other_sessions() {
        let (ctx, session) = harness().await;
        let projection = RuntimeContextProjection::new(&ctx, &session);
        let retained = projection.project(&sections("retained")).unwrap();
        let seq = append(&session, &retained);
        let other = RuntimeContextProjection::new(&ctx, &session);
        let _ = other;
        assert!(projection.project(&sections("retained")).is_none());
        let restored = RuntimeContextProjection::restore(&archive(&session)).unwrap();
        assert!(restored.project(&sections("retained")).is_none());
        assert_eq!(text_of(&restored.project(&sections("next")).unwrap()), UPDATED);
        let live = RuntimeContextProjection::new(&ctx, &session);
        assert!(live.project(&sections("retained")).is_none());
        let _ = seq;
    }

    #[tokio::test]
    async fn replacement_invalidates_retained_snapshot_and_next_uses_superseding_intro() {
        let (ctx, session) = harness().await;
        let projection = RuntimeContextProjection::new(&ctx, &session);
        let first = projection.project(&sections("retained")).unwrap();
        let baseline = append(&session, &first);
        let checkpoint = create_user_message(
            vec![ContentBlock::Text {
                text: "Summary: previous policy retained.".into(),
            }],
            MessageSource::User {
                rpc_id: None,
                client_time_zone: None,
            },
        );
        session
            .append(
                "user/message",
                serde_json::to_value(checkpoint).unwrap(),
                Some(SurfaceIntent {
                    surface_op: SurfaceOp::Replace {
                        start: baseline,
                        end: baseline,
                    },
                    source_event_seqs: Some(vec![baseline]),
                }),
            )
            .unwrap();
        for state in [
            &projection,
            &RuntimeContextProjection::restore(&archive(&session)).unwrap(),
        ] {
            assert_eq!(text_of(&state.project(&sections("retained")).unwrap()), UPDATED.replace(
                "\n\nnext\n",
                "\n\nretained\n"
            ));
            assert_eq!(text_of(&state.project(&sections("next")).unwrap()), UPDATED);
        }
    }

    #[tokio::test]
    async fn keeps_the_first_reminder_introductory_after_unrelated_compaction() {
        let (ctx, session) = harness().await;
        let original = create_user_message(
            vec![ContentBlock::Text {
                text: "user task".into(),
            }],
            MessageSource::User {
                rpc_id: None,
                client_time_zone: None,
            },
        );
        let original_seq = append(&session, &original);
        let summary = create_user_message(
            vec![ContentBlock::Text {
                text: "task summary".into(),
            }],
            MessageSource::Producer(dsh_llm::ProducerMessageSource {
                kind: "test-compaction".into(),
                fields: Default::default(),
            }),
        );
        session
            .append(
                "user/message",
                serde_json::to_value(summary).unwrap(),
                Some(SurfaceIntent {
                    surface_op: SurfaceOp::Replace {
                        start: original_seq,
                        end: original_seq,
                    },
                    source_event_seqs: Some(vec![original_seq]),
                }),
            )
            .unwrap();
        let projection = RuntimeContextProjection::new(&ctx, &session);
        assert_eq!(text_of(&projection.project(&sections("retained")).unwrap()), INITIAL);
    }

    #[tokio::test]
    async fn escapes_closing_tags_only_in_the_framed_text() {
        for (tag, escaped) in [
            ("</system-reminder>", "<\\/system-reminder>"),
            ("</SYSTEM-REMINDER>", "<\\/SYSTEM-REMINDER>"),
            ("</system-reminder >", "<\\/system-reminder >"),
        ] {
            let (ctx, session) = harness().await;
            let projection = RuntimeContextProjection::new(&ctx, &session);
            let contributions = sections(&format!("Directory: /repo/{tag}/{{{{literal}}}}"));
            let message = projection.project(&contributions).unwrap();
            assert_eq!(
                text_of(&message),
                format!(
                    "<system-reminder>\nThe following information describes your current session:\n\nDirectory: /repo/{escaped}/{{{{literal}}}}\n</system-reminder>"
                )
            );
            let source = serde_json::to_value(&message.source).unwrap();
            assert_eq!(source["sections"], serde_json::to_value(&contributions).unwrap());
            append(&session, &message);
            assert!(projection.project(&contributions).is_none());
        }
    }
}
