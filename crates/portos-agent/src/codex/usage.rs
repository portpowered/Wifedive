//! The app-server's single plan bucket. Keep only numbers, flags and known
//! reasons. The envelope can also contain account metadata and free text.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use super::{
    ClientInfo, Cmd, CodexBrain, CodexIo, Deadlines, Launch, Owner, Path, Reply, RpcError, Value, error_codes, json, typed, watch,
};
use tokio::time::timeout;

mod pending;
pub(super) use pending::{Input, Pending, next};

const READ: &str = "account/rateLimits/read";
const WITHIN: Duration = Duration::from_secs(4);

#[must_use]
pub fn unavailable() -> RpcError {
    typed(
        error_codes::UNAVAILABLE,
        "USAGE_UNAVAILABLE",
        "Plan usage is unavailable. Check that the droid is running and signed in to ChatGPT.",
    )
}

#[derive(Default)]
struct Source {
    brain: Weak<CodexBrain>,
    temporary: Option<Arc<Launch>>,
    signing_in: bool,
    revision: u64,
    has_full_read: bool,
    account: Account,
}

/// Clearing the visible snapshot during a sign-in check preserves these
/// flags until we know whether the credentials changed.
#[derive(Default)]
struct Account {
    rejected: bool,
    blocked: bool,
}

#[derive(Clone)]
pub(crate) struct Usage {
    source: Arc<Mutex<Source>>,
    latest: watch::Sender<Value>,
    reading: Arc<tokio::sync::Mutex<()>>,
    reread: Arc<AtomicBool>,
}

impl Usage {
    pub(crate) fn new() -> Self {
        Self { source: Arc::default(), latest: watch::channel(Value::Null).0, reading: Arc::default(), reread: Arc::default() }
    }

    pub(crate) fn watch(&self) -> watch::Receiver<Value> {
        self.latest.subscribe()
    }

    pub(crate) fn disconnect(&self) {
        let mut source = self.source.lock().unwrap_or_else(PoisonError::into_inner);
        source.brain = Weak::new();
        source.signing_in = false;
        self.invalidate(&mut source);
    }

    pub(crate) fn on_demand(&self, program: &Path, home: &Path, deadlines: Deadlines) {
        let client = ClientInfo::new("portos_agent", "Port OS agent", env!("CARGO_PKG_VERSION"));
        let launch = Launch { program: program.to_owned(), codex_home: home.to_owned(), client, deadlines };
        self.source.lock().unwrap_or_else(PoisonError::into_inner).temporary = Some(Arc::new(launch));
    }

    pub(crate) fn signing_in(&self) {
        let mut source = self.source.lock().unwrap_or_else(PoisonError::into_inner);
        source.signing_in = true;
        self.invalidate(&mut source);
    }

    fn invalidate(&self, source: &mut Source) {
        // Advance rather than reuse a revision an old request might still hold.
        source.revision += 1;
        source.has_full_read = false;
        self.latest.send_replace(Value::Null);
    }

    pub(crate) fn account_changed(&self) {
        let mut source = self.source.lock().unwrap_or_else(PoisonError::into_inner);
        source.account = Account::default();
        self.invalidate(&mut source);
        // During sign-in, after_login issues the first read itself.
        self.reread.store(!source.signing_in, Ordering::Relaxed);
    }

    pub(crate) fn sign_in_failed(&self, brain: Option<&Arc<CodexBrain>>) {
        let mut source = self.source.lock().unwrap_or_else(PoisonError::into_inner);
        source.signing_in = false;
        source.brain = brain.map_or_default(Arc::downgrade);
    }

    /// A pre-login result must never satisfy the first read for the new account.
    pub(crate) async fn after_login(&self, brain: &Arc<CodexBrain>, retire: bool) {
        let _read = self.reading.lock().await;
        {
            let mut source = self.source.lock().unwrap_or_else(PoisonError::into_inner);
            source.signing_in = false;
            source.account.rejected = false;
            source.brain = Arc::downgrade(brain);
        }
        let _ = self.read_brain(brain).await;
        if retire {
            self.source.lock().unwrap_or_else(PoisonError::into_inner).brain = Weak::new();
            brain.stop().await;
        }
    }

    fn cached(&self) -> Result<Value, RpcError> {
        self.latest.borrow().as_object().cloned().map(Value::Object).ok_or_else(unavailable)
    }

    pub(crate) async fn refresh(&self) -> Result<Value, RpcError> {
        // A focus event can arrive while the window's initial read is in flight.
        // Wait for the same result, including when a temporary child is starting.
        let Ok(_read) = self.reading.try_lock() else {
            let _finished = self.reading.lock().await;
            return self.cached();
        };
        let (brain, temporary, revision) = {
            let source = self.source.lock().unwrap_or_else(PoisonError::into_inner);
            if source.signing_in {
                return Err(unavailable());
            }
            (source.brain.upgrade(), source.temporary.clone(), source.revision)
        };
        if let Some(brain) = brain {
            return self.read_brain(&brain).await;
        }
        let result = temporary.as_ref().ok_or_else(unavailable)?.read_once().await;
        self.publish(revision, result)
    }

    async fn read_brain(&self, brain: &CodexBrain) -> Result<Value, RpcError> {
        let request = brain.ask(|reply| Cmd::Usage(self.clone(), reply));
        // A long text turn can still own the IO. Drop its queued read.
        match timeout(WITHIN + Duration::from_secs(1), request).await {
            Ok(result) => result.map_err(|_| unavailable()),
            Err(_) => self.cached(),
        }
    }

    pub(crate) fn rejected(&self) -> bool {
        self.source.lock().unwrap_or_else(PoisonError::into_inner).account.rejected
    }

    fn revision(&self) -> u64 {
        self.source.lock().unwrap_or_else(PoisonError::into_inner).revision
    }

    fn publish(&self, revision: u64, reply: Result<Value, ReadError>) -> Result<Value, RpcError> {
        let mut source = self.source.lock().unwrap_or_else(PoisonError::into_inner);
        if source.revision != revision || source.signing_in {
            return self.cached();
        }
        source.account.rejected = matches!(reply, Err(ReadError::Auth));
        let result = reply.ok().and_then(|v| {
            let mut new = snapshot(&v, &Value::Null)?;
            if source.account.blocked && new["allowed"] != true && v["rateLimits"]["limitReached"] != false {
                new["limitReached"] = Value::Bool(true);
            }
            source.account.blocked = new["limitReached"] == true;
            Some(new)
        });
        source.has_full_read = result.is_some();
        self.latest.send_replace(result.clone().unwrap_or_default());
        result.ok_or_else(unavailable)
    }

    pub(super) fn notification(&self, method: &str, params: &Value) {
        match method {
            "account/updated" if params["reason"] != "workspaceRoutingReady" => {
                self.account_changed();
            }
            "account/rateLimits/updated" => {
                let limits = &params["rateLimits"];
                if limits["limitId"].as_str().is_some_and(|id| id != "codex") {
                    return;
                }
                let mut source = self.source.lock().unwrap_or_else(PoisonError::into_inner);
                if source.signing_in {
                    return;
                }
                self.latest.send_if_modified(|last| {
                    let Some(mut new) = snapshot(params, last) else { return false };
                    source.revision += 1;
                    source.account.rejected = false;
                    // A rolling update can omit permission and the reason in both
                    // directions. Don't let an old permission hide a new limit.
                    let full = ["primary", "secondary"].iter().any(|key| limits[key]["usedPercent"].as_i64().is_some_and(|n| n >= 100));
                    let reached = full
                        || limits["rateLimitReachedType"].is_string()
                        || limits["limitReached"] == true
                        || limits["spendControlReached"] == true
                        || limits["credits"]["overageLimitReached"] == true;
                    source.account.blocked |= reached || new["limitReached"] == true || last["limitReached"] == true;
                    // Without a full read to merge into, the superseded reply
                    // may have been our only source of credits and reset times.
                    if !source.has_full_read || source.account.blocked {
                        self.reread.store(true, Ordering::Relaxed);
                    }
                    if source.account.blocked {
                        new["limitReached"] = Value::Bool(true);
                        if new["allowed"] == true {
                            new["allowed"] = Value::Null;
                        }
                    }
                    let changed = new != *last;
                    *last = new;
                    changed
                });
            }
            _ => {}
        }
    }
}

impl Launch {
    /// No event forwarder or restart policy for an account-only read.
    async fn read_once(&self) -> Result<Value, ReadError> {
        let (mut child, mut io) = self.start(self.deadlines.initialize).await.map_err(|_| ReadError::Unavailable)?;
        let read = async {
            let id = begin(&mut io)?;
            read_reply(&mut io, &id).await
        };
        let result = timeout(WITHIN.min(self.deadlines.request), read).await;
        let _ = child.shutdown(super::SHUTDOWN_WITHIN).await;
        result.map_err(|_| ReadError::Unavailable)?
    }
}

pub(super) enum ReadError {
    Auth,
    Unavailable,
}

fn begin(io: &mut CodexIo) -> Result<super::RequestId, ReadError> {
    io.begin_request(READ, &json!({"excludeResetCreditDetails": true})).map_err(|_| ReadError::Unavailable)
}

// Inspect the refusal only at the IO boundary. Generic JSON-RPC codes (even
// non-retryable ones) aren't evidence that the saved login was refused.
pub(super) fn auth_required(error: &codex_jsonrpc::RemoteError) -> bool {
    if error.retryable {
        return false;
    }
    let data = error.data.as_ref().unwrap_or(&Value::Null);
    let message = error.message.to_ascii_lowercase();
    // A proxy challenge says nothing about the user's ChatGPT credentials,
    // even when the wrapper also reports an authentication failure.
    let proxy = message.split(|c: char| !c.is_alphanumeric() && c != '_').any(|word| matches!(word, "407" | "proxy"));
    if error.code == 407 || data["httpStatusCode"] == 407 || proxy {
        return false;
    }
    error.code == 401
        || data["httpStatusCode"] == 401
        || data["codexErrorInfo"] == "unauthorized"
        || matches!(message.as_str(), "sign in" | "not logged in")
        || message.contains("authentication required to read rate limits")
        || wrapped_unauthorized(&message)
}

fn wrapped_unauthorized(message: &str) -> bool {
    // Require HTTP context for 401. A request number or duration alone cannot justify login.
    let mut words = message
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '.')
        .map(|word| word.trim_matches('.'))
        .filter(|w| !w.is_empty())
        .peekable();
    let (mut before, mut last) = ("", "");
    while let Some(word) = words.next() {
        if word == "401"
            && (matches!(last, "http" | "status" | "unauthorized")
                || matches!((before, last), ("status", "code") | ("http", "error" | "1.0" | "1.1" | "2" | "3"))
                || words.peek() == Some(&"unauthorized"))
        {
            return true;
        }
        (before, last) = (last, word);
    }
    false
}

async fn read_reply(io: &mut CodexIo, id: &super::RequestId) -> Result<Value, ReadError> {
    io.wait_reply_detailed(id)
        .await
        .map_err(|e| if e.remote.as_ref().is_some_and(auth_required) { ReadError::Auth } else { ReadError::Unavailable })
}

fn window(v: &Value, previous: &Value) -> Value {
    let Some(used) = v["usedPercent"].as_i64() else { return previous.clone() };
    json!({
        "usedPercent": used.clamp(0, 100),
        "windowDurationMins": v["windowDurationMins"].as_u64().or_else(|| previous["windowDurationMins"].as_u64()),
        "resetsAt": v["resetsAt"].as_i64().or_else(|| previous["resetsAt"].as_i64()),
    })
}

fn credits(v: &Value, previous: &Value) -> Value {
    if !v.is_object() {
        return previous.clone();
    }
    let balance = v["balance"].as_f64().or_else(|| v["balance"].as_str()?.parse::<f64>().ok()).filter(|n| n.is_finite());
    json!({
        "balance": balance.or_else(|| previous["balance"].as_f64()),
        "hasCredits": v["hasCredits"].as_bool().or_else(|| previous["hasCredits"].as_bool()),
        "unlimited": v["unlimited"].as_bool().or_else(|| previous["unlimited"].as_bool()),
        "overageLimitReached": v["overageLimitReached"].as_bool().or_else(|| previous["overageLimitReached"].as_bool()),
    })
}

/// A full read replaces the plan. Rolling notifications may omit a
/// window, credits or metadata. Never merge an unrelated model bucket.
fn snapshot(envelope: &Value, previous: &Value) -> Option<Value> {
    let v = &envelope["rateLimits"];
    if !v.is_object() {
        return None;
    }
    let primary = window(&v["primary"], &previous["primary"]);
    let secondary = window(&v["secondary"], &previous["secondary"]);
    let credits = credits(&v["credits"], &previous["credits"]);
    let spend = v["spendControlReached"].as_bool().or_else(|| previous["spendControlReached"].as_bool());
    let allowed = envelope["ordinaryUsageAllowed"].as_bool().or_else(|| v["allowed"].as_bool()).or_else(|| previous["allowed"].as_bool());
    let reason = v["rateLimitReachedType"]
        .as_str()
        .and_then(|s| match s {
            "rate_limit_reached"
            | "workspace_owner_credits_depleted"
            | "workspace_member_credits_depleted"
            | "workspace_owner_usage_limit_reached"
            | "workspace_member_usage_limit_reached" => Some(s),
            _ => None,
        })
        .or_else(|| previous["rateLimitReachedType"].as_str());
    let full = [&primary, &secondary].iter().any(|w| w["usedPercent"] == 100);
    let blocked = v["limitReached"].as_bool().unwrap_or(false)
        || reason.is_some()
        || spend == Some(true)
        || credits["overageLimitReached"] == true
        || allowed == Some(false)
        || (allowed.is_none() && full);
    if primary.is_null() && secondary.is_null() && credits.is_null() && !blocked && allowed.is_none() && spend.is_none() {
        return None;
    }
    Some(json!({
        "primary": primary, "secondary": secondary, "credits": credits,
        "allowed": allowed, "limitReached": blocked, "rateLimitReachedType": reason, "spendControlReached": spend,
    }))
}

#[cfg(test)]
mod tests;
