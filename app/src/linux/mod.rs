//! Linux overlay: a wlr-layer-shell surface (niri, KDE, Hyprland, Sway; not GNOME), a StatusNotifierItem tray and
//! IPC with the settings app over a Unix socket. Mirrors `win/mod.rs`; what is on screen comes from `scene`.
//!
//! Differences from Windows, by design:
//! - Click-through is an empty input region. "Hide in fullscreen" puts the overlay on the Top layer, which
//!   fullscreen windows cover; otherwise it sits on the Overlay layer above them.
//! - Glass blur is the compositor's (ext-background-effect), a plain rectangle behind the lyrics, not a capture.
//! - "Allow being captured" is up to the compositor (niri: `block-out-from` window rules).
pub mod gfx;
mod tray;

use crate::scene::{self, PREVIEW_TIMEOUT};
use crate::{dlog, log, lrc, media, update};
use anyhow::Context as _;
use gfx::Gfx;
use lyrics_core::ipc::{self, CMD_HEARTBEAT, CMD_PREVIEW_OFF, CMD_RETRY, CMD_SETTINGS};
use lyrics_core::{Rect, Settings};
use smithay_client_toolkit::background_effect::{BackgroundEffectHandler, BackgroundEffectState};
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState, FrameCallbackData, Region};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::calloop::channel::{self, Event as ChannelEvent, Sender};
use smithay_client_toolkit::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay_client_toolkit::reexports::calloop::{EventLoop, LoopHandle};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::reexports::client::globals::registry_queue_init;
use smithay_client_toolkit::reexports::client::protocol::{wl_output, wl_shm, wl_surface};
use smithay_client_toolkit::reexports::client::{Connection, QueueHandle};
use smithay_client_toolkit::reexports::protocols::ext::background_effect::v1::client::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1;
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure};
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{delegate_registry, registry_handlers};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

/// The settings app's executable on Linux (`mainBinaryName` in settings/src-tauri/tauri.linux.conf.json).
const SETTINGS_EXE: &str = "on-screen-lyrics-settings";

/// Everything that wakes the main loop from another thread.
pub enum Msg {
    /// Track, play state or lyrics changed.
    State,
    /// A newer release was found.
    Update,
    /// A message from the settings app; the stream gets the ack once it is handled.
    Ipc(usize, Vec<u8>, UnixStream),
    Tray(tray::Cmd),
}

struct App {
    registry: RegistryState,
    outputs: OutputState,
    compositor: CompositorState,
    layer_shell: LayerShell,
    shm: Shm,
    effects: BackgroundEffectState,
    qh: QueueHandle<App>,
    pool: SlotPool,
    /// The overlay surface; recreated when it moves to another output.
    layer: Option<LayerSurface>,
    /// Blur behind the lyrics, when the compositor offers it.
    blur: Option<ExtBackgroundEffectSurfaceV1>,
    /// The output the surface was made for (None: compositor's choice).
    output: Option<wl_output::WlOutput>,
    configured: bool,
    /// A frame callback is outstanding. While lines move or a word is sung, a frame is drawn on every refresh of
    /// the screen, paced by the compositor's frame callbacks.
    frame_pending: bool,
    gfx: Gfx,
    settings: Settings,
    rect: Rect,
    shown: bool,
    lines: Vec<lrc::Shown>,
    preview_until: Option<Instant>,
    paused: bool,
    credit: Option<String>,
    links: Vec<(String, String)>,
    update: Option<(String, String)>,
    tray: Option<ksni::blocking::Handle<tray::Tray>>,
    /// The settings app this overlay started, so a second "Settings..." does not open another window.
    settings_child: Option<std::process::Child>,
    exit: bool,
}

/// Playback position the lyrics follow, sync offset included.
fn now_ms(app: &App) -> i64 {
    if app.preview_until.is_some_and(|t| t > Instant::now()) {
        return scene::preview_ms();
    }
    media::SHARED.lock().unwrap().pos_ms() + app.settings.sync_offset_ms as i64
}

/// Output with this connector name (`DP-1`) or model (what the settings app stores: GTK 3 only knows models); the
/// first output when the name is empty or not connected. shortcut: two monitors of the same model can't be told apart.
fn pick_output(outputs: &OutputState, name: &str) -> Option<wl_output::WlOutput> {
    let all: Vec<_> = outputs.outputs().collect();
    let matches = |o: &wl_output::WlOutput| outputs.info(o).is_some_and(|i| i.name.as_deref() == Some(name) || i.model == name);
    all.iter().find(|o| !name.is_empty() && matches(o)).or(all.first()).cloned()
}

impl App {
    /// Logical size of the overlay's output.
    fn output_size(&self) -> (u32, u32) {
        self.output.as_ref().and_then(|o| self.outputs.info(o)).and_then(|i| i.logical_size).map_or((1920, 1080), |(w, h)| (w.max(1) as u32, h.max(1) as u32))
    }

    fn layer_kind(&self) -> Layer {
        if self.settings.hide_in_fullscreen { Layer::Top } else { Layer::Overlay }
    }

    /// Creates the layer surface on `self.output`: click-through, no keyboard, positioned by margins from the
    /// output's top-left so `rect` means the same as on Windows.
    fn create_surface(&mut self) {
        let surface = self.compositor.create_surface(&self.qh);
        let layer = self.layer_shell.create_layer_surface(&self.qh, surface, self.layer_kind(), Some("on-screen-lyrics"), self.output.as_ref());
        layer.set_anchor(Anchor::TOP | Anchor::LEFT);
        layer.set_exclusive_zone(-1); // ignore bars: position relative to the whole output, like Windows' monitor rect
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        if let Ok(empty) = Region::new(&self.compositor) {
            layer.wl_surface().set_input_region(Some(empty.wl_region()));
        }
        self.blur = self.effects.get_background_effect(layer.wl_surface(), &self.qh).ok();
        self.place(&layer);
        layer.commit(); // the first commit carries no buffer; the compositor answers with a configure
        self.layer = Some(layer);
        self.configured = false;
        self.frame_pending = false; // a callback on the old surface never comes
    }

    fn place(&self, layer: &LayerSurface) {
        layer.set_size(self.rect.w, self.rect.h);
        layer.set_margin(self.rect.y, 0, 0, self.rect.x);
    }

    /// Renders and presents a frame; asks for the next one while lines move or a word is being sung.
    fn draw(&mut self) {
        if self.shown {
            let pos = now_ms(self);
            self.gfx.set_pos(pos);
        }
        let Some(layer) = self.layer.clone().filter(|_| self.configured) else { return };
        let was_animating = self.gfx.animating();
        let (w, h) = self.gfx.size();
        let frame = self.gfx.render();
        let stride = w as i32 * 4;
        let need = (stride * h as i32) as usize;
        if self.pool.len() < need * 2 {
            let _ = self.pool.resize(need * 2);
        }
        let Ok((buffer, canvas)) = self.pool.create_buffer(w as i32, h as i32, stride, wl_shm::Format::Argb8888) else {
            log("could not allocate a frame buffer");
            return;
        };
        // tiny-skia is premultiplied RGBA; wl_shm ARGB8888 is premultiplied BGRA in memory.
        for (d, s) in canvas.chunks_exact_mut(4).zip(frame.data().chunks_exact(4)) {
            d.copy_from_slice(&[s[2], s[1], s[0], s[3]]);
        }
        let surface = layer.wl_surface();
        surface.damage_buffer(0, 0, w as i32, h as i32);
        // One more callback after the animation ends draws the last frame at whole pixels.
        if (was_animating || self.gfx.animating()) && !self.frame_pending {
            surface.frame(&self.qh, FrameCallbackData(surface.clone()));
            self.frame_pending = true;
        }
        self.sync_blur();
        if buffer.attach_to(surface).is_ok() {
            layer.commit();
        }
    }

    /// Compositor blur behind the lyrics while glass is on and something shows.
    fn sync_blur(&self) {
        let (Some(blur), Some(layer)) = (&self.blur, &self.layer) else { return };
        let b = &self.settings.blur;
        if self.shown && b.glass_enabled {
            if let Ok(r) = Region::new(&self.compositor) {
                let pad = b.glass_padding.round() as i32;
                let (top, bottom) = self.gfx.content_span().unwrap_or((0, 0));
                if bottom > top {
                    r.add(0, (top - pad).max(0), self.rect.w as i32, bottom - top + 2 * pad);
                }
                blur.set_blur_region(Some(r.wl_region()));
            }
        } else {
            blur.set_blur_region(None);
        }
        let _ = layer;
    }

    /// Applies settings: moves/resizes the surface, rebuilds renderer state.
    fn apply_settings(&mut self, mut s: Settings) {
        s.sanitize();
        let output = pick_output(&self.outputs, &s.monitor);
        let output_changed = output != self.output;
        let layer_changed = s.hide_in_fullscreen != self.settings.hide_in_fullscreen;
        self.output = output;
        let (mw, mh) = self.output_size();
        let rect = s.window_rect(mw, mh);
        let rect_changed = rect != self.rect;
        self.rect = rect;
        self.settings = s.clone();
        if output_changed || self.layer.is_none() {
            self.layer = None; // dropping it destroys the old surface
            self.blur = None;
            self.create_surface();
        } else if let Some(layer) = self.layer.clone() {
            if layer_changed {
                layer.set_layer(self.layer_kind());
            }
            if rect_changed {
                self.place(&layer);
            }
            if layer_changed || rect_changed {
                layer.commit();
            }
        }
        self.gfx.apply(&s, rect.w, rect.h);
        media::set_follow(s.follow, &s.follow_app);
        update::ENABLED.store(s.check_updates, std::sync::atomic::Ordering::Relaxed);
        if crate::lyrics::set_prefer_spicy(s.lyrics_source == lyrics_core::LyricsSource::Spicy) {
            media::retry(); // the current song is looked up again from the new first source
        }
        self.refresh();
        self.draw();
        self.sync_tray();
    }

    /// Recomputes what should be on screen from the playback state or the preview.
    fn refresh(&mut self) {
        let previewing = self.preview_until.is_some_and(|t| t > Instant::now());
        let (lines, show, found) = scene::on_screen(&self.settings, previewing, self.paused);
        let links = found.as_ref().map(|f| f.links.clone()).unwrap_or_default();
        if links != self.links {
            self.links = links;
            self.sync_tray();
        }
        let credit = found.and_then(|f| f.credit.clone());
        let credit_changed = credit != self.credit;
        if credit_changed {
            self.credit = credit.clone();
            self.gfx.set_credit(credit);
        }
        if show != self.shown {
            self.shown = show;
            if !show {
                // Fade the lines out; the surface stays mapped and ends up fully transparent.
                self.lines.clear();
                self.gfx.set_lines(Vec::new());
                self.draw();
            }
        }
        if show && (lines != self.lines || credit_changed) {
            self.lines = lines.clone();
            self.gfx.set_lines(lines);
            self.draw();
        } else if show && !self.frame_pending && self.gfx.set_pos(now_ms(self)) {
            self.draw(); // a word wipe is out of date, e.g. after a seek within the line
        }
    }

    fn on_ipc(&mut self, code: usize, data: &[u8]) {
        match code {
            CMD_SETTINGS => {
                if let Ok(mut s) = serde_json::from_slice::<Settings>(data) {
                    s.sanitize();
                    // The settings app resends its settings every second; an unchanged repeat only keeps the preview alive.
                    if self.preview_until.is_some() && s == self.settings {
                        self.preview_until = Some(Instant::now() + PREVIEW_TIMEOUT);
                        return;
                    }
                    self.preview_until = Some(Instant::now() + PREVIEW_TIMEOUT);
                    self.lines.clear();
                    self.apply_settings(s);
                }
            }
            // Only extends a running preview; after preview ends, the settings app starts a new one by sending settings.
            CMD_HEARTBEAT if self.preview_until.is_some() => self.preview_until = Some(Instant::now() + PREVIEW_TIMEOUT),
            CMD_PREVIEW_OFF => self.end_preview(),
            CMD_RETRY => media::retry(),
            _ => {}
        }
    }

    /// Leaves preview mode; the settings app saved the settings, so reload them to match the file.
    fn end_preview(&mut self) {
        self.preview_until = None;
        self.lines.clear();
        self.apply_settings(lyrics_core::load());
    }

    /// Every 100 ms while shown (word timing, line changes), every second otherwise.
    fn tick(&mut self) -> Duration {
        if self.preview_until.is_some_and(|t| t <= Instant::now()) {
            self.end_preview();
        } else {
            self.refresh();
        }
        if self.shown { Duration::from_millis(100) } else { Duration::from_secs(1) }
    }

    fn sync_tray(&self) {
        let Some(t) = &self.tray else { return };
        let st = tray::State {
            paused: self.paused,
            links: self.links.clone(),
            offset: self.settings.sync_offset_ms,
            previewing: self.preview_until.is_some(),
            update: self.update.clone(),
            playing: media::SHARED.lock().unwrap().track.is_some(),
        };
        t.update(|t| t.state = st);
    }

    fn on_tray(&mut self, cmd: tray::Cmd) {
        use tray::Cmd;
        match cmd {
            Cmd::Settings => self.open_settings(),
            Cmd::Pause => {
                self.paused = !self.paused;
                self.refresh();
            }
            Cmd::Retry => media::retry(),
            Cmd::Sync(delta) if self.preview_until.is_none() => {
                self.settings.sync_offset_ms = match delta {
                    Some(d) => self.settings.sync_offset_ms + d,
                    None => 0,
                };
                self.settings.sanitize();
                let _ = lyrics_core::save(&self.settings);
                self.refresh();
                if self.shown {
                    self.draw();
                }
            }
            Cmd::Sync(_) => {}
            // The url comes from the GitHub API: only ever hand a github.com link to the desktop.
            Cmd::Update => {
                if let Some((_, url)) = self.update.clone().filter(|(_, u)| u.starts_with("https://github.com/")) {
                    open_url(&url);
                }
            }
            // The url comes from the lyrics server: only ever hand a web link to the desktop.
            Cmd::Link(i) => {
                if let Some((_, url)) = self.links.get(i).filter(|(_, u)| u.starts_with("https://")) {
                    open_url(url);
                }
            }
            Cmd::Quit => self.exit = true,
        }
        self.sync_tray();
    }

    /// Starts the settings app (LY_SETTINGS_EXE, next to this executable, or on PATH), unless the one it started still
    /// runs. A second copy would only focus the first (single-instance plugin), so this just saves the start.
    fn open_settings(&mut self) {
        if self.settings_child.as_mut().is_some_and(|c| c.try_wait().is_ok_and(|s| s.is_none())) {
            return; // shortcut: can't raise another app's window on Wayland; the open one stays where it is
        }
        let exe = std::env::var_os("LY_SETTINGS_EXE")
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::current_exe().ok().map(|p| p.with_file_name(SETTINGS_EXE)).filter(|p| p.exists()))
            // Packages put the overlay in /usr/lib/On Screen Lyrics and the settings app on PATH.
            .or_else(|| std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(SETTINGS_EXE)).find(|p| p.exists()));
        match exe.filter(|p| p.exists()) {
            Some(p) => self.settings_child = std::process::Command::new(p).spawn().ok(),
            None => log("on-screen-lyrics-settings not found next to the overlay or on PATH"),
        }
    }

    fn on_update(&mut self) {
        let found = update::FOUND.lock().unwrap().clone();
        if let Some((tag, _)) = &found {
            notify_once(tag);
        }
        self.update = found;
        self.sync_tray();
    }
}

fn open_url(url: &str) {
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}

/// One desktop notification per release tag; the tag is remembered in a file the settings app never writes.
fn notify_once(tag: &str) {
    let Some(file) = lyrics_core::data_dir().map(|d| d.join("update-notified.txt")) else { return };
    if std::fs::read_to_string(&file).is_ok_and(|t| t.trim() == tag) {
        return;
    }
    let _ = std::fs::write(&file, tag);
    let title = format!("On Screen Lyrics v{} is available", tag.trim_start_matches('v'));
    std::thread::spawn(move || {
        let Ok(conn) = zbus::blocking::Connection::session() else { return };
        let hints: std::collections::HashMap<&str, zbus::zvariant::Value> = Default::default();
        let _ = conn.call_method(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.Notifications"),
            "Notify",
            &("On Screen Lyrics", 0u32, "", title.as_str(), "Open the tray menu to download it.", Vec::<&str>::new(), hints, -1i32),
        );
    });
}

/// Accepts settings-app connections on a thread and hands each message to the main loop.
fn serve_ipc(listener: std::os::unix::net::UnixListener, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            if let Some((code, data)) = ipc::read_message(&mut stream)
                && tx.send(Msg::Ipc(code, data, stream)).is_err()
            {
                return;
            }
        }
    });
}

pub fn run() -> anyhow::Result<()> {
    // Held until the process exits; a second copy (autostart plus a manual start) quits here.
    let Some(listener) = ipc::listen().context("binding the IPC socket")? else {
        return Ok(());
    };
    let conn = Connection::connect_to_env().context("no Wayland display (the overlay needs a Wayland session)")?;
    let (globals, queue) = registry_queue_init(&conn).context("Wayland registry")?;
    let qh = queue.handle();
    let mut event_loop: EventLoop<App> = EventLoop::try_new()?;
    let handle: LoopHandle<'static, App> = event_loop.handle();
    let compositor = CompositorState::bind(&globals, &qh).context("wl_compositor")?;
    let layer_shell = LayerShell::bind(&globals, &qh).context("the compositor has no layer shell (GNOME is not supported)")?;
    let shm = Shm::bind(&globals, &qh).context("wl_shm")?;
    let settings = lyrics_core::load();
    let pool = SlotPool::new(4 << 20, &shm)?;
    let mut app = App {
        registry: RegistryState::new(&globals),
        outputs: OutputState::new(&globals, &qh),
        compositor,
        layer_shell,
        shm,
        effects: BackgroundEffectState::new(&globals, &qh),
        qh: qh.clone(),
        pool,
        layer: None,
        blur: None,
        output: None,
        configured: false,
        frame_pending: false,
        gfx: Gfx::new(&settings, 1, 1),
        settings: Settings::default(),
        rect: Rect { x: 0, y: 0, w: 0, h: 0 },
        shown: false,
        lines: Vec::new(),
        preview_until: None,
        paused: false,
        credit: None,
        links: Vec::new(),
        update: None,
        tray: None,
        settings_child: None,
        exit: false,
    };
    WaylandSource::new(conn.clone(), queue).insert(handle.clone()).map_err(|e| anyhow::anyhow!("{e}"))?;
    // Output names and sizes arrive in events; wait for them before placing the surface.
    event_loop.dispatch(Duration::from_millis(200), &mut app)?;
    conn.roundtrip()?;
    event_loop.dispatch(Duration::from_millis(50), &mut app)?;

    let (tx, rx) = channel::channel::<Msg>();
    handle
        .insert_source(rx, |ev, _, app| {
            let ChannelEvent::Msg(msg) = ev else { return };
            match msg {
                Msg::State => {
                    app.refresh();
                    app.sync_tray();
                }
                Msg::Update => app.on_update(),
                Msg::Ipc(code, data, mut stream) => {
                    app.on_ipc(code, &data);
                    ipc::ack(&mut stream);
                }
                Msg::Tray(cmd) => app.on_tray(cmd),
            }
        })
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    handle
        .insert_source(Timer::from_duration(Duration::from_millis(100)), |_, _, app| TimeoutAction::ToDuration(app.tick()))
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    serve_ipc(listener, tx.clone());
    app.tray = tray::spawn(tx.clone());

    app.apply_settings(settings);
    if !app.settings.setup_done {
        app.open_settings(); // first run: start the setup wizard
    }
    let t = tx.clone();
    media::spawn(move || {
        let _ = t.send(Msg::State);
    });
    let t = tx;
    update::spawn(move || {
        let _ = t.send(Msg::Update);
    });
    dlog("overlay started");

    while !app.exit {
        event_loop.dispatch(None, &mut app)?;
    }
    if let Some(p) = ipc::socket_path() {
        let _ = std::fs::remove_file(p);
    }
    Ok(())
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.frame_pending = false;
        self.draw();
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        self.relayout_outputs();
    }
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        self.relayout_outputs();
    }
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, o: wl_output::WlOutput) {
        if self.output.as_ref() == Some(&o) {
            self.output = None;
            self.layer = None;
        }
        self.relayout_outputs();
    }
}

impl App {
    /// Monitors were plugged, unplugged or resized: re-place the overlay (only once it exists).
    fn relayout_outputs(&mut self) {
        if self.rect.w > 0 {
            self.lines.clear();
            let s = self.settings.clone();
            self.apply_settings(s);
        }
    }
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        // The compositor took the surface away (its output went); make a new one.
        self.layer = None;
        self.blur = None;
        let s = self.settings.clone();
        self.apply_settings(s);
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface, _: LayerSurfaceConfigure, _: u32) {
        self.configured = true;
        self.draw();
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl BackgroundEffectHandler for App {
    fn background_effect_state(&mut self) -> &mut BackgroundEffectState {
        &mut self.effects
    }
    fn update_capabilities(&mut self) {}
}

delegate_registry!(App);

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState];
}

smithay_client_toolkit::delegate_dispatch2!(App);
