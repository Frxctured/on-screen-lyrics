//! Tray icon and menu as a StatusNotifierItem (shown by waybar, quickshell bars, KDE and most panels).
//! The menu mirrors the Windows tray; picks are sent to the main loop as `Cmd`s.
use super::Msg;
use ksni::blocking::TrayMethods;
use ksni::menu::{CheckmarkItem, StandardItem, SubMenu};
use ksni::{Icon, MenuItem, ToolTip};
use smithay_client_toolkit::reexports::calloop::channel::Sender;

pub enum Cmd {
    Settings,
    Pause,
    Retry,
    /// Shift the sync offset by this many ms, or reset it (None).
    Sync(Option<i32>),
    Update,
    Link(usize),
    Quit,
}

/// What the menu shows; the main loop replaces it whenever it changes.
#[derive(Default)]
pub struct State {
    pub paused: bool,
    pub links: Vec<(String, String)>,
    pub offset: i32,
    pub previewing: bool,
    pub update: Option<(String, String)>,
    pub playing: bool,
}

pub struct Tray {
    tx: Sender<Msg>,
    pub state: State,
}

impl Tray {
    fn send(&self, c: Cmd) {
        let _ = self.tx.send(Msg::Tray(c));
    }
}

fn item(label: impl Into<String>, enabled: bool, cmd: fn() -> Cmd) -> MenuItem<Tray> {
    StandardItem { label: label.into(), enabled, activate: Box::new(move |t: &mut Tray| t.send(cmd())), ..Default::default() }.into()
}

/// The same round blue icon the Windows tray draws, as ARGB32 in network byte order.
fn icon() -> Icon {
    const N: i32 = 32;
    let mut data = Vec::with_capacity((N * N * 4) as usize);
    for y in 0..N {
        for x in 0..N {
            let (dx, dy) = (x as f32 - 15.5, y as f32 - 15.5);
            let d = (dx * dx + dy * dy).sqrt();
            let a = ((15.0 - d) * 255.0).clamp(0.0, 255.0) as u8; // anti-aliased edge
            let t = y as f32 / N as f32;
            data.extend_from_slice(&[a, (70.0 + 20.0 * t) as u8, (150.0 - 30.0 * t) as u8, (255.0 - 40.0 * t) as u8]);
        }
    }
    Icon { width: N, height: N, data }
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "on-screen-lyrics".into()
    }
    fn title(&self) -> String {
        "On Screen Lyrics".into()
    }
    fn icon_pixmap(&self) -> Vec<Icon> {
        vec![icon()]
    }
    fn tool_tip(&self) -> ToolTip {
        ToolTip { title: "On Screen Lyrics".into(), ..Default::default() }
    }
    /// Left click opens the settings, like double-clicking the Windows tray icon.
    fn activate(&mut self, _x: i32, _y: i32) {
        self.send(Cmd::Settings);
    }
    fn menu(&self) -> Vec<MenuItem<Self>> {
        let st = &self.state;
        let mut m = Vec::new();
        if let Some((tag, _)) = &st.update {
            m.push(item(format!("Update available: v{}", tag.trim_start_matches('v')), true, || Cmd::Update));
            m.push(MenuItem::Separator);
        }
        for (i, (label, _)) in st.links.iter().enumerate() {
            m.push(StandardItem { label: format!("{label} (profile)"), activate: Box::new(move |t: &mut Tray| t.send(Cmd::Link(i))), ..Default::default() }.into());
        }
        if !st.links.is_empty() {
            m.push(MenuItem::Separator);
        }
        m.push(item("Settings...", true, || Cmd::Settings));
        m.push(CheckmarkItem { label: "Pause lyrics".into(), checked: st.paused, activate: Box::new(|t: &mut Tray| t.send(Cmd::Pause)), ..Default::default() }.into());
        m.push(item("Retry lyrics for this song", st.playing, || Cmd::Retry));
        let label = if st.offset == 0 { "Sync (0 ms)".to_string() } else { format!("Sync ({:+} ms)", st.offset) };
        m.push(
            SubMenu {
                label,
                // Gray while the settings app is open: it would overwrite the saved offset.
                enabled: !st.previewing,
                submenu: vec![
                    item("Show lyrics earlier (+50 ms)", true, || Cmd::Sync(Some(50))),
                    item("Show lyrics later (-50 ms)", true, || Cmd::Sync(Some(-50))),
                    item("Reset to 0 ms", true, || Cmd::Sync(None)),
                ],
                ..Default::default()
            }
            .into(),
        );
        m.push(MenuItem::Separator);
        m.push(item("Quit", true, || Cmd::Quit));
        m
    }
}

/// Starts the tray service; None (and a log line) when there is no session bus.
pub fn spawn(tx: Sender<Msg>) -> Option<ksni::blocking::Handle<Tray>> {
    match (Tray { tx, state: State::default() }).spawn() {
        Ok(h) => Some(h),
        Err(e) => {
            crate::log(&format!("tray unavailable: {e}"));
            None
        }
    }
}
