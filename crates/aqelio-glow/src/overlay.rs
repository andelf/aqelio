//! Wayland layer-shell glue: one fullscreen, input-transparent overlay
//! surface per monitor. A calloop timer polls state and draws at up to 30 fps.

use std::time::{Duration, Instant};

use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::delegate_registry;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::client::globals::GlobalList;
use smithay_client_toolkit::reexports::client::protocol::{wl_output, wl_region, wl_shm, wl_surface};
use smithay_client_toolkit::reexports::client::{Connection, Dispatch, Proxy, QueueHandle};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::registry_handlers;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
    LayerSurfaceConfigure,
};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use tracing::{debug, info, warn};

use crate::daemon::{Daemon, Phase, Snapshot, Style};
use crate::hypr::{ActiveWindow, Hypr};
use crate::render::{
    advance_recording, clip_rect, fade_gain, local_rect, paint_glow, paint_pill, paint_window_flash,
    rect_center_in_monitor, GlowFrame, PixelBounds, RectF,
};

/// The WM config sets no_anim rules for namespaces matching ^aqelio-.
const NAMESPACE: &str = "aqelio-glow";
/// Daemon poll cadence while something is visible / while fully hidden.
const POLL_ACTIVE: Duration = Duration::from_millis(33);
const POLL_IDLE: Duration = Duration::from_millis(80);
const RECORDING_LIMIT_FLASH_SECS: f32 = 0.7;

/// One layer surface per monitor.
struct Surf {
    output_id: u32,
    name: Option<String>,
    /// Monitor top-left in compositor space (wl_output info).
    info_loc: (i32, i32),
    layer: LayerSurface,
    /// Surface size in buffer pixels, from the compositor configure.
    size: (u32, u32),
    /// Rectangle to glow (surface-local), recomputed each tick while shown.
    plan_rect: Option<(i32, i32, u32, u32)>,
    /// Draw a pill here instead of a glow band.
    plan_pill: bool,
    /// True while this surface has visible content (needs a clear frame).
    displayed: bool,
}

/// Which snapshot drives the current draw (live while active, frozen during
/// the fade-out).
#[derive(Clone, Copy)]
struct RenderCtx {
    snap: Snapshot,
    fade_start: Option<Instant>,
    active: bool,
}

pub struct Overlay {
    registry_state: RegistryState,
    output_state: OutputState,
    compositor: CompositorState,
    layer_shell: LayerShell,
    shm: Shm,
    pool: SlotPool,
    surfaces: Vec<Surf>,

    daemon: Daemon,
    hypr: Hypr,
    snap: Snapshot,
    last_phase: Phase,
    flash_window: Option<ActiveWindow>,

    flow_phase: f32,
    voice_level: f32,
    last_tick: Instant,
    /// Frozen snapshot used for fade-out frames.
    frozen: Snapshot,
    fade_start: Option<Instant>,
    ctx: Option<RenderCtx>,

    exit: bool,
}

impl Overlay {
    pub fn new(globals: &GlobalList, qh: &QueueHandle<Overlay>) -> anyhow::Result<Overlay> {
        let compositor = CompositorState::bind(globals, qh)
            .map_err(|_| anyhow::anyhow!("wl_compositor is not available"))?;
        let layer_shell = LayerShell::bind(globals, qh).map_err(|_| {
            anyhow::anyhow!(
                "the compositor does not advertise wlr-layer-shell; aqelio-glow needs a Wayland \
                 compositor with layer support (Hyprland, wlroots, KDE)"
            )
        })?;
        let shm = Shm::bind(globals, qh).map_err(|_| anyhow::anyhow!("wl_shm is not available"))?;
        // ARGB8888 is mandatory in the core wl_shm protocol; `shm.formats()`
        // would still be empty this early (the format events have not been
        // dispatched yet), so buffer creation below is the real guard.
        let pool =
            SlotPool::new(64 * 64 * 4, &shm).map_err(|e| anyhow::anyhow!("cannot create shm pool: {e}"))?;
        let now = Instant::now();
        Ok(Overlay {
            registry_state: RegistryState::new(globals),
            output_state: OutputState::new(globals, qh),
            compositor,
            layer_shell,
            shm,
            pool,
            surfaces: Vec::new(),
            daemon: Daemon::new(aqelio_core::paths::control_socket()),
            hypr: Hypr::new(),
            snap: Snapshot::hidden(),
            last_phase: Phase::Idle,
            flash_window: None,
            flow_phase: 0.0,
            voice_level: 0.0,
            last_tick: now,
            frozen: Snapshot::hidden(),
            fade_start: None,
            ctx: None,
            exit: false,
        })
    }

    pub fn should_exit(&self) -> bool {
        self.exit
    }

    /// Timer interval: fast while anything may need redrawing, slow when the
    /// overlay is fully hidden (no CPU burn while idle).
    pub fn poll_interval(&self) -> Duration {
        if self.snap.active() || self.ctx.is_some() || self.recording_limit_alpha() > 0 {
            POLL_ACTIVE
        } else {
            POLL_IDLE
        }
    }

    fn recording_limit_alpha(&self) -> u8 {
        let Some(age) = self.snap.recording_limit_warning_age else { return 0 };
        let remaining = (1.0 - age / RECORDING_LIMIT_FLASH_SECS).clamp(0.0, 1.0);
        (112.0 * remaining.powi(2)).round() as u8
    }

    /// One daemon/hyprctl poll + animation-state update; schedules draw
    /// requests for the surfaces that must animate.
    pub fn tick(&mut self) -> Duration {
        let now = Instant::now();
        let prev_active = self.snap.active();
        let was_flashing = self.recording_limit_alpha() > 0;
        self.snap = self.daemon.poll();
        let active = self.snap.active();
        let flash_alpha = self.recording_limit_alpha();
        let flash_started = !was_flashing && flash_alpha > 0;
        let phase_changed = self.snap.phase != self.last_phase;
        self.last_phase = self.snap.phase;

        if active && self.snap.phase == Phase::Recording && self.snap.style == Style::EdgeGlow {
            if phase_changed || !prev_active {
                self.flow_phase = 0.0;
                self.voice_level = 0.0;
            }
            self.flow_phase = advance_recording(
                self.flow_phase,
                &mut self.voice_level,
                self.snap.rms,
                now.duration_since(self.last_tick).as_secs_f32(),
            );
        }
        self.last_tick = now;

        if active {
            self.fade_start = None;
            self.frozen = self.snap; // fade will start from the last live frame
        } else if prev_active {
            self.fade_start = Some(now); // return to idle: 150 ms fade-out
        }

        if self
            .fade_start
            .map(|f| now.duration_since(f) >= Duration::from_secs_f32(crate::render::FADE_S))
            .unwrap_or(false)
        {
            self.fade_start = None;
        }

        let show = active || self.fade_start.is_some();
        if show || flash_started {
            self.hypr.refresh(now, phase_changed || flash_started);
        }
        if flash_started {
            self.flash_window = self.hypr.win;
        } else if flash_alpha == 0 {
            self.flash_window = None;
        }

        self.ctx = if active {
            Some(RenderCtx {
                snap: self.snap,
                fade_start: None,
                active: true,
            })
        } else if self.fade_start.is_some() {
            Some(RenderCtx {
                snap: self.frozen,
                fade_start: self.fade_start,
                active: false,
            })
        } else {
            None
        };

        if self.ctx.is_some() {
            self.update_plans();
        }
        for i in 0..self.surfaces.len() {
            let flash = self.flash_window.and_then(|win| {
                let surface = &self.surfaces[i];
                let rect = local_rect(win.x, win.y, win.w, win.h, self.monitor_position(surface));
                clip_rect(rect, surface.size).map(|bounds| (bounds, flash_alpha))
            });
            let surface = &mut self.surfaces[i];
            if self.ctx.is_none() {
                surface.plan_rect = None;
                surface.plan_pill = false;
            }
            // Also repaint once when focus moves off a previously drawn surface.
            if flash.is_some() || surface.plan_rect.is_some() || surface.plan_pill || surface.displayed {
                self.draw(i, flash);
            }
        }
        self.poll_interval()
    }

    fn monitor_position(&self, surface: &Surf) -> (i32, i32) {
        self.hypr.monitor_named(surface.name.as_deref())
            .map_or(surface.info_loc, |monitor| (monitor.x, monitor.y))
    }

    /// Decide, per surface, whether (and where) to glow or draw a pill.
    fn update_plans(&mut self) {
        let Some(ctx) = self.ctx else { return };
        // During the fade-out keep the last plans (frozen frame).
        if !ctx.active {
            return;
        }
        let pill = ctx.snap.style == Style::Pill;

        let win = self.hypr.win;

        for i in 0..self.surfaces.len() {
            self.surfaces[i].plan_pill = false;
            self.surfaces[i].plan_rect = None;
            let (sw, sh) = self.surfaces[i].size;
            if sw == 0 || sh == 0 {
                continue; // not configured yet
            }
            let pos = self.monitor_position(&self.surfaces[i]);
            // Which monitor has the focused window? Unknown geometry → all.
            let on_this_monitor = win
                .map(|w| rect_center_in_monitor(w.x, w.y, w.w, w.h, pos, (sw, sh)))
                .unwrap_or(true);
            if !on_this_monitor {
                continue;
            }
            if pill {
                self.surfaces[i].plan_pill = true;
                continue;
            }
            self.surfaces[i].plan_rect = win.map(|w| local_rect(w.x, w.y, w.w, w.h, pos));
        }
    }

    fn draw(&mut self, idx: usize, flash: Option<(PixelBounds, u8)>) {
        let (w, h) = self.surfaces[idx].size;
        if w == 0 || h == 0 {
            return;
        }
        let stride = (w as i32) * 4;
        let (buffer, canvas) =
            match self.pool.create_buffer(w as i32, h as i32, stride, wl_shm::Format::Argb8888) {
                Ok(v) => v,
                Err(e) => {
                    warn!(target: "aqelio_glow", "shm buffer failed: {e}");
                    return;
                }
            };
        let len = (w as usize) * (h as usize) * 4;
        if canvas.len() < len {
            return; // pool gave us a short slot (should not happen)
        }

        let now = Instant::now();
        let gain = match self.ctx.as_ref().and_then(|c| c.fade_start) {
            Some(f) => fade_gain(now.duration_since(f).as_secs_f32()),
            None => 1.0,
        };
        let plan_rect = self.surfaces[idx].plan_rect;
        let plan_pill = self.surfaces[idx].plan_pill;
        let snap = self.ctx.as_ref().map_or_else(Snapshot::hidden, |ctx| ctx.snap);

        let mut drew = false;
        if let Some((bounds, alpha)) = flash {
            paint_window_flash(&mut canvas[..len], w, bounds, alpha);
            drew = true;
        } else if let Some((x, y, rw, rh)) = plan_rect {
            let g = GlowFrame {
                rect: RectF::new(x, y, rw, rh),
                flow_phase: self.flow_phase,
                breath_seconds: snap.seconds as f32,
                voice_level: self.voice_level,
                transcribing: snap.phase == Phase::Transcribing,
                gain,
            };
            paint_glow(&mut canvas[..len], w, h, &g);
            drew = true;
        } else if plan_pill {
            paint_pill(
                &mut canvas[..len],
                w,
                h,
                snap.seconds,
                snap.phase == Phase::Transcribing,
                gain,
            );
            drew = true;
        } else {
            canvas[..len].fill(0);
        }

        let layer = self.surfaces[idx].layer.clone();
        let surf = layer.wl_surface().clone();
        surf.damage_buffer(0, 0, w as i32, h as i32);
        if buffer.attach_to(&surf).is_err() {
            debug!(target: "aqelio_glow", "buffer attach failed");
            return;
        }
        layer.commit();
        self.surfaces[idx].displayed = drew;
    }

    fn create_surface_for(&mut self, output: &wl_output::WlOutput, qh: &QueueHandle<Self>) {
        let output_id = output.id().protocol_id();
        if self.surfaces.iter().any(|s| s.output_id == output_id) {
            return;
        }
        let surface = self.compositor.create_surface(qh);
        // Empty input region: all pointer events fall through to the windows
        // underneath (input-transparent overlay). The region is consumed by
        // the request, so it can be destroyed right after.
        let region = self.compositor.wl_compositor().create_region(qh, ());
        surface.set_input_region(Some(&region));
        region.destroy();
        let layer = self.layer_shell.create_layer_surface(
            qh,
            surface,
            Layer::Overlay,
            Some(NAMESPACE),
            Some(output),
        );
        layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        // Draw in monitor coordinates even where a bar reserves space.
        layer.set_exclusive_zone(-1);
        layer.commit(); // initial commit; the compositor answers with configure
        let info = self.output_state.info(output);
        info!(target: "aqelio_glow", "overlay surface for output {output_id} ({:?})",
            info.as_ref().and_then(|i| i.name.clone()));
        self.surfaces.push(Surf {
            output_id,
            name: info.as_ref().and_then(|i| i.name.clone()),
            info_loc: info.map(|i| i.location).unwrap_or((0, 0)),
            layer,
            size: (0, 0),
            plan_rect: None,
            plan_pill: false,
            displayed: false,
        });
    }

    fn refresh_surface_info(&mut self, output: &wl_output::WlOutput) {
        let id = output.id().protocol_id();
        let info = self.output_state.info(output);
        for s in self.surfaces.iter_mut() {
            if s.output_id == id {
                if let Some(i) = info.clone() {
                    s.name = i.name;
                    s.info_loc = i.location;
                }
            }
        }
    }

    fn remove_surface(&mut self, output: &wl_output::WlOutput) {
        let id = output.id().protocol_id();
        self.surfaces.retain(|s| s.output_id != id);
    }


}

impl CompositorHandler for Overlay {
    fn scale_factor_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_factor: i32,
    ) {
    }

    fn transform_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_transform: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
    }

    fn surface_enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for Overlay {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        self.create_surface_for(&output, qh);
    }

    fn update_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        self.refresh_surface_info(&output);
    }

    fn output_destroyed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        self.remove_surface(&output);
    }
}

impl LayerShellHandler for Overlay {
    fn closed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, layer: &LayerSurface) {
        // The compositor asked this layer surface to go away (e.g. disabled
        // layer rules); keep the other monitors running.
        warn!(target: "aqelio_glow", "a layer surface was closed by the compositor");
        self.surfaces
            .retain(|s| s.layer.wl_surface() != layer.wl_surface());
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        for s in self.surfaces.iter_mut() {
            if s.layer.wl_surface() == layer.wl_surface() {
                s.size = (configure.new_size.0.max(1), configure.new_size.1.max(1));
            }
        }
    }
}

impl ShmHandler for Overlay {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for Overlay {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState];
}

delegate_registry!(Overlay);
smithay_client_toolkit::delegate_dispatch2!(Overlay);

impl Dispatch<wl_region::WlRegion, ()> for Overlay {
    fn event(
        _state: &mut Self,
        _region: &wl_region::WlRegion,
        _event: wl_region::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}
