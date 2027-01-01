mod approval;
mod credentials;
pub mod setup;

use std::{sync::Arc, time::Duration};

use grammers_client::{Client, InvocationError, client::ClientConfiguration};
use grammers_mtsender::{ConnectionParams, NoRetries, SenderPool};
use grammers_session::{SessionData, storages::MemorySession};
use grammers_tl_types as tl;
use rmcp::{
    ServerHandler,
    handler::server::wrapper::Parameters,
    model::CallToolResult,
    schemars,
    service::{RequestContext, RoleServer},
    tool, tool_handler, tool_router,
};
use serde_json::json;
use tokio::{task::JoinHandle, time::timeout};
use unicode_normalization::UnicodeNormalization;

use self::{approval::FixtureApprovals, credentials::StoredSession};
use crate::{
    approval_form::form_host,
    mcp::{CHAT_DENIED, ChatArgs, MessageArgs, structured, tool_error},
};

const CHAT_ID: &str = "saved-fixture";
const FIXTURE_TEXT: &str = "Unofficial Telegram MCP Saved Messages test fixture";
const GRANT_DENIED: &str = "Saved Messages fixture consent is missing, expired, or out of scope.";
const STATUS_TIMEOUT: Duration = Duration::from_secs(8);
const SELF_CHAT_ID: &str = "saved-messages";
const LIVE_CHAT_SCOPE: &str = "saved_messages_self_only";
const LIVE_SCOPE_DENIED: &str = "Live chat scope is not approved. Only Saved Messages metadata is supported. The full Telegram account directory is unavailable.";
const LIVE_SCOPE_OFFLINE: &str = "Live Saved Messages metadata is unavailable in offline mode. The full Telegram account directory is unavailable.";
const SELF_NOT_VERIFIED: &str =
    "Telegram did not verify the saved session's self peer. No live chat metadata is available.";

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListChatsArgs {
    /// Omit this field. The supported self scope has no additional page.
    after: Option<String>,
    /// Optional result cap from 1 to 20. The self scope contains one chat.
    #[schemars(range(min = 1, max = 20))]
    limit: Option<usize>,
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct FindChatArgs {
    /// The exact supported ID `saved-messages` or the name `Saved Messages`.
    #[schemars(length(min = 1, max = 100))]
    query: String,
}

struct Connection {
    client: Client,
    runner: JoinHandle<()>,
}

impl Connection {
    fn from_stored(stored: &StoredSession) -> Self {
        let mut session = SessionData {
            home_dc: stored.home_dc.id,
            ..SessionData::default()
        };
        session
            .dc_options
            .insert(stored.home_dc.id, stored.home_dc.clone());
        Self::new(Arc::new(MemorySession::from(session)), stored.api_id)
    }

    fn new(session: Arc<MemorySession>, api_id: i32) -> Self {
        let pool = SenderPool::with_configuration(
            session,
            api_id,
            ConnectionParams {
                device_model: "Unofficial Telegram MCP".into(),
                app_version: env!("CARGO_PKG_VERSION").into(),
                retry_policy: Box::new(NoRetries),
                ..ConnectionParams::default()
            },
        );
        // The MCP server never consumes an update stream or requests an update difference.
        drop(pool.updates);
        Self {
            client: Client::with_configuration(
                pool.handle,
                ClientConfiguration {
                    auto_cache_peers: false,
                },
            ),
            runner: tokio::spawn(pool.runner.run()),
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.runner.abort();
    }
}

#[derive(Clone, Default)]
pub struct SavedMessageTools {
    fixture_approvals: Arc<FixtureApprovals>,
    offline: bool,
}

fn chat() -> serde_json::Value {
    json!({"id": CHAT_ID, "title": "Saved Messages test fixture"})
}

fn saved_messages_metadata(
    users: &[tl::enums::User],
    owner_id: i64,
) -> Result<serde_json::Value, &'static str> {
    match users {
        [tl::enums::User::User(user)]
            if user.is_self && !user.bot && !user.deleted && user.id == owner_id =>
        {
            Ok(json!({"id": SELF_CHAT_ID, "name": "Saved Messages", "type": "saved_messages"}))
        }
        _ => Err(SELF_NOT_VERIFIED),
    }
}

fn matches_self_query(query: &str) -> bool {
    if query.len() > 400 || query.chars().count() > 100 || query.chars().any(char::is_control) {
        return false;
    }
    let normalized: String = query.nfkc().flat_map(char::to_lowercase).collect();
    normalized == SELF_CHAT_ID || normalized.split_whitespace().eq(["saved", "messages"])
}

fn self_peer_request() -> tl::functions::users::GetUsers {
    tl::functions::users::GetUsers {
        id: vec![tl::enums::InputUser::UserSelf],
    }
}

fn status_result(
    session: &str,
    permission: &str,
    network: &str,
    authorization: &str,
) -> CallToolResult {
    structured(json!({
        "mode": "telegram",
        "read_only": true,
        "local_session": session,
        "read_permission": permission,
        "network_connection": network,
        "authorization": authorization,
    }))
}

#[tool_router]
impl SavedMessageTools {
    pub fn production(offline: bool) -> Self {
        Self {
            offline,
            ..Self::default()
        }
    }

    async fn verified_saved_messages(&self) -> Result<serde_json::Value, &'static str> {
        if self.offline {
            return Err(LIVE_SCOPE_OFFLINE);
        }
        let session = StoredSession::load().map_err(|_| {
            "A usable saved Telegram session is required for live Saved Messages metadata. The full account directory is unavailable."
        })?;
        let connection = Connection::from_stored(&session);
        let request = tl::functions::InvokeWithoutUpdates {
            query: self_peer_request(),
        };
        let Ok(Ok(users)) = timeout(STATUS_TIMEOUT, connection.client.invoke(&request)).await
        else {
            return Err(SELF_NOT_VERIFIED);
        };
        saved_messages_metadata(&users, session.owner_id)
    }

    async fn status_for_local_session(
        &self,
        local_session: Result<Option<StoredSession>, &'static str>,
    ) -> CallToolResult {
        let session = match local_session {
            Ok(Some(session)) => session,
            Ok(None) => return status_result("missing", "no_grant", "not_checked", "not_checked"),
            Err(_) => {
                return status_result("unavailable", "no_grant", "not_checked", "not_checked");
            }
        };
        let connection = Connection::from_stored(&session);
        // In grammers 0.12 this invokes only updates.getState and discards its state fields.
        let (network, authorization) =
            match timeout(STATUS_TIMEOUT, connection.client.is_authorized()).await {
                Ok(Ok(true)) => ("verified", "authorized"),
                Ok(Ok(false)) => ("verified", "unauthorized"),
                Ok(Err(InvocationError::Io(_) | InvocationError::Transport(_))) => {
                    ("transport_failure", "not_checked")
                }
                Ok(Err(_)) => ("probe_failed", "not_checked"),
                Err(_) => ("timeout", "not_checked"),
            };
        let permission = self.fixture_approvals.permission(session.owner_id);
        status_result("present", permission, network, authorization)
    }

    #[tool(
        description = "Report local session presence and fixture permission. If a saved Telegram session is available, check its authorization with one bounded read-only network request. Returns no account details or content.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn telegram_status(&self) -> CallToolResult {
        if self.offline {
            return status_result("not_checked", "no_grant", "not_checked", "not_checked");
        }
        self.status_for_local_session(StoredSession::lookup()).await
    }

    #[tool(
        description = "Get verified Saved Messages metadata from Telegram for the exact ID saved-messages. Other chat scopes are unavailable.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn telegram_chat_info(&self, Parameters(args): Parameters<ChatArgs>) -> CallToolResult {
        if args.chat_id != SELF_CHAT_ID {
            return tool_error(LIVE_SCOPE_DENIED);
        }
        match self.verified_saved_messages().await {
            Ok(chat) => structured(
                json!({"chat": chat, "scope": LIVE_CHAT_SCOPE, "full_account_directory_available": false}),
            ),
            Err(message) => tool_error(message),
        }
    }

    #[tool(
        description = "Verify and list the authenticated owner's Saved Messages chat only. Full Telegram account directory access is unavailable.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn telegram_list_chats(
        &self,
        Parameters(args): Parameters<ListChatsArgs>,
    ) -> CallToolResult {
        if args.limit.is_some_and(|limit| !(1..=20).contains(&limit)) {
            return tool_error("Chat page size must be between 1 and 20.");
        }
        if args.after.is_some() {
            return tool_error(
                "Saved Messages has no additional page. The full Telegram account directory is unavailable.",
            );
        }
        match self.verified_saved_messages().await {
            Ok(chat) => structured(
                json!({"chats": [chat], "next_cursor": null, "scope": LIVE_CHAT_SCOPE, "full_account_directory_available": false}),
            ),
            Err(message) => tool_error(message),
        }
    }

    #[tool(
        description = "Find the owner's real Saved Messages chat by its supported name or ID. This is not a Telegram people or chat directory search.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn telegram_find_chat(
        &self,
        Parameters(args): Parameters<FindChatArgs>,
    ) -> CallToolResult {
        if !matches_self_query(&args.query) {
            return tool_error(LIVE_SCOPE_DENIED);
        }
        match self.verified_saved_messages().await {
            Ok(chat) => structured(
                json!({"chats": [chat], "truncated": false, "scope": LIVE_CHAT_SCOPE, "full_account_directory_available": false}),
            ),
            Err(message) => tool_error(message),
        }
    }

    #[tool(
        description = "Report the MCP protocol and advertised approval form support. This tool does not contact Telegram.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    fn telegram_approval_diagnostics(&self, context: RequestContext<RoleServer>) -> CallToolResult {
        structured(form_host(&context))
    }

    #[tool(
        description = "Ask the user in a native MCP form to allow one read of the exact self-authored test fixture. Requires chat_id saved-fixture and the exact message_id provided by the owner.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn telegram_request_read_approval(
        &self,
        Parameters(args): Parameters<MessageArgs>,
        context: RequestContext<RoleServer>,
    ) -> CallToolResult {
        if args.chat_id != CHAT_ID {
            return tool_error(CHAT_DENIED);
        }
        if !credentials::valid_message_id(args.message_id) {
            return tool_error("Provide the exact Saved Messages fixture ID.");
        }
        if !form_host(&context).supports_native_form {
            return tool_error(
                "This MCP connection does not support native approval forms. Call telegram_approval_diagnostics for the negotiated protocol and capability.",
            );
        }
        let owner_id = if self.offline {
            None
        } else {
            match StoredSession::load() {
                Ok(session) => Some(session.owner_id),
                Err(_) => {
                    return tool_error(
                        "A usable saved Telegram session is required for fixture approval.",
                    );
                }
            }
        };
        let message = if self.offline {
            format!(
                "Offline form test with invented ID {}. This approval cannot read Telegram data.",
                args.message_id
            )
        } else {
            format!(
                "Allow this Codex connection one read of message ID {} in your own Saved Messages? Confirm that you authored this exact message with the text: {}. Approval is limited to this fixture and expires when the connection closes or the duration ends.",
                args.message_id, FIXTURE_TEXT
            )
        };
        match self
            .fixture_approvals
            .request(&context, owner_id, args.message_id, message)
            .await
        {
            Ok(minutes) => structured(json!({
                "chat_id": CHAT_ID, "message_id": args.message_id, "duration_minutes": minutes,
                "approval": if self.offline { "offline_test_only" } else { "one_fixture_attempt" },
            })),
            Err(message) => tool_error(message),
        }
    }

    #[tool(
        description = "Revoke the pending or active Saved Messages fixture approval for this MCP connection.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    fn telegram_revoke_read_approval(
        &self,
        Parameters(args): Parameters<ChatArgs>,
    ) -> CallToolResult {
        if args.chat_id != CHAT_ID {
            return tool_error(CHAT_DENIED);
        }
        match self.fixture_approvals.revoke() {
            Ok(revoked) => structured(json!({"chat_id": CHAT_ID, "revoked": revoked})),
            Err(message) => tool_error(message),
        }
    }

    #[tool(
        description = "Verify the one approved synthetic Saved Messages fixture using its exact message ID.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn telegram_get_message(
        &self,
        Parameters(args): Parameters<MessageArgs>,
    ) -> CallToolResult {
        if args.chat_id != CHAT_ID {
            return tool_error(CHAT_DENIED);
        }
        if self.offline {
            return tool_error(GRANT_DENIED);
        }
        let Some(grant) = self
            .fixture_approvals
            .current()
            .filter(|grant| grant.message_id == args.message_id)
        else {
            return tool_error(GRANT_DENIED);
        };
        let Ok(session) = StoredSession::load() else {
            return tool_error("The local Telegram session is unavailable.");
        };
        if grant.owner_id != Some(session.owner_id) {
            return tool_error(GRANT_DENIED);
        }
        if let Err(message) = self.fixture_approvals.permit_read(&grant) {
            return tool_error(message);
        }
        let verified = match timeout(
            Duration::from_secs(15),
            fetch_fixture(&session, args.message_id),
        )
        .await
        {
            Ok(Ok(verified)) => verified,
            Ok(Err(())) | Err(_) => return tool_error("Telegram fixture lookup failed."),
        };
        if !self.fixture_approvals.is_current(&grant) {
            return tool_error(GRANT_DENIED);
        }
        if !verified {
            return tool_error(
                "The approved message did not match the Saved Messages test fixture.",
            );
        }
        structured(
            json!({"chat": chat(), "message": {"id": args.message_id, "text": FIXTURE_TEXT}}),
        )
    }
}

#[tool_handler(
    name = "telegram-mcp",
    version = "0.1.0",
    instructions = "Chat metadata is limited to the owner's Saved Messages. For a fixture read, ask the owner for the exact ID and call telegram_request_read_approval. Only an affirmative native MCP form response allows one exact fixture attempt on this connection. The full account directory is unavailable."
)]
impl ServerHandler for SavedMessageTools {}

fn fixture_request(message_id: i32) -> tl::functions::messages::GetHistory {
    tl::functions::messages::GetHistory {
        peer: tl::enums::InputPeer::PeerSelf,
        offset_id: 0,
        offset_date: 0,
        add_offset: 0,
        limit: 1,
        max_id: message_id + 1,
        min_id: message_id - 1,
        hash: 0,
    }
}

async fn fetch_fixture(stored: &StoredSession, message_id: i32) -> Result<bool, ()> {
    let connection = Connection::from_stored(stored);
    let response = connection
        .client
        .invoke(&tl::functions::InvokeWithoutUpdates {
            query: fixture_request(message_id),
        })
        .await
        .map_err(|_| ())?;
    let messages = match response {
        tl::enums::messages::Messages::Messages(result) => result.messages,
        tl::enums::messages::Messages::Slice(result) => result.messages,
        _ => return Ok(false),
    };
    let [tl::enums::Message::Message(message)] = messages.as_slice() else {
        return Ok(false);
    };
    Ok(matches_fixture(message, stored.owner_id, message_id))
}

fn fixture_formatting_is_safe(entities: Option<&[tl::enums::MessageEntity]>) -> bool {
    entities.is_none_or(|items| {
        items.iter().all(|entity| {
            matches!(
                entity,
                tl::enums::MessageEntity::Bold(_)
                    | tl::enums::MessageEntity::Italic(_)
                    | tl::enums::MessageEntity::Code(_)
                    | tl::enums::MessageEntity::Pre(_)
                    | tl::enums::MessageEntity::Underline(_)
                    | tl::enums::MessageEntity::Strike(_)
                    | tl::enums::MessageEntity::Spoiler(_)
                    | tl::enums::MessageEntity::Blockquote(_)
            )
        })
    })
}

fn matches_fixture(message: &tl::types::Message, owner_id: i64, message_id: i32) -> bool {
    let is_self = |peer: &tl::enums::Peer| matches!(peer, tl::enums::Peer::User(user) if user.user_id == owner_id);
    message.id == message_id
        && is_self(&message.peer_id)
        && message.from_id.as_ref().is_none_or(is_self)
        && message.saved_peer_id.as_ref().is_none_or(is_self)
        && message.fwd_from.is_none()
        && message.via_bot_id.is_none()
        && message.via_business_bot_id.is_none()
        && message.reply_to.is_none()
        && message.media.is_none()
        && fixture_formatting_is_safe(message.entities.as_deref())
        && message.message == FIXTURE_TEXT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_request_selects_only_self_and_projects_no_profile_fields() {
        use tl::Deserializable;

        const SELF_FLAG: u32 = 1 << 10;
        const DELETED_FLAG: u32 = 1 << 13;
        const BOT_FLAG: u32 = 1 << 14;
        const NAME_FLAG: u32 = 1 << 1;

        fn invented_user(id: i64, flags: u32) -> tl::enums::User {
            // Bare TL User: two flag words, the ID, and an invented first name.
            let mut bytes = (flags | NAME_FLAG).to_le_bytes().to_vec();
            bytes.extend_from_slice(&0u32.to_le_bytes());
            bytes.extend_from_slice(&id.to_le_bytes());
            bytes.extend_from_slice(b"\x05Alice\x00\x00");
            if flags & BOT_FLAG != 0 {
                bytes.extend_from_slice(&0i32.to_le_bytes());
            }
            tl::enums::User::User(tl::types::User::from_bytes(&bytes).unwrap())
        }

        let request = self_peer_request();
        assert!(matches!(
            request.id.as_slice(),
            [tl::enums::InputUser::UserSelf]
        ));
        assert_eq!(
            saved_messages_metadata(&[invented_user(42, SELF_FLAG)], 42).unwrap(),
            json!({"id": "saved-messages", "name": "Saved Messages", "type": "saved_messages"})
        );
        for users in [
            vec![],
            vec![invented_user(41, SELF_FLAG)],
            vec![invented_user(42, 0)],
            vec![invented_user(42, SELF_FLAG | BOT_FLAG)],
            vec![invented_user(42, SELF_FLAG | DELETED_FLAG)],
            vec![invented_user(42, SELF_FLAG), invented_user(41, 0)],
        ] {
            assert_eq!(saved_messages_metadata(&users, 42), Err(SELF_NOT_VERIFIED));
        }
    }

    #[tokio::test]
    async fn status_without_a_usable_session_skips_the_network_and_sanitizes_errors() {
        let tools = SavedMessageTools::default();
        for (session, label) in [
            (Ok(None), "missing"),
            (Err("private error detail"), "unavailable"),
        ] {
            let status = tools.status_for_local_session(session).await;
            assert_eq!(
                status.structured_content,
                Some(json!({
                    "mode": "telegram", "read_only": true, "local_session": label,
                    "read_permission": "no_grant", "network_connection": "not_checked",
                    "authorization": "not_checked",
                }))
            );
            assert!(
                !serde_json::to_string(&status)
                    .unwrap()
                    .contains("private error detail")
            );
        }
    }

    #[test]
    fn fixture_allows_plain_style_but_not_embedded_links() {
        let code = tl::enums::MessageEntity::Code(tl::types::MessageEntityCode {
            offset: 0,
            length: 10,
        });
        let link = tl::enums::MessageEntity::TextUrl(tl::types::MessageEntityTextUrl {
            offset: 0,
            length: 10,
            url: "https://example.invalid".to_owned(),
        });
        assert!(fixture_formatting_is_safe(None));
        assert!(fixture_formatting_is_safe(Some(&[code])));
        assert!(!fixture_formatting_is_safe(Some(&[link])));
    }

    #[test]
    fn request_is_scoped_to_self_and_one_exact_message() {
        let request = fixture_request(42);
        assert!(matches!(request.peer, tl::enums::InputPeer::PeerSelf));
        assert_eq!((request.min_id, request.max_id, request.limit), (41, 43, 1));
    }
}
