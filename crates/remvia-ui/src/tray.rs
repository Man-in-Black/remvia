//! Symbol im Infobereich (`remvia-ui tray`).
//!
//! Läuft als eigener Prozess neben dem Agent, solange dieser läuft:
//! Klick bzw. „Remvia öffnen“ → [`Line::Show`], „Beenden“ → [`Line::Quit`]
//! (stdout). Vom Agent kommen Verbindungsstatus und Update-Hinweis (stdin);
//! endet stdin, endet auch das Symbol.
//!
//! Linux: StatusNotifierItem über D-Bus (KDE, GNOME mit AppIndicator-
//! Erweiterung, Xfce, …), ohne GTK. Windows/macOS: `tray-icon`.

use remvia_proto::UiLine as Line;

use crate::dialogs::emit;

/// Was der Agent zuletzt gemeldet hat.
#[derive(Default, Clone)]
struct State {
    online: bool,
    /// Neue Version, falls verfügbar.
    update: Option<String>,
}

impl State {
    /// Übernimmt eine Zeile vom Agent; `true` = geändert.
    fn apply(&mut self, line: Line) -> bool {
        match line {
            Line::Status { online } => self.online = online,
            Line::Update(info) => self.update = Some(info.version),
            _ => return false,
        }
        true
    }

    fn tooltip(&self) -> String {
        let status = if self.online { "Bereit" } else { "Offline" };
        match &self.update {
            Some(v) => format!("Remvia – {status}\nUpdate auf {v} verfügbar"),
            None => format!("Remvia – {status}"),
        }
    }

    fn update_label(&self) -> Option<String> {
        self.update.as_ref().map(|v| format!("Update auf {v} verfügbar …"))
    }
}

const OPEN: &str = "Remvia öffnen";
const QUIT: &str = "Beenden";

/// Zeilen vom Agent lesen, bis stdin endet.
fn read_agent(mut f: impl FnMut(Line)) {
    use std::io::BufRead;
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if let Ok(l) = serde_json::from_str::<Line>(&line) {
            f(l);
        }
    }
}

pub fn run() -> i32 {
    platform::run()
}

#[cfg(target_os = "linux")]
mod platform {
    use ksni::{blocking::TrayMethods, menu::StandardItem, MenuItem};

    use super::*;

    struct Tray {
        state: State,
        icons: Vec<ksni::Icon>,
    }

    impl ksni::Tray for Tray {
        fn id(&self) -> String {
            "remvia".into()
        }
        fn title(&self) -> String {
            "Remvia".into()
        }
        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            self.icons.clone()
        }
        fn tool_tip(&self) -> ksni::ToolTip {
            ksni::ToolTip { title: self.state.tooltip(), ..Default::default() }
        }
        fn activate(&mut self, _x: i32, _y: i32) {
            emit(&Line::Show);
        }
        fn menu(&self) -> Vec<MenuItem<Self>> {
            let mut items: Vec<MenuItem<Self>> = vec![StandardItem {
                label: OPEN.into(),
                activate: Box::new(|_: &mut Self| emit(&Line::Show)),
                ..Default::default()
            }
            .into()];
            if let Some(label) = self.state.update_label() {
                items.push(
                    StandardItem {
                        label,
                        icon_name: "software-update-available".into(),
                        activate: Box::new(|_: &mut Self| emit(&Line::Show)),
                        ..Default::default()
                    }
                    .into(),
                );
            }
            items.push(MenuItem::Separator);
            items.push(
                StandardItem {
                    label: QUIT.into(),
                    icon_name: "application-exit".into(),
                    activate: Box::new(|_: &mut Self| emit(&Line::Quit)),
                    ..Default::default()
                }
                .into(),
            );
            items
        }
    }

    /// RGBA → ARGB32 (Netzwerk-Bytereihenfolge), wie es die Spezifikation will.
    fn icon(n: usize) -> ksni::Icon {
        let mut data = crate::theme::icon_rgba(n);
        for px in data.as_chunks_mut::<4>().0 {
            px.rotate_right(1);
        }
        ksni::Icon { width: n as i32, height: n as i32, data }
    }

    pub fn run() -> i32 {
        let tray = Tray { state: State::default(), icons: vec![icon(22), icon(32), icon(48), icon(64)] };
        let handle = match tray.spawn() {
            Ok(h) => h,
            Err(e) => {
                eprintln!("Symbol im Infobereich nicht verfügbar: {e}");
                return 2;
            }
        };
        read_agent(|line| {
            handle.update(|t| t.state.apply(line));
        });
        handle.shutdown().wait();
        0
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
mod platform {
    use std::sync::Mutex;

    use tray_icon::{
        menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
        Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    };
    use winit::{
        application::ApplicationHandler,
        event::{StartCause, WindowEvent},
        event_loop::{ActiveEventLoop, EventLoop},
        window::WindowId,
    };

    use super::*;

    enum Ev {
        Menu(MenuEvent),
        Tray(TrayIconEvent),
        Agent(Line),
        /// Agent beendet.
        Eof,
    }

    struct App {
        tray: Option<TrayIcon>,
        menu: Menu,
        open: MenuItem,
        update: MenuItem,
        update_shown: bool,
        quit: MenuItem,
        state: State,
    }

    impl App {
        fn refresh(&mut self) {
            if let Some(t) = &self.tray {
                let _ = t.set_tooltip(Some(self.state.tooltip()));
            }
            if let Some(label) = self.state.update_label() {
                self.update.set_text(label);
                if !self.update_shown {
                    self.update_shown = self.menu.insert(&self.update, 1).is_ok();
                }
            }
        }
    }

    impl ApplicationHandler<Ev> for App {
        fn new_events(&mut self, _el: &ActiveEventLoop, cause: StartCause) {
            // macOS: Das Symbol erst anlegen, wenn die Ereignisschleife läuft.
            if cause != StartCause::Init || self.tray.is_some() {
                return;
            }
            const N: u32 = 64;
            let icon = Icon::from_rgba(crate::theme::icon_rgba(N as usize), N, N).ok();
            let mut b = TrayIconBuilder::new()
                .with_menu(Box::new(self.menu.clone()))
                .with_tooltip(self.state.tooltip())
                // Windows: Linksklick öffnet das Fenster, rechts das Menü.
                // macOS: Menü wie bei allen Symbolen in der Menüleiste.
                .with_menu_on_left_click(cfg!(target_os = "macos"));
            if let Some(i) = icon {
                b = b.with_icon(i);
            }
            match b.build() {
                Ok(t) => self.tray = Some(t),
                Err(e) => {
                    eprintln!("Symbol im Infobereich nicht verfügbar: {e}");
                    std::process::exit(2);
                }
            }
        }

        fn resumed(&mut self, _el: &ActiveEventLoop) {}

        fn window_event(&mut self, _el: &ActiveEventLoop, _id: WindowId, _ev: WindowEvent) {}

        fn user_event(&mut self, el: &ActiveEventLoop, ev: Ev) {
            match ev {
                Ev::Menu(e) => {
                    if e.id == *self.open.id() || e.id == *self.update.id() {
                        emit(&Line::Show);
                    } else if e.id == *self.quit.id() {
                        emit(&Line::Quit);
                    }
                }
                Ev::Tray(TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. })
                | Ev::Tray(TrayIconEvent::DoubleClick { button: MouseButton::Left, .. }) => {
                    if !cfg!(target_os = "macos") {
                        emit(&Line::Show);
                    }
                }
                Ev::Tray(_) => {}
                Ev::Agent(line) => {
                    if self.state.apply(line) {
                        self.refresh();
                    }
                }
                Ev::Eof => {
                    self.tray = None;
                    el.exit();
                }
            }
        }
    }

    pub fn run() -> i32 {
        #[allow(unused_mut)]
        let mut builder = EventLoop::<Ev>::with_user_event();
        #[cfg(target_os = "macos")]
        {
            use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
            // Kein Dock-Symbol für diesen Prozess.
            builder.with_activation_policy(ActivationPolicy::Accessory);
        }
        let event_loop = match builder.build() {
            Ok(l) => l,
            Err(e) => {
                eprintln!("Ereignisschleife: {e}");
                return 2;
            }
        };

        let proxy = Mutex::new(event_loop.create_proxy());
        TrayIconEvent::set_event_handler(Some(move |e| {
            let _ = proxy.lock().unwrap().send_event(Ev::Tray(e));
        }));
        let proxy = Mutex::new(event_loop.create_proxy());
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e| {
            let _ = proxy.lock().unwrap().send_event(Ev::Menu(e));
        })));
        let proxy = event_loop.create_proxy();
        std::thread::spawn(move || {
            read_agent(|line| {
                let _ = proxy.send_event(Ev::Agent(line));
            });
            let _ = proxy.send_event(Ev::Eof);
        });

        let open = MenuItem::new(OPEN, true, None);
        let update = MenuItem::new("", true, None);
        let quit = MenuItem::new(QUIT, true, None);
        let menu = Menu::new();
        let _ = menu.append(&open);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&quit);
        let mut app = App { tray: None, menu, open, update, update_shown: false, quit, state: State::default() };
        match event_loop.run_app(&mut app) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("Ereignisschleife: {e}");
                2
            }
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
mod platform {
    pub fn run() -> i32 {
        eprintln!("Symbol im Infobereich wird auf diesem System nicht unterstützt");
        2
    }
}
