use std::{
    io::{self, IsTerminal, Write},
    sync::Arc,
    time::Duration,
};

use grammers_client::{InvocationError, SignInError};
use grammers_session::{Session, storages::MemorySession};
use tokio::time::timeout;
use zeroize::Zeroizing;

use super::{
    Connection,
    credentials::{self, SESSION_ENTRY, StoredSession},
};

pub const USAGE: &str = "Usage: telegram-login login";

pub async fn run(command: &str) -> Result<(), &'static str> {
    if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        return Err("Run telegram-login in a private interactive terminal.");
    }
    match command {
        "login" => login().await,
        _ => Err(USAGE),
    }
}

fn prompt(label: &str) -> Result<Zeroizing<String>, &'static str> {
    rpassword::prompt_password(label)
        .map(Zeroizing::new)
        .map_err(|_| "Could not read from the private terminal.")
}

fn prompt_visible(label: &str) -> Result<String, &'static str> {
    eprint!("{}", label);
    io::stderr()
        .flush()
        .map_err(|_| "Could not display the terminal prompt.")?;
    let mut input = String::new();
    io::stdin()
        .read_line(&mut input)
        .map_err(|_| "Could not read from the private terminal.")?;
    Ok(input.trim().to_owned())
}

fn login_code_error(error: InvocationError) -> &'static str {
    match error {
        InvocationError::Rpc(rpc) => match rpc.name.as_str() {
            "API_ID_INVALID" => {
                "Telegram rejected the API ID/hash pair (API_ID_INVALID). Recheck both values at my.telegram.org."
            }
            "API_ID_PUBLISHED_FLOOD" => {
                "Telegram rejected this API ID (API_ID_PUBLISHED_FLOOD). Do not retry repeatedly."
            }
            "PHONE_NUMBER_INVALID" => {
                "Telegram rejected the phone number (PHONE_NUMBER_INVALID). Check the international format."
            }
            "PHONE_NUMBER_BANNED" => {
                "Telegram rejected the phone number (PHONE_NUMBER_BANNED). Contact Telegram support."
            }
            "PHONE_NUMBER_FLOOD" | "FLOOD_WAIT" | "FLOOD_PREMIUM_WAIT" => {
                "Telegram rate limited login attempts (FLOOD_WAIT). Wait before retrying."
            }
            "UPDATE_APP_TO_LOGIN" => {
                "Telegram requires an updated API client (UPDATE_APP_TO_LOGIN)."
            }
            "AUTH_RESTART" => "Telegram requested a fresh authorization attempt (AUTH_RESTART).",
            "PHONE_NUMBER_APP_SIGNUP_FORBIDDEN" => {
                "Telegram does not allow this app to register the number (PHONE_NUMBER_APP_SIGNUP_FORBIDDEN)."
            }
            "SMS_CODE_CREATE_FAILED" => {
                "Telegram could not create a login code (SMS_CODE_CREATE_FAILED)."
            }
            "PHONE_PASSWORD_FLOOD" => {
                "Telegram rate limited password attempts (PHONE_PASSWORD_FLOOD). Wait before retrying."
            }
            _ => {
                "Telegram rejected the login request (unclassified RPC error). No code was issued."
            }
        },
        InvocationError::Io(_) | InvocationError::Transport(_) => {
            "Telegram connection or MTProto transport failed. Check connectivity; no code was confirmed."
        }
        InvocationError::Authentication(_) => {
            "MTProto handshake authentication failed. No code was confirmed."
        }
        InvocationError::Deserialize(_) => {
            "Telegram response decoding failed. No code was confirmed."
        }
        _ => "Telegram login request failed locally. No code was confirmed.",
    }
}

async fn login() -> Result<(), &'static str> {
    if credentials::read::<StoredSession>(SESSION_ENTRY)?.is_some() {
        return Err(
            "A local session already exists. Remove its Windows credential after revoking the corresponding Telegram device if you need to replace it.",
        );
    }
    eprintln!("Opening a personal Telegram MTProto session from this computer.");
    if prompt_visible("Type LOGIN to continue: ")?.as_str() != "LOGIN" {
        return Err("Login cancelled.");
    }
    let api_id = prompt_visible("Telegram API ID: ")?
        .parse::<i32>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or("Invalid API ID.")?;
    let api_hash = rpassword::prompt_password_with_config(
        "Telegram API hash: ",
        rpassword::ConfigBuilder::new()
            .password_feedback_mask('*')
            .build(),
    )
    .map(Zeroizing::new)
    .map_err(|_| "Could not read from the private terminal.")?;
    if api_hash.len() != 32 || !api_hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("Invalid API hash.");
    }
    let phone = Zeroizing::new(prompt_visible(
        "Personal phone number in international format: ",
    )?);
    if !phone.strip_prefix('+').is_some_and(|digits| {
        (6..=15).contains(&digits.len()) && digits.bytes().all(|byte| byte.is_ascii_digit())
    }) {
        return Err("Invalid international phone number.");
    }

    let session = Arc::new(MemorySession::default());
    let connection = Connection::new(Arc::clone(&session), api_id);
    let client = &connection.client;
    let token = timeout(
        Duration::from_secs(30),
        client.request_login_code(&phone, &api_hash),
    )
    .await
    .map_err(|_| "Timed out requesting the login code.")?
    .map_err(login_code_error)?;
    drop((api_hash, phone));
    let code = prompt("Telegram login code: ")?;
    let result = timeout(Duration::from_secs(30), client.sign_in(&token, code.trim()))
        .await
        .map_err(|_| "Telegram sign-in timed out.")?;
    drop((token, code));
    let user = match result {
        Ok(user) => user,
        Err(SignInError::PasswordRequired(token)) => {
            let password = prompt("Telegram two-step verification password: ")?;
            timeout(
                Duration::from_secs(30),
                client.check_password(token, password.as_bytes()),
            )
            .await
            .map_err(|_| "Telegram two-step verification timed out.")?
            .map_err(|_| "Telegram two-step verification failed.")?
        }
        Err(_) => return Err("Telegram sign-in failed."),
    };
    if user.is_bot() {
        return Err("The session must belong to a personal account.");
    }
    let owner_id = user.id().bare_id().ok_or("Missing Telegram account ID.")?;
    let dc_id = session
        .home_dc_id()
        .map_err(|_| "Could not inspect the Telegram session.")?;
    let home_dc = session
        .dc_option(dc_id)
        .map_err(|_| "Could not inspect the Telegram session.")?
        .filter(|dc| dc.auth_key.is_some())
        .ok_or("Missing Telegram session authorization.")?;
    credentials::write(
        SESSION_ENTRY,
        &StoredSession {
            api_id,
            owner_id,
            home_dc,
        },
    )?;
    eprintln!(
        "Session saved to Windows Credential Manager. Saved Messages access is disabled until separately approved."
    );
    Ok(())
}
