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
            Self::AgentRefused => "GROK_AGENT_REFUSED",
            Self::AgentOutcomeUnknown => "OUTCOME_UNKNOWN",
            Self::AgentInterrupted => "USER_ACTIVE",
            Self::Settings => "GROK_VOICE_INVALID",
            _ => "GROK_UNREACHABLE",
        }
    }
}

/// Convenience for a desktop settings worker that has no async runtime.
pub fn validate_key(key: &str) -> Result<Vec<String>, Error> {
    validate_for(key, None)
}

/// Capabilities to check before accepting a new credential. A text-only
/// host never has to request access to the speech catalogue, or vice versa.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Access {
    Voice,
    Agent(String),
    Both(String),
}

impl Access {
    /// Check each selected capability once. `None` selects the voice catalogue.
    pub fn checks(&self) -> impl Iterator<Item = Option<&str>> {
        let agent = match self {
            Self::Agent(model) | Self::Both(model) => Some(model.as_str()),
            Self::Voice => None,
        };
        agent.map(Some).into_iter().chain((!matches!(self, Self::Agent(_))).then_some(None))
    }

    /// Validate a key in a synchronous host. Return the voice list when requested.
    pub fn validate(&self, key: &str) -> Result<Vec<String>, Error> {
        let mut voices = Vec::new();
        for model in self.checks() {
            voices = validate_for(key, model)?;
        }
        Ok(voices)
    }
}

/// In agent-only mode a restricted key need not have access to speech.
/// The metadata check cannot guarantee a successful inference or call.
pub fn validate_for(key: &str, agent_model: Option<&str>) -> Result<Vec<String>, Error> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|_| Error::Disconnected)?
                    .block_on(validate_for_async(key, agent_model))
            })
            .join()
            .map_err(|_| Error::Disconnected)?
    })
}

pub async fn validate_key_async(key: &str) -> Result<Vec<String>, Error> {
    validate_for_async(key, None).await
}

/// Fetch either the chosen text model's metadata or the voice catalogue.
/// Only allow known routes on the fixed provider host.
pub async fn validate_for_async(key: &str, agent_model: Option<&str>) -> Result<Vec<String>, Error> {
    let path = match agent_model {
        None => "tts/voices".to_owned(),
        Some(name) if super::agent::valid_model(name) => format!("models/{name}"),
        Some(_) => return Err(Error::AgentRefused),
    };
    let key = key.trim();
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(Error::Credential);
    }
    let client =
        reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(WITHIN).build().map_err(|_| Error::Disconnected)?;
    let mut response = client
        .get(format!("https://api.grok.com/v1/{path}"))
        .bearer_auth(key)
        .send()
        .await
        .map_err(|e| if e.is_timeout() { Error::Timeout } else { Error::Disconnected })?;
    if agent_model.is_some() && matches!(response.status().as_u16(), 403 | 404) {
        return Err(Error::AgentRefused);
    }
    check_status(response.status().as_u16())?;
    let mut buf = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Error::Disconnected)? {
        if buf.len() + chunk.len() > 1024 * 1024 {
            return Err(Error::Protocol);
        }
        buf.extend_from_slice(&chunk);
    }
    if agent_model.is_some() {
        let model: Value = serde_json::from_slice(&buf).map_err(|_| Error::Protocol)?;
        if !model["id"].as_str().is_some_and(super::agent::valid_model) {
            return Err(Error::Protocol);
        }
        return Ok(Vec::new());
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
    fn a_combined_credential_checks_the_model_and_returns_the_voice_catalogue() {
        let model = "grok-4.7";
        assert_eq!(Access::Both(model.into()).checks().collect::<Vec<_>>(), vec![Some(model), None]);
        assert_eq!(Access::Agent(model.into()).checks().collect::<Vec<_>>(), vec![Some(model)]);
        assert_eq!(Access::Voice.checks().collect::<Vec<_>>(), vec![None]);
        assert_eq!(Access::Both("invalid/path".into()).validate("fake"), Err(Error::AgentRefused));
    }

    #[test]
    fn verifies_voice_ids_and_refusals_without_exposing_credentials() {
        assert_eq!(validate_key("secret\r\nattack"), Err(Error::Credential));
        assert_eq!(validate_for("fake", Some("grok-4.7/../../api")), Err(Error::AgentRefused));
        assert_eq!(validate_for("bad key", Some("grok-4.7")), Err(Error::Credential));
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
