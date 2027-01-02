//! Live assistant turn runtime (stage 8).
//!
//! The provider-backed half of `assistant.run_turn`: the pieces the
//! `TurnSeam` boundary (`opendash_jobs::assistant::run_turn`) left to the
//! handler layer. The drive (`drive_turn`), the streaming sink, the SQL
//! shapes, and the error classifier live in the jobs crate; everything
//! here is the live wiring behind the seam:
//!
//! * `opendash_jobs::cloud_agent::history` — the `model_messages` codec:
//!   pydantic-ai 1.107 `ModelMessage` JSON <-> the loop's message model,
//!   plus the retry-feedback renderer for replayed validation errors.
//! * [`mcp_client`] — the MCP tool-server client (PIDASHCONV-1112):
//!   JSON-RPC `initialize` / `tools/list` / `tools/call` over Streamable
//!   HTTP with the legacy SSE fallback, the fail-open `ResilientToolset`
//!   policy, tool-name prefixing, and per-call timeouts.
//! * The chat engine (`opendash_jobs::cloud_agent`: provider streaming,
//!   the agent loop) lives in the jobs crate since P2; the live seam
//!   (863), local tools (1113) and the MCP client land behind the same
//!   `turn` root; each cites its Python source at the top.
//!
//! Reuse rule: foundation pieces that are `pub` and constructible from
//! this crate are reused (`Lane`, `ToolCall`, usage, `KeyResolver`,
//! the services decision surfaces). The D-11 history/request-builder
//! types are not (their struct-variant fields are crate-private), so
//! the turn message model lives here, pinned against the same
//! pydantic-ai sources and the
//! `fixtures/assistant/turn-runtime/` captures.
//!
//! Live seam (PIDASHCONV-863): [`live::LiveTurnSeam`] implements the
//! assistant turn seam and is composed by the binary in
//! `bin/opendash-api/src/inventory.rs`; the agent loop serves
//! `assistant.run_turn` end to end.
//!
//! Local tools layer (PIDASHCONV-1113): the 18 local tool schemas +
//! executors (`assistant/tools/*.py` port). Each layer merges as its own
//! tested module and is exercised by its unit tests plus the assistant
//! contract suite.

pub mod instructions;
pub mod live;
pub mod mcp_client;
#[cfg(test)]
mod mcp_parity;
#[cfg(test)]
mod mcp_stub;
pub mod tool_args;
pub mod tool_schemas;
pub mod tools_local;
pub mod tools_local_store;
