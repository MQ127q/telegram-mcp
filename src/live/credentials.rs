use std::{collections::HashMap, sync::Arc};

use grammers_session::types::DcOption;
use keyring_core::{CredentialStore, Entry, Error};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use windows_native_keyring_store::Store;
use zeroize::{Zeroize, Zeroizing};

pub(super) const SESSION_ENTRY: &str = "session-v1";
const SERVICE: &str = "UnofficialTelegramMCP";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredSession {
    pub api_id: i32,
    pub owner_id: i64,
    pub home_dc: DcOption,
}

impl StoredSession {
    pub fn load() -> Result<Self, &'static str> {
        Self::lookup()?.ok_or("No local Telegram session is configured.")
    }

    pub fn lookup() -> Result<Option<Self>, &'static str> {
        let Some(session): Option<Self> = read(SESSION_ENTRY)? else {
            return Ok(None);
        };
        if session.api_id <= 0
            || session.owner_id <= 0
            || session.home_dc.id <= 0
            || session.home_dc.auth_key.is_none()
        {
            return Err("The local Telegram session is invalid.");
        }
        Ok(Some(session))
    }
}

impl Drop for StoredSession {
    fn drop(&mut self) {
        self.home_dc.auth_key.zeroize();
    }
}

pub(super) fn valid_message_id(id: i32) -> bool {
    // Both exclusive getHistory bounds must be positive and representable.
    (2..i32::MAX).contains(&id)
}

fn entry(name: &str) -> Result<Entry, &'static str> {
    let store: Arc<CredentialStore> =
        Store::new().map_err(|_| "Windows Credential Manager is unavailable.")?;
    Entry::new_in_store_with_modifiers(
        &store,
        SERVICE,
        name,
        &HashMap::from([("persistence", "Local")]),
    )
    .map_err(|_| "Could not open the local credential entry.")
}

pub(super) fn read<T: DeserializeOwned>(name: &str) -> Result<Option<T>, &'static str> {
    match entry(name)?.get_secret() {
        Ok(bytes) => {
            let bytes = Zeroizing::new(bytes);
            serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|_| "The local credential entry is invalid.")
        }
        Err(Error::NoEntry) => Ok(None),
        Err(_) => Err("Could not read the local credential entry."),
    }
}

pub(super) fn write<T: Serialize>(name: &str, data: &T) -> Result<(), &'static str> {
    let bytes = Zeroizing::new(
        serde_json::to_vec(data).map_err(|_| "Could not encode the local credential entry.")?,
    );
    entry(name)?
        .set_secret(&bytes)
        .map_err(|_| "Could not save the local credential entry.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_session_round_trips_within_the_windows_credential_limit() {
        let session = StoredSession {
            api_id: 1,
            owner_id: 7,
            home_dc: DcOption {
                id: 2,
                ipv4: "192.0.2.1:443".parse().unwrap(),
                ipv6: "[2001:db8::1]:443".parse().unwrap(),
                auth_key: Some([0; 256]),
            },
        };
        let encoded = serde_json::to_vec(&session).unwrap();
        assert!(encoded.len() <= 2560);
        let decoded: StoredSession = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(decoded.api_id, session.api_id);
        assert_eq!(decoded.owner_id, session.owner_id);
        assert_eq!(decoded.home_dc, session.home_dc);
    }
}
