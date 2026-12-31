//! A sign-in belongs to its window. Dropping the window or cancelling the
//! flow aborts polling and invalidates queued replies, including approvals.
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use super::{Tray, User, Value, json, open_url};
use portos_tray::settings::grok::{self, AccountAction, Approved, Private};
use tokio_util::sync::CancellationToken;

static NEXT: AtomicU64 = AtomicU64::new(1);

/// One credential operation for this tray's profile, across both windows.
/// During verification only the window owns the permit. A write takes a
/// strong reference until it finishes, even if the window closes meanwhile.
#[derive(Default)]
pub(super) struct Jobs(Weak<()>);

impl Jobs {
    fn begin(&mut self) -> Option<Job> {
        if self.0.upgrade().is_some() {
            return None;
        }
        let job = Job::new();
        self.0 = Arc::downgrade(&job.permit);
        Some(job)
    }
}

pub(super) struct Job {
    id: u64,
    permit: Arc<()>,
    cancel: CancellationToken,
    url: Option<Private>,
    approved: Option<Approved>,
    committing: bool,
}

impl Job {
    fn new() -> Self {
        Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            permit: Arc::new(()),
            cancel: CancellationToken::new(),
            url: None,
            approved: None,
            committing: false,
        }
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

fn finish_key<T>(permit: &Weak<()>, result: Result<T, Value>, commit: impl FnOnce(T) -> Value) -> Option<Value> {
    // Claim the write atomically with respect to closing the window. A
    // cancellation flag checked before storing would leave a race here.
    let _writing = permit.upgrade()?;
    Some(match result {
        Ok(checked) => commit(checked),
        Err(state) => state,
    })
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

    pub(super) fn grok_key(&mut self, setup: Option<u64>, key: Private, access: Option<portos_voice::grok::Access>) {
        if self.grok_job(setup).is_none() {
            return;
        }
        let Some(job) = self.grok_jobs.begin() else {
            self.grok_state(setup, &json!({"grokKey":{"message":"Finish or cancel the other Grok sign-in first."}}));
            return;
        };
        let id = job.id;
        let stop = job.cancel.clone();
        let permit = Arc::downgrade(&job.permit);
        let Some(slot) = self.grok_job(setup) else { return };
        *slot = Some(job);
        let (cli, home, proxy, runtime) = (self.cli.clone(), self.home.clone(), self.proxy.clone(), self.runtime.clone());
        self.runtime.spawn_blocking(move || {
            let check = grok::verify_key(&home, &key, access);
            let Some(result) = runtime.block_on(stop.run_until_cancelled(check)) else { return };
            if let Some(state) = finish_key(&permit, result, |verified| verified.commit(&cli, setup.is_some())) {
                proxy.send(User::Grok(Update { id, setup, state, approved: None }));
            }
        });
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
                let Some(job) = slot.as_mut() else { return };
                let Some(approved) = job.commit(id) else { return };
                let writing = Arc::clone(&job.permit);
                let (cli, home, proxy) = (self.cli.clone(), self.home.clone(), self.proxy.clone());
                self.runtime.spawn_blocking(move || {
                    let state = approved.commit(&home, setup.map(|_| &cli));
                    drop(writing);
                    proxy.send(User::Grok(Update { id, setup, state, approved: None }));
                });
                return;
            }
            _ => {}
        }
        let Some(mut job) = self.grok_jobs.begin() else {
            let state = json!({"grokAccount":{"phase":"error","message":"Finish or cancel the other Grok sign-in first."}});
            self.grok_state(setup, &state);
            return;
        };
        job.committing = action == AccountAction::SignOut;
        let writing = job.committing.then(|| Arc::clone(&job.permit));
        let id = job.id;
        let stop = job.cancel.clone();
        let (home, proxy, runtime) = (self.home.clone(), self.proxy.clone(), self.runtime.clone());
        self.runtime.spawn_blocking(move || {
            if let Some(writing) = writing {
                let state = grok::sign_out(&home);
                drop(writing);
                proxy.send(User::Grok(Update { id, setup, state, approved: None }));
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

    #[test]
    fn a_late_key_check_after_reopening_cannot_write_or_reply_to_the_new_window() {
        let mut jobs = Jobs::default();
        let old = jobs.begin().unwrap();
        let stale = Arc::downgrade(&old.permit);
        let stop = old.cancel.clone();
        assert!(jobs.begin().is_none(), "a second window must wait");
        drop(old);
        assert!(stop.is_cancelled());

        let next = jobs.begin().unwrap();
        let mut stored = None;
        let mut save = |key| {
            stored = Some(key);
            json!({"grokKey":{"ok":true}})
        };
        assert!(finish_key(&Arc::downgrade(&next.permit), Ok("second"), &mut save).is_some());
        assert!(finish_key(&stale, Ok("first"), &mut save).is_none());
        assert!(finish_key(&stale, Err(json!({"grokKey":{"message":"late failure"}})), &mut save).is_none());
        assert_eq!(stored, Some("second"));
    }

    #[test]
    fn closing_during_a_write_keeps_both_sign_in_paths_busy_until_it_finishes() {
        let mut jobs = Jobs::default();
        let job = jobs.begin().unwrap();
        let permit = Arc::downgrade(&job.permit);
        let failure = json!({"grokKey":{"message":"could not save"}});
        let result = finish_key(&permit, Ok(()), |()| {
            drop(job);
            assert!(jobs.begin().is_none());
            failure.clone()
        });
        assert_eq!(result, Some(failure));
        assert!(jobs.begin().is_some(), "a failed write leaves the profile available for retry");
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
