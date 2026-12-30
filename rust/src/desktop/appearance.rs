use super::{ACCENT, BACKGROUND, BORDER, INK, PAPER, SECONDARY};
use eframe::egui::{
    self, Color32, FontData, FontDefinitions, FontFamily, FontId, Pos2, Rect, Stroke, StrokeKind,
    TextStyle, Vec2, pos2, vec2,
};
use std::{fs, sync::Arc};

pub(super) const SIDEBAR: Color32 = Color32::from_rgb(239, 240, 236);
pub(super) const TINT: Color32 = Color32::from_rgb(235, 243, 238);
pub(super) const HOVER: Color32 = Color32::from_rgb(228, 231, 226);

pub(super) fn emphasis(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("Semibold".into()))
}

pub(super) fn switch(ui: &mut egui::Ui, label: &str, value: &mut bool) -> bool {
    let (row, mut response) =
        ui.allocate_exact_size(vec2(ui.available_width(), 30.), egui::Sense::click());
    if response.clicked() {
        *value = !*value;
        response.mark_changed();
    }
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, *value, label));
    let track = Rect::from_center_size(row.right_center() - vec2(18., 0.), vec2(36., 21.));
    let painter = ui.painter();
    painter.text(
        row.left_center(),
        egui::Align2::LEFT_CENTER,
        label,
        FontId::proportional(14.),
        INK,
    );
    painter.rect_filled(
        track,
        11,
        if *value {
            super::LIVE
        } else {
            Color32::from_gray(185)
        },
    );
    let t = ui.ctx().animate_bool(response.id, *value);
    painter.circle_filled(track.center() + vec2((t - 0.5) * 15., 0.), 8.5, PAPER);
    if response.has_focus() {
        painter.rect_stroke(
            track.expand(2.),
            12,
            Stroke::new(1., ACCENT),
            StrokeKind::Outside,
        );
    }
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .changed()
}

pub(super) fn configure(context: &egui::Context) {
    context.set_theme(egui::ThemePreference::Light);
    let mut fonts = FontDefinitions::default();
    let mut regular = Vec::new();
    let mut semibold = Vec::new();
    #[cfg(target_os = "macos")]
    for (body, title) in [
        ("HelveticaNeue", "HelveticaNeue-Bold"),
        ("PingFangSC-Regular", "PingFangSC-Semibold"),
    ] {
        if let Some((normal, bold)) = mac_faces(body, title) {
            fonts.font_data.insert(body.into(), Arc::new(normal));
            fonts.font_data.insert(title.into(), Arc::new(bold));
            regular.push(body.to_owned());
            semibold.push(title.to_owned());
        }
    }
    #[cfg(target_os = "macos")]
    let fallbacks = [
        "/System/Library/Fonts/PingFang.ttc",
        "/System/Library/Fonts/STHeiti Light.ttc",
    ];
    #[cfg(target_os = "windows")]
    let fallbacks = [r"C:\Windows\Fonts\msyh.ttc", r"C:\Windows\Fonts\simhei.ttf"];
    #[cfg(target_os = "linux")]
    let fallbacks = {
        // The same metrics keep labels and actions aligned on GNOME and XFCE.
        for weight in ["Regular", "Bold"] {
            let family = if weight == "Regular" {
                &mut regular
            } else {
                &mut semibold
            };
            let latin = format!("LiberationSans-{weight}");
            if let Some(bytes) = ["liberation", "liberation2"].iter().find_map(|dir| {
                fs::read(format!("/usr/share/fonts/truetype/{dir}/{latin}.ttf")).ok()
            }) {
                fonts
                    .font_data
                    .insert(latin.clone(), Arc::new(FontData::from_owned(bytes)));
                family.push(latin);
            }
            let name = format!("NotoSansCJKsc-{weight}");
            let path = format!("/usr/share/fonts/opentype/noto/NotoSansCJK-{weight}.ttc");
            if let Ok(bytes) = fs::read(path) {
                let data = FontData::from_owned(bytes);
                let face = named_face(&data, &name).unwrap_or(data);
                fonts.font_data.insert(name.clone(), Arc::new(face));
                family.push(name);
            }
        }
        ["/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc"]
    };
    if !regular
        .iter()
        .any(|n| n == "PingFangSC-Regular" || n == "NotoSansCJKsc-Regular")
        && let Some(data) = fallbacks.iter().find_map(|path| fs::read(path).ok())
    {
        fonts
            .font_data
            .insert("CJK".into(), Arc::new(FontData::from_owned(data)));
        regular.push("CJK".to_owned());
    }
    regular.extend(fonts.families[&FontFamily::Proportional].iter().cloned());
    semibold.extend(regular.iter().cloned());
    fonts.families.insert(FontFamily::Proportional, regular);
    fonts.families.insert(emphasis(14.0).family, semibold);
    context.set_fonts(fonts);

    let mut style = (*context.style_of(egui::Theme::Light)).clone();
    style.text_styles.insert(TextStyle::Heading, emphasis(17.0));
    style
        .text_styles
        .insert(TextStyle::Button, FontId::proportional(14.0));
    style
        .text_styles
        .insert(TextStyle::Body, FontId::proportional(14.0));
    style.spacing.item_spacing = vec2(9.0, 9.0);
    style.spacing.button_padding = vec2(11.0, 6.0);
    style.spacing.interact_size.y = 28.0;
    style.visuals = egui::Visuals::light();
    let visuals = &mut style.visuals;
    visuals.override_text_color = Some(INK);
    visuals.selection.bg_fill = Color32::from_rgb(208, 228, 217);
    visuals.selection.stroke = Stroke::new(1.3, ACCENT);
    visuals.panel_fill = BACKGROUND;
    visuals.window_fill = PAPER;
    visuals.faint_bg_color = SIDEBAR;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    for (widget, fill, edge) in [
        (&mut visuals.widgets.inactive, BACKGROUND, BORDER),
        (&mut visuals.widgets.hovered, TINT, SECONDARY),
        (&mut visuals.widgets.active, HOVER, ACCENT),
    ] {
        widget.corner_radius = 6.into();
        widget.weak_bg_fill = fill;
        widget.bg_fill = fill;
        widget.bg_stroke = Stroke::new(1.0, edge);
        widget.fg_stroke = Stroke::new(1.4, INK);
        widget.expansion = 0.0;
    }
    context.set_style_of(egui::Theme::Light, style);
}

// Core Text locates downloaded system fonts as well as built-in faces.
// Face order in a .ttc varies across macOS releases, so match by name.
#[cfg(target_os = "macos")]
fn mac_faces(body: &str, title: &str) -> Option<(FontData, FontData)> {
    use objc2_core_foundation::{CFString, CFURL};
    use objc2_core_text::{CTFont, kCTFontURLAttribute};

    // A null transform requests the default font matrix. Core Text owns the attribute key.
    let url = unsafe {
        CTFont::with_name(&CFString::from_str(body), 14.0, std::ptr::null())
            .attribute(kCTFontURLAttribute)?
    };
    let path = url.downcast_ref::<CFURL>()?.path()?.to_string();
    let data = FontData::from_owned(fs::read(path).ok()?);
    Some((named_face(&data, body)?, named_face(&data, title)?))
}

// Noto's first face is typically Japanese. Select Simplified Chinese explicitly,
// just as Core Text selects the named PingFang face on macOS.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn named_face(data: &FontData, name: &str) -> Option<FontData> {
    use skrifa::{MetadataProvider, raw::FileRef, string::StringId};
    let file = FileRef::new(data.bytes()).ok()?;
    let index = file.fonts().position(|font| {
        font.is_ok_and(|face| {
            face.localized_strings(StringId::POSTSCRIPT_NAME)
                .any(|s| s.chars().eq(name.chars()))
        })
    })?;
    Some(FontData::from_blob(data.font.clone(), index as u32))
}

#[derive(Clone, Copy)]
pub(super) enum Icon {
    Home,
    Display,
    Laptop,
    Sound,
    Keyboard,
    Clipboard,
    Layout,
    Settings,
    Plus,
    Play,
    Pause,
    Arrow,
    Windows,
    Share,
    Stop,
}

impl Icon {
    pub(super) fn draw(self, painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
        let scale = size / 20.0;
        let at = |x, y| center + (pos2(x, y) - pos2(10.0, 10.0)) * scale;
        let stroke = Stroke::new((1.55 * scale).max(1.25), color);
        let line = |a, b| {
            painter.line_segment([a, b], stroke);
        };
        let rect = |a, b| {
            painter.rect_stroke(Rect::from_min_max(a, b), 2, stroke, StrokeKind::Middle);
        };
        let solid = |a, b| {
            painter.rect_filled(Rect::from_min_max(a, b), 1, color);
        };
        match self {
            Self::Home => {
                painter.add(egui::Shape::convex_polygon(
                    vec![at(1., 9.), at(10., 1.5), at(19., 9.)],
                    color,
                    Stroke::NONE,
                ));
                solid(at(4., 8.), at(16., 12.));
                solid(at(4., 11.), at(8.5, 17.5));
                solid(at(11.5, 11.), at(16., 17.5));
            }
            Self::Display | Self::Laptop => {
                rect(at(2., 3.5), at(18., 14.5));
                if matches!(self, Self::Laptop) {
                    line(at(0.5, 16.5), at(19.5, 16.5));
                } else {
                    line(at(10., 14.5), at(10., 17.5));
                    line(at(6., 17.5), at(14., 17.5));
                }
            }
            Self::Sound => {
                painter.add(egui::Shape::line(
                    vec![
                        at(2., 7.),
                        at(5., 7.),
                        at(10., 3.),
                        at(10., 17.),
                        at(5., 13.),
                        at(2., 13.),
                        at(2., 7.),
                    ],
                    stroke,
                ));
                for r in [4.8, 8.0] {
                    painter.add(egui::Shape::line(
                        (-4..=4)
                            .map(|i| {
                                let angle = i as f32 * 0.204;
                                at(10. + r * angle.cos(), 10. + r * angle.sin())
                            })
                            .collect(),
                        stroke,
                    ));
                }
            }
            Self::Keyboard => {
                rect(at(1., 4.), at(19., 16.));
                for y in [7., 10.] {
                    for x in [4.5, 8., 11.5, 15.] {
                        painter.circle_filled(at(x, y), 0.85 * scale, color);
                    }
                }
                line(at(6., 13.), at(14., 13.));
            }
            Self::Clipboard => {
                rect(at(3.5, 3.5), at(16.5, 18.));
                painter.rect_filled(Rect::from_min_max(at(7., 1.), at(13., 5.5)), 2, color);
                line(at(6.5, 9.), at(13.5, 9.));
                line(at(6.5, 12.5), at(11.5, 12.5));
            }
            Self::Layout => {
                for x in [2., 11.5] {
                    for y in [2., 11.5] {
                        rect(at(x, y), at(x + 6.5, y + 6.5));
                    }
                }
            }
            Self::Settings => {
                painter.circle_stroke(center, 6.0 * scale, stroke);
                painter.circle_stroke(center, 2.1 * scale, stroke);
                for i in 0..8 {
                    let axis = Vec2::angled(i as f32 * std::f32::consts::FRAC_PI_4) * scale;
                    painter.line_segment(
                        [center + axis * 6., center + axis * 8.5],
                        Stroke::new(2.6 * scale, color),
                    );
                }
            }
            Self::Plus => {
                line(at(3., 10.), at(17., 10.));
                line(at(10., 3.), at(10., 17.));
            }
            Self::Play => {
                painter.add(egui::Shape::convex_polygon(
                    vec![at(5., 2.), at(17., 10.), at(5., 18.)],
                    color,
                    Stroke::NONE,
                ));
            }
            Self::Pause => {
                solid(at(4., 3.), at(8., 17.));
                solid(at(12., 3.), at(16., 17.));
            }
            Self::Arrow => {
                line(at(2., 10.), at(17., 10.));
                line(at(11., 4.), at(17., 10.));
                line(at(11., 16.), at(17., 10.));
            }
            Self::Windows => {
                rect(at(2., 6.), at(14., 17.));
                painter.add(egui::Shape::line(
                    vec![
                        at(6., 4.),
                        at(6., 2.),
                        at(18., 2.),
                        at(18., 13.),
                        at(16., 13.),
                    ],
                    stroke,
                ));
            }
            Self::Share => {
                painter.add(egui::Shape::line(
                    vec![
                        at(6., 7.),
                        at(2., 7.),
                        at(2., 17.),
                        at(18., 17.),
                        at(18., 7.),
                        at(14., 7.),
                    ],
                    stroke,
                ));
                line(at(10., 12.), at(10., 1.5));
                line(at(6., 5.5), at(10., 1.5));
                line(at(14., 5.5), at(10., 1.5));
            }
            Self::Stop => solid(at(4., 4.), at(16., 16.)),
        }
    }
}
