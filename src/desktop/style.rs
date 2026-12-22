use eframe::egui::{emath::GuiRounding, *};

pub const INK: Color32 = Color32::from_rgb(25, 39, 54);
pub const MUTED: Color32 = Color32::from_rgb(93, 110, 127);
pub const LINE: Color32 = Color32::from_rgb(222, 230, 235);
pub const CANVAS: Color32 = Color32::from_rgb(245, 248, 250);
pub const ACCENT: Color32 = Color32::from_rgb(4, 112, 103);
pub const WASH: Color32 = Color32::from_rgb(225, 244, 240);
pub const WARN: Color32 = Color32::from_rgb(169, 79, 12);
pub const DANGER: Color32 = Color32::from_rgb(176, 46, 54);
pub const WHITE: Color32 = Color32::WHITE;

pub fn setup(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    // Prefer a local CJK font. No downloads or redistribution of OS fonts.
    #[cfg(target_os = "macos")]
    let paths = [
        ("/System/Library/Fonts/Hiragino Sans GB.ttc", 0, 2),
        ("/System/Library/Fonts/STHeiti Light.ttc", 0, 0),
    ];
    #[cfg(windows)]
    let paths = [("msyh.ttc", 0, 0), ("simsun.ttc", 0, 0)];
    #[cfg(target_os = "linux")]
    let paths = [
        (
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            2,
            2,
        ),
        ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", 2, 2),
        (
            "/usr/share/fonts/google-noto-sans-cjk-ttc-fonts/NotoSansCJK-Regular.ttc",
            2,
            2,
        ),
        ("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc", 0, 0),
    ];
    let mut headings = fonts.families[&FontFamily::Proportional].clone();
    for (path, index, weight) in paths {
        #[cfg(windows)]
        let path = std::path::PathBuf::from(
            std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()),
        )
        .join("Fonts")
        .join(path);
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        // One shared TTC allocation for the lifetime of all desktop windows.
        static CJK: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
        let mut face = FontData::from_static(CJK.get_or_init(|| bytes));
        #[cfg(target_os = "macos")]
        {
            face.tweak.y_offset_factor = 0.245;
        }
        face.index = index;
        // Load the bold face only where the collection includes it.
        if weight != index {
            let mut bold = face.clone();
            bold.index = weight;
            fonts.font_data.insert("cjk-bold".into(), bold.into());
            headings.push("cjk-bold".into());
        } else {
            headings.push("cjk".into());
        }
        fonts.font_data.insert("cjk".into(), face.into());
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            fonts.families.get_mut(&family).unwrap().push("cjk".into());
        }
        break;
    }
    #[cfg(target_os = "macos")]
    if let Ok(bytes) = std::fs::read("/System/Library/Fonts/HelveticaNeue.ttc") {
        let mut latin = FontData::from_owned(bytes);
        latin.index = 1;
        fonts.font_data.insert("latin-bold".into(), latin.into());
        headings.insert(0, "latin-bold".into());
    }
    fonts
        .families
        .insert(FontFamily::Name("heading".into()), headings);
    ctx.set_fonts(fonts);
    ctx.set_theme(Theme::Light);
    ctx.set_visuals(Visuals::light());
    ctx.style_mut(|s| {
        s.spacing.item_spacing = vec2(10., 9.);
        s.spacing.button_padding = vec2(13., 8.);
        s.spacing.combo_width = 152.;
        s.visuals.panel_fill = CANVAS;
        s.visuals.hyperlink_color = ACCENT;
        s.visuals.widgets.inactive.bg_fill = CANVAS;
        s.visuals.widgets.inactive.corner_radius = 7.into();
        s.visuals.widgets.hovered.corner_radius = 7.into();
        s.spacing.interact_size.y = 28.;
        s.spacing.scroll.floating = true;
        s.visuals.window_fill = WHITE;
        s.visuals.window_stroke = Stroke::new(1.0_f32, LINE);
        s.visuals.override_text_color = Some(INK);
        s.visuals.selection.bg_fill = WASH;
        s.visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT);
        s.visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, LINE);
        s.visuals.widgets.inactive.weak_bg_fill = WHITE;
        s.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, LINE);
        s.visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACCENT);
        s.visuals.widgets.hovered.weak_bg_fill = WASH;
        s.visuals.widgets.active.weak_bg_fill = WASH;
        s.visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT);
        for t in [TextStyle::Body, TextStyle::Button] {
            s.text_styles.insert(t, FontId::proportional(14.));
        }
    });
}

pub fn heading(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text)
        .font(FontId::new(size, FontFamily::Name("heading".into())))
        .color(INK)
}
pub fn muted(text: impl Into<String>) -> RichText {
    RichText::new(text).size(13.).color(MUTED)
}
// Reserve the tallest control's height before positioning shorter siblings.
pub fn toolbar(ui: &mut Ui, height: f32, contents: impl FnOnce(&mut Ui)) {
    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), height),
        Layout::left_to_right(Align::Center).with_main_wrap(true),
        contents,
    );
}
pub fn card(ui: &mut Ui, contents: impl FnOnce(&mut Ui)) {
    Frame::new()
        .inner_margin(20)
        .corner_radius(13)
        .fill(WHITE)
        .stroke(Stroke::new(1.0_f32, LINE))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            contents(ui);
        });
}
pub fn action(ui: &mut Ui, label: &str, primary: bool) -> Response {
    let (fill, fg, border) = if primary {
        (ACCENT, WHITE, ACCENT)
    } else {
        (WHITE, INK, LINE)
    };
    let response = ui
        .add(
            Button::new(RichText::new(label).size(14.).color(fg))
                .corner_radius(8)
                .fill(fill)
                .stroke(Stroke::new(1.0_f32, border))
                .min_size(vec2(if primary { 100. } else { 70. }, 36.)),
        )
        .on_hover_cursor(CursorIcon::PointingHand);
    if response.has_focus() || response.hovered() {
        ui.painter().rect_stroke(
            response.rect.expand(2.),
            10.,
            Stroke::new(1.0_f32, ACCENT),
            StrokeKind::Outside,
        );
    }
    response
}

#[derive(Clone, Copy)]
pub enum Icon {
    Drive,
    Compare,
    Pulse,
    Sliders,
}
// The sidebar uses four purpose-drawn outline icons on an 18 pt grid.
fn icon(p: &Painter, at: Pos2, symbol: Icon, color: Color32) {
    let s = Stroke::new(1.6_f32, color);
    let pt = |x, y| at + vec2(x, y);
    let line = |coords: &[(f32, f32)]| {
        p.add(Shape::line(
            coords.iter().map(|&(x, y)| pt(x, y)).collect(),
            s,
        ));
    };
    match symbol {
        Icon::Drive => {
            p.rect_stroke(
                Rect::from_min_max(pt(1., 9.), pt(17., 15.5)),
                2.,
                s,
                StrokeKind::Middle,
            );
            line(&[(1., 10.), (4., 2.5), (14., 2.5), (17., 10.)]);
            p.circle_filled(pt(5., 12.25), 1., color);
            line(&[(10., 12.25), (14., 12.25)]);
        }
        Icon::Compare => {
            line(&[(1., 6.), (16., 6.), (12., 2.)]);
            line(&[(17., 12.), (2., 12.), (6., 16.)]);
        }
        Icon::Pulse => line(&[
            (0., 10.),
            (4., 10.),
            (7., 2.),
            (11., 16.),
            (14., 8.),
            (18., 8.),
        ]),
        Icon::Sliders => {
            for (x, y) in [(6., 5.), (12., 13.)] {
                line(&[(1., y), (x - 2.5, y)]);
                line(&[(x + 2.5, y), (17., y)]);
                p.circle_stroke(pt(x, y), 2.5, s);
            }
        }
    }
}
pub fn nav(ui: &mut Ui, label: &str, symbol: Icon, selected: bool) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 43.), Sense::click());
    resp.widget_info(|| {
        WidgetInfo::selected(
            WidgetType::SelectableLabel,
            ui.is_enabled(),
            selected,
            label,
        )
    });
    let p = ui.painter();
    if selected || resp.hovered() || resp.has_focus() {
        p.rect_filled(r, 8., if selected { WASH } else { CANVAS });
    }
    if resp.has_focus() {
        p.rect_stroke(r, 8., Stroke::new(1.0_f32, ACCENT), StrokeKind::Inside);
    }
    let color = if selected { ACCENT } else { MUTED };
    // Use visible glyph bounds. CJK collections have different ascenders and
    // descenders even at the same em size, particularly on scaled displays.
    let text = p.layout_no_wrap(label.to_owned(), FontId::proportional(15.), color);
    let center = r.left_center().round_to_pixels(p.pixels_per_point());
    icon(p, center + vec2(14., -9.), symbol, color);
    let y = if text.mesh_bounds.is_positive() {
        text.mesh_bounds.center().y
    } else {
        text.size().y / 2.
    };
    p.galley(
        (center + vec2(45., -y)).round_to_pixels(p.pixels_per_point()),
        text,
        color,
    );
    resp.on_hover_cursor(CursorIcon::PointingHand).clicked()
}
