use eframe::egui;
use egui::text::LayoutJob;
use egui::{Color32, FontFamily, FontId, TextFormat};
use egui_plot::Corner;

/// One legend row, prepared by the caller.
pub struct LegendEntry {
    /// Index into the app-wide flat series list (visibility toggling).
    pub flat_idx: usize,
    pub name: String,
    pub color: [u8; 3],
    /// Latest value within the series' visible range (None = nothing to show).
    pub latest: Option<f64>,
}

/// Render custom legend overlay with bold value formatting and click-to-toggle.
/// One legend per sub-plot: `id_salt` (the stack index) keeps the egui Areas
/// distinct; `series_visible` is indexed by `LegendEntry::flat_idx`.
pub fn render_legend(
    ctx: &egui::Context,
    frame_rect: egui::Rect,
    corner: Corner,
    id_salt: usize,
    entries: &[LegendEntry],
    series_visible: &mut [bool],
    y_unit: &str,
    is_log_scale: bool,
) {

    // Theme-aware colors: text follows the current visuals, the translucent
    // background is dark-on-dark / light-on-light.
    let base_text = ctx.global_style().visuals.text_color();
    let legend_fill = if ctx.global_style().visuals.dark_mode {
        Color32::from_black_alpha(180)
    } else {
        Color32::from_white_alpha(200)
    };

    let (legend_anchor, legend_pivot) = match corner {
        Corner::LeftTop => (
            frame_rect.left_top() + egui::vec2(8.0, 8.0),
            egui::Align2::LEFT_TOP,
        ),
        Corner::RightTop => (
            frame_rect.right_top() + egui::vec2(-8.0, 8.0),
            egui::Align2::RIGHT_TOP,
        ),
        Corner::LeftBottom => (
            frame_rect.left_bottom() + egui::vec2(8.0, -8.0),
            egui::Align2::LEFT_BOTTOM,
        ),
        Corner::RightBottom => (
            frame_rect.right_bottom() + egui::vec2(-8.0, -8.0),
            egui::Align2::RIGHT_BOTTOM,
        ),
    };

    egui::Area::new(egui::Id::unique(("plot_legend", id_salt)))
        .fixed_pos(legend_anchor)
        .pivot(legend_pivot)
        .order(egui::Order::Foreground)
        .movable(false)
        .interactable(true)
        .show(ctx, |legend_ui| {
            egui::Frame::NONE
                .fill(legend_fill)
                .stroke(egui::Stroke::new(1.0, base_text))
                .corner_radius(2.0)
                .inner_margin(6.0)
                .show(legend_ui, |legend_ui| {
                    for entry in entries.iter() {
                        let visible = series_visible.get(entry.flat_idx).copied().unwrap_or(true);
                        let [r, g, b] = entry.color;
                        let series_color = if visible {
                            Color32::from_rgb(r, g, b)
                        } else {
                            Color32::from_rgba_unmultiplied(r, g, b, 80)
                        };
                        let text_color = if visible {
                            base_text
                        } else {
                            Color32::from_rgba_unmultiplied(
                                base_text.r(),
                                base_text.g(),
                                base_text.b(),
                                80,
                            )
                        };

                        let normal_fmt = TextFormat {
                            font_id: FontId::new(13.0, FontFamily::Proportional),
                            color: text_color,
                            ..Default::default()
                        };
                        let bold_fmt = TextFormat {
                            font_id: FontId::new(13.0, FontFamily::Name("Bold".into())),
                            color: text_color,
                            ..Default::default()
                        };

                        let mut job = LayoutJob::default();
                        job.append(&entry.name, 0.0, normal_fmt.clone());
                        if let Some(v) = entry.latest {
                            let display_val =
                                crate::tooltip::format_series_value(v, is_log_scale);
                            job.append(" : ", 0.0, normal_fmt.clone());
                            job.append(&display_val, 0.0, bold_fmt);
                            if !y_unit.is_empty() {
                                job.append(&format!("({})", y_unit), 0.0, normal_fmt);
                            }
                        }

                        legend_ui.horizontal(|ui| {
                            let (marker_rect, _) = ui.allocate_exact_size(
                                egui::vec2(10.0, 10.0),
                                egui::Sense::hover(),
                            );
                            ui.painter().rect_filled(marker_rect, 2.0, series_color);
                            let resp = ui.add(
                                egui::Label::new(job)
                                    .selectable(false)
                                    .sense(egui::Sense::click()),
                            );
                            if resp.clicked() {
                                if let Some(v) = series_visible.get_mut(entry.flat_idx) {
                                    *v = !*v;
                                }
                            }
                        });
                    }
                });
        });
}
