//! The Tasks and notes window: a standard Port OS window like Usage. The tray reads the droid's
//! saved tasks ([`portos_tray::tasks`]); the webview sees only the merged list, never the droid's
//! private loopback URL.
use super::{EventLoopWindowTarget, ORIGIN, Tray, User, Value, WebContext, WebView, WebViewBuilder, Window, first_run, page, windows};
use tao::window::WindowId;

const SIZE: page::Window = page::Window { size: (480.0, 560.0), min_size: (320.0, 320.0), resizable: true, maximizable: true };

pub(super) struct TasksWindow {
    pub(super) window: Window,
    webview: WebView,
    _context: WebContext,
    generation: u64,
    read: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for TasksWindow {
    fn drop(&mut self) {
        if let Some(read) = self.read.take() {
            read.abort();
        }
    }
}

impl Tray {
    pub(super) fn open_tasks(&mut self, target: &EventLoopWindowTarget<User>) {
        if let Some(open) = &self.tasks {
            open.window.set_minimized(false);
            open.window.set_focus();
            let _ = open.webview.evaluate_script("window.portosTasksReload?.()");
            return;
        }
        match self.tasks_window(target) {
            Ok(open) => self.tasks = Some(open),
            Err(()) => self.tooltip(&format!("{} couldn’t open Tasks and notes", portos_config::PRODUCT_NAME)),
        }
    }

    fn tasks_window(&self, target: &EventLoopWindowTarget<User>) -> Result<TasksWindow, ()> {
        let window = windows::window_builder("Tasks and notes", SIZE).build(target).map_err(|_| ())?;
        let id = window.id();
        let proxy = self.proxy.clone();
        let agents = self.agents.clone();
        let mut context = WebContext::new(Some(first_run::webview_data_dir(&self.home)));
        let webview = WebViewBuilder::new_with_web_context(&mut context)
            .with_custom_protocol("portos".into(), move |_, request| windows::serve(&agents, &request))
            .with_url(format!("{ORIGIN}tasks.html"))
            .with_ipc_handler(move |request| proxy.send(User::TasksCommand(id, request.into_body())))
            .with_navigation_handler(|to| to == format!("{ORIGIN}tasks.html"))
            .build(&window)
            .map_err(|_| ())?;
        Ok(TasksWindow { window, webview, _context: context, generation: 0, read: None })
    }

    /// `load`: read the latest saved snapshot again.
    pub(super) fn tasks_command(&mut self, id: WindowId, cmd: &str) {
        let Some(open) = self.tasks.as_mut().filter(|o| o.window.id() == id) else { return };
        if cmd != "load" {
            return;
        }
        if let Some(read) = open.read.take() {
            read.abort();
        }
        open.generation += 1;
        let generation = open.generation;
        let proxy = self.proxy.clone();
        let home = self.home.clone();
        open.read = Some(self.runtime.spawn(async move {
            let state = portos_tray::tasks::read(&home).await;
            proxy.send(User::TasksState(id, generation, state));
        }));
    }

    pub(super) fn tasks_state(&self, id: WindowId, generation: u64, state: &Value) {
        if let Some(open) = self.tasks.as_ref().filter(|o| o.window.id() == id && o.generation == generation) {
            let _ = open.webview.evaluate_script(&format!("window.portosTasks?.({state})"));
        }
    }
}
