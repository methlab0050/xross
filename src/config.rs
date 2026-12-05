//! The config file: `$XDG_CONFIG_HOME/xross/config.toml` (or `--config PATH`).
//!
//! Every setting is optional: the file only needs what differs from the defaults in
//! `resources/default-config.toml` (built in, and copied read-only to
//! `$XDG_STATE_HOME/xross/default-config.toml` for reference). Binds merge one combo at a
//! time: the defaults' `[binds.dev]`/`[binds.prod]` entries, then the user's. The file is re-read when it changes. Tuning values (springs, gaps,
//! sensitivity, colours) apply immediately; binds and touchpad settings are recompiled
//! and reapplied; startup commands only run at startup.
//!
//! Tuning values are read through [`current`], so the pure modules (springs, swipe
//! tracking, the snap combo) don't need the config threaded through every call.

use std::{
    cell::RefCell,
    collections::BTreeMap,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use serde::Deserialize;

use crate::anim::spring::SpringParams;

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub general: General,
    pub startup: Startup,
    pub output: OutputConfig,
    pub xwayland: Xwayland,
    pub layout: Layout,
    pub gestures: Gestures,
    pub animations: Animations,
    pub overview: Overview,
    pub touchpad: Touchpad,
    pub mouse: Mouse,
    pub appearance: Appearance,
    /// Keybinds per profile, `"Super+Left" = "snap left"` (see `input::user_binds`).
    /// After [`load`], these are the defaults' entries followed by the user's.
    pub binds: Binds,
}

/// `[binds.dev]` and `[binds.prod]`: (combo, action) entries, in the order they apply.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Binds {
    #[serde(deserialize_with = "bind_entries")]
    pub dev: Vec<(String, String)>,
    #[serde(deserialize_with = "bind_entries")]
    pub prod: Vec<(String, String)>,
}

fn bind_entries<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<(String, String)>, D::Error> {
    Ok(BTreeMap::<String, String>::deserialize(d)?.into_iter().collect())
}

impl Binds {
    pub fn for_profile(&self, profile: crate::input::binds::Profile) -> &[(String, String)] {
        match profile {
            crate::input::binds::Profile::Dev => &self.dev,
            crate::input::binds::Profile::Prod => &self.prod,
        }
    }

    /// `self`'s entries, then `user`'s (which win for the same combo).
    fn then(mut self, user: Binds) -> Binds {
        self.dev.extend(user.dev);
        self.prod.extend(user.prod);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct General {
    /// What `spawn-terminal` runs, through `sh -c`.
    pub terminal: String,
    /// "dev" (Alt-based) or "prod" (Super-based). Unset: dev nested, prod on a TTY.
    /// `--binds` on the command line wins.
    pub binds: Option<String>,
}

impl Default for General {
    fn default() -> Self {
        Self { terminal: "foot".into(), binds: None }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Startup {
    /// Run once, through `sh -c`, after Xwayland is up (e.g. a wallpaper or a bar).
    pub commands: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OutputConfig {
    /// Scale factor, fractional allowed (1.25, 1.5, 2...). Unset: 1. `--scale` wins.
    pub scale: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Xwayland {
    /// Don't scale X11 apps: show their pixels 1:1 (sharp at fractional scales) and have
    /// them scale themselves via `Xft.dpi` (most toolkits do; very old apps look small).
    pub native_scaling: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Layout {
    /// Gap around and between snapped windows (logical px).
    pub gaps: i32,
    /// How quickly a second Mod+arrow must follow the first to make a quadrant.
    pub snap_combo_ms: u64,
}

impl Default for Layout {
    fn default() -> Self {
        Self { gaps: 0, snap_combo_ms: 500 }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Gestures {
    /// Finger travel (touchpad units) for one whole workspace; bigger is slower.
    pub swipe_px_per_workspace: f64,
    /// The same for panning around the open overview (two or three fingers, or
    /// scrolling): travel to move by one workspace.
    pub overview_swipe_px_per_workspace: f64,
}

impl Default for Gestures {
    fn default() -> Self {
        Self { swipe_px_per_workspace: 500.0, overview_swipe_px_per_workspace: 400.0 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Spring {
    pub stiffness: f64,
    /// 1.0 is critically damped; lower bounces, higher is sluggish.
    pub damping: f64,
}

impl Spring {
    const fn new(stiffness: f64) -> Self {
        Self { stiffness, damping: 1.0 }
    }
}

impl Default for Spring {
    fn default() -> Self {
        Self::new(800.0)
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Animations {
    /// Off: everything snaps into place instantly.
    pub enabled: bool,
    /// Sliding between workspaces.
    pub workspace: Spring,
    /// Snapping, maximizing, restoring.
    pub window: Spring,
    /// New windows appearing.
    pub open: Spring,
    /// Opening and closing the overview.
    pub overview: Spring,
    /// Panning and settling inside the overview.
    pub pan: Spring,
}

impl Default for Animations {
    fn default() -> Self {
        Self {
            enabled: true,
            workspace: Spring::new(900.0),
            window: Spring::new(700.0),
            open: Spring::new(900.0),
            overview: Spring::new(800.0),
            pan: Spring::new(600.0),
        }
    }
}

impl Animations {
    /// Spring parameters, or an effectively instant spring when animations are off.
    pub fn params(&self, spring: Spring, epsilon: f64) -> SpringParams {
        if self.enabled {
            SpringParams::new(spring.damping.max(0.05), spring.stiffness.max(1.0), epsilon)
        } else {
            SpringParams::new(1.0, 1e9, epsilon)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Overview {
    /// Workspace size in the overview, relative to the screen.
    pub scale: f64,
    /// Typing in the overview closes it and starts this (through `sh -c`), passing on
    /// what was typed. Unset: typing does nothing.
    pub launcher: Option<String>,
    /// Corner radius of workspace tiles in the overview (logical px); 0 for square.
    pub corner_radius: f64,
    /// Space between workspace tiles in the overview (logical px).
    pub gap: f64,
    /// Space kept around the windows spread out inside each tile, and between them
    /// (logical px at full size; they shrink with the tile).
    pub window_margin: f64,
    pub window_gap: f64,
}

impl Default for Overview {
    fn default() -> Self {
        Self { scale: 0.25, launcher: None, corner_radius: 12.0, gap: 24.0, window_margin: 50.0, window_gap: 48.0 }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Touchpad {
    pub tap: bool,
    pub natural_scroll: bool,
    /// Scales two-finger scrolling in apps (0.5 = half as far).
    pub scroll_factor: f64,
    /// Pointer speed, -1 (slowest) to 1 (fastest); 0 is libinput's default.
    pub accel_speed: f64,
    pub accel_profile: AccelProfile,
}

impl Default for Touchpad {
    fn default() -> Self {
        Self {
            tap: true,
            natural_scroll: true,
            scroll_factor: 1.0,
            accel_speed: 0.0,
            accel_profile: AccelProfile::Adaptive,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Mouse {
    /// Scales wheel (and trackpoint button) scrolling in apps (0.5 = half as far).
    pub scroll_factor: f64,
    /// Pointer speed, -1 (slowest) to 1 (fastest); 0 is libinput's default.
    pub accel_speed: f64,
    pub accel_profile: AccelProfile,
}

impl Default for Mouse {
    fn default() -> Self {
        Self { scroll_factor: 1.0, accel_speed: 0.0, accel_profile: AccelProfile::Adaptive }
    }
}

/// How pointer speed responds to how fast you move (libinput's acceleration profiles).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccelProfile {
    /// Faster movements move the pointer further (libinput's default).
    Adaptive,
    /// The same speed however fast you move.
    Flat,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Appearance {
    /// Behind everything (and between workspaces while they slide), as `#rrggbb`.
    pub background: String,
    /// For apps that can draw their own title bar or use ours: use ours. Apps that only
    /// do one or the other always get that.
    pub server_decorations: bool,
    /// Corner radius of windows with our title bar (logical px); 0 for square.
    pub corner_radius: f64,
    /// Soft shadows behind windows with our title bar.
    pub shadows: bool,
    /// Shadow colour, `#rrggbbaa`.
    pub shadow_color: String,
    /// How far shadows spread (logical px); bigger is softer.
    pub shadow_size: f64,
    /// Freedesktop icon theme for the title bar buttons.
    pub icon_theme: String,
    /// Font for title bars and the window switcher: a fontconfig name or pattern.
    pub font: String,
    /// Title text size (logical px).
    pub font_size: f64,
    /// Show the workspace minimap for a moment after switching workspaces. Turn it off
    /// to use your own (e.g. a quickshell widget fed by `xross events`).
    pub workspace_osd: bool,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            background: "#141419".into(),
            server_decorations: true,
            corner_radius: 10.0,
            shadows: true,
            shadow_color: "#00000066".into(),
            shadow_size: 40.0,
            icon_theme: "Adwaita".into(),
            font: "NotoSans Nerd Font".into(),
            font_size: 12.5,
            workspace_osd: true,
        }
    }
}

impl Config {
    pub fn snap_combo_timeout(&self) -> Duration {
        Duration::from_millis(self.layout.snap_combo_ms)
    }

    /// The background as RGBA, falling back to the default if it doesn't parse.
    pub fn background(&self) -> [f32; 4] {
        parse_color(&self.appearance.background).unwrap_or([0.08, 0.08, 0.10, 1.0])
    }

    /// Settings that would silently misbehave, reported as warnings.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if parse_color(&self.appearance.background).is_none() {
            out.push(format!("appearance.background: '{}' is not #rrggbb", self.appearance.background));
        }
        if parse_color(&self.appearance.shadow_color).is_none() {
            out.push(format!("appearance.shadow_color: '{}' is not #rrggbb(aa)", self.appearance.shadow_color));
        }
        if !(0.0..=64.0).contains(&self.appearance.corner_radius) {
            out.push(format!("appearance.corner_radius: {} is outside 0..64", self.appearance.corner_radius));
        }
        if !(0.05..=1.0).contains(&self.overview.scale) {
            out.push(format!("overview.scale: {} is outside 0.05..1.0", self.overview.scale));
        }
        if !(0.0..=64.0).contains(&self.overview.corner_radius) {
            out.push(format!("overview.corner_radius: {} is outside 0..64", self.overview.corner_radius));
        }
        if !(0.0..=256.0).contains(&self.overview.gap) {
            out.push(format!("overview.gap: {} is outside 0..256", self.overview.gap));
        }
        for (name, v) in [("window_margin", self.overview.window_margin), ("window_gap", self.overview.window_gap)] {
            if !(0.0..=500.0).contains(&v) {
                out.push(format!("overview.{name}: {v} is outside 0..500"));
            }
        }
        if self.gestures.swipe_px_per_workspace <= 0.0 {
            out.push("gestures.swipe_px_per_workspace must be positive".into());
        }
        if self.gestures.overview_swipe_px_per_workspace <= 0.0 {
            out.push("gestures.overview_swipe_px_per_workspace must be positive".into());
        }
        for (name, v) in [("touchpad", self.touchpad.scroll_factor), ("mouse", self.mouse.scroll_factor)] {
            if !(0.05..=10.0).contains(&v) {
                out.push(format!("{name}.scroll_factor: {v} is outside 0.05..10"));
            }
        }
        for (name, v) in [("touchpad", self.touchpad.accel_speed), ("mouse", self.mouse.accel_speed)] {
            if !(-1.0..=1.0).contains(&v) {
                out.push(format!("{name}.accel_speed: {v} is outside -1..1"));
            }
        }
        if let Some(s) = self.output.scale
            && !(0.5..=4.0).contains(&s)
        {
            out.push(format!("output.scale: {s} is outside 0.5..4.0"));
        }
        if self.layout.gaps < 0 {
            out.push("layout.gaps must not be negative".into());
        }
        if let Some(b) = &self.general.binds
            && b != "dev"
            && b != "prod"
        {
            out.push(format!("general.binds: '{b}' is not dev or prod"));
        }
        out
    }
}

/// `#rrggbb` or `#rrggbbaa`.
pub fn parse_color(s: &str) -> Option<[f32; 4]> {
    let hex = s.strip_prefix('#')?;
    if !matches!(hex.len(), 6 | 8) || !hex.is_ascii() {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok().map(|v| v as f32 / 255.0);
    let a = if hex.len() == 8 { byte(6)? } else { 1.0 };
    Some([byte(0)?, byte(2)?, byte(4)?, a])
}

// --- Loading -------------------------------------------------------------------

/// Where the config lives unless `--config` says otherwise.
pub fn default_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("xross").join("config.toml"))
}

/// xross's defaults, every option documented.
pub const DEFAULT_CONFIG: &str = include_str!("../resources/default-config.toml");

impl Config {
    /// The defaults with `user` (a config file's text) on top.
    pub fn layered(user: &str) -> Result<Config, String> {
        let defaults: Config = toml::from_str(DEFAULT_CONFIG).map_err(|e| format!("built-in defaults: {e}"))?;
        // Unset keys take their Rust defaults, which match the default config (tested).
        let mut config: Config = toml::from_str(user).map_err(|e| e.to_string())?;
        config.binds = defaults.binds.then(std::mem::take(&mut config.binds));
        Ok(config)
    }

    /// Just the defaults.
    pub fn builtin() -> Config {
        Config::layered("").expect("the built-in default config parses")
    }
}

/// Read a config file over the defaults. A missing file is just the defaults.
pub fn load(path: &Path) -> Result<Config, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Config::layered(&text).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::builtin()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Where the read-only copy of the defaults goes: `$XDG_STATE_HOME/xross/default-config.toml`.
pub fn default_copy_path() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(state.join("xross").join("default-config.toml"))
}

/// Write the read-only reference copy of the defaults, if it's missing or outdated.
pub fn write_default_copy(path: &Path) -> std::io::Result<bool> {
    use std::os::unix::fs::PermissionsExt;
    if std::fs::read_to_string(path).is_ok_and(|t| t == DEFAULT_CONFIG) {
        return Ok(false);
    }
    let dir = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(dir)?;
    // Write beside it and rename over it: replaces the old read-only copy in one step.
    let tmp = dir.join(".default-config.toml.tmp");
    let _ = std::fs::remove_file(&tmp);
    std::fs::write(&tmp, DEFAULT_CONFIG)?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o444))?;
    std::fs::rename(&tmp, path)?;
    Ok(true)
}

thread_local! {
    static CURRENT: RefCell<Rc<Config>> = RefCell::new(Rc::new(Config::default()));
}

/// The active config.
pub fn current() -> Rc<Config> {
    CURRENT.with(|c| c.borrow().clone())
}

pub fn set_current(config: Config) {
    CURRENT.with(|c| *c.borrow_mut() = Rc::new(config));
}

// --- Applying and watching -------------------------------------------------------

/// How often the config file is checked for changes.
const WATCH_INTERVAL: Duration = Duration::from_secs(1);

/// File identity for change detection: (modified time, length).
fn stamp(path: &Path) -> Option<(std::time::SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

impl crate::state::XrossState {
    /// Load the config at startup (falling back to defaults on errors) and start
    /// watching it for changes.
    pub fn init_config(&mut self, path: Option<PathBuf>) {
        if let Some(copy) = default_copy_path() {
            match write_default_copy(&copy) {
                Ok(true) => tracing::info!(path = %copy.display(), "wrote the default config"),
                Ok(false) => {}
                Err(err) => tracing::warn!(%err, path = %copy.display(), "can't write the default config"),
            }
        }
        let config = match path.as_deref().map(load) {
            Some(Ok(c)) => c,
            Some(Err(err)) => {
                tracing::warn!(%err, "config error; using defaults");
                Config::builtin()
            }
            None => Config::builtin(),
        };
        if let Some(p) = &path {
            tracing::info!(path = %p.display(), exists = p.exists(), "config");
        }
        self.config_stamp = path.as_deref().and_then(stamp);
        self.config_path = path;
        self.pending_startup_commands.extend(config.startup.commands.iter().cloned());
        self.apply_config(config);

        // Housekeeping every second: reap exited children, re-read a changed config.
        let res = self.loop_handle.insert_source(
            smithay::reexports::calloop::timer::Timer::from_duration(WATCH_INTERVAL),
            |_, _, state| {
                state.reap_children();
                state.check_config();
                smithay::reexports::calloop::timer::TimeoutAction::ToDuration(WATCH_INTERVAL)
            },
        );
        if let Err(err) = res {
            tracing::warn!(%err, "can't start the housekeeping timer");
        }
    }

    /// Re-read the config if the file changed. Errors keep the current config.
    fn check_config(&mut self) {
        let Some(path) = self.config_path.clone() else { return };
        let now = stamp(&path);
        if now == self.config_stamp {
            return;
        }
        self.config_stamp = now;
        match load(&path) {
            Ok(config) => {
                tracing::info!("config reloaded");
                self.apply_config(config);
            }
            Err(err) => tracing::warn!(%err, "config error; keeping the previous config"),
        }
    }

    /// The output scale: `--scale`, else the config's `output.scale`, else 1.
    pub fn output_scale(&self) -> f64 {
        let s = self.scale_override.or(current().output.scale).unwrap_or(1.0);
        if (0.5..=4.0).contains(&s) { s } else { 1.0 }
    }

    /// Bring every output to [`Self::output_scale`], telling surfaces their new
    /// preferred scale (fractional-scale and wl_surface.preferred_buffer_scale).
    pub fn apply_output_scale(&mut self) {
        use smithay::{
            desktop::layer_map_for_output,
            output::Scale as OutputScale,
            reexports::wayland_server::protocol::wl_surface::WlSurface,
            wayland::{
                compositor::{SurfaceData, send_surface_state},
                fractional_scale::with_fractional_scale,
            },
        };
        let scale = self.output_scale();
        let outputs: Vec<_> = self.space.outputs().cloned().collect();
        for output in outputs {
            if (output.current_scale().fractional_scale() - scale).abs() < 1e-9 {
                continue;
            }
            output.change_current_state(None, None, Some(OutputScale::Fractional(scale)), None);
            tracing::info!(scale, output = output.name(), "output scale");
            let transform = output.current_transform();
            let update = |surface: &WlSurface, data: &SurfaceData| {
                with_fractional_scale(data, |fs| fs.set_preferred_scale(scale));
                send_surface_state(surface, data, scale.ceil() as i32, transform);
            };
            for window in self.space.elements() {
                window.with_surfaces(update);
            }
            let mut layers = layer_map_for_output(&output);
            for layer in layers.layers() {
                layer.with_surfaces(update);
            }
            // Panels re-arrange for the new logical size; snapped windows follow on the
            // next frame (the usable area changed).
            layers.arrange();
        }
    }

    /// Make `config` current: profile, binds, touchpads, layout.
    pub fn apply_config(&mut self, config: Config) {
        for problem in config.problems() {
            tracing::warn!("config: {problem}");
        }
        let profile = self
            .binds_override
            .or_else(|| config.general.binds.as_deref().and_then(|b| b.parse().ok()))
            .unwrap_or(self.default_profile);
        if profile != self.bind_profile {
            tracing::info!(?profile, "bind profile changed");
        }
        self.bind_profile = profile;

        let (binds, errors) = crate::input::user_binds::compile(config.binds.for_profile(profile), profile);
        for err in errors {
            tracing::warn!("config: {err}");
        }
        self.user_binds = binds;
        let (touchpad, mouse) = (config.touchpad.clone(), config.mouse.clone());
        set_current(config);
        self.apply_output_scale();
        self.apply_xwayland_scale();

        if let Some(udev) = self.udev.as_ref() {
            udev.borrow_mut().reconfigure_input(&touchpad, &mouse);
        }
        // Gaps may have changed.
        self.relayout();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::input::{
        binds::{Action, Mods, Profile},
        user_binds::{BoundAction, compile, lookup_tap},
    };

    #[test]
    fn empty_file_is_the_default() {
        assert_eq!(toml::from_str::<Config>("").unwrap(), Config::default());
        assert_eq!(Config::layered("").unwrap(), Config::builtin());
    }

    #[test]
    fn default_config_matches_the_code_defaults() {
        // Every value in the default config is the code's default, so a user file only
        // needs what it changes.
        let mut defaults: Config = toml::from_str(DEFAULT_CONFIG).unwrap();
        defaults.binds = Binds::default();
        assert_eq!(defaults, Config::default());
    }

    #[test]
    fn default_binds_compile_cleanly() {
        let c = Config::builtin();
        for profile in [Profile::Dev, Profile::Prod] {
            let (binds, errors) = compile(c.binds.for_profile(profile), profile);
            assert!(errors.is_empty(), "{profile:?}: {errors:?}");
            assert_eq!(binds.len(), c.binds.for_profile(profile).len(), "{profile:?}: no combo listed twice");
            assert!(binds.len() >= 15, "{profile:?}: every bind is listed");
        }
        let (prod, _) = compile(&c.binds.prod, Profile::Prod);
        let logo = Mods { logo: true, ..Default::default() };
        assert_eq!(lookup_tap(&prod, logo), Some(&BoundAction::Builtin(Action::Overview)), "tap Super");
        let (dev, _) = compile(&c.binds.dev, Profile::Dev);
        let shift_alt = Mods { shift: true, alt: true, ..Default::default() };
        assert_eq!(lookup_tap(&dev, shift_alt), Some(&BoundAction::Builtin(Action::Overview)), "tap Shift+Alt");
    }

    #[test]
    fn user_binds_layer_over_the_defaults() {
        let c = Config::layered("[binds.prod]\n\"Super+q\" = \"close\"\n\"Super\" = \"none\"\n").unwrap();
        let (prod, errors) = compile(&c.binds.prod, Profile::Prod);
        assert!(errors.is_empty());
        let logo = Mods { logo: true, ..Default::default() };
        assert!(lookup_tap(&prod, logo).is_none(), "tap removed");
        assert_eq!(prod.len(), Config::builtin().binds.prod.len(), "one added, one removed; the rest stay");
        assert_eq!(c.binds.dev, Config::builtin().binds.dev, "dev untouched");
    }

    #[test]
    fn old_flat_binds_table_is_an_error() {
        assert!(Config::layered("[binds]\n\"Mod+q\" = \"close\"\n").is_err());
    }

    #[test]
    fn default_copy_is_written_read_only_and_refreshed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("xross-test-{}", std::process::id()));
        let path = dir.join("xross/default-config.toml");
        assert!(write_default_copy(&path).unwrap(), "written when missing");
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o444);
        assert!(!write_default_copy(&path).unwrap(), "left alone when current");
        // An outdated copy (even read-only) is replaced.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::write(&path, "old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
        assert!(write_default_copy(&path).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), DEFAULT_CONFIG);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn partial_sections() {
        let c: Config = toml::from_str("[layout]\ngaps = 8\n[animations.window]\nstiffness = 300").unwrap();
        assert_eq!(c.layout.gaps, 8);
        assert_eq!(c.layout.snap_combo_ms, 500, "unset keys keep their defaults");
        assert_eq!(c.animations.window, Spring { stiffness: 300.0, damping: 1.0 });
    }

    #[test]
    fn unknown_keys_are_errors() {
        assert!(toml::from_str::<Config>("[layout]\ngap = 8").is_err(), "typos shouldn't pass silently");
    }

    #[test]
    fn colors() {
        assert_eq!(parse_color("#ff0000"), Some([1.0, 0.0, 0.0, 1.0]));
        assert_eq!(parse_color("#00000080").map(|c| (c[3] * 255.0).round()), Some(128.0));
        assert_eq!(parse_color("ff0000"), None);
        assert_eq!(parse_color("#12345"), None);
    }

    #[test]
    fn problems_are_reported() {
        let c: Config = toml::from_str("[appearance]\nbackground = \"blue\"\n[overview]\nscale = 2.0").unwrap();
        assert_eq!(c.problems().len(), 2);
        assert!(Config::default().problems().is_empty());
    }

    #[test]
    fn disabled_animations_are_instant() {
        let a = Animations { enabled: false, ..Default::default() };
        assert!(a.params(a.window, 0.001).stiffness > 1e8);
    }
}
