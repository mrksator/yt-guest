//! Black & white, square, dithered UI primitives.

use egui::{Color32, FontId, Painter, Rect, Response, Sense, Stroke, Ui, Vec2};

pub const BG: Color32 = Color32::from_rgb(7, 7, 7);
pub const FG: Color32 = Color32::from_rgb(235, 235, 235);
pub const DIM: Color32 = Color32::from_rgb(118, 118, 118);
pub const FAINT: Color32 = Color32::from_rgb(62, 62, 62);
pub const LINE: Color32 = Color32::from_rgb(46, 46, 46);
pub const FIELD: Color32 = Color32::from_rgb(13, 13, 13);

// Semantic accents (status checks, bitrate chart).
pub const OK: Color32 = Color32::from_rgb(96, 214, 130);
pub const WARN: Color32 = Color32::from_rgb(238, 192, 92);
pub const ERR: Color32 = Color32::from_rgb(240, 98, 98);
pub const C_VIDEO: Color32 = Color32::from_rgb(96, 214, 130);
pub const C_AUDIO: Color32 = Color32::from_rgb(244, 196, 84);
pub const C_NET: Color32 = Color32::from_rgb(96, 180, 244);

pub fn mono(size: f32) -> FontId {
    FontId::monospace(size)
}

pub fn setup(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    let v = &mut style.visuals;

    v.dark_mode = true;
    v.panel_fill = BG;
    v.window_fill = BG;
    v.extreme_bg_color = FIELD;
    v.faint_bg_color = Color32::from_rgb(18, 18, 18);
    v.selection.bg_fill = Color32::from_rgb(55, 55, 55);
    v.selection.stroke = Stroke::new(1.0_f32, FG);
    v.window_stroke = Stroke::new(1.0_f32, LINE);
    v.window_corner_radius = 0.into();
    v.menu_corner_radius = 0.into();

    v.widgets.noninteractive.bg_fill = BG;
    v.widgets.noninteractive.weak_bg_fill = BG;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, LINE);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, FG);

    v.widgets.inactive.bg_fill = Color32::from_rgb(15, 15, 15);
    v.widgets.inactive.weak_bg_fill = Color32::from_rgb(15, 15, 15);
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, LINE);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, FG);

    v.widgets.hovered.bg_fill = FG;
    v.widgets.hovered.weak_bg_fill = FG;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, FG);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, BG);

    v.widgets.active.bg_fill = Color32::from_rgb(205, 205, 205);
    v.widgets.active.weak_bg_fill = Color32::from_rgb(205, 205, 205);
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, FG);
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, BG);

    v.widgets.open.bg_fill = Color32::from_rgb(22, 22, 22);
    v.widgets.open.weak_bg_fill = Color32::from_rgb(22, 22, 22);
    v.widgets.open.bg_stroke = Stroke::new(1.0_f32, LINE);
    v.widgets.open.fg_stroke = Stroke::new(1.0_f32, FG);

    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.corner_radius = 0.into();
    }

    style.spacing.item_spacing = Vec2::new(8.0, 8.0);
    style.spacing.button_padding = Vec2::new(10.0, 5.0);
    style.spacing.menu_margin = egui::Margin::ZERO;
    style.spacing.window_margin = egui::Margin::ZERO;

    style
        .text_styles
        .insert(egui::TextStyle::Body, FontId::monospace(14.0));
    style
        .text_styles
        .insert(egui::TextStyle::Button, FontId::monospace(13.0));
    style
        .text_styles
        .insert(egui::TextStyle::Small, FontId::monospace(11.0));
    style
        .text_styles
        .insert(egui::TextStyle::Monospace, FontId::monospace(13.0));
    style
        .text_styles
        .insert(egui::TextStyle::Heading, FontId::monospace(20.0));

    ctx.set_style(style);
}

/// 1px rectangle outline made of four filled bars (no rounding, no AA).
pub fn border(p: &Painter, rect: Rect, color: Color32) {
    let s = 1.0;
    p.rect_filled(
        Rect::from_min_max(rect.min, egui::pos2(rect.max.x, rect.min.y + s)),
        0.0,
        color,
    );
    p.rect_filled(
        Rect::from_min_max(egui::pos2(rect.min.x, rect.max.y - s), rect.max),
        0.0,
        color,
    );
    p.rect_filled(
        Rect::from_min_max(rect.min, egui::pos2(rect.min.x + s, rect.max.y)),
        0.0,
        color,
    );
    p.rect_filled(
        Rect::from_min_max(egui::pos2(rect.max.x - s, rect.min.y), rect.max),
        0.0,
        color,
    );
}

/// Square monochrome button that inverts on hover.
pub fn button(ui: &mut Ui, text: &str, w: f32, h: f32, enabled: bool) -> Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), sense);
    let hovered = enabled && resp.hovered();
    let painter = ui.painter();

    painter.rect_filled(
        rect,
        0.0,
        if hovered {
            FG
        } else if enabled {
            Color32::from_rgb(15, 15, 15)
        } else {
            BG
        },
    );
    border(painter, rect, if hovered { FG } else { LINE });
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        mono(11.5),
        if !enabled {
            FAINT
        } else if hovered {
            BG
        } else {
            FG
        },
    );
    resp
}

/// Square dropdown button: label on the left, `v` / `^` arrow on the right,
/// same square style as the other buttons (inverts on hover and while open).
pub fn drop_button(ui: &mut Ui, text: &str, w: f32, h: f32, open: bool, enabled: bool) -> Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), sense);
    let hot = enabled && (resp.hovered() || open);
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        0.0,
        if hot {
            FG
        } else if enabled {
            Color32::from_rgb(15, 15, 15)
        } else {
            BG
        },
    );
    border(painter, rect, if hot { FG } else { LINE });
    let fg = if !enabled {
        FAINT
    } else if hot {
        BG
    } else {
        FG
    };
    painter.text(
        egui::pos2(rect.left() + 9.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        text,
        mono(11.5),
        fg,
    );
    painter.text(
        egui::pos2(rect.right() - 8.0, rect.center().y),
        egui::Align2::RIGHT_CENTER,
        if open { "^" } else { "v" },
        mono(11.0),
        fg,
    );
    resp
}

/// Height of a `drop_menu` with `n` items.
pub fn drop_menu_height(n: usize) -> f32 {
    8.0 + n as f32 * 24.0 + (n.saturating_sub(1)) as f32 * 3.0
}

/// Square dropdown list drawn at `pos` (top-left, screen points). Returns the
/// chosen value (when an item was clicked) together with the menu rectangle.
pub fn drop_menu(
    ctx: &egui::Context,
    id: &str,
    pos: egui::Pos2,
    width: f32,
    items: &[(u32, String)],
    selected: u32,
) -> (Option<u32>, Rect) {
    let mut chosen = None;
    let area = egui::Area::new(egui::Id::new(id))
        .order(egui::Order::Foreground)
        .fixed_pos(pos)
        .movable(false)
        .fade_in(false)
        .show(ctx, |ui| {
            egui::Frame::NONE
                .fill(BG)
                .stroke(Stroke::new(1.0_f32, LINE))
                .inner_margin(egui::Margin::same(4))
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(0.0, 3.0);
                    for (val, label) in items {
                        let sel = *val == selected;
                        let (rect, resp) =
                            ui.allocate_exact_size(Vec2::new(width, 24.0), Sense::click());
                        let hovered = resp.hovered();
                        let (bg, fg) = if sel {
                            (
                                if hovered {
                                    FG
                                } else {
                                    Color32::from_rgb(205, 205, 205)
                                },
                                BG,
                            )
                        } else if hovered {
                            (FG, BG)
                        } else {
                            (Color32::from_rgb(15, 15, 15), FG)
                        };
                        let p = ui.painter();
                        p.rect_filled(rect, 0.0, bg);
                        border(p, rect, if hovered || sel { FG } else { LINE });
                        p.text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            label,
                            mono(11.5),
                            fg,
                        );
                        if resp.clicked() {
                            chosen = Some(*val);
                        }
                    }
                });
        });
    (chosen, area.response.rect)
}

/// Choice chip: selected chips are filled white with dark text, unselected ones
/// are dark squares that invert on hover.
pub fn chip(ui: &mut Ui, text: &str, w: f32, h: f32, selected: bool, enabled: bool) -> Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), sense);
    let hovered = enabled && resp.hovered();
    let painter = ui.painter();
    let (bg, fg, line) = if !enabled {
        (BG, FAINT, LINE)
    } else if selected {
        (
            if hovered {
                FG
            } else {
                Color32::from_rgb(205, 205, 205)
            },
            BG,
            FG,
        )
    } else if hovered {
        (FG, BG, FG)
    } else {
        (Color32::from_rgb(15, 15, 15), FG, LINE)
    };
    painter.rect_filled(rect, 0.0, bg);
    border(painter, rect, line);
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        mono(11.5),
        fg,
    );
    resp
}

/// Label with a solid black plate behind it, so it stays readable over the
/// dithered background. Wraps at `max_w` (content width) and allocates the
/// resulting galley + padding in the current layout.
pub fn label_plate(ui: &mut Ui, text: &str, font: FontId, color: Color32, max_w: f32) -> Response {
    let job = egui::text::LayoutJob::simple(text.to_string(), font, color, max_w.max(40.0));
    let galley = ui.painter().layout_job(job);
    let pad = Vec2::new(10.0, 5.0);
    let size = galley.size() + pad * 2.0;
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 0.0, BG);
    p.galley(rect.min + pad, galley, color);
    resp
}

/// Thin dotted divider, dithered by hand.
pub fn dither_rule(p: &Painter, rect: Rect, seed: u32) {
    let mut x = rect.left();
    let mut i = 0u32;
    while x < rect.right() {
        let h = i
            .wrapping_mul(2_654_435_761)
            .wrapping_add(seed.wrapping_mul(97))
            .wrapping_mul(224_682_522);
        let on = (h >> 15) & 1 == 1;
        if on {
            p.rect_filled(
                Rect::from_min_size(egui::pos2(x, rect.center().y - 1.0), Vec2::new(3.0, 2.0)),
                0.0,
                LINE,
            );
        }
        x += 6.0;
        i += 1;
    }
}
