//! Shows the picture of a response.

use askpad_core::picture::Picture;
use eframe::egui::{
    Color32, ColorImage, Rect, Role, ScrollArea, Sense, TextStyle, TextureHandle, TextureOptions,
    Ui, Vec2, WidgetInfo, emath::GuiRounding, pos2, vec2,
};

/// In a small window, the picture scrolls instead of getting tiny.
const MIN_HEIGHT: f32 = 120.0;
const PATTERN_SQUARE: f32 = 8.0;
/// Black and white are both visible on these.
const PATTERN: [Color32; 2] = [Color32::from_gray(150), Color32::from_gray(120)];

pub struct PictureView {
    description: String,
    size: Vec2,
    /// Until the first frame turns it into a texture.
    picture: Option<Picture>,
    texture: Option<TextureHandle>,
    /// Behind transparent pictures.
    pattern: Option<TextureHandle>,
}

impl PictureView {
    pub fn new(picture: Picture) -> Self {
        Self {
            description: format!("{}, {} × {}", picture.format, picture.width, picture.height),
            size: vec2(picture.width as f32, picture.height as f32),
            picture: Some(picture),
            texture: None,
            pattern: None,
        }
    }

    fn load(&mut self, ui: &Ui) {
        let Some(picture) = self.picture.take() else {
            return;
        };
        let max_side = ui.input(|input| input.max_texture_side);
        let picture = picture.shrink(max_side as u32);
        let image = ColorImage::from_rgba_unmultiplied(picture.pixel_size(), picture.rgba());
        // Small pictures such as QR codes stay sharp, and large ones get smooth.
        let options = TextureOptions {
            minification: TextureOptions::LINEAR.minification,
            mipmap_mode: Some(TextureOptions::LINEAR.minification),
            ..TextureOptions::NEAREST
        };
        self.texture = Some(ui.ctx().load_texture("response", image, options));
        if picture.is_transparent() {
            let [a, b] = PATTERN;
            let image = ColorImage::new([2, 2], vec![a, b, b, a]);
            let options = TextureOptions::NEAREST_REPEAT;
            self.pattern = Some(ui.ctx().load_texture("pattern", image, options));
        }
    }

    pub fn ui(&mut self, ui: &mut Ui) {
        self.load(ui);
        let Some(texture) = &self.texture else { return };
        let line = ui.text_style_height(&TextStyle::Body) + 2.0 * ui.spacing().item_spacing.y;
        let height = (ui.available_height() - line).max(MIN_HEIGHT);
        ScrollArea::vertical()
            .id_salt("picture")
            .auto_shrink(false)
            .show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    let scale = (vec2(ui.available_width(), height) / self.size).min_elem();
                    let size = (self.size * scale.min(1.0)).max(Vec2::splat(1.0));
                    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
                    response.widget_info(|| {
                        let name = format!("Image, {}", self.description);
                        WidgetInfo::labeled(Role::Image, true, name)
                    });
                    let rect = rect.round_to_pixels(ui.pixels_per_point());
                    if let Some(pattern) = &self.pattern {
                        let repeats = rect.size() / (2.0 * PATTERN_SQUARE);
                        let part = Rect::from_min_size(pos2(0.0, 0.0), repeats);
                        ui.painter().image(pattern.id(), rect, part, Color32::WHITE);
                    }
                    let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                    ui.painter()
                        .image(texture.id(), rect, whole, Color32::WHITE);
                    ui.weak(&self.description);
                });
            });
    }
}
