//! The tabs an agent uses beside its device.
//!
//! The desktop panel (`skydive-cli`) and the droid runner show the same tabs. What they share is
//! here: drawing ([`canvas`], [`font`]), the tab bar ([`tabs`]), the [`piano`] with the [`mixer`]
//! that plays it through a camera's speaker, the [`notes`] page over a [`notebook`], and the page
//! where an agent changes what it is told ([`me`]).
//!
//! A page draws into the area it is given and answers with the regions that can be clicked, each
//! with its own command. The program keeps the window, the device, the pointer and the files, and
//! hands a page the command that was clicked. A new tab is a page here and an entry in the list of
//! tabs of each program that offers it.
#![forbid(unsafe_code)]

pub mod canvas;
pub mod files;
pub mod font;
pub mod me;
pub mod mixer;
pub mod notebook;
pub mod notes;
pub mod piano;
pub mod sounds;
pub mod tabs;

/// A place in a list as a coordinate factor. The lists of a page are short.
fn small(i: usize) -> u32 {
    u32::try_from(i).unwrap_or_default()
}
