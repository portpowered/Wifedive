//! Check an explicitly supplied credential without opening a billed voice
//! session. No redirect, server body, request or credential escapes this module.
use super::{Error, VOICES, WITHIN};
use serde_json::Value;

#[must_use]
pub fn valid_voice(id: &str) -> bool {
    VOICES.contains(&id)
        || ((8..=128).contains(&id.len())
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            && id.bytes().any(|b| !b.is_ascii_alphabetic()))
}

impl Error {
    #[must_use]
    pub fn reason(&self) -> &'static str {
        match self {
            Self::SignInExpired => "GROK_SIGNIN_EXPIRED",
            Self::SignInDenied => "GROK_SIGNIN_DENIED",
            Self::CallActive => "VOICE_CALL_ACTIVE",
            Self::ClientRefused => "GROK_ACCOUNT_UNAVAILABLE",
            Self::AccountStore => "GROK_ACCOUNT_STORE",
            Self::CredentialChanged => "GROK_KEY_CHANGED",
            Self::Credential => "GROK_KEY_REQUIRED",
            Self::Rejected => "GROK_KEY_REJECTED",
            Self::PlanRefused => "GROK_PLAN_REFUSED",
            Self::Settings => "GROK_VOICE_INVALID",
            _ => "GROK_UNREACHABLE",
        }
    }
}

/// Convenience for a desktop settings worker that has no async runtime.
pub fn validate_key(key: &str) -> Result<Vec<String>, Error> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|_| Error::Disconnected)?
                    .block_on(validate_key_async(key))
            })
            .join()
            .map_err(|_| Error::Disconnected)?
    })
}

pub async fn validate_key_async(key: &str) -> Result<Vec<String>, Error> {
    let key = key.trim();
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(Error::Credential);
    }
    let client =
        reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(WITHIN).build().map_err(|_| Error::Disconnected)?;
    let mut response = client
        .get("https://api.grok.com/v1/tts/voices")
        .bearer_auth(key)
        .send()
        .await
        .map_err(|e| if e.is_timeout() { Error::Timeout } else { Error::Disconnected })?;
    check_status(response.status().as_u16())?;
    let mut buf = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Error::Disconnected)? {
        if buf.len() + chunk.len() > 1024 * 1024 {
            return Err(Error::Protocol);
        }
        buf.extend_from_slice(&chunk);
    }
    catalogue(&buf)
}

fn check_status(status: u16) -> Result<(), Error> {
    match status {
        200 => Ok(()),
        401 => Err(Error::Rejected),
        403 => Err(Error::PlanRefused),
        _ => Err(Error::Disconnected),
    }
}

fn catalogue(bytes: &[u8]) -> Result<Vec<String>, Error> {
    let doc: Value = serde_json::from_slice(bytes).map_err(|_| Error::Protocol)?;
    let mut ids = Vec::new();
    for voice in doc["voices"].as_array().ok_or(Error::Protocol)? {
        if let Some(id) = voice["voice_id"].as_str().filter(|id| valid_voice(id))
            && !ids.iter().any(|v| v == id)
        {
            ids.push(id.to_owned());
        }
    }
    if ids.is_empty() { Err(Error::Protocol) } else { Ok(ids) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_voice_ids_and_refusals_without_exposing_credentials() {
        assert_eq!(validate_key("secret\r\nattack"), Err(Error::Credential));
        assert_eq!(check_status(401), Err(Error::Rejected));
        assert_eq!(check_status(403), Err(Error::PlanRefused));
        assert_eq!(check_status(302), Err(Error::Disconnected));
        assert_eq!(check_status(200), Ok(()));
        assert!(valid_voice("user-12345"));
        assert!(!valid_voice("juniper"));
        assert!(!valid_voice("user/12345"));
        assert_eq!(
            catalogue(br#"{"voices":[{"voice_id":"eve"},{"voice_id":"eve"},{"voice_id":"rex"}]}"#),
            Ok(vec!["eve".to_string(), "rex".to_string()])
        );
        assert_eq!(catalogue(br#"{"error":"oops"}"#), Err(Error::Protocol));
    }
}
