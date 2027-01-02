//! What is ordered from whoever writes the apps, and what comes back. Nothing here knows how they are made.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use crate::app::Asks;

/// An app that is to be made or changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Order {
    /// What the droid wrote that it is to do, or what is to change.
    pub request: String,
    /// The app as it is, when it is to be changed.
    pub present: Option<Present>,
}

/// An app as it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Present {
    pub name: String,
    pub source: String,
    /// What it keeps.
    pub saved: Option<String>,
    /// Why it stopped, if it did.
    pub failed: Option<String>,
}

/// An app that was made and has passed [`crate::try_out`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Built {
    pub name: String,
    pub source: String,
}

/// What is heard of an order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum News {
    /// What is done now.
    Doing(String),
    /// The app, or why there is none, in words for the droid.
    Done(Result<Built, String>),
}

/// Who makes apps, and answers their questions. An order is made on a thread of its own; when it was too much or took
/// too long is for the maker to say.
pub trait Maker: Asks {
    fn make(&self, order: Order, site: Site);
}

/// An order that is being made. Dropping it calls it off.
pub struct Job {
    news: Receiver<News>,
    off: Arc<AtomicBool>,
}

/// The maker's end of a [`Job`].
pub struct Site {
    tell: Sender<News>,
    off: Arc<AtomicBool>,
}

impl Job {
    #[must_use]
    pub fn new() -> (Job, Site) {
        let (tell, news) = channel();
        let off = Arc::<AtomicBool>::default();
        (Job { news, off: Arc::clone(&off) }, Site { tell, off })
    }

    /// What came since the last time. A maker that is gone has made nothing.
    #[must_use]
    pub fn hear(&self) -> Option<News> {
        use std::sync::mpsc::TryRecvError;
        match self.news.try_recv() {
            Ok(news) => Some(news),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(News::Done(Err("It was broken off. Nothing was changed".into()))),
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.off.store(true, Ordering::Relaxed);
    }
}

impl Site {
    /// Nobody waits for it any more.
    #[must_use]
    pub fn called_off(&self) -> bool {
        self.off.load(Ordering::Relaxed)
    }

    pub fn doing(&self, what: impl Into<String>) {
        let _ = self.tell.send(News::Doing(what.into()));
    }

    pub fn done(self, result: Result<Built, String>) {
        let _ = self.tell.send(News::Done(result));
    }
}
