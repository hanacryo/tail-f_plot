// Use console subsystem so that stdout/stderr works in all terminals
// (cmd, PowerShell, Git Bash / mintty).  For double-click launches a
// transient console window is hidden immediately — see `hide_own_console()`.
// #![windows_subsystem = "console"]  ← implicit default; kept as a comment for clarity.

mod app;
mod cmdline;
mod csv_watcher;
mod custom_legend;
mod decimate;
mod groups;
mod icons;
mod log_grid;
mod plot_state;
mod settings;
mod toolbar;
mod tooltip;

use clap::Parser;
use eframe::egui;
use std::path::PathBuf;
use std::sync::Arc;

/// If this process owns its console (double-click launch) AND stdout is not piped,
/// hide the console window immediately and return `true`.
/// When launched from a terminal or when stdout is redirected/piped by a parent
/// process, return `false` so output goes to stdout instead of a GUI window.
#[cfg(windows)]
fn hide_own_console() -> bool {
    use windows_sys::Win32::System::Console::{GetConsoleProcessList, GetConsoleWindow};
    use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE};
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_OUTPUT_HANDLE};
    use windows_sys::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_PIPE};
    unsafe {
        // If stdout is a pipe, a parent process is capturing our output — stay in CLI mode.
        let stdout_handle = GetStdHandle(STD_OUTPUT_HANDLE);
        if GetFileType(stdout_handle) == FILE_TYPE_PIPE {
            return false;
        }

        let mut pids = [0u32; 4];
        let count = GetConsoleProcessList(pids.as_mut_ptr(), pids.len() as u32);
        if count <= 1 {
            // Only this process uses the console → we allocated it (double-click).
            let wnd = GetConsoleWindow();
            if !wnd.is_null() {
                ShowWindow(wnd, SW_HIDE);
            }
            return true;
        }
        false
    }
}

#[cfg(not(windows))]
fn hide_own_console() -> bool { false }

/// DLLs loaded by name at run time (d3d12.dll, vulkan-1.dll, dcomp.dll, ...)
/// come from System32 only, never from the folder the executable is in or
/// the working directory: the portable exe runs from folders like Downloads.
/// A DLL loaded by its full path (a GPU driver) is not affected. The DLLs
/// the executable imports are covered at link time (build.rs).
#[cfg(windows)]
fn restrict_dll_search() {
    use windows_sys::Win32::System::LibraryLoader::{
        SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32,
    };
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
}

#[cfg(not(windows))]
fn restrict_dll_search() {}

/// Memory-map a font file for the rest of the process. Many instances run at
/// once and Malgun Gothic alone is ~13 MB: a mapping is backed by the shared
/// OS page cache, and egui borrows `from_static` bytes without copying them
/// (`from_owned` data is cloned again when the font is built).
fn map_font(path: &std::path::Path) -> Option<&'static [u8]> {
    let file = std::fs::File::open(path).ok()?;
    // SAFETY: system font files are not modified while the process runs;
    // the mapping is leaked so the slice stays valid for 'static.
    let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
    Some(&Box::leak(Box::new(map))[..])
}

/// Register OS fonts as primary, with egui defaults as fallback.
pub fn register_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();

    // Load OS fonts from this system's Windows directory. Not a fixed
    // drive C: where Windows is installed on another drive, a Windows\Fonts
    // folder on C: is one any user of the machine may create and fill.
    let font_dir = std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| r"C:\Windows".into())
        .join("Fonts");
    let mut load = |key: &str, file: &str| -> bool {
        if let Some(data) = map_font(&font_dir.join(file)) {
            fonts.font_data.insert(key.into(), egui::FontData::from_static(data).into());
            true
        } else {
            false
        }
    };
    let has_segoe  = load("segoe_ui", "segoeui.ttf");
    let has_bold   = load("segoe_bold", "segoeuib.ttf");
    let has_mono   = load("consolas", "consola.ttf");
    let has_symbol = load("segoe_symbol", "seguisym.ttf");
    // Hangul fallback (legend names, file paths); Segoe UI has no Hangul
    let has_malgun = load("malgun", "malgun.ttf");
    let has_malgun_bold = load("malgun_bold", "malgunbd.ttf");

    // Prepend OS font to Proportional
    // (Segoe UI → Segoe UI Symbol → Malgun Gothic → egui defaults)
    if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
        if has_malgun { family.insert(0, "malgun".into()); }
        if has_symbol { family.insert(0, "segoe_symbol".into()); }
        if has_segoe  { family.insert(0, "segoe_ui".into()); }
    }

    // Prepend OS font to Monospace (Consolas → Malgun Gothic → egui defaults)
    if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
        if has_malgun { family.insert(0, "malgun".into()); }
        if has_mono   { family.insert(0, "consolas".into()); }
    }

    // Bold family: Segoe UI Bold + Proportional fallback
    let proportional_names = fonts
        .families
        .get(&egui::FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let bold_family = fonts
        .families
        .entry(egui::FontFamily::Name("Bold".into()))
        .or_default();
    if has_bold {
        bold_family.push("segoe_bold".into());
    }
    if has_malgun_bold {
        bold_family.push("malgun_bold".into());
    }
    for name in proportional_names {
        bold_family.push(name);
    }

    ctx.set_fonts(fonts);
}

/// Render About modal dialog (shared between PlotApp and HelpApp)
pub fn render_about_modal(ctx: &egui::Context, show: &mut bool) {
    use egui::text::LayoutJob;
    use egui::{FontFamily, FontId, TextFormat};

    let modal = egui::containers::Modal::new(egui::Id::unique("about_modal")).show(ctx, |ui| {
        ui.vertical_centered(|ui| {
            let mut job = LayoutJob::default();
            job.append(
                "HANA tail-f_plot",
                0.0,
                TextFormat {
                    font_id: FontId::new(16.0, FontFamily::Name("Bold".into())),
                    ..Default::default()
                },
            );
            job.append(
                &format!(" v{}", env!("FULL_VERSION")),
                0.0,
                TextFormat {
                    font_id: FontId::new(14.0, FontFamily::Proportional),
                    ..Default::default()
                },
            );
            ui.label(job);

            ui.add_space(8.0);
            ui.label("Real-time CSV/TSV plotting tool (tail -f with a graph)");
            ui.add_space(4.0);
            ui.label("Copyright \u{24d2}2026 HANA");
            ui.add_space(4.0);
            ui.hyperlink("https://github.com/hanacryo/tail-f_plot");
            ui.add_space(12.0);

            let btn = egui::Button::new("OK").min_size(egui::vec2(80.0, 28.0));
            if ui.add(btn).clicked() {
                *show = false;
            }
        });
    });

    if modal.should_close() {
        *show = false;
    }
}

/// HelpApp: eframe app for displaying help text when launched without arguments (double-click)
struct HelpApp {
    help_text: String,
    show_about: bool,
}

impl eframe::App for HelpApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::Panel::bottom("help_buttons").show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let btn_size = egui::vec2(80.0, 28.0);
                if ui.add(egui::Button::new("About").min_size(btn_size)).clicked() {
                    self.show_about = true;
                }
                if ui.add(egui::Button::new("OK").min_size(btn_size)).clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.add_space(4.0);
        });

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::both().show(ui, |ui| {
                let mut text = self.help_text.clone();
                ui.add(
                    egui::TextEdit::multiline(&mut text)
                        .font(egui::TextStyle::Monospace)
                        .desired_width(f32::INFINITY)
                        .desired_rows(30),
                );
            });
        });

        if self.show_about {
            render_about_modal(ui.ctx(), &mut self.show_about);
        }
    }
}

/// Show help text in an eframe window (used when double-clicking the exe)
fn show_help_window(help_text: String) {
    let viewport = egui::ViewportBuilder::default()
        .with_title("tail-f_plot Usage")
        .with_inner_size([700.0, 520.0])
        .with_icon(Arc::new(load_icon()));
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native("tail-f_plot Usage", options, Box::new(move |cc| {
        register_fonts(&cc.egui_ctx);
        Ok(Box::new(HelpApp { help_text, show_about: false }))
    })).ok();
}

/// Load icon data from embedded PNG
fn load_icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../hana.png"))
        .expect("Failed to load icon")
}

#[derive(Parser, Debug, Clone)]
#[command(name = "tail-f_plot", version = env!("FULL_VERSION"), disable_help_flag = true)]
pub struct Cli {
    /// Print help
    #[arg(long, default_value_t = false)]
    help: bool,

    /// CSV file path
    csv_path: Option<PathBuf>,

    /// X-axis column (1-based)
    #[arg(long, default_value_t = 1)]
    x_col: usize,

    /// Y-axis columns (1-based, comma separated)
    #[arg(long, value_delimiter = ',')]
    y_cols: Vec<usize>,

    /// Y-axis legend names (comma separated; `""` = default names)
    #[arg(long, value_delimiter = ',')]
    y_names: Vec<String>,

    /// Stack index per Y column (1-based, comma separated): series with the
    /// same index share one sub-plot; different indices stack vertically.
    #[arg(long, value_delimiter = ',')]
    y_stacks: Vec<usize>,

    /// Y-axis unit per stack index (comma separated; overrides --y-unit)
    #[arg(long, value_delimiter = ',')]
    y_units: Vec<String>,

    /// Header row number (1-based)
    #[arg(long, default_value_t = 2)]
    header_row: usize,

    /// Data start row number (1-based)
    #[arg(long, default_value_t = 3)]
    data_start_row: usize,

    /// Y-axis unit (used in window title)
    #[arg(long, default_value = "")]
    y_unit: String,

    /// Start with log scale on Y-axis
    #[arg(long, default_value_t = false)]
    log_y: bool,

    /// Monitor index (0-based, optional)
    #[arg(long)]
    monitor: Option<u32>,

    /// Window bounds as work-area percentages: x1%,y1%,x2%,y2%
    #[arg(long, value_delimiter = ',')]
    bounds: Vec<f64>,

    /// Use absolute X values (skip origin subtraction)
    #[arg(long, default_value_t = false)]
    absolute_x: bool,

    // --- CSV parsing options ---

    /// Field delimiter: comma, tab, semicolon, space, vbar
    #[arg(long, default_value = "comma")]
    delimiter: String,

    /// String quote character: none, squote, dquote, backtick
    #[arg(long, default_value = "none")]
    string_quote: String,

    /// Merge consecutive delimiters into one (`--merge-delimiter=false` to disable)
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    merge_delimiter: Option<bool>,

    /// Fixed-width column widths (comma separated). Overrides delimiter when set.
    #[arg(long, value_delimiter = ',')]
    fixed_width: Vec<usize>,

    /// Epoch-time column (1-based) used to align multiple files whose
    /// recordings started at different times. 0 = disabled.
    #[arg(long, default_value_t = 0)]
    epochtime_col: usize,

    /// Proportional constant applied to the epoch-time column
    /// (default or 0: this file's resolved --x-proportion)
    #[arg(long)]
    epochtime_proportion: Option<f64>,

    // --- Rendering options ---

    /// Repaint interval in milliseconds
    #[arg(long, default_value_t = 250)]
    repaint_interval_ms: u64,

    /// X-axis label
    #[arg(long, default_value = "Time")]
    x_axis_label: String,

    /// X-axis unit
    #[arg(long, default_value = "min")]
    x_unit: String,

    /// X-axis time scale: d, h, m, s (overrides --x-proportion)
    #[arg(long)]
    x_time_scale: Option<String>,

    /// X-value proportional constant (multiplied to raw X)
    #[arg(long, default_value_t = 0.0166666666666667)]
    x_proportion: f64,

    /// Line width
    #[arg(long, default_value_t = 1.5)]
    line_width: f32,

    /// Series colors as #RRGGBB (comma separated). Empty = default 12 colors.
    #[arg(long, value_delimiter = ',')]
    colors: Vec<String>,

    /// Maximum points per series to render
    #[arg(long, default_value_t = 5000)]
    max_points: usize,

    /// Maximum X range (after proportion applied)
    #[arg(long, default_value_t = 120.0)]
    max_x_range: f64,

    /// Marker radius
    #[arg(long, default_value_t = 4.0)]
    marker_radius: f32,

    /// Render once, save a PNG screenshot of the window to this path, exit
    #[arg(long)]
    oneshot: Option<PathBuf>,

    /// With --oneshot: also open the settings window on this tab (display,
    /// files, window, command-line) and save it as `<PNG stem>-settings.png`
    #[arg(long, requires = "oneshot", value_parser = ["display", "files", "window", "command-line"])]
    oneshot_settings: Option<String>,
}

/// Resolve delimiter name to actual string
pub fn resolve_delimiter(name: &str) -> String {
    match name {
        "tab" => "\t".to_string(),
        "semicolon" => ";".to_string(),
        "space" => " ".to_string(),
        "vbar" => "|".to_string(),
        _ => ",".to_string(), // "comma" and default
    }
}

/// Resolve string-quote name to Option<char>
pub fn resolve_string_quote(name: &str) -> Option<char> {
    match name {
        "squote" => Some('\''),
        "dquote" => Some('"'),
        "backtick" => Some('`'),
        _ => None, // "none" and default
    }
}

fn exe_name() -> String {
    std::env::current_exe()
        .map(|p| p.file_name().unwrap_or_default().to_string_lossy().into_owned())
        .unwrap_or_else(|_| env!("CARGO_PKG_NAME").to_string())
}

fn help_text() -> String {
    let exe = exe_name();
    format!(
        "HANA tail-f_plot v{ver}\n\n\
        Real-time CSV plotting tool.\n\n\
        Usage:\n\
        {exe} <CSV_PATH> [OPTIONS] [-- [CSV_PATH] [OPTIONS] ...]\n\n\
        Arguments:\n\
        <CSV_PATH>  CSV file path\n\n\
        Options:\n\
        --x-col <N>              X-axis column (1-based) [default: 1]\n\
        --y-cols <N,N,...>       Y-axis columns (comma separated)\n\
        --y-names <A,B,...>      Y-axis legend names (comma separated; \"\"=reset)\n\
        --y-stacks <N,N,...>     Stack index per Y column (1-based): series\n\
        \x20                        with different indices stack vertically\n\
        --header-row <N>         Header row number [default: 2]\n\
        --data-start-row <N>     Data start row [default: 3]\n\
        --y-unit <UNIT>          Y-axis unit (shown in title)\n\
        --y-units <U,U,...>      Y-axis unit per stack index (overrides --y-unit)\n\
        --log-y                  Start with log scale on Y-axis\n\
        --monitor <N>            Monitor index (0-based)\n\
        --bounds <x1,y1,x2,y2>  Window bounds (work-area %)\n\
        --absolute-x             Use absolute X (no origin subtraction)\n\n\
        CSV Parsing:\n\
        --delimiter <NAME>       comma|tab|semicolon|space|vbar [default: comma]\n\
        --string-quote <NAME>    none|squote|dquote|backtick [default: none]\n\
        --merge-delimiter        Merge consecutive delimiters (=false to reset)\n\
        --fixed-width <N,N,...>  Fixed-width columns (overrides delimiter; 0=reset)\n\
        --epochtime-col <N>      Epoch-time column for multi-file alignment (0=off)\n\
        --epochtime-proportion <F>  Epoch scale [default: --x-proportion; 0=reset]\n\n\
        Rendering:\n\
        --repaint-interval-ms <N>  Repaint interval [default: 250]\n\
        --x-axis-label <STR>       X-axis label [default: Time]\n\
        --x-unit <UNIT>            X-axis unit [default: min]\n\
        --x-time-scale <NAME>      Time scale: d,h,m,s (overrides --x-proportion)\n\
        --x-proportion <F>         X proportional constant [default: 1/60]\n\
        --line-width <F>           Line width [default: 1.5]\n\
        --colors <#RRGGBB,...>     Series colors (empty=default 12)\n\
        --max-points <N>           Max points per series [default: 5000]\n\
        --max-x-range <F>          Max X range [default: 120.0]\n\
          (max-points / max-x-range: stricter of the two applies)\n\
        --marker-radius <F>        Marker radius [default: 4.0]\n\
        --oneshot <PNG_PATH>       Render once, save a screenshot, exit\n\
        --oneshot-settings <TAB>   With --oneshot: also capture the settings window\n\
        \x20                          (display|files|window|command-line)\n\n\
        Multi-file:\n\
        `--` starts a new file group plotted on the same axes. Omitted options\n\
        (even the file path) inherit from the previous group. Per-group options:\n\
        x-col, y-cols, y-names, y-stacks, header-row, data-start-row, delimiter,\n\
        string-quote, merge-delimiter, fixed-width, x-time-scale, x-proportion,\n\
        epochtime-col, epochtime-proportion. All other options are global and\n\
        belong to the first group.\n\
        X offset: every file shares the first file's X origin (unless\n\
        --absolute-x). When both the first file and a later file define\n\
        --epochtime-col, that file is instead shifted by the wall-clock\n\
        difference of the epoch values, so different start times align.\n\n\
        Example:\n\
        {exe} data.csv --y-cols 2,3 --y-names \"Temp,Pressure\"\n\
        {exe} data.tsv --delimiter tab --y-cols 2,3\n\
        {exe} a.csv --y-cols 2 -- b.csv -- c.csv --y-cols 4\n\
        {exe} a.csv --y-cols 2 --epochtime-col 5 -- b.csv",
        ver = env!("FULL_VERSION"),
        exe = exe
    )
}

/// Default 12-color palette
pub const DEFAULT_COLORS: [[u8; 3]; 12] = [
    [31, 119, 180],   // blue
    [255, 127, 14],   // orange
    [44, 160, 44],    // green
    [214, 39, 40],    // red
    [148, 103, 189],  // purple
    [140, 86, 75],    // brown
    [227, 119, 194],  // pink
    [127, 127, 127],  // gray
    [188, 189, 34],   // olive
    [23, 190, 207],   // cyan
    [255, 187, 120],  // light orange
    [152, 223, 138],  // light green
];

/// Parse #RRGGBB strings to [u8;3]. Falls back to the default 12 colors
/// when none is usable.
pub fn resolve_colors(input: &[String]) -> Vec<[u8; 3]> {
    let colors: Vec<[u8; 3]> = input.iter().filter_map(|s| parse_color(s)).collect();
    // No usable color (none given, or none valid) = the default palette;
    // an empty palette would divide by zero when picking series colors.
    if colors.is_empty() {
        DEFAULT_COLORS.to_vec()
    } else {
        colors
    }
}

/// `#RRGGBB` (the `#` is optional) as RGB.
pub fn parse_color(s: &str) -> Option<[u8; 3]> {
    let hex = s.trim_start_matches('#');
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some([r, g, b])
}

/// Window title: unique file names (order kept) + explicit legend names
pub fn window_title(group_cfgs: &[groups::GroupConfig]) -> String {
    let mut file_names: Vec<String> = Vec::new();
    for cfg in group_cfgs {
        let name = cfg
            .csv_path
            .file_name()
            .map(|f| f.to_string_lossy().to_string())
            .unwrap_or_default();
        if !file_names.contains(&name) {
            file_names.push(name);
        }
    }
    let files_str = file_names.join(" + ");

    let mut names: Vec<String> = Vec::new();
    for cfg in group_cfgs {
        for n in &cfg.y_names {
            if !names.contains(n) {
                names.push(n.clone());
            }
        }
    }
    let names_str = names.join(",");
    if names_str.is_empty() {
        format!("{} - HANA tail-f_plot - v{}", files_str, env!("FULL_VERSION"))
    } else {
        format!("{} - {} - HANA tail-f_plot - v{}", names_str, files_str, env!("FULL_VERSION"))
    }
}

/// `--bounds` (work-area percentages of `--monitor`, default 0) as a physical
/// pixel placement [x, y, width, height] for SetWindowPos.
pub fn physical_placement(cli: &Cli) -> Option<[i32; 4]> {
    if cli.bounds.len() != 4 {
        return None;
    }
    let mon_idx = cli.monitor.unwrap_or(0);
    #[cfg(windows)]
    {
        get_monitor_work_area(mon_idx).map(|(wl, wt, wr, wb, _dpi, _scale)| {
            let ww = (wr - wl) as f64;
            let wh = (wb - wt) as f64;
            let left = wl + (ww * cli.bounds[0] / 100.0) as i32;
            let top = wt + (wh * cli.bounds[1] / 100.0) as i32;
            let right = wl + (ww * cli.bounds[2] / 100.0) as i32;
            let bottom = wt + (wh * cli.bounds[3] / 100.0) as i32;
            [left, top, right - left, bottom - top]
        })
    }
    #[cfg(not(windows))]
    {
        let _ = mon_idx;
        None
    }
}

/// One line per monitor, in `--monitor` index order: "0: 1920 x 1080 (primary)".
#[cfg(windows)]
pub fn monitor_labels() -> Vec<String> {
    use windows_sys::Win32::Foundation::{LPARAM, RECT};
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;

    unsafe extern "system" fn cb(hmon: HMONITOR, _hdc: HDC, _rect: *mut RECT, data: LPARAM) -> i32 {
        let vec = &mut *(data as *mut Vec<HMONITOR>);
        vec.push(hmon);
        1 // TRUE
    }
    let mut monitors: Vec<HMONITOR> = Vec::new();
    unsafe {
        EnumDisplayMonitors(0 as HDC, std::ptr::null(), Some(cb), &mut monitors as *mut _ as LPARAM);
    }
    monitors
        .iter()
        .enumerate()
        .map(|(i, &hmon)| {
            let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if unsafe { GetMonitorInfoW(hmon, &mut info) } == 0 {
                return format!("{i}");
            }
            let r = info.rcMonitor;
            let primary = if info.dwFlags & MONITORINFOF_PRIMARY != 0 { " (primary)" } else { "" };
            format!("{i}: {} x {}{primary}", r.right - r.left, r.bottom - r.top)
        })
        .collect()
}

#[cfg(not(windows))]
pub fn monitor_labels() -> Vec<String> {
    Vec::new()
}

/// A maximized window keeps its maximized size over a placement: restore it
/// first (winit picks up the change from WM_SIZE).
#[cfg(windows)]
pub fn restore_if_maximized(hwnd: isize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsZoomed, ShowWindow, SW_RESTORE};
    unsafe {
        if IsZoomed(hwnd as _) != 0 {
            ShowWindow(hwnd as _, SW_RESTORE);
        }
    }
}

/// Work area [left, top, right, bottom] of the monitor a window is on.
#[cfg(windows)]
pub fn work_area_of(hwnd: isize) -> Option<[i32; 4]> {
    use windows_sys::Win32::Graphics::Gdi::*;
    let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    let monitor = unsafe { MonitorFromWindow(hwnd as _, MONITOR_DEFAULTTONEAREST) };
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return None;
    }
    let r = info.rcWork;
    Some([r.left, r.top, r.right, r.bottom])
}

/// Work area [left, top, right, bottom] of monitor `index` (`--monitor`).
#[cfg(windows)]
pub fn work_area_of_monitor(index: u32) -> Option<[i32; 4]> {
    get_monitor_work_area(index).map(|(l, t, r, b, _, _)| [l, t, r, b])
}

/// Center a window, keeping its size, in a work area [left, top, right,
/// bottom]. Moving onto a monitor with another DPI resizes the window, so a
/// second pass centers it again with the new size.
#[cfg(windows)]
pub fn center_window(hwnd: isize, work: [i32; 4]) {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, SetWindowPos, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    };
    let [left, top, right, bottom] = work;
    for _ in 0..2 {
        let mut r: RECT = unsafe { std::mem::zeroed() };
        if unsafe { GetWindowRect(hwnd as _, &mut r) } == 0 {
            return;
        }
        let x = left + (right - left - (r.right - r.left)) / 2;
        let y = top + (bottom - top - (r.bottom - r.top)) / 2;
        if (r.left, r.top) == (x, y) {
            break;
        }
        let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
        unsafe { SetWindowPos(hwnd as _, std::ptr::null_mut(), x, y, 0, 0, flags) };
    }
}

/// Get monitor work area (excluding taskbar) + DPI scale factor for given index (0-based).
/// Returns: (left, top, right, bottom, dpi, scale_factor) in physical pixels (virtual screen coords).
#[cfg(windows)]
fn get_monitor_work_area(index: u32) -> Option<(i32, i32, i32, i32, u32, f64)> {
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::Foundation::{LPARAM, RECT};
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use std::mem;

    unsafe extern "system" fn cb(
        hmon: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> i32 {
        let vec = &mut *(data as *mut Vec<HMONITOR>);
        vec.push(hmon);
        1 // TRUE
    }

    let mut monitors: Vec<HMONITOR> = Vec::new();
    unsafe {
        EnumDisplayMonitors(
            0 as HDC,
            std::ptr::null(),
            Some(cb),
            &mut monitors as *mut _ as LPARAM,
        );
    }

    let hmon = *monitors.get(index as usize)?;
    let mut info: MONITORINFO = unsafe { mem::zeroed() };
    info.cbSize = mem::size_of::<MONITORINFO>() as u32;

    if unsafe { GetMonitorInfoW(hmon, &mut info) } == 0 {
        return None;
    }

    // Query per-monitor DPI
    let mut dpi_x: u32 = 96;
    let mut dpi_y: u32 = 96;
    unsafe {
        GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
    }
    let scale = dpi_x as f64 / 96.0;

    let r = info.rcWork;
    Some((r.left, r.top, r.right, r.bottom, dpi_x, scale))
}

fn main() -> eframe::Result {
    // Before anything loads a DLL by name
    restrict_dll_search();

    // If launched by double-click, hide the auto-allocated console window immediately
    // so it never visibly flashes.  CLI launches (cmd / PowerShell / Git Bash) are
    // unaffected — their console belongs to the shell.
    let owns_console = hide_own_console();

    // Set Per-Monitor DPI Aware v2 (must be called first for accurate physical coords/DPI)
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::HiDpi::SetProcessDpiAwarenessContext;
        // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = -4
        SetProcessDpiAwarenessContext(-4isize as _);
    }

    // Parse CLI (globals + one config per `--`-separated file group) — all
    // error/help paths show the same help_text()
    let (cli, group_cfgs) = match cmdline::parse_args(std::env::args().collect()) {
        Ok(cmdline::ParsedArgs::Run { cli, groups }) => (cli, groups),
        Ok(cmdline::ParsedArgs::Help { requested }) => {
            let help = help_text();
            if owns_console {
                show_help_window(help);
            } else {
                println!("{}", help);
            }
            std::process::exit(if requested { 0 } else { 1 });
        }
        Err(e) => exit_with_parse_error(e, owns_console),
    };

    println!("PID: {}", std::process::id());
    for cfg in &group_cfgs {
        if cfg.csv_path.exists() {
            println!("WATCHING: {}", cfg.csv_path.display());
        } else {
            println!("WAITING: {}", cfg.csv_path.display());
        }
    }

    let title = window_title(&group_cfgs);

    // Physical pixel placement when --bounds is specified (for SetWindowPos)
    let physical_placement = physical_placement(&cli);

    let viewport = egui::ViewportBuilder::default()
        .with_title(&title)
        .with_icon(Arc::new(load_icon()));

    const WIN_W: f32 = 1200.0;
    const WIN_H: f32 = 600.0;

    // Set default size for eframe. Actual position/size handled by SetWindowPos.
    let viewport = if let Some(_mon_idx) = cli.monitor {
        #[cfg(windows)]
        {
            if let Some((wl, wt, wr, wb, _dpi, scale)) = get_monitor_work_area(_mon_idx) {
                let phys_w = WIN_W as f64 * scale;
                let phys_h = WIN_H as f64 * scale;
                let cx = ((wl + wr) as f64 / 2.0 - phys_w / 2.0) / scale;
                let cy = ((wt + wb) as f64 / 2.0 - phys_h / 2.0) / scale;
                viewport
                    .with_position([cx as f32, cy as f32])
                    .with_inner_size([WIN_W, WIN_H])
            } else {
                viewport.with_inner_size([WIN_W, WIN_H])
            }
        }
        #[cfg(not(windows))]
        {
            viewport.with_inner_size([WIN_W, WIN_H])
        }
    } else {
        viewport.with_inner_size([WIN_W, WIN_H])
    };

    // One-shot capture: don't steal focus from whatever the user is doing.
    let viewport = if cli.oneshot.is_some() {
        viewport.with_active(false)
    } else {
        viewport
    };

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    // One-shot watchdog: if the capture never completes (window minimized,
    // unsupported surface format, stalled event loop), exit anyway.
    if cli.oneshot.is_some() {
        std::thread::spawn(|| {
            std::thread::sleep(app::ONESHOT_TIMEOUT + ONESHOT_WATCHDOG_GRACE);
            println!("EXCEPTION: oneshot: no screenshot was captured");
            std::process::exit(ONESHOT_EXIT_STALLED);
        });
    }

    // Free the hidden console before launching the GUI (double-click case).
    // For CLI launches this is a no-op since we don't own the console.
    if owns_console {
        #[cfg(windows)]
        unsafe { windows_sys::Win32::System::Console::FreeConsole(); }
    }

    let oneshot = cli.oneshot.is_some();
    let result = eframe::run_native(
        &title,
        options,
        Box::new(move |cc| {
            Ok(Box::new(app::PlotApp::new(cc, cli, group_cfgs, physical_placement)))
        }),
    );
    if oneshot {
        // A window that could not even start (no desktop, no GPU adapter)
        // still reports on stdout, as the capture lines do
        if let Err(e) = &result {
            println!("EXCEPTION: oneshot: {e}");
        }
        std::process::exit(ONESHOT_EXIT.load(std::sync::atomic::Ordering::SeqCst));
    }
    result
}

/// Exit code of a `--oneshot` run, set by the app before it closes:
/// 0 = captured after the view settled, `ONESHOT_EXIT_TIMEOUT` = captured
/// after the settle timeout (e.g. a file never appeared), 1 = PNG write
/// failed. Stays at `ONESHOT_EXIT_STALLED` until a capture is handled.
pub static ONESHOT_EXIT: std::sync::atomic::AtomicI32 =
    std::sync::atomic::AtomicI32::new(ONESHOT_EXIT_STALLED);
pub const ONESHOT_EXIT_TIMEOUT: i32 = 3;
const ONESHOT_EXIT_STALLED: i32 = 4;
/// Extra time the watchdog grants a requested screenshot to arrive.
const ONESHOT_WATCHDOG_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

/// Shared clap-error exit path (used by the main CLI and each `--` group).
fn exit_with_parse_error(e: clap::Error, owns_console: bool) -> ! {
    // --version: clap 기본 동작 유지
    if e.kind() == clap::error::ErrorKind::DisplayVersion {
        if !owns_console {
            println!("{}", e);
        }
        std::process::exit(0);
    }
    let help = help_text();
    if owns_console {
        show_help_window(help);
    } else {
        let msg = e.to_string();
        let filtered: String = msg.lines()
            .filter(|l| !l.starts_with("Usage:"))
            // clap suggests `--` as a value escape, but tail-f_plot uses `--`
            // as the file-group separator — hide the misleading tip.
            .filter(|l| !l.trim_start().starts_with("tip: to pass"))
            .collect::<Vec<_>>()
            .join("\n");
        println!("EXCEPTION: {}\n\nRun `{} --help` for usage.", filtered.trim(), exe_name());
    }
    std::process::exit(1);
}

/// Native window handle (HWND as isize) of an eframe window, taken straight
/// from the window itself. Never search windows by title: many instances with
/// identical titles run at once, and a title lookup can hit another process.
pub fn native_hwnd(handle: &impl raw_window_handle::HasWindowHandle) -> Option<isize> {
    match handle.window_handle().ok()?.as_raw() {
        raw_window_handle::RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

/// Place a window by its exact HWND (physical pixel coordinates). Landing
/// on a monitor with another DPI makes winit rescale the window it was just
/// given, so the rect is set again until it holds (twice at most).
#[cfg(windows)]
pub fn apply_window_placement(hwnd: isize, x: i32, y: i32, w: i32, h: i32) {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER,
    };
    for _ in 0..2 {
        unsafe {
            SetWindowPos(hwnd as _, std::ptr::null_mut(), x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        let mut r: RECT = unsafe { std::mem::zeroed() };
        let placed = unsafe { GetWindowRect(hwnd as _, &mut r) } != 0
            && (r.left, r.top, r.right - r.left, r.bottom - r.top) == (x, y, w, h);
        if placed {
            break;
        }
    }
}

#[cfg(not(windows))]
pub fn apply_window_placement(_hwnd: isize, _x: i32, _y: i32, _w: i32, _h: i32) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_fall_back_to_the_default_palette() {
        let strs = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(resolve_colors(&[]), DEFAULT_COLORS.to_vec());
        // None usable: the default palette, never an empty one
        assert_eq!(resolve_colors(&strs(&["red", "#12345"])), DEFAULT_COLORS.to_vec());
        // Unusable entries are skipped
        let mixed = strs(&["#ff0000", "red", "00FF00"]);
        assert_eq!(resolve_colors(&mixed), vec![[255, 0, 0], [0, 255, 0]]);
        // Six bytes that are not six characters must not panic
        assert_eq!(parse_color("\u{20ac}\u{20ac}"), None);
        assert_eq!(parse_color("#\u{20ac}\u{20ac}"), None);
    }
}
