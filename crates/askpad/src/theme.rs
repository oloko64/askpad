//! Colors and spacing.

use eframe::egui::{
    Color32, Context, CornerRadius, FontFamily, FontId, Margin, Stroke, Style, TextStyle, Theme,
    Vec2, Visuals,
};

pub fn install(ctx: &Context) {
    for theme in [Theme::Dark, Theme::Light] {
        ctx.style_mut_of(theme, |style| apply(style, theme));
    }
}

fn apply(style: &mut Style, theme: Theme) {
    style.text_styles = [
        (TextStyle::Small, 11.5, FontFamily::Proportional),
        (TextStyle::Body, 13.5, FontFamily::Proportional),
        (TextStyle::Button, 13.5, FontFamily::Proportional),
        (TextStyle::Heading, 17.0, FontFamily::Proportional),
        (TextStyle::Monospace, 13.0, FontFamily::Monospace),
    ]
    .map(|(name, size, family)| (name, FontId::new(size, family)))
    .into();
    style.spacing.item_spacing = Vec2::new(6.0, 6.0);
    style.spacing.button_padding = Vec2::new(9.0, 4.0);
    style.spacing.interact_size.y = 26.0;
    style.spacing.window_margin = Margin::same(14);

    let dark = theme == Theme::Dark;
    let mut visuals = if dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    let (panel, input, line, accent) = if dark {
        (0x001e_1f23, 0x0016_171a, 0x0032_343a, 0x0033_6fc4)
    } else {
        (0x00f6_f7f9, 0x00ff_ffff, 0x00d9_dce2, 0x00a9_cbf7)
    };
    visuals.panel_fill = rgb(panel);
    visuals.window_fill = rgb(panel);
    visuals.extreme_bg_color = rgb(input);
    visuals.text_edit_bg_color = Some(rgb(input));
    visuals.selection.bg_fill = rgb(accent);
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, rgb(line));
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, rgb(line));
    for widget in [
        &mut visuals.widgets.noninteractive,
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
    ] {
        widget.corner_radius = CornerRadius::same(4);
        widget.expansion = 0.0;
    }
    style.visuals = visuals;
}

const fn rgb(hex: u32) -> Color32 {
    let [_, r, g, b] = hex.to_be_bytes();
    Color32::from_rgb(r, g, b)
}

pub fn success(dark: bool) -> Color32 {
    rgb(if dark { 0x007f_c98a } else { 0x001f_7a37 })
}

pub fn warning(dark: bool) -> Color32 {
    rgb(if dark { 0x00e8_b768 } else { 0x0094_5a00 })
}

pub fn error(dark: bool) -> Color32 {
    rgb(if dark { 0x00f0_8080 } else { 0x00b3_261e })
}

pub fn info(dark: bool) -> Color32 {
    rgb(if dark { 0x0082_b4f5 } else { 0x001d_5fb8 })
}

pub fn variable(dark: bool) -> Color32 {
    rgb(if dark { 0x00c5_a3f0 } else { 0x006b_3fa0 })
}

pub fn method_color(method: &str, dark: bool) -> Color32 {
    match method {
        "GET" => success(dark),
        "POST" => warning(dark),
        "PUT" | "PATCH" => info(dark),
        "DELETE" => error(dark),
        _ => variable(dark),
    }
}

pub fn status_color(status: u16, dark: bool) -> Color32 {
    match status {
        200..300 => success(dark),
        300..400 => info(dark),
        400..500 => warning(dark),
        _ => error(dark),
    }
}
