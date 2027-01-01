use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use rmcp::{
    model::ElicitationSchema,
    service::{RequestContext, RoleServer},
};
use serde_json::Value;
use tokio::time::Instant;
use uuid::Uuid;

use super::GRANT_DENIED;
use crate::approval_form::{FORM_TIMEOUT, ask_form};

const MAX_MINUTES: u64 = 15;
const DEFAULT_MINUTES: u64 = 5;
const UNAVAILABLE: &str = "The approval session is unavailable.";
const ATTEMPT_USED: &str = "This server process has already attempted its fixture read.";

pub(super) struct FixtureGrant {
    pub owner_id: Option<i64>,
    pub message_id: i32,
    expires_at: Instant,
}

#[derive(Default)]
struct State {
    pending: Option<Arc<()>>,
    grant: Option<Arc<FixtureGrant>>,
    attempted: bool,
}

impl State {
    fn active_grant(&self) -> Option<&Arc<FixtureGrant>> {
        self.grant
            .as_ref()
            .filter(|grant| Instant::now() < grant.expires_at)
    }
}

#[derive(Default)]
pub(super) struct FixtureApprovals(Mutex<State>);

impl FixtureApprovals {
    pub fn current(&self) -> Option<Arc<FixtureGrant>> {
        self.0.lock().ok()?.active_grant().cloned()
    }

    pub fn is_current(&self, grant: &Arc<FixtureGrant>) -> bool {
        self.current()
            .is_some_and(|active| Arc::ptr_eq(&active, grant))
    }

    pub fn permit_read(&self, grant: &Arc<FixtureGrant>) -> Result<(), &'static str> {
        let mut state = self.0.lock().map_err(|_| UNAVAILABLE)?;
        if !state
            .active_grant()
            .is_some_and(|active| Arc::ptr_eq(active, grant))
        {
            return Err(GRANT_DENIED);
        }
        if state.attempted {
            return Err(ATTEMPT_USED);
        }
        state.attempted = true;
        Ok(())
    }

    pub fn permission(&self, owner_id: i64) -> &'static str {
        let Ok(state) = self.0.lock() else {
            return "no_grant";
        };
        if !state
            .active_grant()
            .is_some_and(|grant| grant.owner_id == Some(owner_id))
        {
            "no_grant"
        } else if state.attempted {
            "attempt_used"
        } else {
            "fixture_only"
        }
    }

    pub fn revoke(&self) -> Result<bool, &'static str> {
        let mut state = self.0.lock().map_err(|_| UNAVAILABLE)?;
        let pending = state.pending.take().is_some();
        let active = state.grant.take().is_some();
        Ok(pending || active)
    }

    pub async fn request(
        &self,
        context: &RequestContext<RoleServer>,
        owner_id: Option<i64>,
        message_id: i32,
        message: String,
    ) -> Result<u64, &'static str> {
        let pending = self.begin()?;
        // A reply copied to a fresh form cannot supply its required field.
        let confirm = format!("confirm_fixture_{}", Uuid::new_v4().simple());
        let schema = ElicitationSchema::builder()
            .required_bool_with(confirm.as_str(), |field| {
                field.title("I confirm this exact fixture and approve one read")
            })
            .optional_integer_with("duration_minutes", |field| {
                field
                    .range(1, MAX_MINUTES as i64)
                    .title("Duration in minutes (optional)")
                    .description("If omitted, access lasts five minutes.")
            })
            .build()
            .map_err(|_| "Could not build the fixture approval form.")?;
        let response = ask_form(context, message, schema)
            .await?
            .ok_or("The approval form was incomplete.")?;
        let minutes = confirmed_duration(&response, &confirm)?;
        pending.accept(context, owner_id, message_id, minutes)?;
        Ok(minutes)
    }

    fn begin(&self) -> Result<Pending<'_>, &'static str> {
        let mut state = self.0.lock().map_err(|_| UNAVAILABLE)?;
        if state.attempted {
            return Err(ATTEMPT_USED);
        }
        if state.pending.is_some() || state.active_grant().is_some() {
            return Err(
                "Resolve or revoke the current fixture approval before requesting another.",
            );
        }
        let token = Arc::new(());
        state.pending = Some(Arc::clone(&token));
        Ok(Pending {
            approvals: self,
            token,
            deadline: Instant::now() + FORM_TIMEOUT,
        })
    }
}

fn confirmed_duration(response: &Value, confirm: &str) -> Result<u64, &'static str> {
    let fields = response
        .as_object()
        .ok_or("The approval form was incomplete.")?;
    if fields.get(confirm).and_then(Value::as_bool) != Some(true)
        || fields
            .keys()
            .any(|key| key != confirm && key != "duration_minutes")
    {
        return Err("The form did not affirm this exact fixture.");
    }
    match fields.get("duration_minutes") {
        None => Ok(DEFAULT_MINUTES),
        Some(value) => value
            .as_u64()
            .filter(|minutes| (1..=MAX_MINUTES).contains(minutes))
            .ok_or("The approval duration must be from 1 to 15 minutes."),
    }
}

struct Pending<'a> {
    approvals: &'a FixtureApprovals,
    token: Arc<()>,
    deadline: Instant,
}

impl Pending<'_> {
    fn is_current(&self, state: &State) -> bool {
        state
            .pending
            .as_ref()
            .is_some_and(|token| Arc::ptr_eq(token, &self.token))
    }

    fn accept(
        self,
        context: &RequestContext<RoleServer>,
        owner_id: Option<i64>,
        message_id: i32,
        minutes: u64,
    ) -> Result<(), &'static str> {
        let mut state = self.approvals.0.lock().map_err(|_| UNAVAILABLE)?;
        let now = Instant::now();
        if !self.is_current(&state) || context.ct.is_cancelled() || now >= self.deadline {
            return Err("The fixture approval request is no longer active.");
        }
        state.pending = None;
        state.grant = Some(Arc::new(FixtureGrant {
            owner_id,
            message_id,
            expires_at: now + Duration::from_secs(minutes * 60),
        }));
        Ok(())
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.approvals.0.lock()
            && self.is_current(&state)
        {
            state.pending = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(approvals: &FixtureApprovals) -> Arc<FixtureGrant> {
        let grant = Arc::new(FixtureGrant {
            owner_id: Some(19),
            message_id: 42,
            expires_at: Instant::now() + Duration::from_secs(60),
        });
        approvals.0.lock().unwrap().grant = Some(Arc::clone(&grant));
        grant
    }

    #[tokio::test(start_paused = true)]
    async fn fixture_grant_expires_and_cannot_authorize_twice_after_revocation() {
        let approvals = FixtureApprovals::default();
        let expired = grant(&approvals);
        tokio::time::advance(Duration::from_secs(60)).await;
        assert_eq!(approvals.permit_read(&expired), Err(GRANT_DENIED));
        let active = grant(&approvals);
        assert_eq!(approvals.permission(18), "no_grant");
        assert_eq!(approvals.permit_read(&expired), Err(GRANT_DENIED));
        assert_eq!(approvals.permit_read(&active), Ok(()));
        assert_eq!(approvals.permit_read(&active), Err(ATTEMPT_USED));
        assert_eq!(approvals.revoke(), Ok(true));
        assert!(!approvals.is_current(&active));
        assert!(matches!(approvals.begin(), Err(ATTEMPT_USED)));
    }
}
