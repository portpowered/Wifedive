//! One optional account request shares the call's IO. Its deadline never
//! restarts Codex, and a replacement connection never inherits its ID.
use super::{CodexIo, Owner, ReadError, Reply, Usage, Value, WITHIN, begin, read_reply};
use codex_jsonrpc::{Error, Message, RequestId};
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::time::{Instant, timeout_at};

pub(in crate::codex) struct Pending {
    id: RequestId,
    revision: u64,
    deadline: Instant,
    reply: Option<Reply<Value>>,
}

pub(in crate::codex) enum Input {
    Event(Result<Message, Error>),
    Usage(Result<Value, ReadError>),
}

/// `RpcIo` has two cancellation-safe waits on the same mutable transport.
/// Probe the reply first, then drain events immediately. The event wait can
/// itself buffer a reply, so recheck it within one short tick while pending.
pub(in crate::codex) async fn next(io: &mut CodexIo, pending: Option<&Pending>) -> Input {
    let Some(read) = pending else { return Input::Event(io.next_event().await) };
    loop {
        tokio::select! {
            biased;
            result = read_reply(io, &read.id) => return Input::Usage(result),
            () = std::future::ready(()) => {}
        }
        let now = Instant::now();
        if now >= read.deadline {
            io.cancel(&read.id);
            return Input::Usage(Err(ReadError::Unavailable));
        }
        if let Ok(event) = timeout_at(read.deadline.min(now + Duration::from_millis(20)), io.next_event()).await {
            return Input::Event(event);
        }
    }
}

impl Owner {
    pub(in crate::codex) fn request_usage(&mut self, usage: Usage, reply: Reply<Value>) {
        if reply.is_closed() {
            return;
        }
        if let Some(read) = &mut self.usage_read {
            // Refresh callers already share a lock. This joins a read
            // initiated by a notification, or replaces a cancelled waiter.
            if read.revision != usage.revision() {
                usage.reread.store(true, Ordering::Relaxed);
            }
            read.reply = Some(reply);
        } else {
            self.tools.usage = Some(usage);
            self.begin_usage(Some(reply));
        }
    }

    fn begin_usage(&mut self, reply: Option<Reply<Value>>) {
        let Some(usage) = &self.tools.usage else { return };
        let revision = usage.revision();
        let Ok(id) = begin(&mut self.io) else {
            self.complete_usage(revision, reply, Err(ReadError::Unavailable));
            return;
        };
        let deadline = Instant::now() + WITHIN.min(self.launch.deadlines.request);
        self.usage_read = Some(Pending { id, revision, deadline, reply });
    }

    pub(in crate::codex) fn check_usage(&mut self) {
        if self.alive && self.usage_read.is_none() && self.take_reread() {
            self.begin_usage(None);
        }
    }

    fn take_reread(&self) -> bool {
        self.tools.usage.as_ref().is_some_and(|u| u.reread.swap(false, Ordering::Relaxed))
    }

    pub(in crate::codex) fn cancel_usage(&mut self) {
        if let Some(read) = self.usage_read.take() {
            self.io.cancel(&read.id);
            self.complete_usage(read.revision, read.reply, Err(ReadError::Unavailable));
        }
    }

    pub(in crate::codex) fn finish_usage(&mut self, value: Result<Value, ReadError>) {
        let Some(read) = self.usage_read.take() else { return };
        // A request sent before the notification cannot settle it. Coalesce
        // all such updates into one follow-up without publishing stale data.
        if self.take_reread() {
            self.begin_usage(read.reply);
        } else {
            self.complete_usage(read.revision, read.reply, value);
        }
    }

    fn complete_usage(&self, revision: u64, reply: Option<Reply<Value>>, value: Result<Value, ReadError>) {
        if let Some(usage) = &self.tools.usage {
            let result = usage.publish(revision, value);
            if let Some(reply) = reply {
                let _ = reply.send(result);
            }
        }
    }
}
