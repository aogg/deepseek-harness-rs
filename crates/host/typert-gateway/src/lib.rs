//! Typert Remote Host gateway. Rust port of the dispatch half of
//! `packages/api/gateway` (`dispatchRpc`/`invoke` in `src/index.ts` of
//! dsh-v0.2.3-alpha.4) plus the `packages/typert/registry` endpoint
//! registry semantics, reduced to what the Rust Host can serve today:
//!
//! - **Registry**: `endpoint → (descriptor, handler)`, registration-order
//!   stable, concurrently readable, atomically withdrawable. The official
//!   per-Peer scope bindings have no carrier yet, so every registration is
//!   host-global (owner face only).
//! - **Unary dispatch**: descriptor lookup → mode guard → named-args
//!   validation → handler call under a deadline and a cancellation signal,
//!   folding every failure into the shared Remote vocabulary
//!   ([`dsh_typert_protocol::remote`]).
//! - **Legacy bridge**: the pre-existing 103-method table
//!   (`crates/host/apiproxy/src/api/rpc_map.rs`) registers into the same
//!   registry through [`bridge::bridge_legacy_methods`], so a 0.2.x-grammar
//!   client (`<namespace>/<method>`) and the legacy dotted paths resolve to
//!   the identical implementation. Old routes are untouched — the HTTP
//!   carrier resolves the legacy table first and only falls through here.
//!
//! # Carrier note (deliberate subset)
//!
//! The official unary carrier rides the connection RPC intercept, and
//! streams ride the `/api/remote.mux` WebSocket mux
//! (`REMOTE_STREAM_MUX_PATH`, `packages/api/gateway/src/stream-protocol.ts:8`).
//! The Rust HTTP carrier (apiproxy `fetch/handler.rs`) already owns the
//! unary envelope, so unary Remote dispatch is wired as its fallback route
//! instead of a second server; the WebSocket mux needs
//! `crates/host/webserver` upgrade support, which stays out of this round —
//! stream descriptors are admitted into the registry but rejected on the
//! unary carrier with `gateway/signature-invalid`, byte-identical to the
//! official Gateway's refusal text.
//!
//! # Example service
//!
//! [`introspection::install_registry_introspection`] mounts
//! `remoteRegistry/list` + `remoteRegistry/describe`, the smallest live
//! demonstration of a native Remote service; `session/list` demonstrates the
//! legacy bridge (both are exercised in the tests).

pub mod bridge;
pub mod introspection;
pub mod registry;

pub use dsh_typert_protocol::remote::{RemoteError, RemoteOutcome};
pub use registry::{
    LegacyFailure, LegacyInvoker, RemoteCallSignal, RemoteHandler, RemoteMethodRegistration,
    RemoteServiceRegistry, RemoteStream, RemoteStreamHandler,
};
