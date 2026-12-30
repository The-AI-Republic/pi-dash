//! The one actor model every frontend resolves its request into.
//!
//! Every operation receives the whole [`Actor`]. `surface` is for audit
//! fields and logs only: authorization takes no surface argument, so a rule
//! cannot depend on the frontend. There is no human-versus-agent
//! distinction: both people and agents act as the user whose credential the
//! request carries.

use uuid::Uuid;

use crate::domain::ctx::{WriteActor, WriteCtx};

/// The authenticated user behind one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Actor {
    pub user_id: Uuid,
    /// The stored time zone name, loaded but not parsed (parsing happens
    /// after the gate).
    pub timezone: Option<String>,
    pub credential: Credential,
    /// Which frontend built this actor. Audit only; no rule reads it.
    pub surface: Surface,
    /// The agent run acting through this request, when one is named or
    /// inferred. Request context, not identity.
    pub run: Option<RunContext>,
}

/// How the actor authenticated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Credential {
    Session,
    ApiToken,
    MachineToken,
    SessionJwt,
    System,
}

/// Which frontend built the actor. Audit only; no rule reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    Web,
    V1,
    Mcp,
    Space,
    Assistant,
    Job,
}

/// The agent run acting through this request. `explicit` is true when the
/// caller named the run (the `X-Pi-Dash-Run-Id` header); false when it was
/// inferred.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunContext {
    pub run_id: Uuid,
    pub explicit: bool,
}

impl From<&Actor> for WriteCtx {
    fn from(actor: &Actor) -> Self {
        Self::new(WriteActor {
            user_id: actor.user_id,
            timezone: actor.timezone.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn actor() -> Actor {
        Actor {
            user_id: Uuid::from_u128(7),
            timezone: Some("Europe/Paris".to_owned()),
            credential: Credential::Session,
            surface: Surface::Web,
            run: None,
        }
    }

    #[test]
    fn write_ctx_from_actor_carries_user_and_timezone() {
        let actor = actor();
        let ctx = WriteCtx::from(&actor);
        assert_eq!(ctx.actor.user_id, Uuid::from_u128(7));
        assert_eq!(ctx.actor.timezone.as_deref(), Some("Europe/Paris"));
        assert!(ctx.origin.is_none());
        assert!(ctx.scope.workspace_id.is_none());
        assert!(ctx.scope.project_id.is_none());
    }

    #[test]
    fn write_ctx_from_actor_keeps_none_timezone() {
        let actor = Actor {
            timezone: None,
            ..actor()
        };
        let ctx = WriteCtx::from(&actor);
        assert_eq!(ctx.actor.timezone, None);
    }

    #[test]
    fn run_context_records_explicitness() {
        let run = RunContext {
            run_id: Uuid::from_u128(42),
            explicit: true,
        };
        let actor = Actor {
            run: Some(run),
            surface: Surface::V1,
            credential: Credential::MachineToken,
            ..actor()
        };
        assert_eq!(actor.run, Some(run));
        assert_eq!(actor.surface, Surface::V1);
        assert_eq!(actor.credential, Credential::MachineToken);
    }
}
