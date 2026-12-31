//! Opt-in, billable test of the same saved grant and session used by the hosts.
use portos_voice::{
    Error, Event, Input, SAMPLE_RATE, Session,
    grok::{Config, profile},
};
use std::{path::PathBuf, time::Duration};

#[tokio::test]
#[ignore = "Opens a billable Grok call with PORTOS_GROK_LIVE_PRIVATE. No microphone or speaker."]
async fn saved_account_returns_voice() -> Result<(), Error> {
    let private = std::env::var_os("PORTOS_GROK_LIVE_PRIVATE").filter(|v| !v.is_empty()).ok_or(Error::AccountStore)?;
    let private = PathBuf::from(private);
    if !private.is_absolute() || !profile::account_set(&private) {
        return Err(Error::AccountStore);
    }
    profile::validate_account(&private).await?;
    let config = Config { web_search: false, x_search: false, resumption: false, ..Config::default() };
    tokio::time::timeout(Duration::from_secs(15), async move {
        let mut session = Session::start(profile::AccountVoice::new(private, config));
        assert!(matches!(session.next().await?, Event::Ready));
        session.input.send(Input::request("Say only the words: voice check.".into())).await.map_err(|_| Error::Disconnected)?;
        let mut samples = 0;
        let mut audible = false;
        loop {
            if let Event::Audio { pcm, .. } = session.next().await? {
                samples += pcm.len() / 2;
                audible |= pcm.as_chunks::<2>().0.iter().any(|&s| i16::from_le_bytes(s).unsigned_abs() > 128);
                if audible && samples >= SAMPLE_RATE as usize / 4 {
                    println!("Received {samples} PCM samples at {SAMPLE_RATE} Hz.");
                    return Ok(());
                }
            }
        }
    })
    .await
    .map_err(|_| Error::Timeout)?
}
