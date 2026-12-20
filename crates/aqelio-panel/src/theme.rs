use eframe::egui::{self, Color32, FontId, TextStyle, Visuals};

#[derive(Default, PartialEq)]
pub struct Palette {
    colors: Option<toml::Table>,
}

impl Palette {
    pub fn read() -> Self {
        let colors = dirs::state_dir()
            .into_iter()
            .chain(dirs::config_dir())
            .find_map(|base| {
                let path = base.join("omarchy/current/theme/colors.toml");
                std::fs::read_to_string(path).ok()?.parse().ok()
            });
        Self { colors }
    }

    fn rgb(&self, key: &str) -> Option<Color32> {
        let hex = self
            .colors
            .as_ref()?
            .get(key)?
            .as_str()?
            .strip_prefix('#')?;
        if hex.len() != 6 {
            return None;
        }
        let rgb = u32::from_str_radix(hex, 16).ok()?;
        Some(Color32::from_rgb(
            (rgb >> 16) as u8,
            (rgb >> 8) as u8,
            rgb as u8,
        ))
    }

    pub fn apply(&self, ctx: &egui::Context) {
        let mode = self
            .colors
            .as_ref()
            .and_then(|colors| colors.get("mode"))
            .and_then(toml::Value::as_str);
        match mode {
            Some("light") => ctx.set_theme(egui::Theme::Light),
            Some("dark") => ctx.set_theme(egui::Theme::Dark),
            _ => ctx.set_theme(egui::ThemePreference::System),
        }
        let mut visuals = match ctx.theme() {
            egui::Theme::Light => Visuals::light(),
            egui::Theme::Dark => Visuals::dark(),
        };
        if let (Some(bg), Some(fg)) = (self.rgb("background"), self.rgb("foreground")) {
            let surface = self.rgb("lighter_background").unwrap_or(bg);
            let accent = self.rgb("accent").unwrap_or(fg);
            let border = bg.lerp_to_gamma(fg, 0.2);
            let hover = bg.lerp_to_gamma(accent, 0.23);
            let selection = self.rgb("selection").unwrap_or(hover);
            visuals.panel_fill = bg;
            visuals.window_fill = surface;
            visuals.extreme_bg_color = self.rgb("dark_background").unwrap_or(bg);
            visuals.faint_bg_color = surface;
            visuals.override_text_color = Some(fg);
            visuals.hyperlink_color = accent;
            visuals.selection.bg_fill = selection;
            visuals.selection.stroke.color = accent;
            visuals.window_stroke.color = border;
            visuals.error_fg_color = self.rgb("red").unwrap_or(visuals.error_fg_color);
            visuals.warn_fg_color = self.rgb("yellow").unwrap_or(visuals.warn_fg_color);
            for (widget, fill, stroke) in [
                (&mut visuals.widgets.noninteractive, bg, border),
                (&mut visuals.widgets.inactive, surface, border),
                (&mut visuals.widgets.hovered, hover, accent),
                (&mut visuals.widgets.active, selection, accent),
                (&mut visuals.widgets.open, surface, accent),
            ] {
                widget.bg_fill = fill;
                widget.weak_bg_fill = fill;
                widget.bg_stroke.color = stroke;
                widget.fg_stroke.color = fg;
                widget.corner_radius = 7.into();
            }
        }
        ctx.set_visuals(visuals);
        ctx.all_styles_mut(|style| {
            style.spacing.item_spacing = egui::vec2(12.0, 12.0);
            style.spacing.button_padding = egui::vec2(13.0, 7.0);
            style.spacing.interact_size.y = 32.0;
            style
                .text_styles
                .insert(TextStyle::Body, FontId::proportional(16.0));
            style
                .text_styles
                .insert(TextStyle::Button, FontId::proportional(15.0));
            style
                .text_styles
                .insert(TextStyle::Heading, FontId::proportional(22.0));
            style
                .text_styles
                .insert(TextStyle::Small, FontId::proportional(13.0));
        });
    }
}
