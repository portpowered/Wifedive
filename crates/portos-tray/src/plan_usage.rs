//! The Usage window on a Grok-only profile. Settings already reads the
//! current UTC month's counters locally without starting a Codex reader.
use std::time::Duration;

use portos_config::Home;
use serde_json::{Value, json};

use crate::first_run;
use crate::portos::Portos;

/// `None` keeps the `ChatGPT` plan stream, including for mixed profiles.
/// A missing local estimate must never turn into a `ChatGPT` login prompt.
#[must_use]
pub fn grok_snapshot(portos: &dyn Portos, home: &Home) -> Option<Value> {
    let config = first_run::droid_config(home)?;
    if !first_run::grok_selected(&config) || config.get("delegate_provider").is_some_and(|v| v == "chatgpt") {
        return None;
    }
    let voice = config.get("voice").is_some_and(|v| v == "grok");
    let usage = if voice { voice_usage(portos) } else { None };
    Some(json!({"provider":"grok", "voice":voice, "grokVoiceUsage":usage}))
}

fn voice_usage(portos: &dyn Portos) -> Option<Value> {
    let result = portos.run_within(&["--json", "agent", "settings"], Duration::from_secs(5)).ok()?;
    if result.code != 0 {
        return None;
    }
    // Never forward settings, instructions or credential status to Usage.
    let settings = result.json();
    let usage = &settings["grokVoiceUsage"];
    Some(json!({"calls":usage["calls"].as_u64()?, "connectedMillis":usage["connectedMillis"].as_u64()?}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::first_run::TEST_DROID;
    use crate::portos::Output;
    use portos_testkit::TestHome;

    struct Settings(Option<Value>);

    impl Portos for Settings {
        fn run(&self, args: &[&str]) -> std::io::Result<Output> {
            assert_eq!(args, ["--json", "agent", "settings"]);
            let reply = self.0.as_ref().expect("unexpected settings read");
            Ok(Output { stdout: reply.to_string(), ..Output::default() })
        }

        fn start_daemon(&self) -> std::io::Result<()> {
            unreachable!()
        }
    }

    #[test]
    fn only_grok_voice_without_chatgpt_reads_the_local_estimate() {
        let th = TestHome::new();
        let home = &th.home;
        std::fs::create_dir_all(home.instances_dir()).unwrap();
        let configure = |profile: &str| {
            std::fs::write(home.instances_dir().join("desk.toml"), format!("{TEST_DROID}{profile}\n")).unwrap();
        };
        for profile in [
            "voice = 'live'",
            "voice = 'wifedive'",
            "voice = 'off'",
            "voice = 'grok'\ndelegate_provider = 'chatgpt'",
            "voice = 'live'\ndelegate_provider = 'grok'",
        ] {
            configure(profile);
            assert_eq!(grok_snapshot(&Settings(None), home), None, "{profile}");
        }
        configure("voice = 'off'\ndelegate_provider = 'grok'");
        assert_eq!(grok_snapshot(&Settings(None), home).unwrap(), json!({"provider":"grok", "voice":false, "grokVoiceUsage":null}));

        let reply = json!({"settings":{"instructions":"private"}, "grokVoiceUsage":{"calls":2,"connectedMillis":90000,"other":"private"}});
        let expected = json!({"provider":"grok", "voice":true, "grokVoiceUsage":{"calls":2,"connectedMillis":90000}});
        for delegate in ["", "delegate_provider = 'grok'", "delegate_provider = 'off'"] {
            configure(&format!("voice = 'grok'\n{delegate}"));
            assert_eq!(grok_snapshot(&Settings(Some(reply.clone())), home).unwrap(), expected);
        }
        for usage in [Value::Null, json!({"calls":2}), json!({"calls":-1,"connectedMillis":1})] {
            let settings = Settings(Some(json!({"grokVoiceUsage": usage})));
            assert_eq!(grok_snapshot(&settings, home).unwrap(), json!({"provider":"grok", "voice":true, "grokVoiceUsage":null}));
        }
    }
}
