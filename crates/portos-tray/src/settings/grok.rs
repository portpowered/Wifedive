//! Grok authentication for both setup and settings. No credential goes into
//! the instance config, a command line, the page state or debug output.

use portos_config::Home;
use portos_plugin_host::SecretResolver as _;
use portos_runtime::FileSecrets;
use portos_voice::grok;
use serde_json::{Value, json};

use super::editable::GROK_KEY;
use crate::portos::{Cli, INSTANCE, Portos};

/// Setup always checks voice. Only Settings can propose a specific model
/// or an agent without speech. Resolve the selection on the worker thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    SetupVoice,
    SetupVoiceAndTasks,
    Settings(grok::Access),
}

impl Selection {
    pub(crate) fn setup(msg: &Value) -> Option<Self> {
        match msg.get("backgroundTasks") {
            // Earlier setup pages always enabled both capabilities.
            None | Some(Value::Bool(true)) => Some(Self::SetupVoiceAndTasks),
            Some(Value::Bool(false)) => Some(Self::SetupVoice),
            _ => None,
        }
    }

    /// Bind the provider to the check. Settings saves its draft separately.
    fn resolve(self, home: &Home) -> (grok::Access, Option<&'static str>) {
        match self {
            Self::SetupVoice => (grok::Access::Voice, Some("off")),
            Self::SetupVoiceAndTasks => {
                let config = crate::first_run::droid_config(home);
                let model = config.as_ref().and_then(|c| c.get("grok_agent_model")).and_then(Value::as_str).filter(|s| !s.is_empty());
                (grok::Access::Both(model.unwrap_or(grok::agent::DEFAULT_MODEL).into()), Some("auto"))
            }
            Self::Settings(access) => (access, None),
        }
    }
}

/// Explicit actions only. The page never supplies the OAuth client, the
/// verification URL or a token. Sign-out is a separate confirmed action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountAction {
    SignIn(Selection),
    Verify(Selection),
    Open,
    Cancel,
    Commit(u64),
    SignOut,
}

impl AccountAction {
    #[must_use]
    pub fn parse(msg: &Value) -> Option<Self> {
        Self::parse_with(msg, |msg| access(msg).map(Selection::Settings))
    }

    pub(crate) fn parse_setup(msg: &Value) -> Option<Self> {
        Self::parse_with(msg, Selection::setup).filter(|action| *action != Self::SignOut)
    }

    fn parse_with(msg: &Value, selection: impl FnOnce(&Value) -> Option<Selection>) -> Option<Self> {
        Some(match msg["cmd"].as_str()? {
            "grok-sign-in" => Self::SignIn(selection(msg)?),
            "grok-verify-account" => Self::Verify(selection(msg)?),
            "grok-open" => Self::Open,
            "grok-cancel" => Self::Cancel,
            "grok-commit" => Self::Commit(msg["request"].as_u64()?),
            "grok-sign-out" if msg["confirmed"] == true => Self::SignOut,
            _ => return None,
        })
    }
}

/// Settings describes the proposed selection.
pub(super) fn access(msg: &Value) -> Option<grok::Access> {
    let model = msg["agentModel"].as_str().filter(|s| !s.is_empty());
    capabilities(msg["speech"].as_bool()?, model)
}

fn capabilities(speech: bool, model: Option<&str>) -> Option<grok::Access> {
    match (speech, model) {
        (true, Some(model)) => Some(grok::Access::Both(model.into())),
        (true, None) => Some(grok::Access::Voice),
        (false, Some(model)) => Some(grok::Access::Agent(model.into())),
        (false, None) => None,
    }
}

// Credentials are stored independently of Save. Even if the user cancels
// the draft, a replacement must keep the saved voice and agent working.
// Only add checks that the draft does not already cover.
fn additional_access(home: &Home, account: bool, draft: &grok::Access) -> Option<grok::Access> {
    let config = crate::first_run::droid_config(home)?;
    let setting = |key: &str| config.get(key).and_then(Value::as_str).filter(|s| !s.is_empty());
    if (setting("grok_auth") == Some("account")) != account {
        return None;
    }
    let voice = setting("voice").unwrap_or("live");
    let delegate = setting("delegate_provider").unwrap_or("auto");
    let speech = voice == "grok" && !draft.checks().any(|check| check.is_none());
    let agent = match voice {
        "grok" => matches!(delegate, "auto" | "grok"),
        "live" | "off" => delegate == "grok",
        _ => false,
    };
    let model = setting("grok_agent_model").unwrap_or(grok::agent::DEFAULT_MODEL);
    let missing = capabilities(speech, (agent && !draft.checks().any(|check| check == Some(model))).then_some(model))?;
    let replacing =
        if account { grok::profile::account_set(&home.private_dir()) } else { FileSecrets::new(home).is_set(INSTANCE, GROK_KEY) };
    replacing.then_some(missing)
}

/// The grant stays in native memory until the initiating window acknowledges
/// this exact attempt. Cancelling or closing before then drops it unchanged.
pub struct Approved {
    grant: Option<grok::account::Account>,
    voices: Vec<String>,
    setup_delegate: Option<&'static str>,
}

// Check before resolving a credential, then again before committing it.
// A device-code prompt or key check can outlive the instance it started for.
fn droid_problem(home: &Home, account: bool) -> Option<Value> {
    if matches!(portos_config::droid_instance(home), Ok(Some(_))) {
        return None;
    }
    let mut problem = json!({"reason":"DROID_SETUP_FAILED","message":"Check this profile’s droid settings before using Grok credentials."});
    if account {
        problem["phase"] = json!("error");
        Some(json!({"grokAccount":problem}))
    } else {
        Some(json!({"grokKey":problem}))
    }
}

impl Approved {
    #[must_use]
    pub fn commit(self, home: &Home, portos: &dyn Portos) -> Value {
        if let Some(problem) = droid_problem(home, true) {
            return problem;
        }
        if let Some(grant) = self.grant
            && let Err(e) = grok::profile::save(&home.private_dir(), &grant)
        {
            return failure(&e);
        }
        match self.setup_delegate {
            Some(delegate) => activate_verified(portos, true, delegate),
            None => json!({"grokAccount":{"phase":"ready","voices":self.voices}}),
        }
    }
}

fn failure(e: &portos_voice::Error) -> Value {
    json!({"grokAccount":{"phase":"error","reason":e.reason(),"message":e.to_string()}})
}

/// The one-time user code and public verification page are all the UI
/// needs. A successful verification still needs a separate commit.
pub async fn authenticate(home: &Home, action: AccountAction, present: impl FnOnce(&str, &str)) -> Result<Approved, Value> {
    if let Some(problem) = droid_problem(home, true) {
        return Err(problem);
    }
    match action {
        AccountAction::Verify(selection) => verify_account_with(home, selection, grok::profile::validate_account_for).await,
        AccountAction::SignIn(selection) => sign_in(home, present, selection).await,
        _ => Err(portos_voice::Error::InvalidInput),
    }
    .map_err(|e| failure(&e))
}

async fn verify_account_with(
    home: &Home,
    selection: Selection,
    mut validate: impl AsyncFnMut(&std::path::Path, Option<&str>) -> Result<Vec<String>, portos_voice::Error>,
) -> Result<Approved, portos_voice::Error> {
    let (access, setup_delegate) = selection.resolve(home);
    let private = home.private_dir();
    let mut voices = Vec::new();
    for model in access.checks() {
        voices = validate(&private, model).await?;
    }
    Ok(Approved { grant: None, voices, setup_delegate })
}

#[must_use]
pub fn sign_out(home: &Home) -> Value {
    match grok::profile::sign_out(&home.private_dir()) {
        Ok(()) => json!({"grokAccount":{"phase":"signed-out"}}),
        Err(e) => failure(&e),
    }
}

/// Recheck the URL immediately before it can reach the browser.
#[must_use]
pub fn verification_url(url: &str) -> bool {
    crate::page::is_plain_https(url) && (url.starts_with("https://auth.x.ai/") || url.starts_with("https://accounts.x.ai/"))
}

async fn sign_in(home: &Home, present: impl FnOnce(&str, &str), selection: Selection) -> Result<Approved, portos_voice::Error> {
    let (access, setup_delegate) = selection.resolve(home);
    let client = grok::profile::client_id().ok_or(portos_voice::Error::ClientRefused)?;
    let device = grok::account::begin(client).await?;
    if !verification_url(&device.url) {
        return Err(portos_voice::Error::Protocol);
    }
    present(&device.url, &device.user_code);
    let mut account = device.poll().await?;
    if let Some(extra) = additional_access(home, true, &access) {
        (account, _) = grok::profile::verify_grant(account, &extra).await?;
    }
    let (account, voices) = grok::profile::verify_grant(account, &access).await?;
    Ok(Approved { grant: Some(account), voices, setup_delegate })
}

/// An IPC body or candidate key. The tray's event enum derives Debug.
#[derive(Clone, PartialEq, Eq)]
pub struct Private(String);

impl From<String> for Private {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl std::ops::Deref for Private {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Private {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[redacted]")
    }
}

/// A successful check is still provisional until its window claims the write.
/// Checking the saved key never puts a copy of it in the reply.
pub struct CheckedKey {
    replacement: Option<Private>,
    voices: Vec<String>,
    setup_delegate: Option<&'static str>,
}

/// Dropping this future cancels the check without touching the profile.
pub async fn verify_key(home: &Home, key: &Private, selection: Selection) -> Result<CheckedKey, Value> {
    if let Some(problem) = droid_problem(home, false) {
        return Err(problem);
    }
    verify_key_with(home, key, selection, grok::validate_for_async).await
}

async fn verify_key_with(
    home: &Home,
    candidate: &str,
    selection: Selection,
    mut validate: impl AsyncFnMut(&str, Option<&str>) -> Result<Vec<String>, portos_voice::Error>,
) -> Result<CheckedKey, Value> {
    let (access, setup_delegate) = selection.resolve(home);
    let candidate = candidate.trim();
    let existing;
    let (key, extra) = if candidate.is_empty() {
        existing = FileSecrets::new(home).get(INSTANCE, GROK_KEY).unwrap_or_default();
        (existing.as_str(), None)
    } else {
        (candidate, additional_access(home, false, &access))
    };
    let mut voices = Vec::new();
    for model in extra.iter().chain([&access]).flat_map(grok::Access::checks) {
        voices = validate(key, model).await.map_err(|e| json!({"grokKey":{"reason": e.reason(), "message": e.to_string()}}))?;
    }
    Ok(CheckedKey { replacement: (!candidate.is_empty()).then(|| Private(candidate.to_owned())), voices, setup_delegate })
}

impl CheckedKey {
    #[must_use]
    pub fn commit(self, home: &Home, cli: &Cli) -> Value {
        self.commit_with(home, cli, |key| cli.store_grok_key(key))
    }

    fn commit_with(self, home: &Home, portos: &dyn Portos, store: impl FnOnce(&str) -> std::io::Result<()>) -> Value {
        if let Some(problem) = droid_problem(home, false) {
            return problem;
        }
        let delegate = self.setup_delegate;
        let result = self.store(store);
        if let Some(delegate) = delegate
            && result["ok"] == true
        {
            activate_verified(portos, false, delegate)
        } else {
            json!({"grokKey": result})
        }
    }

    fn store(self, store: impl FnOnce(&str) -> std::io::Result<()>) -> Value {
        if self.replacement.is_some_and(|key| store(&key).is_err()) {
            return json!({"reason": "SETTINGS_NOT_SAVED", "message": "Could not store the xAI key in this Port OS profile."});
        }
        json!({"ok": true, "voices": self.voices})
    }
}

/// Apply the credential selection and provider together, only after verification.
#[must_use]
fn activate_verified(portos: &dyn Portos, account: bool, delegate: &str) -> Value {
    let auth = if account { "account" } else { "api_key" };
    let changes = serde_json::Map::from_iter([
        ("voice".into(), json!("grok")),
        ("grok_auth".into(), json!(auth)),
        ("delegate_provider".into(), json!(delegate)),
    ]);
    if let Err(failure) = super::save_droid(portos, &changes) {
        if account {
            return json!({"grokAccount":{"phase":"error","reason":failure["error"]["reason"],"message":failure["error"]["message"]}});
        }
        return json!({"grokKey": failure["error"]});
    }
    json!({"grokActivated": true, "standaloneVoice": true, "skipCodex": true})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::first_run::TEST_DROID;

    #[derive(Default)]
    struct Saves(std::cell::RefCell<Vec<Vec<String>>>);

    impl Portos for Saves {
        fn run(&self, args: &[&str]) -> std::io::Result<crate::portos::Output> {
            assert_eq!(&args[..4], ["--json", "agent", "settings", "set"]);
            let mut changes: Vec<_> = args[4..].iter().map(|arg| (*arg).to_owned()).collect();
            changes.sort();
            self.0.borrow_mut().push(changes);
            Ok(crate::portos::Output::default())
        }

        fn start_daemon(&self) -> std::io::Result<()> {
            panic!("verification should only save the selected provider")
        }
    }

    #[test]
    fn setup_and_settings_validate_every_requested_capability() {
        use grok::Access;
        let th = portos_testkit::TestHome::new();
        assert_eq!(Selection::SetupVoiceAndTasks.resolve(&th.home), (Access::Both(grok::agent::DEFAULT_MODEL.into()), Some("auto")));
        std::fs::create_dir_all(th.home.instances_dir()).unwrap();
        std::fs::write(th.home.instances_dir().join("agent.toml"), format!("{TEST_DROID}grok_agent_model = 'grok-custom'\n")).unwrap();
        assert_eq!(Selection::SetupVoiceAndTasks.resolve(&th.home), (Access::Both("grok-custom".into()), Some("auto")));
        assert_eq!(Selection::SetupVoice.resolve(&th.home), (Access::Voice, Some("off")));
        let model = "grok-4.7";
        for (speech, agent, expected) in [
            (true, None, Access::Voice),
            (true, Some(model), Access::Both(model.into())),
            (false, Some(model), Access::Agent(model.into())),
        ] {
            let request = json!({"cmd":"grok-sign-in","speech":speech,"agentModel":agent});
            assert_eq!(access(&request), Some(expected.clone()));
            assert_eq!(AccountAction::parse(&request), Some(AccountAction::SignIn(Selection::Settings(expected))));
        }
        assert!(access(&json!({"speech":false})).is_none());
    }

    #[tokio::test]
    async fn setup_commits_only_the_delegate_verified_with_the_key_or_account() {
        let th = portos_testkit::TestHome::new();
        std::fs::create_dir_all(th.home.instances_dir()).unwrap();
        std::fs::write(th.home.instances_dir().join("agent.toml"), format!("{TEST_DROID}grok_agent_model = 'grok-custom'\n")).unwrap();
        let activated = json!({"grokActivated":true, "standaloneVoice":true, "skipCodex":true});
        for (selection, expected, delegate) in [
            (Selection::SetupVoice, vec![None], "off"),
            (Selection::SetupVoiceAndTasks, vec![Some("grok-custom".to_owned()), None], "auto"),
        ] {
            let saves = Saves::default();
            let mut key_checks = Vec::new();
            let key = verify_key_with(&th.home, "new", selection.clone(), async |_, model: Option<&str>| {
                key_checks.push(model.map(str::to_owned));
                Ok(vec!["eve".into()])
            })
            .await
            .unwrap();
            assert_eq!(key_checks, expected);
            let mut account_checks = Vec::new();
            let approved = verify_account_with(&th.home, selection, async |_, model: Option<&str>| {
                account_checks.push(model.map(str::to_owned));
                Ok(vec!["eve".into()])
            })
            .await
            .unwrap();
            assert_eq!(account_checks, expected);
            assert_eq!(key.commit_with(&th.home, &saves, |_| Ok(())), activated);
            assert_eq!(approved.commit(&th.home, &saves), activated);
            let changes = |auth: &str| vec![format!("delegate_provider={delegate}"), format!("grok_auth={auth}"), "voice=grok".to_owned()];
            assert_eq!(*saves.0.borrow(), [changes("api_key"), changes("account")]);
        }
    }

    #[tokio::test]
    async fn a_voice_only_draft_cannot_replace_the_saved_delegates_key_with_a_restricted_key() {
        use grok::Access;
        let th = portos_testkit::TestHome::new();
        let home = &th.home;
        std::fs::create_dir_all(home.instances_dir()).unwrap();
        std::fs::write(home.instances_dir().join("agent.toml"), format!("{TEST_DROID}voice = 'grok'\n")).unwrap();
        let validate = async |_: &str, model: Option<&str>| {
            if model.is_some() { Err(portos_voice::Error::AgentRefused) } else { Ok(vec!["eve".into()]) }
        };
        // A first-time user can explicitly choose voice only.
        assert!(verify_key_with(home, "first", Selection::SetupVoice, validate).await.is_ok());
        let refused = verify_key_with(home, "first", Selection::SetupVoiceAndTasks, validate).await.err().unwrap();
        assert_eq!(refused["grokKey"]["reason"], "GROK_AGENT_REFUSED");
        let dir = home.private_dir().join("secrets/agent");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(GROK_KEY), "working").unwrap();
        // Checking the existing credential has no write to protect.
        for selection in [Selection::SetupVoice, Selection::Settings(Access::Voice)] {
            assert!(verify_key_with(home, "", selection.clone(), validate).await.is_ok());
            let refused = verify_key_with(home, "replacement", selection, validate).await.err().unwrap();
            assert_eq!(refused["grokKey"]["reason"], "GROK_AGENT_REFUSED");
        }
        assert_eq!(FileSecrets::new(home).get(INSTANCE, GROK_KEY).unwrap(), "working");
    }

    #[test]
    fn replacements_preserve_only_the_active_accounts_missing_capabilities() {
        use grok::Access;
        let th = portos_testkit::TestHome::new();
        let home = &th.home;
        std::fs::create_dir_all(home.instances_dir()).unwrap();
        let configure = |options: &str| {
            let config = format!("{TEST_DROID}grok_auth = 'account'\ngrok_agent_model = 'grok-4.5'\n{options}\n");
            std::fs::write(home.instances_dir().join("agent.toml"), config).unwrap();
        };
        configure("voice = 'grok'");
        assert_eq!(additional_access(home, true, &Access::Voice), None);
        let grant = grok::account::Account {
            id: "test".into(),
            client_id: "test".into(),
            access_token: "test-bearer".into(),
            refresh_token: "test-refresh".into(),
            expires_at: u64::MAX,
        };
        grok::profile::save(&home.private_dir(), &grant).unwrap();
        let old = Access::Agent("grok-4.5".into());
        let next = Access::Agent("grok-4.7".into());
        assert_eq!(additional_access(home, true, &Access::Voice), Some(old.clone()));
        assert_eq!(additional_access(home, true, &old), Some(Access::Voice));
        assert_eq!(additional_access(home, true, &next), Some(Access::Both("grok-4.5".into())));
        assert_eq!(additional_access(home, true, &Access::Both("grok-4.5".into())), None);
        for voice in ["off", "live"] {
            configure(&format!("voice = '{voice}'\ndelegate_provider = 'grok'"));
            assert_eq!(additional_access(home, true, &next), Some(old.clone()));
        }
        configure("voice = 'grok'\ndelegate_provider = 'chatgpt'");
        assert_eq!(additional_access(home, true, &next), Some(Access::Voice));
        configure("voice = 'live'");
        assert_eq!(additional_access(home, true, &next), None);
    }

    #[test]
    fn only_committed_grants_are_saved_and_the_page_gets_no_tokens() {
        let th = portos_testkit::TestHome::new();
        let private = th.home.private_dir();
        let approved = || Approved {
            grant: Some(grok::account::Account {
                id: "test".into(),
                client_id: "test".into(),
                access_token: "test-bearer".into(),
                refresh_token: "test-refresh".into(),
                expires_at: u64::MAX,
            }),
            voices: vec!["eve".into()],
            setup_delegate: None,
        };
        drop(approved());
        assert!(!grok::profile::account_set(&private));
        let saves = Saves::default();
        th.add_mock_instance("agent", "");
        let refused = approved().commit(&th.home, &saves);
        assert_eq!(refused["grokAccount"]["phase"], "error");
        assert_eq!(refused["grokAccount"]["reason"], "DROID_SETUP_FAILED");
        assert!(!grok::profile::account_set(&private));
        let key = CheckedKey { replacement: Some("test".to_owned().into()), voices: vec![], setup_delegate: Some("off") };
        let refused = key.commit_with(&th.home, &saves, |_| panic!("cannot save a key for a foreign plugin"));
        assert_eq!(refused["grokKey"]["reason"], "DROID_SETUP_FAILED");

        std::fs::write(th.home.instances_dir().join("agent.toml"), TEST_DROID).unwrap();
        let state = approved().commit(&th.home, &saves);
        assert!(saves.0.borrow().is_empty());
        assert!(grok::profile::account_set(&private));
        assert_eq!(state, json!({"grokAccount":{"phase":"ready","voices":["eve"]}}));
        assert_eq!(sign_out(&th.home), json!({"grokAccount":{"phase":"signed-out"}}));
        assert!(!grok::profile::account_set(&private));
    }

    #[test]
    fn only_native_xai_links_can_open_and_sign_out_requires_confirmation() {
        assert!(verification_url("https://auth.x.ai/device"));
        assert!(verification_url("https://accounts.x.ai/device?user_code=EXAMPLE"));
        for url in ["http://auth.x.ai/", "https://auth.x.ai.evil.test/", "https://auth.x.ai@evil.test/", "https://auth.x.ai/ bad"] {
            assert!(!verification_url(url));
        }
        assert_eq!(AccountAction::parse(&json!({"cmd":"grok-open", "url":"https://elsewhere.test"})), Some(AccountAction::Open));
        assert_eq!(AccountAction::parse(&json!({"cmd":"grok-commit"})), None);
        assert_eq!(AccountAction::parse(&json!({"cmd":"grok-sign-out"})), None);
        assert_eq!(AccountAction::parse(&json!({"cmd":"grok-sign-out", "confirmed":true})), Some(AccountAction::SignOut));
    }

    #[tokio::test]
    async fn stores_a_verified_key_through_the_cli_and_checks_it_again_without_rewriting() {
        let th = portos_testkit::TestHome::new();
        let cli = Cli { exe: portos_testkit::workspace_bin("portos"), home_arg: Some(th.path().into()), home: th.path().into() };
        let validate = async |key: &str, model: Option<&str>| {
            assert_eq!(key, "test-replacement");
            assert_eq!(model, None);
            Ok(vec!["eve".to_owned()])
        };
        let selection = Selection::Settings(grok::Access::Voice);
        let checked = verify_key_with(&th.home, "test-replacement", selection.clone(), validate).await.unwrap();
        assert!(!FileSecrets::new(&th.home).is_set(INSTANCE, GROK_KEY));
        let stored = checked.store(|key| cli.store_grok_key(key));
        assert_eq!(stored["ok"], true, "{stored}");
        let read = verify_key_with(&th.home, "", selection, validate).await.unwrap().store(|_| panic!("rewrote the saved key"));
        assert_eq!(read, stored);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let path = th.home.private_dir().join("secrets").join(INSTANCE).join(GROK_KEY);
            assert_eq!(std::fs::metadata(path).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[tokio::test]
    async fn verifies_before_replacing_and_never_returns_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path());
        let input = Private::from("fake-api-key".to_owned());
        assert!(!format!("{input:?}").contains("fake-api-key"));
        let selection = Selection::Settings(grok::Access::Voice);
        let rejected =
            verify_key_with(&home, &input, selection.clone(), async |_, _| Err(portos_voice::Error::Rejected)).await.err().unwrap();
        assert_eq!(rejected["grokKey"]["reason"], "GROK_KEY_REJECTED");
        assert!(!rejected.to_string().contains("fake-api-key"));
        let checked = || verify_key_with(&home, &input, selection.clone(), async |_, _| Ok(vec!["eve".into()]));
        let failed = checked().await.unwrap().store(|_| Err(std::io::Error::other("fake-api-key")));
        assert_eq!(failed["reason"], "SETTINGS_NOT_SAVED");
        assert!(!failed.to_string().contains("fake-api-key"));
        let mut saved = None;
        let accepted = checked().await.unwrap().store(|key| {
            saved = Some(key.to_owned());
            Ok(())
        });
        assert_eq!(accepted, json!({"ok": true, "voices": ["eve"]}));
        assert_eq!(saved.as_deref(), Some("fake-api-key"));
    }
}
