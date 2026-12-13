//! What the tray launcher (`portos-tray`) does that needs no window: start
//! Port OS ([`portos`]), the setup page's steps ([`first_run`]), its sign-in
//! to Port OS ([`cloud`]) and agents ([`agents`]), the Droid settings window ([`settings`]), and the pages'
//! files ([`page`]). The binary adds the icon,
//! its menu and the window on Windows and macOS; the tests drive these
//! directly, with the page in a headless browser.

pub mod agents;
pub mod cloud;
pub mod first_run;
pub mod page;
pub mod portos;
pub mod settings;
