//! The Droid settings window's side of the tray: opening it (at its screen
//! section for **Screen...**), its state and its commands.

use super::{EventLoopWindowTarget, Instant, Tray, User, Value, View, log, open_url, settings, windows};

impl Tray {
    /// Opens the Droid settings window, or brings it forward; `screen`: at its screen section
    /// (**Screen...**: change or revoke the display grant).
    pub(super) fn open_settings(&mut self, target: &EventLoopWindowTarget<User>, screen: bool) {
        if let Some(open) = &self.settings {
            open.window.set_minimized(false);
            open.window.set_focus();
            if screen {
                let _ = open.webview.evaluate_script("window.PortosWifediveSettings && window.PortosWifediveSettings.focusScreen()");
            }
            return;
        }
        let asked = Instant::now();
        match windows::open_settings(target, &self.proxy, &self.agents, &self.home, screen) {
            Ok(mut window) => {
                window.asked = asked;
                self.timing("the window is up", asked);
                self.settings = Some(window);
            }
            Err(e) => log(&self.home, &format!("cannot open the settings window: {e}")),
        }
    }

    /// The settings window's state, read again (on a worker thread).
    pub(super) fn load_settings(&self) {
        let Some(open) = &self.settings else { return };
        self.timing("its page asks for the settings", open.asked);
        let (cli, home, agents, proxy) = (self.cli.clone(), self.home.clone(), self.agents.clone(), self.proxy.clone());
        std::thread::spawn(move || {
            let read = Instant::now();
            let state = settings::load(&cli, &home, &agents);
            log(&home, &format!("settings: reading them took {} ms", read.elapsed().as_millis()));
            proxy.send(User::SettingsState(state));
        });
    }

    /// One step of opening the settings window, in `tray.log`: how long
    /// after it was asked for, and how long after the tray started (a slow
    /// window right after a start is the tray, the daemon or the droid
    /// still starting).
    fn timing(&self, step: &str, asked: Instant) {
        let (since, started) = (asked.elapsed().as_millis(), self.started.elapsed().as_millis());
        log(&self.home, &format!("settings: {step} after {since} ms ({started} ms after the tray started)"));
    }

    pub(super) fn settings_command(&mut self, body: &str, target: &EventLoopWindowTarget<User>) {
        let Some(command) = settings::Command::parse(body) else { return };
        match command {
            settings::Command::Load => self.load_settings(),
            settings::Command::ComputerAccess(action) => {
                let (cli, proxy) = (self.cli.clone(), self.proxy.clone());
                std::thread::spawn(move || proxy.send(User::SettingsState(settings::computer::run(&cli, &action))));
            }
            settings::Command::GrokAccount(action) => self.grok_action(None, action),
            settings::Command::GrokKey(key, access) => {
                let (cli, home, proxy) = (self.cli.clone(), self.home.clone(), self.proxy.clone());
                std::thread::spawn(move || {
                    proxy.send(User::SettingsState(settings::grok::verify_for(&cli, &home, &key, &access)));
                });
            }
            settings::Command::ForgetHistory => {
                let (cli, proxy) = (self.cli.clone(), self.proxy.clone());
                std::thread::spawn(move || proxy.send(User::SettingsState(portos_tray::wifedive_settings::forget_history(&cli))));
            }
            settings::Command::DeleteData => {
                let (cli, proxy, timings) = (self.cli.clone(), self.proxy.clone(), self.timings_cache.clone());
                std::thread::spawn(move || {
                    let result = portos_tray::wifedive_settings::delete_data(&cli);
                    // The Call timings pages worked out from the recordings go with them.
                    timings.forget();
                    proxy.send(User::SettingsState(result));
                });
            }
            settings::Command::Hotkey => {
                let (cli, home, proxy) = (self.cli.clone(), self.home.clone(), self.proxy.clone());
                std::thread::spawn(move || {
                    proxy.send(User::SettingsState(settings::hotkey_status(&cli, &home)));
                });
            }
            settings::Command::Save(changes) => {
                let (cli, home, agents, proxy) = (self.cli.clone(), self.home.clone(), self.agents.clone(), self.proxy.clone());
                std::thread::spawn(move || proxy.send(User::SettingsState(settings::save(&cli, &home, &agents, &changes))));
            }
            settings::Command::ChooseAgent => self.open_setup(target, View::Agents),
            settings::Command::OpenUrl(url) => open_url(url),
            settings::Command::OpenFolder => windows::open_folder(&self.home.instance_data_dir("wifedive")),
            settings::Command::OpenTimings => self.open_timings(target),
            settings::Command::Close => self.settings = None,
        }
    }

    pub(super) fn settings_state(&self, state: &Value) {
        if let Some(open) = &self.settings {
            let _ = open.webview.evaluate_script(&format!("window.portosSettings && window.portosSettings({state})"));
            self.timing("it shows the settings", open.asked);
        }
    }
}
