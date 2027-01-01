use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::Duration,
};

use serde_json::{Value, json};

struct Client {
    child: Child,
    stdin: Option<ChildStdin>,
    responses: Receiver<Value>,
    next_id: u32,
}

impl Client {
    fn start(args: &[&str], protocol: &str) -> Self {
        Self::start_with_capabilities(args, protocol, json!({}))
    }

    fn start_with_capabilities(args: &[&str], protocol: &str, capabilities: Value) -> Self {
        let mut client = Self::spawn(args);
        let init = client.request(
            "initialize",
            json!({
                "protocolVersion": protocol,
                "capabilities": capabilities,
                "clientInfo": {"name": "stdio-integration-test", "version": "0.1.0"}
            }),
        );
        assert_eq!(init["result"]["protocolVersion"], protocol);
        assert_eq!(init["result"]["serverInfo"]["name"], "telegram-mcp");
        assert!(init["result"]["capabilities"]["tools"].is_object());
        client.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        client
    }

    fn spawn(args: &[&str]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_telegram-mcp"))
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let (sender, responses) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let line = line.unwrap();
                let message = serde_json::from_str(&line)
                    .unwrap_or_else(|_| panic!("Non-JSON line on MCP stdout: {line:?}"));
                if sender.send(message).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin,
            responses,
            next_id: 1,
        }
    }

    fn send(&mut self, message: Value) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.begin(method, params);
        self.finish(id)
    }

    fn begin(&mut self, method: &str, params: Value) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        id
    }

    fn receive(&self) -> Value {
        self.responses
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
    }

    fn finish(&self, id: u32) -> Value {
        let response = self.receive();
        assert_eq!(response["jsonrpc"], "2.0");
        assert_eq!(response["id"], id);
        response
    }

    fn call(&mut self, name: &str, arguments: Value) -> Value {
        let response = self.request("tools/call", json!({"name": name, "arguments": arguments}));
        assert!(response["result"].is_object(), "{response}");
        response["result"].clone()
    }

    fn check_clean_shutdown(mut self) {
        drop(self.stdin.take());
        assert_eq!(
            self.responses.recv_timeout(Duration::from_secs(10)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
        assert!(self.child.wait().unwrap().success());
    }
}

const APPROVAL_TOOL: &str = "telegram_request_read_approval";
const REVOKE_TOOL: &str = "telegram_revoke_read_approval";

fn begin_approval(client: &mut Client, chat_id: &str) -> (u32, Value, String) {
    let id = client.begin(
        "tools/call",
        json!({"name": APPROVAL_TOOL, "arguments": {"chat_id": chat_id}}),
    );
    let form = client.receive();
    assert_eq!(form["method"], "elicitation/create");
    assert_eq!(form["params"]["mode"], "form");
    let prompt = form["params"]["message"].as_str().unwrap();
    assert!(prompt.contains(chat_id) && prompt.contains("read messages"));
    let schema = &form["params"]["requestedSchema"];
    let required = schema["required"].as_array().unwrap();
    assert_eq!(required.len(), 1);
    let field = required[0].as_str().unwrap();
    assert!(field.starts_with("duration_minutes_"));
    assert!(
        schema
            .as_object()
            .unwrap()
            .keys()
            .all(|key| ["$schema", "type", "properties", "required"].contains(&key.as_str()))
    );
    let duration = &schema["properties"][field];
    assert_eq!(duration["title"], "Duration in minutes");
    assert_eq!(duration["type"], "integer");
    assert_eq!(duration["minimum"].as_f64(), Some(1.0));
    assert_eq!(duration["maximum"].as_f64(), Some(60.0));
    assert!(duration.get("default").is_none());
    (id, form["id"].clone(), field.to_owned())
}

fn form_reply(id: Value, action: &str, content: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": {"action": action, "content": content}})
}

fn approval_client() -> Client {
    Client::start_with_capabilities(
        &["--approval-demo"],
        "2025-11-25",
        json!({"elicitation": {"form": {}}}),
    )
}

fn read_fixture(client: &mut Client, chat_id: &str) -> Value {
    client.call(
        "telegram_get_message",
        json!({"chat_id": chat_id, "message_id": 101}),
    )
}

#[test]
fn stdio_approval_requires_host_response_and_scopes_use_revoke_and_replay() {
    let mut client = approval_client();
    let status = client.call("telegram_status", json!({}));
    assert_eq!(status["structuredContent"]["mode"], "approval_demo");
    assert_eq!(status["structuredContent"]["live_enabled"], false);
    assert!(status["structuredContent"]["approval"].is_null());
    assert_tool_error(
        read_fixture(&mut client, "fixture-project"),
        "Chat access denied.",
    );

    let (id, form, field) = begin_approval(&mut client, "fixture-project");
    assert_tool_error(
        read_fixture(&mut client, "fixture-project"),
        "Chat access denied.",
    );
    let reply = form_reply(form, "accept", json!({(field): 17}));
    client.send(reply.clone());
    let granted = client.finish(id);
    assert_eq!(
        granted["result"]["structuredContent"],
        json!({"chat_id": "fixture-project", "operation": "read_message", "duration_minutes": 17})
    );
    assert_eq!(
        read_fixture(&mut client, "fixture-project")["structuredContent"]["message"]["id"],
        101
    );
    assert_tool_error(
        read_fixture(&mut client, "fixture-notes"),
        "Chat access denied.",
    );
    let unrelated = client.call(REVOKE_TOOL, json!({"chat_id": "fixture-notes"}));
    assert_eq!(unrelated["structuredContent"]["revoked"], false);
    let revoked = client.call(REVOKE_TOOL, json!({"chat_id": "fixture-project"}));
    assert_eq!(revoked["structuredContent"]["revoked"], true);

    let (next_id, next_form, _) = begin_approval(&mut client, "fixture-notes");
    assert_ne!(reply["id"], next_form);
    client.send(reply.clone());
    assert_tool_error(
        read_fixture(&mut client, "fixture-notes"),
        "Chat access denied.",
    );
    client.send(form_reply(next_form, "decline", Value::Null));
    assert_tool_error(
        client.finish(next_id)["result"].clone(),
        "The user declined read access.",
    );
    assert_tool_error(
        read_fixture(&mut client, "fixture-project"),
        "Chat access denied.",
    );
    let mut new_session = approval_client();
    let (fresh_id, fresh_form, _) = begin_approval(&mut new_session, "fixture-project");
    new_session.send(form_reply(
        fresh_form,
        "accept",
        reply["result"]["content"].clone(),
    ));
    assert_tool_error(
        new_session.finish(fresh_id)["result"].clone(),
        "The approval form must contain a whole number from 1 to 60 minutes.",
    );
    assert_tool_error(
        read_fixture(&mut new_session, "fixture-project"),
        "Chat access denied.",
    );
    new_session.check_clean_shutdown();
    client.check_clean_shutdown();
}

#[test]
fn stdio_approval_fails_closed_for_cancel_invalid_and_revoked_pending_form() {
    let mut client = approval_client();
    let injected = client.request("tools/call", json!({"name": APPROVAL_TOOL, "arguments": {"chat_id": "fixture-project", "approve": true, "duration_minutes": 5}}));
    assert!(injected["error"].is_object() || injected["result"]["isError"] == true);
    assert_tool_error(
        client.call(APPROVAL_TOOL, json!({"chat_id": "*"})),
        "Chat access denied.",
    );
    for (action, minutes, error) in [
        ("cancel", None, "The approval request was cancelled."),
        (
            "accept",
            Some(61),
            "The approval form must contain a whole number from 1 to 60 minutes.",
        ),
        (
            "accept",
            None,
            "The approval form must contain a whole number from 1 to 60 minutes.",
        ),
    ] {
        let (id, form, field) = begin_approval(&mut client, "fixture-project");
        let data = minutes.map_or(Value::Null, |minutes| json!({(field): minutes}));
        client.send(form_reply(form, action, data));
        assert_tool_error(client.finish(id)["result"].clone(), error);
    }
    let (old_id, old_form, old_field) = begin_approval(&mut client, "fixture-project");
    let revoked = client.call(REVOKE_TOOL, json!({"chat_id": "fixture-project"}));
    assert_eq!(revoked["structuredContent"]["revoked"], true);
    let (new_id, new_form, new_field) = begin_approval(&mut client, "fixture-project");
    client.send(form_reply(old_form, "accept", json!({(old_field): 60})));
    assert_tool_error(
        client.finish(old_id)["result"].clone(),
        "Approval request is no longer active.",
    );
    assert_tool_error(
        read_fixture(&mut client, "fixture-project"),
        "Chat access denied.",
    );
    client.send(form_reply(new_form, "accept", json!({(new_field): 5})));
    assert_eq!(
        client.finish(new_id)["result"]["structuredContent"]["duration_minutes"],
        5
    );
    client.check_clean_shutdown();
}

#[test]
fn stdio_approval_requires_host_form_support() {
    let mut client = Client::start(&["--approval-demo"], "2025-11-25");
    assert_tool_error(
        client.call(APPROVAL_TOOL, json!({"chat_id": "fixture-project"})),
        "This MCP host does not support approval forms.",
    );
    assert_tool_error(
        read_fixture(&mut client, "fixture-project"),
        "Chat access denied.",
    );
    client.check_clean_shutdown();
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn assert_tool_error(result: Value, message: &str) {
    assert_eq!(result["isError"], true, "{result}");
    assert_eq!(result["content"][0]["text"], message);
    assert!(result.get("structuredContent").is_none());
}

#[test]
fn stdio_defaults_to_deny_for_all_data_tools() {
    let mut client = Client::start(&[], "2025-11-25");
    let status = client.call("telegram_status", json!({}));
    assert_eq!(
        status["structuredContent"],
        json!({
            "mode": "synthetic", "live_enabled": false, "read_only": true,
            "allowed_chat_ids": [], "default_list_limit": 3, "max_list_limit": 10
        })
    );
    for (tool, args) in [
        ("telegram_get_chat", json!({"chat_id": "fixture-project"})),
        (
            "telegram_list_messages",
            json!({"chat_id": "fixture-project"}),
        ),
        (
            "telegram_get_message",
            json!({"chat_id": "fixture-project", "message_id": 101}),
        ),
    ] {
        assert_tool_error(client.call(tool, args), "Chat access denied.");
    }
    client.check_clean_shutdown();
}

#[test]
fn stdio_lists_read_tools_and_enforces_exact_chat_and_message_scope() {
    let mut client = Client::start(&["--allow-chat", "fixture-project"], "2025-06-18");
    let listed = client.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    let mut names: Vec<_> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "telegram_get_chat",
            "telegram_get_message",
            "telegram_list_messages",
            "telegram_status"
        ]
    );
    assert!(
        tools
            .iter()
            .all(|tool| tool["annotations"]["readOnlyHint"] == true)
    );

    let status = client.call("telegram_status", json!({}));
    assert_eq!(
        status["structuredContent"]["allowed_chat_ids"],
        json!(["fixture-project"])
    );
    let chat = client.call("telegram_get_chat", json!({"chat_id": "fixture-project"}));
    assert_eq!(chat["structuredContent"]["chat"]["id"], "fixture-project");
    let recent = client.call(
        "telegram_list_messages",
        json!({"chat_id": "fixture-project"}),
    );
    assert_eq!(
        recent["structuredContent"]["messages"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    let recent = client.call(
        "telegram_list_messages",
        json!({"chat_id": "fixture-project", "limit": 2}),
    );
    let ids: Vec<_> = recent["structuredContent"]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids, [104, 103]);
    let recent = client.call(
        "telegram_list_messages",
        json!({"chat_id": "fixture-project", "limit": 10}),
    );
    assert_eq!(
        recent["structuredContent"]["messages"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    for limit in [0, 11] {
        assert_tool_error(
            client.call(
                "telegram_list_messages",
                json!({"chat_id": "fixture-project", "limit": limit}),
            ),
            "Message limit must be between 1 and 10.",
        );
    }

    let message = client.call(
        "telegram_get_message",
        json!({"chat_id": "fixture-project", "message_id": 101}),
    );
    assert_eq!(
        message["structuredContent"]["message"]["text"],
        "Welcome to the sample project."
    );
    for id in ["fixture-notes", "unknown", "fixture-*", "FIXTURE-PROJECT"] {
        assert_tool_error(
            client.call(
                "telegram_get_message",
                json!({"chat_id": id, "message_id": 101}),
            ),
            "Chat access denied.",
        );
    }
    assert_tool_error(
        client.call(
            "telegram_get_message",
            json!({"chat_id": "fixture-project", "message_id": 999}),
        ),
        "Message not found in the permitted chat.",
    );
    assert_tool_error(
        client.call(
            "telegram_get_message",
            json!({"chat_id": "fixture-project", "message_id": 0}),
        ),
        "Message ID must be positive.",
    );

    let malformed = client.request("tools/call", json!({"name": "telegram_get_chat", "arguments": {"chat_id": "fixture-notes", "allow": true}}));
    assert!(malformed["error"].is_object() || malformed["result"]["isError"] == true);
    let send = client.request(
        "tools/call",
        json!({"name": "telegram_send_message", "arguments": {}}),
    );
    assert!(send["error"].is_object() || send["result"]["isError"] == true);
    client.check_clean_shutdown();
}

#[test]
fn stdio_rejects_wildcard_allowlist_before_startup() {
    let output = Command::new(env!("CARGO_BIN_EXE_telegram-mcp"))
        .args(["--allow-chat", "*"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Unknown fixture ID."));
}

#[cfg(not(all(windows, feature = "live")))]
#[test]
fn default_build_rejects_live_mode_before_startup() {
    let output = Command::new(env!("CARGO_BIN_EXE_telegram-mcp"))
        .arg("--live-saved-message")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("requires a Windows build with the live feature")
    );
}

#[cfg(all(windows, feature = "live"))]
#[test]
fn telegram_entrypoint_starts_without_a_grant_and_denies_content() {
    let mut client = Client::start(&["--telegram", "--offline"], "2025-11-25");
    let listed = client.request("tools/list", json!({}));
    let mut names: Vec<_> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "telegram_approval_diagnostics",
            "telegram_chat_info",
            "telegram_find_chat",
            "telegram_get_message",
            "telegram_list_chats",
            "telegram_request_read_approval",
            "telegram_revoke_read_approval",
            "telegram_status"
        ]
    );
    assert_eq!(
        client.call("telegram_status", json!({}))["structuredContent"],
        json!({
            "mode": "telegram", "read_only": true, "local_session": "not_checked",
            "read_permission": "no_grant", "network_connection": "not_checked", "authorization": "not_checked",
        })
    );
    assert_tool_error(
        client.call(
            "telegram_get_message",
            json!({"chat_id": "saved-fixture", "message_id": 42}),
        ),
        "Saved Messages fixture consent is missing, expired, or out of scope.",
    );
    for (tool, args) in [
        ("telegram_list_chats", json!({})),
        (
            "telegram_find_chat",
            json!({"query": "  ＳＡＶＥＤ  Messages "}),
        ),
        ("telegram_chat_info", json!({"chat_id": "saved-messages"})),
    ] {
        assert_tool_error(
            client.call(tool, args),
            "Live Saved Messages metadata is unavailable in offline mode. The full Telegram account directory is unavailable.",
        );
    }
    for (tool, args) in [
        ("telegram_find_chat", json!({"query": "Invented Notes"})),
        ("telegram_find_chat", json!({"query": "*"})),
        (
            "telegram_chat_info",
            json!({"chat_id": "00000000000000000000000000000001"}),
        ),
        ("telegram_chat_info", json!({"chat_id": "saved-fixture"})),
    ] {
        assert_tool_error(
            client.call(tool, args),
            "Live chat scope is not approved. Only Saved Messages metadata is supported. The full Telegram account directory is unavailable.",
        );
    }
    assert_tool_error(
        client.call("telegram_list_chats", json!({"after": "old-local-id"})),
        "Saved Messages has no additional page. The full Telegram account directory is unavailable.",
    );
    assert_tool_error(
        client.call(
            "telegram_get_message",
            json!({"chat_id": "saved-messages", "message_id": 42}),
        ),
        "Chat access denied.",
    );
    client.check_clean_shutdown();
}

#[cfg(all(windows, feature = "live"))]
#[test]
fn telegram_rejects_the_removed_local_catalog_flag() {
    let output = Command::new(env!("CARGO_BIN_EXE_telegram-mcp"))
        .args(["--telegram", "--offline-catalog", "invented-catalog.json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
}

#[cfg(all(windows, feature = "live"))]
fn begin_fixture_approval(client: &mut Client) -> (u32, Value, String) {
    let id = client.begin(
        "tools/call",
        json!({"name": APPROVAL_TOOL, "arguments": {"chat_id": "saved-fixture", "message_id": 42}}),
    );
    let form = client.receive();
    assert_eq!(form["method"], "elicitation/create");
    assert_eq!(form["params"]["mode"], "form");
    assert!(
        form["params"]["message"]
            .as_str()
            .unwrap()
            .contains("invented ID 42")
    );
    let schema = &form["params"]["requestedSchema"];
    let field = schema["required"][0].as_str().unwrap();
    assert!(field.starts_with("confirm_fixture_"));
    assert_eq!(schema["properties"][field]["type"], "boolean");
    assert_eq!(schema["properties"]["duration_minutes"]["maximum"], 15);
    assert!(schema["properties"][field].get("default").is_none());
    (id, form["id"].clone(), field.to_owned())
}

#[cfg(all(windows, feature = "live"))]
#[test]
fn production_approval_recognizes_legacy_and_explicit_forms_without_network() {
    for (protocol, capability, shape) in [
        ("2025-06-18", json!({"elicitation": {}}), "legacy_empty"),
        ("2025-11-25", json!({"elicitation": {}}), "legacy_empty"),
        ("2025-11-25", json!({"elicitation": {"form": {}}}), "form"),
    ] {
        let mut client =
            Client::start_with_capabilities(&["--telegram", "--offline"], protocol, capability);
        assert_eq!(
            client.call("telegram_approval_diagnostics", json!({}))["structuredContent"],
            json!({"protocol_version": protocol, "capability_source": "initialize", "elicitation": shape, "supports_native_form": true})
        );
        let (id, form, confirm) = begin_fixture_approval(&mut client);
        client.send(form_reply(form, "accept", json!({(confirm): true})));
        assert_eq!(
            client.finish(id)["result"]["structuredContent"],
            json!({
                "approval": "offline_test_only", "chat_id": "saved-fixture", "message_id": 42, "duration_minutes": 5,
            })
        );
        assert_tool_error(
            client.call(
                "telegram_get_message",
                json!({"chat_id": "saved-fixture", "message_id": 42}),
            ),
            "Saved Messages fixture consent is missing, expired, or out of scope.",
        );
        assert_eq!(
            client.call(REVOKE_TOOL, json!({"chat_id": "saved-fixture"}))["structuredContent"]["revoked"],
            true
        );
        client.check_clean_shutdown();
    }
}

#[cfg(all(windows, feature = "live"))]
#[test]
fn production_approval_rejects_unsupported_hosts_and_cross_chat_requests() {
    for (capability, shape) in [
        (json!({}), "absent"),
        (json!({"elicitation": {"url": {}}}), "url_only"),
    ] {
        let mut client =
            Client::start_with_capabilities(&["--telegram", "--offline"], "2025-11-25", capability);
        let diagnostic = client.call("telegram_approval_diagnostics", json!({}));
        assert_eq!(diagnostic["structuredContent"]["elicitation"], shape);
        assert_eq!(
            diagnostic["structuredContent"]["supports_native_form"],
            false
        );
        assert_tool_error(
            client.call(
                APPROVAL_TOOL,
                json!({"chat_id": "saved-fixture", "message_id": 42}),
            ),
            "This MCP connection does not support native approval forms. Call telegram_approval_diagnostics for the negotiated protocol and capability.",
        );
        assert_tool_error(
            client.call(
                APPROVAL_TOOL,
                json!({"chat_id": "fixture-project", "message_id": 42}),
            ),
            "Chat access denied.",
        );
        client.check_clean_shutdown();
    }
}

#[cfg(all(windows, feature = "live"))]
#[test]
fn production_diagnoses_modern_request_capabilities_and_denies_legacy_form() {
    let mut client = Client::spawn(&["--telegram", "--offline"]);
    let meta = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {"elicitation": {"form": {}}},
    });
    let response = client.request(
        "tools/call",
        json!({"name": "telegram_approval_diagnostics", "arguments": {}, "_meta": meta}),
    );
    assert_eq!(
        response["result"]["structuredContent"],
        json!({
            "protocol_version": "2026-07-28", "capability_source": "request_metadata",
            "elicitation": "form", "supports_native_form": false,
        })
    );
    let response = client.request(
        "tools/call",
        json!({"name": APPROVAL_TOOL,
        "arguments": {"chat_id": "saved-fixture", "message_id": 42}, "_meta": meta}),
    );
    assert_tool_error(
        response["result"].clone(),
        "This MCP connection does not support native approval forms. Call telegram_approval_diagnostics for the negotiated protocol and capability.",
    );
    client.check_clean_shutdown();
}

#[cfg(all(windows, feature = "live"))]
#[test]
fn production_approval_denies_decline_revocation_and_form_replay() {
    let mut client = Client::start_with_capabilities(
        &["--telegram", "--offline"],
        "2025-11-25",
        json!({"elicitation": {}}),
    );
    let (id, form, confirm) = begin_fixture_approval(&mut client);
    client.send(form_reply(form, "decline", Value::Null));
    assert_tool_error(
        client.finish(id)["result"].clone(),
        "The user declined read access.",
    );
    let (old_id, old_form, old_confirm) = begin_fixture_approval(&mut client);
    assert_eq!(
        client.call(REVOKE_TOOL, json!({"chat_id": "saved-fixture"}))["structuredContent"]["revoked"],
        true
    );
    let (fresh_id, fresh_form, _) = begin_fixture_approval(&mut client);
    client.send(form_reply(old_form, "accept", json!({(old_confirm): true})));
    assert_tool_error(
        client.finish(old_id)["result"].clone(),
        "The fixture approval request is no longer active.",
    );
    client.send(form_reply(fresh_form, "accept", json!({(confirm): true})));
    assert_tool_error(
        client.finish(fresh_id)["result"].clone(),
        "The form did not affirm this exact fixture.",
    );
    let (id, form, confirm) = begin_fixture_approval(&mut client);
    client.send(form_reply(
        form,
        "accept",
        json!({(confirm): true, "duration_minutes": 12}),
    ));
    assert_eq!(
        client.finish(id)["result"]["structuredContent"]["duration_minutes"],
        12
    );
    client.check_clean_shutdown();
}

#[cfg(all(windows, feature = "live"))]
#[test]
fn login_requires_a_private_interactive_terminal() {
    let output = Command::new(env!("CARGO_BIN_EXE_telegram-login"))
        .arg("login")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("private interactive terminal"));
}
