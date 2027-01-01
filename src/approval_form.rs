use std::time::Duration;

use rmcp::{
    model::{ElicitRequestParams, ElicitationAction, ElicitationSchema, ProtocolVersion},
    service::{RequestContext, RoleServer, ServiceError},
};
use serde::Serialize;
use serde_json::Value;

pub(crate) const FORM_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Serialize)]
pub(crate) struct FormHost {
    protocol_version: &'static str,
    capability_source: &'static str,
    elicitation: &'static str,
    pub supports_native_form: bool,
}

pub(crate) fn form_host(context: &RequestContext<RoleServer>) -> FormHost {
    let handshake = context.peer.peer_info();
    let request_version = context.protocol_version();
    let version = handshake
        .as_ref()
        .map(|info| info.protocol_version.clone())
        .or_else(|| request_version.clone());
    let per_request = handshake.is_none();
    let capabilities = if per_request {
        context.client_capabilities()
    } else {
        handshake.as_ref().map(|info| info.capabilities.clone())
    };
    let elicitation = capabilities.and_then(|capabilities| capabilities.elicitation);
    let shape = match &elicitation {
        None => "absent",
        Some(caps) => match (caps.form.is_some(), caps.url.is_some()) {
            (false, false) => "legacy_empty",
            (true, false) => "form",
            (false, true) => "url_only",
            (true, true) => "form_and_url",
        },
    };
    let legacy_form_version = version.as_ref().is_some_and(|version| {
        version == &ProtocolVersion::V_2025_06_18 || version == &ProtocolVersion::V_2025_11_25
    });
    // Only the negotiated legacy initialize handshake can authorize an outbound
    // form. Request metadata cannot manufacture a missing handshake capability.
    let supports_native_form = legacy_form_version
        && !per_request
        && request_version == version
        && elicitation.is_some_and(|caps| caps.supports_form());
    FormHost {
        protocol_version: ProtocolVersion::KNOWN_VERSIONS
            .iter()
            .find(|known| Some(*known) == version.as_ref())
            .map_or("unknown", ProtocolVersion::as_str),
        capability_source: if per_request {
            "request_metadata"
        } else {
            "initialize"
        },
        elicitation: shape,
        supports_native_form,
    }
}

pub(crate) async fn ask_form(
    context: &RequestContext<RoleServer>,
    message: String,
    requested_schema: ElicitationSchema,
) -> Result<Option<Value>, &'static str> {
    let request = ElicitRequestParams::FormElicitationParams {
        meta: None,
        message,
        requested_schema,
    };
    let response = tokio::select! {
        biased;
        _ = context.ct.cancelled() => return Err("The approval request was cancelled."),
        result = context.peer.create_elicitation_with_timeout(request, Some(FORM_TIMEOUT)) => result,
    };
    let response = match response {
        Ok(response) => response,
        Err(ServiceError::Timeout { .. }) => return Err("The approval form timed out."),
        Err(_) => return Err("The approval form could not be completed on this MCP connection."),
    };
    match response.action {
        ElicitationAction::Decline => Err("The user declined read access."),
        ElicitationAction::Cancel => Err("The approval request was cancelled."),
        ElicitationAction::Accept => Ok(response.content),
        _ => Err("The host returned an unsupported approval action."),
    }
}
