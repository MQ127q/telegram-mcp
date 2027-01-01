# Unofficial Telegram MCP

A local, read-only Telegram MCP server for Codex on Windows. The production server starts even without a saved session or active permission. Its only message access is the account owner's explicitly approved Saved Messages test fixture.

## Build and test

From PowerShell in this project, use a current stable Rust toolchain with a working Windows linker.

```powershell
cargo build --locked --features live
cargo test --locked --features live
```

This workstation's Windows GNU build uses `target\telegram-approval\debug\telegram-mcp.exe`. A standard `cargo build` writes to `target\debug` when its linker is configured.

<details>
<summary>Rebuild with this workstation's Windows GNU toolchain</summary>

```powershell
$gnu = Join-Path $env:USERPROFILE '.rustup\toolchains\stable-x86_64-pc-windows-gnu'
$contained = Join-Path $gnu 'lib\rustlib\x86_64-pc-windows-gnu\bin\self-contained'
$env:Path = "$gnu\bin;C:\msys64\ucrt64\bin;$contained;$env:Path"
$env:RUSTFLAGS = "-C link-self-contained=yes -C linker=$contained\x86_64-w64-mingw32-gcc.exe"
& "$gnu\bin\cargo.exe" build --locked --features live --target-dir target\telegram-approval
& "$gnu\bin\cargo.exe" test --locked --features live --target-dir target\telegram-approval
```

</details>

## Register Telegram once in Codex

When configuring Codex, use one entry named `telegram`. Replace any older Telegram, synthetic, or approval-demo registrations. [Codex MCP configuration](https://learn.chatgpt.com/docs/extend/mcp)

```toml
[mcp_servers.telegram]
command = 'D:\Telegram MCP\target\telegram-approval\debug\telegram-mcp.exe'
args = ['--telegram']
tool_timeout_sec = 150
```

Start a new Codex session and call `telegram_status`. It reports local session availability and Saved Messages fixture permission separately. With a usable saved session, it calls grammers' `is_authorized()` once with an eight-second deadline. The underlying `updates.getState` request returns authorization status without opening chats, fetching history, or consuming updates. Status discards the response fields and returns no account details or message identifiers. [Telegram `updates.getState`](https://core.telegram.org/method/updates.getState)

`local_session` is `present`, `missing`, or `unavailable`. `network_connection` is `verified` when Telegram confirms either `authorized` or `unauthorized`. A failed check reports `transport_failure`, `timeout`, or `probe_failed` with `authorization: not_checked`. Without a usable saved session, both network and authorization report `not_checked`. Fixture permission (`no_grant`, `fixture_only`, or `attempt_used`) describes this connection's form approval and does not depend on the online status result.

`no_grant` means there is no usable Saved Messages fixture grant. Status authorization confirms the session can reach Telegram. It does not grant message access or unlock a chat directory.

## Real chat metadata

The production metadata tools cover only the authenticated account owner's Saved Messages. Each supported call requests `users.getUsers` for `InputUserSelf` and verifies the returned self peer against the saved session's owner ID. The tools discard profile fields and return only the Saved Messages label, type, and MCP alias `saved-messages`. Telegram defines Saved Messages as the private chat with oneself. [Telegram Saved Messages](https://core.telegram.org/api/saved-messages) · [Telegram `users.getUsers`](https://core.telegram.org/method/users.getUsers)

| Tool | Behavior |
| --- | --- |
| `telegram_list_chats` | Lists the verified Saved Messages peer only. The result explicitly identifies the self scope and has no next page. |
| `telegram_find_chat` | Pass `query` as `Saved Messages` or `saved-messages`. It verifies self and returns that one match. |
| `telegram_chat_info` | Pass `chat_id` as `saved-messages` for verified self metadata. |

Other live chat scopes, the full account directory, and global search are unavailable. Supporting a selected third-party chat would require both a genuine peer reference and explicit, applicable consent. The production tools do not read the previous local catalog. Its existing file is preserved in the Windows profile. The `saved-messages` metadata alias provides no message access. [Telegram Content Licensing Terms](https://telegram.org/tos/content-licensing)

A separate private directory viewer is unavailable in this build. Telegram's dialog endpoint includes message objects in its response, and its API terms require third-party clients to support basic Telegram functionality. A titles-only viewer has no verified path under those requirements. `telegram_list_chats` remains scoped to Saved Messages. [Dialog response schema](https://core.telegram.org/type/messages.Dialogs) · [Telegram API Terms, section 1.3](https://core.telegram.org/api/terms)

## Approve one live fixture read in Codex

Telegram restricts AI use of platform content. Its terms describe limited exceptions that may be granted with explicit, informed, affirmative, and continued consent from all relevant users for the specific content and context. Follow both terms before enabling a live test. The scope here is a single fixture created by the account owner. Keep other messages, indexing, and model training out of this workflow. [Telegram API Terms](https://core.telegram.org/api/terms) · [Telegram Content Licensing Terms](https://telegram.org/tos/content-licensing)

1. If setup is required, run `.\telegram-login.exe login` in a private Windows terminal. The API hash, login code, and two-step password are masked or hidden. Enter credentials only in that terminal. Windows Credential Manager stores the reusable session.
2. Personally create the exact text `Unofficial Telegram MCP Saved Messages test fixture` in your own Saved Messages, if permitted under Telegram's terms. Supply that message's exact numeric ID. The MCP has no message ID discovery tool.
3. Ask Codex to call `telegram_request_read_approval` with `chat_id = "saved-fixture"` and that `message_id`. Check the exact ID in the native MCP form, affirm that you authored the fixture, and accept. The form closes after two minutes. Approval lasts five minutes by default, with an optional duration from 1 to 15 minutes.
4. On the same MCP connection, Codex can call `telegram_get_message` with those exact arguments. It attempts one bounded MTProto lookup in the owner's Saved Messages and can return only the fixed fixture text and ID after verifying the response. The form grants no other message or chat access. [Telegram `messages.getHistory`](https://core.telegram.org/method/messages.getHistory)
5. To withdraw approval, call `telegram_revoke_read_approval` with `chat_id = "saved-fixture"` or close the connection. Prior terminal approval records cannot authorize this MCP. To remove the account session, terminate **Unofficial Telegram MCP** in Telegram's **Settings → Devices**, then remove `session-v1.UnofficialTelegramMCP` from Windows Credential Manager.

If the form does not appear, call `telegram_approval_diagnostics`. It returns only the MCP version, capability source, form capability shape, and whether this server can request a native form. With MCP `2025-06-18` or `2025-11-25`, either `elicitation: {}` or an explicit `form` capability works. Absent or URL-only capability fails closed. MCP `2026-07-28` uses per-request metadata and this implementation does not initiate a legacy form on it. Codex CLI 0.170.0 selects its legacy protocol when `features.mcp_2026_07_28` is disabled. [MCP form capability](https://modelcontextprotocol.io/specification/2025-11-25/client/elicitation#capabilities) · [Codex 0.170.0 protocol configuration](https://raw.githubusercontent.com/openai/codex/rust-v0.170.0/codex-rs/core/src/config/mod.rs#L1888-L1921)

## Internal testing

The protocol suite launches the production router with `--telegram --offline`. This mode supports testing the form with invented IDs and cannot read Telegram or Windows credentials. The `--allow-chat` synthetic fixtures and `--approval-demo` forms remain internal development paths. The old `--live-saved-message` flag uses the same native approval requirement.

In a temporary offline test, Codex app-server 0.170.0 negotiated MCP `2025-06-18` with form and URL capability, delivered the fixture form to the protocol client, and denied the subsequent read after cancellation. Rendering in the current Codex conversation and a human-approved live lookup have not been verified.

## Dependencies

The stdio server uses the official Rust MCP SDK `rmcp` 3.17.0. The optional adapter pins `grammers-client`, `grammers-mtsender`, `grammers-session`, and `grammers-tl-types` to 0.12.0. The grammers maintainer moved the project to Codeberg and archived the GitHub mirror. [Official Rust MCP SDK](https://rust.sdk.modelcontextprotocol.io/) · [grammers crates](https://crates.io/crates/grammers-client) · [Upstream move](https://github.com/Lonami/grammers/blob/master/README.md)
