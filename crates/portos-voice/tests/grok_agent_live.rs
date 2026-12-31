//! Opt-in, billable test of the host-independent agent. The only tool
//! returns a synthetic green 32×32 PNG. No access to the real desktop.

use portos_voice::{
    Error,
    grok::{
        agent::{Config, Conversation, Output, Source, Tools},
        profile,
    },
};
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};

struct Sample {
    called: bool,
}

impl Tools for Sample {
    fn definitions(&self) -> Vec<Value> {
        vec![json!({
            "type":"function","name":"sample","description":"Get a picture of a solid color.",
            "parameters":{"type":"object","properties":{},"additionalProperties":false}
        })]
    }

    async fn call(&mut self, name: &str, arguments: Value) -> Output {
        assert!(!self.called && name == "sample" && arguments == json!({}));
        self.called = true;
        let png = concat!(
            "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAACAAAAAgCAIAAAD8GO2jAAAAJklEQVR4nO3NsQkAAAjA",
            "sP7/tF7hIASyp6ZbAoFAIBAIBAKB4EuwNof8LkGrxSIAAAAASUVORK5CYII="
        );
        Output { text: "Here is the sample.".into(), images: vec![png.into()] }
    }
}

#[tokio::test]
#[ignore = "Billable Grok Responses requests with PORTOS_GROK_LIVE_PRIVATE. Synthetic image only."]
async fn saved_account_uses_an_image_tool_and_remembers_the_turn() -> Result<(), Error> {
    let private = std::env::var_os("PORTOS_GROK_LIVE_PRIVATE").filter(|v| !v.is_empty()).ok_or(Error::AccountStore)?;
    let private = PathBuf::from(private);
    if !private.is_absolute() || !profile::account_set(&private) {
        return Err(Error::AccountStore);
    }
    let mut agent = Conversation::new(Source::Account(private), Config::default())?;
    let mut sample = Sample { called: false };
    tokio::time::timeout(Duration::from_secs(90), async {
        let prompt = "Remember the code orchard. Call sample once and identify the picture's color. Reply with the color only.";
        let first = agent.turn(prompt.into(), &mut sample).await?;
        assert!(sample.called && first.to_lowercase().contains("green"));
        let second = agent.turn("Without tools, repeat the code I asked you to remember.".into(), &mut sample).await?;
        assert!(second.to_lowercase().contains("orchard"));
        Ok(())
    })
    .await
    .map_err(|_| Error::Timeout)?
}

#[tokio::test]
#[ignore = "Read-only model metadata check with PORTOS_GROK_LIVE_PRIVATE. No inference or voice call."]
async fn saved_account_can_list_the_agent_model() -> Result<(), Error> {
    let private = PathBuf::from(std::env::var_os("PORTOS_GROK_LIVE_PRIVATE").ok_or(Error::AccountStore)?);
    if !private.is_absolute() || !profile::account_set(&private) {
        return Err(Error::AccountStore);
    }
    profile::validate_account_for(&private, Some(portos_voice::grok::agent::DEFAULT_MODEL)).await?;
    Ok(())
}
