//! A sign-in belongs to its window. Dropping the window or cancelling the
//! flow aborts polling and invalidates queued replies, including approvals.
use std::sync::atomic::{AtomicU64, Ordering};

use super::{Tray, User, Value, json, open_url};
use portos_tray::settings::grok::{self, AccountAction, Approved, Private};
use tokio_util::sync::CancellationToken;

static NEXT: AtomicU64 = AtomicU64::new(1);

pub(super) struct Job {
    id: u64,
    cancel: CancellationToken,
    url: Option<Private>,
    approved: Option<Approved>,
    committing: bool,
}

impl Job {
    fn new() -> Self {
        Self { id: NEXT.fetch_add(1, Ordering::Relaxed), cancel: CancellationToken::new(), url: None, approved: None, committing: false }
    }

    fn commit(&mut self, id: u64) -> Option<Approved> {
        if id != self.id || self.committing {
            return None;
        }
        let approved = self.approved.take()?;
        self.committing = true;
        Some(approved)
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

pub(super) struct Update {
    id: u64,
    setup: Option<u64>,
    state: Value,
    approved: Option<Approved>,
}

impl std::fmt::Debug for Update {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Grok account update [redacted]")
    }
}

impl Tray {
    fn grok_job(&mut self, setup: Option<u64>) -> Option<&mut Option<Job>> {
        match setup {
            Some(from) if self.setup_commands.is_current(from) => self.setup.as_mut().map(|w| &mut w.grok),
            Some(_) => None,
            None => self.settings.as_mut().map(|w| &mut w.grok),
        }
    }

    pub(super) fn grok_action(&mut self, setup: Option<u64>, action: AccountAction) {
        let Some(slot) = self.grok_job(setup) else { return };
        match action {
            AccountAction::Open => {
                if let Some(url) = slot.as_ref().and_then(|job| job.url.as_deref()) {
                    open_url(url);
                }
                return;
            }
            AccountAction::Cancel => {
                if !slot.as_ref().is_some_and(|job| job.committing) {
                    *slot = None;
                }
                return;
            }
            AccountAction::Commit(id) => {
                let Some(approved) = slot.as_mut().and_then(|job| job.commit(id)) else { return };
                let (cli, home, proxy) = (self.cli.clone(), self.home.clone(), self.proxy.clone());
                self.runtime.spawn_blocking(move || {
                    let state = approved.commit(&home, setup.map(|_| &cli));
                    proxy.send(User::Grok(Update { id, setup, state, approved: None }));
                });
                return;
            }
            _ => {}
        }
        if self.settings.as_ref().is_some_and(|w| w.grok.is_some()) || self.setup.as_ref().is_some_and(|w| w.grok.is_some()) {
            let state = json!({"grokAccount":{"phase":"error","message":"Finish or cancel the other Grok sign-in first."}});
            self.grok_state(setup, &state);
            return;
        }
        let mut job = Job::new();
        job.committing = action == AccountAction::SignOut;
        let id = job.id;
        let stop = job.cancel.clone();
        let (home, proxy, runtime) = (self.home.clone(), self.proxy.clone(), self.runtime.clone());
        self.runtime.spawn_blocking(move || {
            if action == AccountAction::SignOut {
                proxy.send(User::Grok(Update { id, setup, state: grok::sign_out(&home), approved: None }));
                return;
            }
            let poll = grok::authenticate(&home, action, |url, code| {
                let state = json!({"grokAccount":{"phase":"device","url":url,"code":code}});
                proxy.send(User::Grok(Update { id, setup, state, approved: None }));
            });
            let Some(result) = runtime.block_on(stop.run_until_cancelled(poll)) else { return };
            let (state, approved) = match result {
                Ok(grant) => (json!({"grokAccount":{"phase":"approved","request":id}}), Some(grant)),
                Err(state) => (state, None),
            };
            proxy.send(User::Grok(Update { id, setup, state, approved }));
        });
        if let Some(slot) = self.grok_job(setup) {
            *slot = Some(job);
        }
    }

    pub(super) fn grok_update(&mut self, update: Update) {
        let Some(slot) = self.grok_job(update.setup) else { return };
        let Some(job) = slot.as_mut().filter(|job| job.id == update.id) else { return };
        let account = &update.state["grokAccount"];
        if account["phase"] == "device" {
            let Some(url) = account["url"].as_str().filter(|url| grok::verification_url(url)) else { return };
            job.url = Some(url.to_owned().into());
            open_url(url);
        } else if update.approved.is_some() {
            job.url = None;
            job.approved = update.approved;
        } else {
            *slot = None;
        }
        self.grok_state(update.setup, &update.state);
    }

    fn grok_state(&mut self, setup: Option<u64>, state: &Value) {
        match setup {
            Some(from) => self.new_page_state(from, state),
            None => self.settings_state(state),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_do_not_print_login_codes() {
        let event = User::Grok(Update { id: 1, setup: None, state: json!({"grokAccount":{"code":"test-code"}}), approved: None });
        assert!(!format!("{event:?}").contains("test-code"));
    }

    #[tokio::test]
    async fn closing_the_sign_in_drops_the_poll_and_invalidates_queued_approvals() {
        let old = Job::new();
        let id = old.id;
        let cancel = old.cancel.clone();
        let poll = cancel.run_until_cancelled(std::future::pending::<()>());
        drop(old);
        assert_eq!(tokio::time::timeout(std::time::Duration::from_secs(2), poll).await.unwrap(), None);
        let mut next = Job::new();
        assert_ne!(next.id, id);
        assert!(next.commit(id).is_none());
        assert!(next.commit(next.id).is_none(), "the browser cannot invent an approval");
    }
}
