use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use egui::{PointerButton, Vec2b};
use egui_plot::{Line, MarkerShape, Plot, PlotPoint, PlotPoints, PlotResponse, PlotTransform, Points};

use crate::csv_watcher::{CsvWatcher, LoadPolicy};
use crate::custom_legend::LegendEntry;
use crate::decimate::{Scale, View};
use crate::groups::GroupConfig;
use crate::plot_state::{GroupView, PlotData, PlotMode};
use crate::settings::SettingsWindow;
use crate::toolbar::ToolbarState;
use crate::{Cli, resolve_colors};

/// Cycle marker shapes per series index
const MARKER_SHAPES: [MarkerShape; 5] = [
    MarkerShape::Circle,
    MarkerShape::Square,
    MarkerShape::Diamond,
    MarkerShape::Cross,
    MarkerShape::Plus,
];

/// id_salt of the linked-x-axis group shared by all stacked sub-plots
const X_LINK_GROUP: &str = "tailf_x_link";

/// Minimum y-axis width so stacked sub-plots align horizontally
const Y_AXIS_MIN_WIDTH: f32 = 52.0;

/// Auto-fit margin fraction (mimics egui_plot's native auto bounds feel)
const AUTO_MARGIN: f64 = 0.05;

/// How far beyond the visible range lines and markers are still prepared,
/// as a fraction of the view's width / height on each side. What to draw is
/// chosen with the view the plot had after the previous frame; the margin
/// covers a pan made since.
const CULL_MARGIN: f64 = 0.25;

/// What a plot can show, by which its series are reduced (see decimate.rs).
#[derive(Clone, Copy)]
struct Shown {
    scale: Scale,
    /// The visible range plus `CULL_MARGIN`
    kept: View,
}

/// Scale and visible range of `transform`, if it has usable ones (not
/// before a plot's first layout, or with nothing to show).
fn shown_by(transform: &PlotTransform) -> Option<(Scale, View)> {
    let [dx, dy] = transform.dpos_dvalue();
    let scale = Scale { x: dx.abs(), y: dy.abs() };
    let bounds = transform.bounds();
    let (min, max) = (bounds.min(), bounds.max());
    let view = View { x: (min[0], max[0]), y: (min[1], max[1]) };
    let usable = |v: f64| v.is_finite() && v > 0.0;
    (usable(scale.x) && usable(scale.y) && view.is_valid()).then_some((scale, view))
}

/// `--oneshot`: capture anyway once this long has passed without the view
/// settling (e.g. a file that never appears, an offset that never resolves).
pub const ONESHOT_TIMEOUT: Duration = Duration::from_secs(15);
/// `--oneshot` frame pacing while waiting to settle. Must exceed egui's
/// predicted frame time (1/60 s): shorter delays are rounded down to an
/// immediate repaint, which the settle check reads as "still changing".
const ONESHOT_FRAME_DELAY: Duration = Duration::from_millis(50);
/// `--oneshot`: consecutive settled frames required before capturing.
const ONESHOT_STABLE_FRAMES: u32 = 2;
/// `--oneshot`: minimum frames before a capture (fonts, legend sizing pass).
const ONESHOT_MIN_FRAMES: u32 = 3;

/// State of a `--oneshot` run: wait for the view to settle, capture one
/// screenshot, write it as PNG, close.
struct OneShot {
    path: PathBuf,
    /// `--oneshot-settings`: where the settings window's capture goes
    settings_path: Option<PathBuf>,
    started: Instant,
    frames: u32,
    /// Consecutive frames that met every settle condition.
    stable: u32,
    /// Screenshot requested; data polling is frozen from here on so the
    /// captured frame shows the state that was judged settled.
    requested: bool,
    timed_out: bool,
    /// The main window's capture arrived (written or failed)
    saved: bool,
    /// The settings window's capture arrived (written or failed)
    settings_saved: bool,
    /// A capture could not be written
    failed: bool,
    /// Where each window's screenshot callback leaves its image
    capture: CaptureSlot,
    settings_capture: CaptureSlot,
}

/// Where a screenshot callback leaves its image. The callback runs once the
/// renderer has read the pixels back, outside any UI pass; the next pass of
/// the main window takes the image and writes it.
#[derive(Clone, Default)]
struct CaptureSlot(Arc<Mutex<Option<Arc<egui::ColorImage>>>>);

impl CaptureSlot {
    /// A callback that stores the screenshot here and wakes the main window.
    /// Each request has its own callback, so the two windows' captures cannot
    /// be mixed up.
    fn callback(&self, ctx: &egui::Context) -> egui::ScreenshotCallback {
        let (slot, ctx) = (self.clone(), ctx.clone());
        egui::ScreenshotCallback::new(move |image| {
            *slot.lock() = Some(image);
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        })
    }

    fn take(&self) -> Option<Arc<egui::ColorImage>> {
        self.lock().take()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Arc<egui::ColorImage>>> {
        // Nothing can panic while holding it; never poison the exit path
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl OneShot {
    fn finished(&self) -> bool {
        self.saved && (self.settings_path.is_none() || self.settings_saved)
    }
}

/// Write one capture and report it on stdout; false = not written.
fn write_capture(path: &Path, image: &egui::ColorImage) -> bool {
    match save_png(path, image) {
        Ok(()) => {
            let shown = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
            println!("SCREENSHOT: {}", shown.display());
            true
        }
        Err(e) => {
            println!("EXCEPTION: oneshot: cannot write {}: {}", path.display(), e);
            false
        }
    }
}

/// Write a screenshot as an opaque RGBA PNG.
fn save_png(path: &Path, image: &egui::ColorImage) -> Result<(), String> {
    let [w, h] = image.resolution();
    let mut rgba = Vec::with_capacity(w * h * 4);
    for c in image.pixels() {
        rgba.extend_from_slice(&[c.r(), c.g(), c.b(), 255]);
    }
    image::save_buffer(path, &rgba, w as u32, h as u32, image::ColorType::Rgba8)
        .map_err(|e| e.to_string())
}

/// Expand a min/max extent by a margin fraction (fixed margin when degenerate).
/// A reversed pair is normalized first — feeding `min > max` into
/// `PlotBounds` collapses the axis to a sliver around the midpoint.
fn with_margin((lo, hi): (f64, f64), frac: f64) -> (f64, f64) {
    let (lo, hi) = if lo <= hi { (lo, hi) } else { (hi, lo) };
    let m = (hi - lo) * frac;
    let m = if m > 0.0 { m } else { 1.0 };
    (lo - m, hi + m)
}

/// A plot axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Axis {
    X,
    Y,
}

/// Visit one series' visible slice in render space exactly as it is drawn:
/// `Some([x, y])` per plotted point, `None` where the line breaks. An empty
/// or non-finite cell breaks the line; under a log scale a non-positive value
/// is skipped without a break (the line joins across it).
fn visit_drawn(
    points: &[(f64, Option<f64>)],
    offset: f64,
    is_log_scale: bool,
    mut f: impl FnMut(Option<[f64; 2]>),
) {
    for &(x, y_opt) in points {
        match y_opt {
            Some(y) if y.is_finite() => {
                let y_render = if is_log_scale {
                    if y > 0.0 { y.log10() } else { continue; }
                } else {
                    y
                };
                f(Some([x + offset, y_render]));
            }
            _ => f(None),
        }
    }
}

/// Grow a min/max extent by one value.
fn extend(ext: &mut Option<(f64, f64)>, v: f64) {
    *ext = Some(match *ext {
        None => (v, v),
        Some((a, b)) => (a.min(v), b.max(v)),
    });
}

/// Parameter range `[t0, t1]` within `[0, 1]` over which `a + (b - a)·t`
/// stays inside `[lo, hi]`; None when the segment never enters it.
fn clip_param(a: f64, b: f64, lo: f64, hi: f64) -> Option<(f64, f64)> {
    let d = b - a;
    if d == 0.0 {
        return (a >= lo && a <= hi).then_some((0.0, 1.0));
    }
    let (t0, t1) = ((lo - a) / d, (hi - a) / d);
    let (t0, t1) = if t0 <= t1 { (t0, t1) } else { (t1, t0) };
    let (t0, t1) = (t0.max(0.0), t1.min(1.0));
    (t0 <= t1).then_some((t0, t1))
}

/// Grow `ext` by the extent along `fit` of the geometry drawn for one series
/// slice, limited to where the other axis lies within `band` (None = no
/// limit). Line segments are clipped to the band, so a line crossing it
/// contributes the part inside even when both of its points lie outside.
fn drawn_extent(
    points: &[(f64, Option<f64>)],
    offset: f64,
    is_log_scale: bool,
    fit: Axis,
    band: Option<(f64, f64)>,
    ext: &mut Option<(f64, f64)>,
) {
    // (index of the fitted coordinate, index of the band coordinate)
    let (fi, bi) = match fit {
        Axis::X => (0, 1),
        Axis::Y => (1, 0),
    };
    let mut prev: Option<[f64; 2]> = None;
    visit_drawn(points, offset, is_log_scale, |p| {
        let Some(p) = p else {
            prev = None;
            return;
        };
        match band {
            None => extend(ext, p[fi]),
            Some((lo, hi)) => {
                // A lone point (no segment on either side) counts on its own.
                if p[bi] >= lo && p[bi] <= hi {
                    extend(ext, p[fi]);
                }
                if let Some(q) = prev {
                    if let Some((t0, t1)) = clip_param(q[bi], p[bi], lo, hi) {
                        extend(ext, q[fi] + (p[fi] - q[fi]) * t0);
                        extend(ext, q[fi] + (p[fi] - q[fi]) * t1);
                    }
                }
            }
        }
        prev = Some(p);
    });
}

/// Auto-fit extent along `fit` (render space: log10 Y under a log scale) of
/// the visible series belonging to `stack_id`, over their visible slices,
/// limited to `band` on the other axis.
///
/// With both axes on auto there is no band: the extent is everything drawn.
/// With only one auto axis, the band is the range the other (manual) axis
/// currently shows, so data that cannot appear on screen anyway does not
/// stretch the auto axis — it trims to what is drawn inside the band and
/// still grows as new data arrives there.
fn stack_extent(
    data: &PlotData,
    views: &[Option<GroupView>],
    series_stacks: &[usize],
    series_visible: &[bool],
    stack_id: usize,
    is_log_scale: bool,
    fit: Axis,
    band: Option<(f64, f64)>,
) -> Option<(f64, f64)> {
    let mut ext: Option<(f64, f64)> = None;
    let mut flat_idx = 0usize;
    for (gi, group) in data.groups.iter().enumerate() {
        let view = views.get(gi).copied().flatten();
        for series in &group.series {
            let i = flat_idx;
            flat_idx += 1;
            if series_stacks.get(i).copied().unwrap_or(1) != stack_id {
                continue;
            }
            if !series_visible.get(i).copied().unwrap_or(true) {
                continue;
            }
            let Some(v) = view else { continue };
            let start = v.range.0.min(series.points.len());
            let end = v.range.1.min(series.points.len());
            drawn_extent(
                &series.points[start..end],
                v.offset,
                is_log_scale,
                fit,
                band,
                &mut ext,
            );
        }
    }
    ext
}

/// What group `gi`'s watcher must read besides the newest `--max-points`
/// rows (see `PlotData::offset` for how origin and anchors are used).
fn load_policy(groups: &[GroupConfig], gi: usize, cli: &Cli) -> LoadPolicy {
    let epoch = |g: &GroupConfig| g.epochtime_col > 0;
    let aligned = !cli.absolute_x && epoch(&groups[0]);
    LoadPolicy {
        keep_rows: cli.max_points.max(1),
        // Only the first file's origin is the shared display origin.
        need_origin: gi == 0 && !cli.absolute_x,
        // A later file aligns its first epoch to the first file's; the
        // first file's anchor matters only if some later file uses it.
        need_anchor: aligned
            && epoch(&groups[gi])
            && (gi > 0 || groups[1..].iter().any(epoch)),
    }
}

/// Deduplicate series names across all groups (flat order): the first
/// occurrence keeps its name, later ones get "(2)", "(3)", ... suffixes.
/// Covers inherited --y-names, explicit duplicates, and the same file
/// appearing in several groups.
fn dedupe_series_names(groups: &mut [Vec<String>]) {
    use std::collections::{HashMap, HashSet};
    let mut used: HashSet<String> = HashSet::new();
    let mut counts: HashMap<String, usize> = HashMap::new();
    for names in groups.iter_mut() {
        for name in names.iter_mut() {
            let count = counts.entry(name.clone()).or_insert(0);
            *count += 1;
            let mut candidate = if *count == 1 {
                name.clone()
            } else {
                format!("{}({})", name, count)
            };
            // A suffixed name may itself collide with an explicit name
            // (e.g. "A", "A", "A(2)") — keep bumping until unique.
            while !used.insert(candidate.clone()) {
                *count += 1;
                candidate = format!("{}({})", name, count);
            }
            *name = candidate;
        }
    }
}

/// Series names, stacks and units the view derives from the settings.
struct SeriesLayout {
    /// Legend names per file group, deduplicated across groups
    names: Vec<Vec<String>>,
    /// Flat across all groups, in (group, series) order
    series_stacks: Vec<usize>,
    /// Used stack indices, sorted ascending — one sub-plot per entry
    stacks: Vec<usize>,
    /// Y unit per entry of `stacks`
    stack_units: Vec<String>,
    series_units: Vec<String>,
}

impl SeriesLayout {
    fn new(cli: &Cli, groups: &[GroupConfig]) -> Self {
        let multi_file = groups.len() > 1;
        let mut names: Vec<Vec<String>> = groups
            .iter()
            .map(|cfg| {
                if cfg.y_names.is_empty() {
                    // Default names get a file-stem prefix in multi-file mode so
                    // identical column numbers from different files stay distinct.
                    let stem = cfg
                        .csv_path
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    cfg.y_cols
                        .iter()
                        .map(|c| {
                            if multi_file {
                                format!("{}:Col{}", stem, c)
                            } else {
                                format!("Col{}", c)
                            }
                        })
                        .collect()
                } else {
                    cfg.y_names.clone()
                }
            })
            .collect();
        dedupe_series_names(&mut names);

        // Flat per-series stack index ((group, series) order, 1-based)
        let mut series_stacks: Vec<usize> = Vec::new();
        for (cfg, names) in groups.iter().zip(&names) {
            for i in 0..names.len() {
                series_stacks.push(cfg.y_stacks.get(i).copied().unwrap_or(1).max(1));
            }
        }
        let mut stacks: Vec<usize> = series_stacks.clone();
        stacks.sort_unstable();
        stacks.dedup();
        if stacks.is_empty() {
            stacks.push(1);
        }
        let stack_unit = |s: usize| -> String {
            cli.y_units
                .get(s - 1)
                .cloned()
                .unwrap_or_else(|| cli.y_unit.clone())
        };
        let stack_units = stacks.iter().map(|&s| stack_unit(s)).collect();
        let series_units = series_stacks.iter().map(|&s| stack_unit(s)).collect();
        Self { names, series_stacks, stacks, stack_units, series_units }
    }
}

/// Start reading every file group from scratch.
fn load_files(
    ctx: &egui::Context,
    cli: &Cli,
    groups: &[GroupConfig],
    names: &[Vec<String>],
) -> (PlotData, Vec<CsvWatcher>) {
    let mut data = PlotData::new(cli.absolute_x);
    let mut watchers = Vec::new();
    for (gi, (cfg, names)) in groups.iter().zip(names).enumerate() {
        data.add_group(names, cfg.epochtime_col > 0);

        let mut watcher = CsvWatcher::new(cfg, load_policy(groups, gi, cli));
        // One-shot paces its own passes and polls on each (oneshot_tick):
        // change notifications would only add immediate repaints, which a
        // file written faster than the pacing turns into a never-settling
        // view.
        if cli.oneshot.is_none() {
            watcher.start(ctx);
        }
        watchers.push(watcher);
    }
    (data, watchers)
}

/// Whether two sets of file groups read the same rows. Stacks only place
/// series in sub-plots (handled through the series layout), and lists that
/// place them the same way may be written differently.
fn reads_same(a: &[GroupConfig], b: &[GroupConfig]) -> bool {
    let without_stacks = |groups: &[GroupConfig]| -> Vec<GroupConfig> {
        groups
            .iter()
            .map(|g| GroupConfig { y_stacks: Vec::new(), ..g.clone() })
            .collect()
    };
    without_stacks(a) == without_stacks(b)
}

fn x_axis_label(cli: &Cli) -> String {
    if cli.x_unit.is_empty() {
        cli.x_axis_label.clone()
    } else {
        format!("{} ({})", cli.x_axis_label, cli.x_unit)
    }
}

pub struct PlotApp {
    /// Settings in effect: global options and one config per file group
    cli: Cli,
    groups: Vec<GroupConfig>,
    watchers: Vec<CsvWatcher>,
    data: PlotData,
    toolbar: ToolbarState,
    repaint_interval_ms: u64,
    x_axis_label: String,
    x_unit: String,
    line_width: f32,
    colors: Vec<[u8; 3]>,
    max_points: usize,
    max_x_range: f64,
    marker_radius: f32,
    /// First group's resolved proportion (used for tooltip time formatting)
    x_proportion: f64,
    /// Used stack indices, sorted ascending — one sub-plot per entry
    stacks: Vec<usize>,
    /// Y unit per entry of `stacks`
    stack_units: Vec<String>,
    /// Legend names per file group (as loaded into `data`)
    series_names: Vec<Vec<String>>,
    /// Flat across all groups, in (group, series) order
    series_stacks: Vec<usize>,
    series_units: Vec<String>,
    series_visible: Vec<bool>,
    /// Shared y-axis width (min_width fed to every sub-plot). Ratchets up to
    /// the widest measured axis so all frames align pixel-exact; resets on Home.
    y_axis_width: f32,
    /// Per stack row: bounds to force on the next frame, per axis. Kept split
    /// because a gesture usually pins only one axis of one sub-plot — writing
    /// X on the others would fight the linked x axis.
    pending_x: Vec<Option<(f64, f64)>>,
    pending_y: Vec<Option<(f64, f64)>>,
    /// Per stack row: currently displayed bounds (x_min, x_max, y_min, y_max)
    current_bounds: Vec<Option<(f64, f64, f64, f64)>>,
    /// Physical pixel placement for SetWindowPos: [x, y, width, height]
    target_placement: Option<[i32; 4]>,
    /// This instance's own root window (HWND as isize)
    root_hwnd: Option<isize>,
    placement_applied: bool,
    oneshot: Option<OneShot>,
    settings: SettingsWindow,
    /// `--oneshot-settings` tab, opened on the first pass
    oneshot_settings_tab: Option<String>,
}

impl PlotApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        cli: Cli,
        groups: Vec<GroupConfig>,
        target_placement: Option<[i32; 4]>,
    ) -> Self {
        crate::register_fonts(&cc.egui_ctx);

        let layout = SeriesLayout::new(&cli, &groups);
        let (data, watchers) = load_files(&cc.egui_ctx, &cli, &groups, &layout.names);
        let series_total = data.series_count();

        let mut toolbar = ToolbarState::default();
        toolbar.set_log_scale(cli.log_y);

        let n_stacks = layout.stacks.len();
        Self {
            watchers,
            data,
            toolbar,
            repaint_interval_ms: cli.repaint_interval_ms,
            x_axis_label: x_axis_label(&cli),
            x_unit: cli.x_unit.clone(),
            line_width: cli.line_width,
            colors: resolve_colors(&cli.colors),
            max_points: cli.max_points,
            max_x_range: cli.max_x_range,
            marker_radius: cli.marker_radius,
            x_proportion: groups[0].x_proportion,
            stacks: layout.stacks,
            stack_units: layout.stack_units,
            series_names: layout.names,
            series_stacks: layout.series_stacks,
            series_units: layout.series_units,
            series_visible: vec![true; series_total],
            y_axis_width: Y_AXIS_MIN_WIDTH,
            pending_x: vec![None; n_stacks],
            pending_y: vec![None; n_stacks],
            current_bounds: vec![None; n_stacks],
            target_placement,
            root_hwnd: crate::native_hwnd(cc),
            placement_applied: false,
            oneshot: cli.oneshot.clone().map(|path| OneShot {
                settings_path: cli.oneshot_settings.as_ref().map(|_| {
                    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
                    path.with_file_name(format!("{stem}-settings.png"))
                }),
                path,
                started: Instant::now(),
                frames: 0,
                stable: 0,
                requested: false,
                timed_out: false,
                saved: false,
                settings_saved: false,
                failed: false,
                capture: CaptureSlot::default(),
                settings_capture: CaptureSlot::default(),
            }),
            settings: SettingsWindow::new(Arc::new(crate::load_icon())),
            oneshot_settings_tab: cli.oneshot_settings.clone(),
            cli,
            groups,
        }
    }

    /// Apply settings from the settings window. Files are read again only
    /// when what is read changes (file groups, --max-points, --absolute-x);
    /// everything else applies in place.
    fn apply_config(&mut self, ctx: &egui::Context, cli: Cli, groups: Vec<GroupConfig>) {
        let layout = SeriesLayout::new(&cli, &groups);
        let reload = !reads_same(&groups, &self.groups)
            || cli.max_points != self.cli.max_points
            || cli.absolute_x != self.cli.absolute_x;
        if reload {
            let (data, watchers) = load_files(ctx, &cli, &groups, &layout.names);
            self.data = data;
            self.watchers = watchers;
            self.toolbar.need_home = true;
        }
        // Hidden series (legend clicks) stay hidden while the series are the same
        if layout.names != self.series_names {
            self.series_visible = vec![true; layout.names.iter().map(Vec::len).sum()];
        }
        // Per-stack state has one entry per sub-plot (indexing past it panics)
        if layout.stacks != self.stacks {
            let n = layout.stacks.len();
            self.pending_x = vec![None; n];
            self.pending_y = vec![None; n];
            self.current_bounds = vec![None; n];
            self.y_axis_width = Y_AXIS_MIN_WIDTH;
            self.toolbar.need_home = true;
        }
        self.stacks = layout.stacks;
        self.stack_units = layout.stack_units;
        self.series_names = layout.names;
        self.series_stacks = layout.series_stacks;
        self.series_units = layout.series_units;

        self.repaint_interval_ms = cli.repaint_interval_ms;
        self.x_axis_label = x_axis_label(&cli);
        self.x_unit = cli.x_unit.clone();
        self.line_width = cli.line_width;
        self.colors = resolve_colors(&cli.colors);
        self.max_points = cli.max_points;
        self.max_x_range = cli.max_x_range;
        self.marker_radius = cli.marker_radius;
        self.x_proportion = groups[0].x_proportion;
        // The toolbar notices the change and fits the view (as a click would)
        self.toolbar.log_scale = cli.log_y;

        let title = crate::window_title(&groups);
        if title != crate::window_title(&self.groups) {
            ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Title(title));
        }
        if cli.bounds != self.cli.bounds || cli.monitor != self.cli.monitor {
            self.place_window(&cli);
        }
        self.cli = cli;
        self.groups = groups;
    }

    /// Move the main window to `--bounds` on `--monitor`, or without bounds
    /// to the center of `--monitor` keeping its size.
    fn place_window(&self, cli: &Cli) {
        let Some(hwnd) = self.root_hwnd else { return };
        // Un-maximize only when something is placed: cleared bounds keep
        // the window as it is
        #[cfg(windows)]
        {
            if let Some([x, y, w, h]) = crate::physical_placement(cli) {
                crate::restore_if_maximized(hwnd);
                crate::apply_window_placement(hwnd, x, y, w, h);
            } else if let Some(work) = cli.monitor.and_then(crate::work_area_of_monitor) {
                crate::restore_if_maximized(hwnd);
                crate::center_window(hwnd, work);
            }
        }
        #[cfg(not(windows))]
        let _ = (hwnd, cli);
    }

    /// The settings in effect as the settings window shows them: the log
    /// scale as toggled in the toolbar.
    fn current_settings(&self) -> Cli {
        let mut cli = self.cli.clone();
        cli.log_y = self.toolbar.log_scale;
        cli
    }
}

impl eframe::App for PlotApp {
    /// Convert scroll-wheel to zoom (inject Ctrl so egui treats scroll as zoom_delta)
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        use egui::Event;
        // One-shot: a window that opens under the cursor would otherwise
        // capture a hover crosshair/tooltip, making the result arbitrary.
        if self.oneshot.is_some() {
            raw_input.events.retain(|e| {
                !matches!(
                    e,
                    Event::PointerMoved(_)
                        | Event::MouseMoved(_)
                        | Event::PointerButton { .. }
                        | Event::PointerGone
                        | Event::MouseWheel { .. }
                        | Event::Touch { .. }
                        | Event::Zoom(_)
                        | Event::Rotate(_)
                )
            });
        }
        // The hook also runs for the settings window, where a wheel scrolls
        if raw_input.viewport_id != egui::ViewportId::ROOT {
            return;
        }
        for event in &mut raw_input.events {
            if let Event::MouseWheel { modifiers, .. } = event {
                modifiers.ctrl = true;
            }
        }
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some((cli, groups)) = self.settings.logic(ctx) {
            self.apply_config(ctx, cli, groups);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // First frame: Win32 SetWindowPos for precise physical coordinate placement
        if !self.placement_applied {
            self.placement_applied = true;
            if let (Some(hwnd), Some([x, y, w, h])) = (self.root_hwnd, self.target_placement) {
                crate::apply_window_placement(hwnd, x, y, w, h);
            }
        }

        self.oneshot_receive(ui.ctx());

        // A requested one-shot capture freezes the data it was judged on.
        let frozen = self.oneshot.as_ref().is_some_and(|o| o.requested);
        if !frozen {
            for (i, watcher) in self.watchers.iter_mut().enumerate() {
                watcher.poll(&mut self.data, i);
            }
        }
        // One-shot paces its own frames (see oneshot_tick)
        if self.oneshot.is_none() {
            ui.ctx()
                .request_repaint_after(Duration::from_millis(self.repaint_interval_ms));
        }

        egui::Panel::top("toolbar").show(ui, |ui| {
            self.toolbar.ui(ui);
        });
        let oneshot_tab = self.oneshot_settings_tab.take();
        if std::mem::take(&mut self.toolbar.open_settings) || oneshot_tab.is_some() {
            let cli = self.current_settings();
            let groups = self.groups.clone();
            self.settings.open(ui.ctx(), self.root_hwnd, cli, groups, oneshot_tab.as_deref());
        }

        if self.toolbar.show_about {
            crate::render_about_modal(ui.ctx(), &mut self.toolbar.show_about);
        }

        let mut all_resolved = false;
        egui::CentralPanel::default().show(ui, |ui| {
            let mode = self.toolbar.mode;
            let is_log_scale = self.toolbar.log_scale;
            let allow_drag = mode == PlotMode::None;
            let is_zoom_in = mode == PlotMode::ZoomIn;

            // Home: reset all sub-plots to full auto view
            let do_reset = self.toolbar.need_home;
            if do_reset {
                self.toolbar.auto_x = true;
                self.toolbar.auto_y = true;
                for p in self.pending_x.iter_mut() {
                    *p = None;
                }
                for p in self.pending_y.iter_mut() {
                    *p = None;
                }
                // Re-fit the shared axis width from scratch (ranges change on Home)
                self.y_axis_width = Y_AXIS_MIN_WIDTH;
                self.toolbar.need_home = false;
            }

            let views = self.data.views(self.max_points, self.max_x_range);
            all_resolved = views.iter().all(Option::is_some);
            let auto_x = self.toolbar.auto_x;
            let auto_y = self.toolbar.auto_y;

            // Manual auto-fit extents. X spans the union of every stack: a
            // native per-plot auto would fit each sub-plot to its own data
            // only and fight the linked x axis. With exactly one axis on
            // auto, each stack's fit is limited to the band its manual axis
            // showed last frame (see stack_extent). No extent = the axis
            // keeps its last range.
            let extent = |stack_id: usize, fit: Axis, band: Option<(f64, f64)>| {
                stack_extent(
                    &self.data,
                    &views,
                    &self.series_stacks,
                    &self.series_visible,
                    stack_id,
                    is_log_scale,
                    fit,
                    band,
                )
            };
            let mut global_x: Option<(f64, f64)> = None;
            if auto_x {
                for (r, &stack_id) in self.stacks.iter().enumerate() {
                    let band = if auto_y {
                        None
                    } else {
                        self.current_bounds[r].map(|c| (c.2, c.3))
                    };
                    if let Some((lo, hi)) = extent(stack_id, Axis::X, band) {
                        extend(&mut global_x, lo);
                        extend(&mut global_x, hi);
                    }
                }
            }
            let stack_y: Vec<Option<(f64, f64)>> = self
                .stacks
                .iter()
                .enumerate()
                .map(|(r, &stack_id)| {
                    if !auto_y {
                        return None;
                    }
                    let band = if auto_x {
                        None
                    } else {
                        self.current_bounds[r].map(|c| (c.0, c.1))
                    };
                    extent(stack_id, Axis::Y, band)
                })
                .collect();

            let n = self.stacks.len();
            let spacing_y = ui.spacing().item_spacing.y;
            let plot_h =
                ((ui.available_height() - spacing_y * (n as f32 - 1.0)) / n as f32).max(50.0);

            // --- Render every stacked sub-plot, collecting responses ---
            let mut shows: Vec<PlotResponse<()>> = Vec::with_capacity(n);
            for (r, &stack_id) in self.stacks.iter().enumerate() {
                let is_bottom = r == n - 1;
                let unit = self.stack_units[r].clone();
                // A blank (not empty) label keeps the unit strip present on
                // every sub-plot so their axis offsets stay comparable.
                let axis_label = if n > 1 && unit.is_empty() {
                    " ".to_string()
                } else {
                    unit.clone()
                };

                let mut plot = Plot::new(("main_plot", stack_id))
                    .height(plot_h)
                    .y_axis_label(axis_label)
                    .y_axis_min_width(self.y_axis_width)
                    .link_axis(egui::Id::unique(X_LINK_GROUP), Vec2b::new(true, false))
                    .show_axes(Vec2b::new(is_bottom, true))
                    .allow_drag(allow_drag)
                    .allow_scroll(false)
                    .allow_boxed_zoom(is_zoom_in)
                    .boxed_zoom_pointer_button(PointerButton::Primary)
                    .allow_zoom(true)
                    .allow_axis_zoom_drag(false)
                    .allow_double_click_reset(false)
                    .show_x(false) // suppress built-in tooltip (renders empty roundbox in 0.34)
                    .show_y(false)
                    .y_axis_formatter(move |mark, range| {
                        let range_size = range.end() - range.start();
                        if is_log_scale {
                            // As many digits as the grid line's own
                            // subdivision has: 1e0, 2e0, 1.1e0, 1.25e0 ...
                            let real_value = 10_f64.powf(mark.value);
                            let s = format!("{:.*e}", crate::log_grid::decimals(&mark), real_value);
                            if let Some(e_pos) = s.find('e') {
                                let (mantissa, exp) = s.split_at(e_pos);
                                let trimmed = mantissa.trim_end_matches('0').trim_end_matches('.');
                                format!("{}{}", trimmed, exp)
                            } else { s }
                        } else {
                            // Dynamic decimals from the visible range's
                            // magnitude (tiny ranges like 1e-4 A need more
                            // than a fixed 4-decimal cap).
                            let precision = if range_size > 0.0 {
                                (2.0 - range_size.log10().floor()).clamp(0.0, 10.0) as usize
                            } else {
                                2
                            };
                            let s = format!("{:.*}", precision, mark.value);
                            if s.contains('.') {
                                s.trim_end_matches('0').trim_end_matches('.').to_string()
                            } else {
                                s
                            }
                        }
                    });

                if is_log_scale {
                    plot = plot.y_grid_spacer(crate::log_grid::marks);
                }
                if is_bottom {
                    plot = plot.x_axis_label(&self.x_axis_label);
                }
                if do_reset {
                    plot = plot.reset();
                }

                let pending_x = self.pending_x[r].take();
                let pending_y = self.pending_y[r].take();
                let y_fit = stack_y[r];
                let pixels_per_point = f64::from(ui.ctx().pixels_per_point());
                // The room a marker is given: half its width. Neighbouring
                // markers may overlap by half; with a whole width each, the
                // gaps between them looked too wide at some zoom levels.
                let marker_spacing = f64::from(self.marker_radius.max(0.0));
                let mut shown: Option<Shown> = None;

                let response = plot.show(ui, |plot_ui| {
                    shown = shown_by(plot_ui.transform())
                        .map(|(scale, view)| Shown { scale, kept: view.expanded(CULL_MARGIN) });

                    // egui_plot's own auto-bounds are never used: auto-fit is
                    // done manually below. Its memory starts out (and returns
                    // after Home's reset) with native auto on, which would
                    // otherwise keep fitting per sub-plot whenever no bound
                    // is set below — e.g. Auto turned off before any data.
                    // With it off, an axis with nothing to fit keeps its last
                    // range.
                    plot_ui.set_auto_bounds(Vec2b::FALSE);

                    // Each axis is driven independently: an axis that is
                    // neither auto-fitted nor explicitly pinned this frame is
                    // left to the plot's own memory, so a gesture applied to
                    // it (zoom / pan / the linked x axis) survives.
                    //
                    if auto_x {
                        if let Some(e) = global_x {
                            let (x0, x1) = with_margin(e, AUTO_MARGIN);
                            plot_ui.set_plot_bounds_x(x0..=x1);
                        }
                    } else if let Some((x0, x1)) = pending_x {
                        plot_ui.set_plot_bounds_x(x0..=x1);
                    }
                    if auto_y {
                        if let Some(e) = y_fit {
                            let (y0, y1) = with_margin(e, AUTO_MARGIN);
                            plot_ui.set_plot_bounds_y(y0..=y1);
                        }
                    } else if let Some((y0, y1)) = pending_y {
                        plot_ui.set_plot_bounds_y(y0..=y1);
                    }

                    let mut flat_idx = 0usize;
                    for (gi, group) in self.data.groups.iter().enumerate() {
                        let view = views.get(gi).copied().flatten();
                        for series in &group.series {
                            let i = flat_idx;
                            flat_idx += 1;
                            if self.series_stacks.get(i).copied().unwrap_or(1) != stack_id {
                                continue;
                            }
                            if !self.series_visible.get(i).copied().unwrap_or(true) {
                                continue;
                            }
                            // Offset unresolved yet (e.g. waiting for the first
                            // file's origin or an epoch anchor): buffer silently.
                            let Some(view) = view else { continue };

                            let (start_idx, end_idx) = view.range;
                            let points_slice = if start_idx < series.points.len() {
                                &series.points[start_idx..end_idx.min(series.points.len())]
                            } else {
                                &[]
                            };

                            // Latest value for legend display name
                            let latest_value = points_slice.iter().rev().find_map(|(_, y)| *y);
                            let legend_name = match latest_value {
                                Some(v) => {
                                    let value =
                                        crate::tooltip::format_series_value(v, is_log_scale);
                                    if unit.is_empty() {
                                        format!("{} : {}", series.name, value)
                                    } else {
                                        format!("{} : {}({})", series.name, value, unit)
                                    }
                                }
                                None => series.name.clone(),
                            };

                            // Build line segments (same rules as the auto-fit)
                            let mut segments: Vec<Vec<[f64; 2]>> = Vec::new();
                            let mut current_segment: Vec<[f64; 2]> = Vec::new();
                            visit_drawn(points_slice, view.offset, is_log_scale, |p| match p {
                                Some(p) => current_segment.push(p),
                                None => {
                                    if !current_segment.is_empty() {
                                        segments.push(std::mem::take(&mut current_segment));
                                    }
                                }
                            });
                            if !current_segment.is_empty() {
                                segments.push(current_segment);
                            }

                            let color_idx = i % self.colors.len();
                            let [r, g, b] = self.colors[color_idx];
                            let line_color = egui::Color32::from_rgb(r, g, b);
                            let marker_color =
                                egui::Color32::from_rgba_unmultiplied(r, g, b, 204);
                            let marker_shape = MARKER_SHAPES[i % MARKER_SHAPES.len()];

                            // Only what the screen can show is handed to the
                            // plot: lines reduced per pixel column, markers
                            // where they have room, nothing far outside the
                            // view. The tooltip still snaps to every point.
                            let mut markers: Vec<[f64; 2]> = Vec::new();
                            for (seg_idx, seg) in segments.into_iter().enumerate() {
                                let line_name = if seg_idx == 0 {
                                    legend_name.clone()
                                } else {
                                    String::new()
                                };
                                let line_points = match shown {
                                    Some(Shown { scale, kept }) => {
                                        let sorted = seg.windows(2).all(|w| w[0][0] <= w[1][0]);
                                        let seen = crate::decimate::cull(&seg, &kept);
                                        crate::decimate::sparse_markers(
                                            &seen,
                                            sorted,
                                            scale,
                                            marker_spacing,
                                            view.offset,
                                            &kept,
                                            &mut markers,
                                        );
                                        crate::decimate::decimate_line(
                                            &seen,
                                            sorted,
                                            scale,
                                            pixels_per_point,
                                        )
                                    }
                                    // No usable view yet (first layout):
                                    // as stored
                                    None => {
                                        markers.extend_from_slice(&seg);
                                        seg
                                    }
                                };
                                let line = Line::new(line_name, PlotPoints::new(line_points))
                                    .color(line_color)
                                    .width(self.line_width);
                                plot_ui.line(line);
                            }
                            if !markers.is_empty() && self.marker_radius > 0.0 {
                                let points = Points::new(String::new(), PlotPoints::new(markers))
                                    .color(marker_color)
                                    .radius(self.marker_radius)
                                    .shape(marker_shape);
                                plot_ui.points(points);
                            }
                        }
                    }
                });

                // The series were reduced for the view of the frame before.
                // If this frame's zoom, pan or fit left that view, draw
                // again for the one the plot has now.
                if let Some((scale, view)) = shown_by(&response.transform) {
                    let still_right = shown
                        .is_some_and(|s| s.scale.close_to(scale) && s.kept.contains_view(&view));
                    if !still_right {
                        ui.ctx().request_repaint();
                    }
                }

                shows.push(response);
            }

            // Pixel-align sub-plot frames: the shared y-axis strip must match
            // the widest one (actual width = max(min_width, label width), so a
            // wider-labeled stack sticks out). Every sub-plot widget starts at
            // the same left x, so the frames' left edges must be identical —
            // feed the spread back into the shared min_width until they are.
            if n > 1 {
                let lefts: Vec<f32> = shows
                    .iter()
                    .map(|s| s.transform.frame().left())
                    .collect();
                let max_l = lefts.iter().copied().fold(f32::MIN, f32::max);
                let min_l = lefts.iter().copied().fold(f32::MAX, f32::min);
                if max_l - min_l > 0.5 && self.y_axis_width < 300.0 {
                    self.y_axis_width = (self.y_axis_width + (max_l - min_l)).min(300.0);
                    // Converge right away instead of at the poll interval
                    ui.ctx().request_repaint();
                }
            }

            // --- Interaction detection across sub-plots ---

            // Detect user scroll-zoom: raw_input_hook injects ctrl into MouseWheel
            // events, so the wheel delta is consumed as zoom. Check for the raw
            // MouseWheel event directly (InputState has no raw scroll delta).
            let wheel_scrolled = ui
                .ctx()
                .input(|i| i.events.iter().any(|e| matches!(e, egui::Event::MouseWheel { .. })));

            let mut any_hovered = false;
            // Sub-plot that received this frame's gesture (pan / wheel zoom /
            // box zoom / zoom-out click). Only its Y is allowed to move.
            let mut event_row: Option<usize> = None;
            let mut zoom_out_on: Option<usize> = None;
            for (r, show) in shows.iter().enumerate() {
                let pr = &show.response;
                any_hovered |= pr.hovered();
                // Match egui_plot's own zoom test (`contains_pointer`, not
                // `hovered`): over the legend overlay the plot still zooms but
                // is not "hovered", and missing that would let the next frame's
                // auto-fit undo the zoom.
                let touched = pr.dragged()
                    || pr.double_clicked()
                    || (wheel_scrolled && pr.contains_pointer())
                    || (is_zoom_in && pr.drag_stopped());
                if touched {
                    event_row.get_or_insert(r);
                }
                if mode == PlotMode::ZoomOut && pr.clicked() {
                    zoom_out_on = Some(r);
                    event_row = Some(r);
                }
            }

            // Save the bounds each sub-plot actually rendered with. This has to
            // run before the Y pin below, which re-asserts exactly these.
            for (r, show) in shows.iter().enumerate() {
                let bounds = show.transform.bounds();
                self.current_bounds[r] = Some((
                    bounds.min()[0],
                    bounds.max()[0],
                    bounds.min()[1],
                    bounds.max()[1],
                ));
            }

            // ZoomOut: click to zoom out 1.5x centered on the cursor. Computed
            // before the pin below so its X reaches every sub-plot too.
            let zoom_out_target: Option<(f64, f64, f64, f64)> = zoom_out_on.and_then(|r| {
                let hover_pos = shows[r].response.hover_pos()?;
                let plot_pos = shows[r].transform.value_from_position(hover_pos);
                let bounds = shows[r].transform.bounds();
                let half_width = (bounds.max()[0] - bounds.min()[0]) / 2.0 * 1.5;
                let half_height = (bounds.max()[1] - bounds.min()[1]) / 2.0 * 1.5;
                Some((
                    plot_pos.x - half_width,
                    plot_pos.x + half_width,
                    plot_pos.y - half_height,
                    plot_pos.y + half_height,
                ))
            });

            // A gesture takes the view off auto and is re-asserted on the next
            // frame, because neither egui_plot's memory nor the link group can
            // be trusted to carry it alone: the link group ends up holding the
            // X of whichever sub-plot was drawn last, which would undo the
            // gesture when the cursor sits on an earlier one.
            //
            // X: the gesture's X goes to every row (the axis is linked).
            // Y: only the row under the cursor moves — every other row
            //    re-asserts the Y it just rendered with.
            if let Some(evt) = event_row {
                self.toolbar.auto_x = false;
                self.toolbar.auto_y = false;
                let shared_x = zoom_out_target
                    .map(|t| (t.0, t.1))
                    .or_else(|| self.current_bounds[evt].map(|c| (c.0, c.1)));
                for r in 0..n {
                    if shared_x.is_some() {
                        self.pending_x[r] = shared_x;
                    }
                    let y = if r == evt {
                        zoom_out_target.map(|t| (t.2, t.3))
                    } else {
                        None
                    }
                    .or_else(|| self.current_bounds[r].map(|c| (c.2, c.3)));
                    if y.is_some() {
                        self.pending_y[r] = y;
                    }
                }
            }

            // Cursor icon per mode
            if any_hovered {
                match mode {
                    PlotMode::ZoomIn => {
                        ui.ctx()
                            .output_mut(|o| o.cursor_icon = egui::CursorIcon::ZoomIn);
                    }
                    PlotMode::ZoomOut => {
                        ui.ctx()
                            .output_mut(|o| o.cursor_icon = egui::CursorIcon::ZoomOut);
                    }
                    PlotMode::None => {}
                }
            }

            // --- Custom tooltip + crosshair synchronized across sub-plots ---
            let hovered_row = shows.iter().enumerate().find_map(|(r, show)| {
                let pos = show.response.hover_pos()?;
                show.transform.frame().contains(pos).then_some((r, pos))
            });
            if let Some((r, hover_pos)) = hovered_row {
                let stack_ctx = crate::tooltip::StackContext {
                    series_stacks: &self.series_stacks,
                    series_units: &self.series_units,
                    hovered_stack: self.stacks[r],
                };
                let hover = crate::tooltip::find_hover(
                    hover_pos,
                    &shows[r].transform,
                    &self.data,
                    &views,
                    &stack_ctx,
                    &self.series_visible,
                    &self.colors,
                    is_log_scale,
                    400.0, // 20px squared
                );

                // Vertical line at the same data X in every sub-plot; the
                // horizontal line only in the hovered one.
                let anchor_x = shows[r].transform.value_from_position(hover.anchor).x;
                for (rr, show) in shows.iter().enumerate() {
                    let frame = *show.transform.frame();
                    let sx = if rr == r {
                        hover.anchor.x
                    } else {
                        show.transform
                            .position_from_point(&PlotPoint::new(anchor_x, 0.0))
                            .x
                    };
                    crate::tooltip::render_crosshair_v(ui, frame, sx);
                    if rr == r {
                        crate::tooltip::render_crosshair_h(ui, frame, hover.anchor.y);
                    }
                }

                // The tooltip may overflow the hovered sub-plot into its
                // neighbours — clip it to the whole stack, not to one frame.
                let stack_rect = shows
                    .iter()
                    .fold(egui::Rect::NOTHING, |acc, s| acc.union(*s.transform.frame()));
                crate::tooltip::render_tooltip(
                    ui,
                    *shows[r].transform.frame(),
                    stack_rect,
                    &hover,
                    &self.x_unit,
                    self.x_proportion,
                    is_log_scale,
                    &self.stack_units[r],
                );
            }

            // --- Custom legend (one per sub-plot, its own series only) ---
            for (r, &stack_id) in self.stacks.iter().enumerate() {
                let mut legend_entries: Vec<LegendEntry> = Vec::new();
                let mut flat_idx = 0usize;
                for (gi, group) in self.data.groups.iter().enumerate() {
                    let view = views.get(gi).copied().flatten();
                    for series in &group.series {
                        let i = flat_idx;
                        flat_idx += 1;
                        if self.series_stacks.get(i).copied().unwrap_or(1) != stack_id {
                            continue;
                        }
                        let latest = view.and_then(|v| {
                            let start = v.range.0.min(series.points.len());
                            let end = v.range.1.min(series.points.len());
                            series.points[start..end].iter().rev().find_map(|(_, y)| *y)
                        });
                        legend_entries.push(LegendEntry {
                            flat_idx: i,
                            name: series.name.clone(),
                            color: self.colors[i % self.colors.len()],
                            latest,
                        });
                    }
                }
                crate::custom_legend::render_legend(
                    ui.ctx(),
                    *shows[r].transform.frame(),
                    self.toolbar.legend_pos,
                    stack_id,
                    &legend_entries,
                    &mut self.series_visible,
                    &self.stack_units[r],
                    is_log_scale,
                );
            }
        });

        self.oneshot_tick(ui.ctx(), all_resolved);
    }
}

impl PlotApp {
    /// One-shot: decide whether the view has settled and request the capture.
    /// Settled = every file read through once, every group renderable, no
    /// image still loading, and no immediate repaint requested last pass
    /// (layout convergence: shared y-axis width, legend sizing pass) — held
    /// for `ONESHOT_STABLE_FRAMES` consecutive frames.
    fn oneshot_tick(&mut self, ctx: &egui::Context, all_resolved: bool) {
        let loaded = self.watchers.iter().all(CsvWatcher::initial_load_done);
        let Some(os) = self.oneshot.as_mut() else { return };
        if os.finished() {
            return;
        }
        if os.requested {
            // The captures arrive a few frames later; keep frames coming.
            ctx.request_repaint();
            return;
        }
        os.frames += 1;
        let settled = loaded
            && all_resolved
            && os.frames >= ONESHOT_MIN_FRAMES
            && !ctx.has_pending_images()
            && !ctx.requested_repaint_last_pass()
            && (os.settings_path.is_none() || self.settings.ready_for_screenshot());
        os.stable = if settled { os.stable + 1 } else { 0 };
        let ready = os.stable >= ONESHOT_STABLE_FRAMES;
        if ready || os.started.elapsed() >= ONESHOT_TIMEOUT {
            os.timed_out = !ready;
            os.requested = true;
            let cmd = egui::ViewportCommand::Screenshot(os.capture.callback(ctx));
            ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, cmd);
            if os.settings_path.is_some() {
                self.settings.request_screenshot(ctx, os.settings_capture.callback(ctx));
            }
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(ONESHOT_FRAME_DELAY);
        }
    }

    /// One-shot: write the delivered screenshots, report them, and close
    /// the app once every requested one is handled.
    fn oneshot_receive(&mut self, ctx: &egui::Context) {
        let Some(os) = self.oneshot.as_mut() else { return };
        if os.finished() || !os.requested {
            return;
        }
        if !os.saved {
            if let Some(image) = os.capture.take() {
                os.saved = true;
                os.failed |= !write_capture(&os.path, &image);
            }
        }
        if !os.settings_saved {
            if let (Some(path), Some(image)) = (&os.settings_path, os.settings_capture.take()) {
                os.settings_saved = true;
                os.failed |= !write_capture(path, &image);
            }
        }
        if !os.finished() {
            return;
        }
        let code = if os.failed {
            1
        } else if os.timed_out {
            crate::ONESHOT_EXIT_TIMEOUT
        } else {
            0
        };
        crate::ONESHOT_EXIT.store(code, std::sync::atomic::Ordering::SeqCst);
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
}

#[cfg(test)]
mod tests {
    use super::{clip_param, dedupe_series_names, drawn_extent, reads_same, stack_extent, Axis};
    use crate::plot_state::PlotData;

    fn pts(v: &[(f64, Option<f64>)]) -> Vec<(f64, Option<f64>)> {
        v.to_vec()
    }

    /// A stack list written another way (the settings window writes one
    /// per column) must not read every file again on Apply
    #[test]
    fn stacks_alone_do_not_change_what_is_read() {
        let args = ["tail-f_plot", "a.csv", "--y-cols=2,3", "--y-stacks=1,1"];
        let Ok(crate::cmdline::ParsedArgs::Run { groups, .. }) =
            crate::cmdline::parse_args(args.iter().map(|s| s.to_string()).collect())
        else {
            panic!()
        };
        let mut other = groups.clone();
        other[0].y_stacks = Vec::new();
        assert!(reads_same(&groups, &other));
        other[0].y_cols = vec![2];
        assert!(!reads_same(&groups, &other));
    }

    fn fit(
        p: &[(f64, Option<f64>)],
        log: bool,
        axis: Axis,
        band: Option<(f64, f64)>,
    ) -> Option<(f64, f64)> {
        let mut ext = None;
        drawn_extent(p, 0.0, log, axis, band, &mut ext);
        ext
    }

    /// The series are reduced for the view `PlotUi::transform` reports while
    /// the plot is built, and drawn again when the finished plot's view
    /// differs. On a plot nobody touches the two must agree, or the app
    /// would repaint without end.
    #[test]
    fn an_untouched_plot_is_built_with_the_view_it_ends_up_with() {
        use super::{shown_by, Shown, CULL_MARGIN};
        use eframe::egui;
        let ctx = egui::Context::default();
        let mut agreed = Vec::new();
        for frame in 0..6 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 700.0))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                for stack in 0..2 {
                    let mut before = None;
                    let response = egui_plot::Plot::new(("plot", stack))
                        .height(300.0)
                        .y_axis_label("V")
                        .y_axis_min_width(52.0)
                        .link_axis(egui::Id::unique("x"), egui::Vec2b::new(true, false))
                        .y_grid_spacer(crate::log_grid::marks)
                        .show(ui, |plot_ui| {
                            before = shown_by(plot_ui.transform());
                            plot_ui.set_auto_bounds(egui::Vec2b::FALSE);
                            // Bounds are set on the first frames only, as
                            // with Auto turned off afterwards
                            if frame < 2 {
                                plot_ui.set_plot_bounds_x(0.0..=120.5);
                                plot_ui.set_plot_bounds_y(-3.0..=2.0 + f64::from(stack));
                            }
                            let line: Vec<[f64; 2]> = (0..50).map(|i| [f64::from(i), 0.0]).collect();
                            plot_ui.line(egui_plot::Line::new("l", egui_plot::PlotPoints::new(line)));
                        });
                    let (scale, view) = shown_by(&response.transform).expect("a usable view");
                    let same = before.is_some_and(|(s, v)| {
                        let shown = Shown { scale: s, kept: v.expanded(CULL_MARGIN) };
                        shown.scale.close_to(scale) && shown.kept.contains_view(&view)
                    });
                    if frame >= 3 {
                        agreed.push(same);
                    }
                }
            });
            out.textures_delta.clear();
        }
        assert_eq!(agreed, [true; 6]);
    }

    #[test]
    fn clip_param_cases() {
        // Fully inside, entering, leaving, crossing, missing, reversed.
        assert_eq!(clip_param(1.0, 2.0, 0.0, 3.0), Some((0.0, 1.0)));
        assert_eq!(clip_param(-1.0, 1.0, 0.0, 3.0), Some((0.5, 1.0)));
        assert_eq!(clip_param(10.0, 0.0, 0.0, 5.0), Some((0.5, 1.0)));
        assert_eq!(clip_param(-2.0, 6.0, 0.0, 4.0), Some((0.25, 0.75)));
        assert_eq!(clip_param(5.0, 6.0, 0.0, 4.0), None);
        // Flat segment: inside or not at all.
        assert_eq!(clip_param(2.0, 2.0, 0.0, 4.0), Some((0.0, 1.0)));
        assert_eq!(clip_param(9.0, 9.0, 0.0, 4.0), None);
    }

    #[test]
    fn unbanded_fit_spans_every_drawn_point() {
        let p = pts(&[(0.0, Some(300.0)), (10.0, Some(4.0)), (20.0, None), (30.0, Some(4.5))]);
        assert_eq!(fit(&p, false, Axis::X, None), Some((0.0, 30.0)));
        assert_eq!(fit(&p, false, Axis::Y, None), Some((4.0, 300.0)));
    }

    #[test]
    fn auto_x_trims_to_the_y_band() {
        // Cool-down 300 K -> 4 K; only the 4 K wobble lies in the 3..5 band.
        let p = pts(&[
            (0.0, Some(300.0)),
            (100.0, Some(150.0)),
            (200.0, Some(5.0)),
            (210.0, Some(4.1)),
            (220.0, Some(3.9)),
            (230.0, Some(4.2)),
        ]);
        assert_eq!(fit(&p, false, Axis::X, Some((3.0, 5.0))), Some((200.0, 230.0)));
    }

    #[test]
    fn a_line_crossing_the_band_counts_between_outside_points() {
        // 10 K at x=0 to 2 K at x=8: the line is inside 3..5 for x in [5, 7].
        let p = pts(&[(0.0, Some(10.0)), (8.0, Some(2.0))]);
        assert_eq!(fit(&p, false, Axis::X, Some((3.0, 5.0))), Some((5.0, 7.0)));
    }

    #[test]
    fn a_line_break_is_not_bridged() {
        // The gap between (0, 10) and (8, 2) is an empty cell: no line there.
        let p = pts(&[(0.0, Some(10.0)), (4.0, None), (8.0, Some(2.0))]);
        assert_eq!(fit(&p, false, Axis::X, Some((3.0, 5.0))), None);
        // Non-finite values break the line too.
        let p = pts(&[(0.0, Some(10.0)), (4.0, Some(f64::NAN)), (8.0, Some(2.0))]);
        assert_eq!(fit(&p, false, Axis::X, Some((3.0, 5.0))), None);
    }

    #[test]
    fn empty_band_yields_no_extent() {
        let p = pts(&[(0.0, Some(300.0)), (10.0, Some(200.0))]);
        assert_eq!(fit(&p, false, Axis::X, Some((3.0, 5.0))), None);
    }

    #[test]
    fn lone_point_inside_the_band_counts() {
        let p = pts(&[(0.0, Some(300.0)), (5.0, None), (7.0, Some(4.0)), (8.0, None)]);
        assert_eq!(fit(&p, false, Axis::X, Some((3.0, 5.0))), Some((7.0, 7.0)));
    }

    #[test]
    fn auto_y_trims_to_the_x_band() {
        let p = pts(&[(0.0, Some(300.0)), (10.0, Some(5.0)), (20.0, Some(4.0)), (30.0, Some(4.4))]);
        // Band [15, 30]: the 5 -> 4 segment enters at x=15 (y=4.5).
        assert_eq!(fit(&p, false, Axis::Y, Some((15.0, 30.0))), Some((4.0, 4.5)));
    }

    #[test]
    fn log_scale_fits_in_log_space_and_joins_over_non_positive() {
        // 0 and -1 are skipped without a break: 100 joins straight to 1.
        let p = pts(&[(0.0, Some(100.0)), (1.0, Some(0.0)), (2.0, Some(-1.0)), (4.0, Some(1.0))]);
        assert_eq!(fit(&p, true, Axis::Y, None), Some((0.0, 2.0)));
        // log band [0.5, 1.5] (≈3.2..31.6): crossing of the 100 -> 1 line.
        let (lo, hi) = fit(&p, true, Axis::X, Some((0.5, 1.5))).unwrap();
        assert!((lo - 1.0).abs() < 1e-12 && (hi - 3.0).abs() < 1e-12);
    }

    #[test]
    fn unsorted_x_trims_by_the_band_too() {
        // X ramps up then back down; only the middle stretch is in band.
        let p = pts(&[(50.0, Some(10.0)), (60.0, Some(4.0)), (40.0, Some(4.0)), (30.0, Some(10.0))]);
        // Lines leave the band at y = 5: x = 58.33 (into the stretch) is
        // inside it, x = 38.33 (out of it) extends the extent past 40.
        let (lo, hi) = fit(&p, false, Axis::X, Some((3.0, 5.0))).unwrap();
        assert!((lo - (40.0 - 10.0 / 6.0)).abs() < 1e-9, "{lo}");
        assert_eq!(hi, 60.0);
    }

    #[test]
    fn stack_extent_skips_hidden_series_and_other_stacks() {
        let mut d = PlotData::new(true);
        d.add_group(&["a".into(), "b".into(), "c".into()], false);
        d.push_row(0, 0.0, None, &[Some(1.0), Some(100.0), Some(-50.0)]);
        d.push_row(0, 10.0, None, &[Some(2.0), Some(200.0), Some(-60.0)]);
        let views = d.views(1000, 1e9);
        let stacks = [1, 1, 2];
        // Series b hidden: stack 1 fits only a.
        let visible = [true, false, true];
        let e = stack_extent(&d, &views, &stacks, &visible, 1, false, Axis::Y, None);
        assert_eq!(e, Some((1.0, 2.0)));
        let e = stack_extent(&d, &views, &stacks, &visible, 2, false, Axis::Y, None);
        assert_eq!(e, Some((-60.0, -50.0)));
        // Everything hidden: nothing to fit (the axis keeps its last range).
        let e = stack_extent(&d, &views, &stacks, &[false; 3], 1, false, Axis::X, None);
        assert_eq!(e, None);
    }

    fn to_groups(v: &[&[&str]]) -> Vec<Vec<String>> {
        v.iter()
            .map(|g| g.iter().map(|s| s.to_string()).collect())
            .collect()
    }

    #[test]
    fn inherited_names_get_numbered_suffixes() {
        let mut g = to_groups(&[&["Temp", "Pres"], &["Temp", "Pres"], &["Temp"]]);
        dedupe_series_names(&mut g);
        assert_eq!(g[0], vec!["Temp", "Pres"]);
        assert_eq!(g[1], vec!["Temp(2)", "Pres(2)"]);
        assert_eq!(g[2], vec!["Temp(3)"]);
    }

    #[test]
    fn unique_names_stay_untouched() {
        let mut g = to_groups(&[&["A", "B"], &["C"]]);
        dedupe_series_names(&mut g);
        assert_eq!(g[0], vec!["A", "B"]);
        assert_eq!(g[1], vec!["C"]);
    }

    #[test]
    fn duplicates_within_one_group_are_suffixed_too() {
        let mut g = to_groups(&[&["A", "A", "A"]]);
        dedupe_series_names(&mut g);
        assert_eq!(g[0], vec!["A", "A(2)", "A(3)"]);
    }

    #[test]
    fn suffix_collision_with_explicit_name_keeps_bumping() {
        let mut g = to_groups(&[&["A", "A", "A(2)"]]);
        dedupe_series_names(&mut g);
        // Second "A" takes "A(2)" first; the literal "A(2)" then bumps.
        assert_eq!(g[0][0], "A");
        assert_eq!(g[0][1], "A(2)");
        assert_eq!(g[0][2], "A(2)(2)");
        // All unique regardless of spelling
        let set: std::collections::HashSet<_> = g[0].iter().collect();
        assert_eq!(set.len(), 3);
    }
}
