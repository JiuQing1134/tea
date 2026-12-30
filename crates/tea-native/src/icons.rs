//! Small vector icons painted directly with the egui painter (no image assets, no
//! font dependencies). Every icon is authored on a 24×24 grid and scaled into the
//! square `rect` passed by the caller.
//!
//! Also paints the borderless hand-written "Tea" brand wordmark (`brand_wordmark`) used
//! by the title bar and the welcome page — the script font's ink box is measured and
//! fitted, so the word never spills past its bounds.

use eframe::egui::{emath::Rect, Color32, CornerRadius, Painter, Pos2, Shape, Stroke, StrokeKind, Vec2};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // complete vector icon catalog; not every glyph is on a live surface
pub enum Icon {
    Search,
    Changes,
    Files,
    /// Git branch glyph — activity rail "Source Control" view.
    GitBranch,
    /// Bookmark/notebook glyph — activity rail "Memory" view.
    Memory,
    Debug,
    Skills,
    Prompts,
    Plugins,
    Settings,
    PanelLeft,
    PanelRight,
    Terminal,
    Plus,
    Refresh,
    Close,
    Minimize,
    Maximize,
    Restore,
    ChevronDown,
    ChevronRight,
    Back,
    Folder,
    File,
    Chat,
    /// Speech bubble with a plus — "New chat" nav row.
    ChatNew,
    /// Three linked nodes — the multi-agent fleet view.
    Agents,
    /// People / team glyph — the shared Team board view.
    Team,
    Items,
    Bell,
    Trash,
    Check,
    Warn,
    Info,
    Send,
    Stop,
    Copy,
    Edit,
    Play,
    Fork,
    Rewind,
    Sparkle,
    Clock,
    Shield,
    Code,
    Menu,
    More,
    Sliders,
}

fn at(rect: Rect, x: f32, y: f32) -> Pos2 {
    rect.min + eframe::egui::vec2(x / 24.0 * rect.width(), y / 24.0 * rect.height())
}

/// Buffers one icon's shapes (same call surface as the subset of `Painter` the icon code
/// uses) so `draw_rotated` can rotate the whole glyph before handing the shapes to the
/// real painter.
struct ShapeSink(Vec<Shape>);

impl ShapeSink {
    fn new() -> Self {
        Self(Vec::new())
    }

    fn add(&mut self, shape: Shape) {
        self.0.push(shape);
    }

    fn circle_filled(&mut self, center: Pos2, radius: f32, fill: Color32) {
        self.0.push(Shape::circle_filled(center, radius, fill));
    }

    fn rect_filled(&mut self, rect: Rect, corner_radius: CornerRadius, fill: Color32) {
        self.0.push(Shape::rect_filled(rect, corner_radius, fill));
    }

    fn rect_stroke(&mut self, rect: Rect, corner_radius: CornerRadius, stroke: Stroke, kind: StrokeKind) {
        self.0.push(Shape::rect_stroke(rect, corner_radius, stroke, kind));
    }
}

fn seg(sink: &mut ShapeSink, rect: Rect, pts: &[(f32, f32)], color: Color32, w: f32, closed: bool) {
    let mut v: Vec<Pos2> = pts.iter().map(|&(x, y)| at(rect, x, y)).collect();
    if closed {
        if let Some(&first) = v.first() {
            v.push(first);
        }
    }
    sink.add(eframe::egui::Shape::line(v, Stroke::new(w, color)));
}

fn circle(sink: &mut ShapeSink, rect: Rect, cx: f32, cy: f32, r: f32, fill: Option<Color32>, stroke: Option<(Color32, f32)>) {
    let c = at(rect, cx, cy);
    let rr = r / 24.0 * rect.width();
    if let Some(f) = fill {
        sink.circle_filled(c, rr, f);
    }
    if let Some((col, w)) = stroke {
        let pts: Vec<Pos2> = (0..=28)
            .map(|i| {
                let a = i as f32 / 28.0 * std::f32::consts::TAU;
                c + eframe::egui::vec2(a.cos() * rr, a.sin() * rr)
            })
            .collect();
        sink.add(eframe::egui::Shape::line(pts, Stroke::new(w, col)));
    }
}

fn boxr(sink: &mut ShapeSink, rect: Rect, x0: f32, y0: f32, x1: f32, y1: f32, fill: Option<Color32>, stroke: Option<(Color32, f32)>, radius: f32) {
    let r = eframe::egui::Rect::from_min_max(at(rect, x0, y0), at(rect, x1, y1));
    let cr = eframe::egui::CornerRadius::same((radius / 24.0 * rect.width()).round().clamp(0.0, 255.0) as u8);
    if let Some(f) = fill {
        sink.rect_filled(r, cr, f);
    }
    if let Some((col, w)) = stroke {
        sink.rect_stroke(r, cr, Stroke::new(w, col), eframe::egui::StrokeKind::Inside);
    }
}

/// Paint `icon` inside `rect` (a square; the icon is centred and scaled to fit).
pub fn draw(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let mut sink = ShapeSink::new();
    emit(&mut sink, rect, icon, color);
    painter.extend(sink.0);
}

/// Paint `icon` inside `rect` rotated `angle_radians` clockwise around the rect's centre.
/// Used for spin feedback on refresh buttons (`Icon::Refresh`).
pub fn draw_rotated(painter: &Painter, rect: Rect, icon: Icon, color: Color32, angle_radians: f32) {
    if !angle_radians.is_finite() || angle_radians.abs() < 1e-4 {
        draw(painter, rect, icon, color);
        return;
    }
    let mut sink = ShapeSink::new();
    emit(&mut sink, rect, icon, color);
    let center = rect.center();
    let (sin, cos) = angle_radians.sin_cos();
    let rotated: Vec<Shape> = sink.0.into_iter().map(|s| rotate_shape(s, center, sin, cos)).collect();
    painter.extend(rotated);
}

/// Rotate `shape` around `c`; rect shapes (box outlines) are converted to convex polygons
/// since axis-aligned rects have no rotation representation.
fn rotate_shape(shape: Shape, c: Pos2, sin: f32, cos: f32) -> Shape {
    let rot = |p: Pos2| -> Pos2 {
        let d = p - c;
        c + Vec2::new(d.x * cos - d.y * sin, d.x * sin + d.y * cos)
    };
    match shape {
        Shape::Path(mut path) => {
            for p in &mut path.points {
                *p = rot(*p);
            }
            Shape::Path(path)
        }
        Shape::Circle(mut circle) => {
            circle.center = rot(circle.center);
            Shape::Circle(circle)
        }
        Shape::LineSegment { points, stroke } => Shape::LineSegment { points: [rot(points[0]), rot(points[1])], stroke },
        Shape::Rect(rect) => {
            let r = rect.rect;
            let pts = vec![rot(r.left_top()), rot(r.right_top()), rot(r.right_bottom()), rot(r.left_bottom())];
            if rect.fill != Color32::TRANSPARENT {
                Shape::convex_polygon(pts, rect.fill, rect.stroke)
            } else {
                let mut outline = pts;
                if let Some(&first) = outline.first() {
                    outline.push(first);
                }
                Shape::line(outline, rect.stroke)
            }
        }
        other => other,
    }
}

fn emit(sink: &mut ShapeSink, rect: Rect, icon: Icon, color: Color32) {
    let side = rect.width().min(rect.height());
    let r = eframe::egui::Rect::from_center_size(rect.center(), eframe::egui::vec2(side, side));
    let w = (side / 12.0).clamp(1.1, 1.9);
    match icon {
        Icon::Search => {
            circle(sink, r, 10.5, 10.5, 6.0, None, Some((color, w)));
            seg(sink, r, &[(15.2, 15.2), (20.0, 20.0)], color, w, false);
        }
        Icon::Changes => {
            seg(sink, r, &[(6.0, 4.5), (6.0, 19.5)], color, w, false);
            seg(sink, r, &[(12.0, 8.0), (19.0, 8.0)], color, w, false);
            seg(sink, r, &[(15.5, 4.5), (15.5, 11.5)], color, w, false);
            seg(sink, r, &[(12.0, 16.0), (19.0, 16.0)], color, w, false);
            circle(sink, r, 6.0, 12.0, 2.0, Some(color), None);
        }
        Icon::Files | Icon::Folder => {
            seg(sink, r, &[(3.5, 7.0), (3.5, 19.0), (20.5, 19.0), (20.5, 10.0), (11.5, 10.0), (9.5, 7.0)], color, w, true);
        }
        Icon::GitBranch => {
            // Three-node branch graph: a trunk (top-left → bottom-left) and a side branch
            // curving up to the top-right node.
            circle(sink, r, 7.0, 5.5, 2.2, None, Some((color, w)));
            circle(sink, r, 7.0, 18.5, 2.2, None, Some((color, w)));
            circle(sink, r, 17.0, 7.5, 2.2, None, Some((color, w)));
            seg(sink, r, &[(7.0, 7.7), (7.0, 16.3)], color, w, false);
            seg(sink, r, &[(7.0, 12.0), (10.5, 12.0), (14.0, 10.5), (17.0, 9.7)], color, w, false);
        }
        Icon::Memory => {
            // Bookmark / notebook: a closed ribbon with a notch and a short text line.
            seg(sink, r, &[(7.0, 4.0), (17.0, 4.0), (17.0, 21.0), (12.0, 17.8), (7.0, 21.0)], color, w, true);
            seg(sink, r, &[(10.0, 8.0), (14.0, 8.0)], color, w, false);
        }
        Icon::Debug => {
            circle(sink, r, 12.0, 13.5, 4.8, None, Some((color, w)));
            seg(sink, r, &[(12.0, 8.5), (12.0, 6.0)], color, w, false);
            seg(sink, r, &[(10.0, 5.0), (12.0, 6.5), (14.0, 5.0)], color, w, false);
            seg(sink, r, &[(7.2, 11.0), (4.0, 9.5)], color, w, false);
            seg(sink, r, &[(16.8, 11.0), (20.0, 9.5)], color, w, false);
            seg(sink, r, &[(7.2, 16.0), (4.5, 17.5)], color, w, false);
            seg(sink, r, &[(16.8, 16.0), (19.5, 17.5)], color, w, false);
            seg(sink, r, &[(12.0, 10.0), (12.0, 18.0)], color, w * 0.8, false);
        }
        Icon::Skills => {
            // Graduation cap ("学士帽"): mortarboard diamond, cap body and a tassel.
            seg(sink, r, &[(12.0, 4.5), (21.0, 8.8), (12.0, 13.1), (3.0, 8.8)], color, w, true);
            seg(sink, r, &[(6.6, 10.8), (6.6, 15.4), (9.2, 17.2), (12.0, 17.9), (14.8, 17.2), (17.4, 15.4), (17.4, 10.8)], color, w, false);
            seg(sink, r, &[(20.6, 9.2), (20.6, 14.6)], color, w, false);
            circle(sink, r, 20.6, 15.9, 1.3, Some(color), None);
        }
        Icon::Sparkle => {
            seg(sink, r, &[(11.0, 3.5), (13.3, 9.7), (19.5, 12.0), (13.3, 14.3), (11.0, 20.5), (8.7, 14.3), (2.5, 12.0), (8.7, 9.7)], color, w, true);
            circle(sink, r, 18.5, 5.5, 1.6, Some(color), None);
        }
        Icon::Prompts | Icon::Chat => {
            seg(sink, r, &[(3.5, 5.0), (20.5, 5.0), (20.5, 16.5), (10.0, 16.5), (5.0, 20.5), (5.5, 16.5), (3.5, 16.5)], color, w, true);
            seg(sink, r, &[(8.0, 9.5), (16.0, 9.5)], color, w, false);
            seg(sink, r, &[(8.0, 13.0), (13.0, 13.0)], color, w, false);
        }
        Icon::ChatNew => {
            seg(sink, r, &[(3.5, 5.0), (20.5, 5.0), (20.5, 16.5), (10.0, 16.5), (5.0, 20.5), (5.5, 16.5), (3.5, 16.5)], color, w, true);
            seg(sink, r, &[(12.0, 7.5), (12.0, 14.0)], color, w, false);
            seg(sink, r, &[(8.75, 10.75), (15.25, 10.75)], color, w, false);
        }
        Icon::Agents => {
            // Three linked nodes: a coordinator on top and two workers below.
            circle(sink, r, 12.0, 6.5, 2.7, None, Some((color, w)));
            circle(sink, r, 5.8, 17.2, 2.7, None, Some((color, w)));
            circle(sink, r, 18.2, 17.2, 2.7, None, Some((color, w)));
            seg(sink, r, &[(10.5, 8.9), (7.1, 14.7)], color, w, false);
            seg(sink, r, &[(13.5, 8.9), (16.9, 14.7)], color, w, false);
            seg(sink, r, &[(8.5, 17.2), (15.5, 17.2)], color, w, false);
        }
        Icon::Team => {
            // Two people: a front figure (head + shoulders) and a second behind on the right.
            circle(sink, r, 8.6, 8.2, 2.8, None, Some((color, w)));
            circle(sink, r, 16.6, 9.4, 2.2, None, Some((color, w)));
            seg(sink, r, &[(3.6, 19.4), (4.4, 15.4), (8.6, 13.4), (12.8, 15.4), (13.6, 19.4)], color, w, false);
            seg(sink, r, &[(15.4, 14.2), (18.6, 15.2), (20.0, 18.2)], color, w, false);
        }
        Icon::Plugins => {
            seg(sink, r, &[(9.0, 3.5), (9.0, 8.0)], color, w, false);
            seg(sink, r, &[(15.0, 3.5), (15.0, 8.0)], color, w, false);
            seg(sink, r, &[(6.5, 8.0), (17.5, 8.0), (17.5, 12.5), (14.5, 16.0), (9.5, 16.0), (6.5, 12.5)], color, w, true);
            seg(sink, r, &[(12.0, 16.0), (12.0, 20.5)], color, w, false);
        }
        Icon::Settings => {
            circle(sink, r, 12.0, 12.0, 3.2, None, Some((color, w)));
            for i in 0..8 {
                let a = i as f32 / 8.0 * std::f32::consts::TAU;
                seg(sink, r, &[(12.0 + a.cos() * 6.0, 12.0 + a.sin() * 6.0), (12.0 + a.cos() * 9.0, 12.0 + a.sin() * 9.0)], color, w, false);
            }
            circle(sink, r, 12.0, 12.0, 6.0, None, Some((color, w)));
        }
        Icon::PanelLeft => {
            boxr(sink, r, 3.5, 4.5, 20.5, 19.5, None, Some((color, w)), 3.0);
            seg(sink, r, &[(9.5, 4.5), (9.5, 19.5)], color, w, false);
        }
        Icon::PanelRight => {
            boxr(sink, r, 3.5, 4.5, 20.5, 19.5, None, Some((color, w)), 3.0);
            seg(sink, r, &[(14.5, 4.5), (14.5, 19.5)], color, w, false);
        }
        Icon::Terminal => {
            boxr(sink, r, 3.5, 5.0, 20.5, 19.0, None, Some((color, w)), 3.0);
            seg(sink, r, &[(7.0, 10.0), (10.0, 12.5), (7.0, 15.0)], color, w, false);
            seg(sink, r, &[(12.5, 15.0), (17.0, 15.0)], color, w, false);
        }
        Icon::Plus => {
            seg(sink, r, &[(12.0, 5.0), (12.0, 19.0)], color, w, false);
            seg(sink, r, &[(5.0, 12.0), (19.0, 12.0)], color, w, false);
        }
        Icon::Refresh => {
            // Counterclockwise single-arrow refresh: an arc around (12,12) radius 7.4
            // from -135° (top-left) sweeping 300° counterclockwise (decreasing angle) to
            // -75° (top-right), ending in a filled triangular arrowhead pointing left.
            let mut pts: Vec<(f32, f32)> = Vec::with_capacity(26);
            let start = -135.0_f32.to_radians();
            let sweep = 300.0_f32.to_radians();
            for i in 0..=24 {
                let a = start - (i as f32 / 24.0) * sweep;
                pts.push((12.0 + a.cos() * 7.4, 12.0 + a.sin() * 7.4));
            }
            seg(sink, r, &pts, color, w, false);
            let head = vec![at(r, 9.66, 3.71), at(r, 13.81, 2.13), at(r, 12.47, 7.15)];
            sink.add(eframe::egui::Shape::convex_polygon(head, color, Stroke::NONE));
        }
        Icon::Close => {
            seg(sink, r, &[(6.0, 6.0), (18.0, 18.0)], color, w, false);
            seg(sink, r, &[(18.0, 6.0), (6.0, 18.0)], color, w, false);
        }
        Icon::Minimize => {
            seg(sink, r, &[(6.0, 12.0), (18.0, 12.0)], color, w, false);
        }
        Icon::Maximize => {
            boxr(sink, r, 6.0, 6.0, 18.0, 18.0, None, Some((color, w)), 1.5);
        }
        Icon::Restore => {
            boxr(sink, r, 5.0, 8.0, 15.5, 18.5, None, Some((color, w)), 1.5);
            seg(sink, r, &[(8.5, 8.0), (8.5, 5.5), (19.0, 5.5), (19.0, 15.5), (16.0, 15.5)], color, w, false);
        }
        Icon::ChevronDown => {
            seg(sink, r, &[(6.5, 9.5), (12.0, 15.0), (17.5, 9.5)], color, w, false);
        }
        Icon::ChevronRight => {
            seg(sink, r, &[(9.5, 6.5), (15.0, 12.0), (9.5, 17.5)], color, w, false);
        }
        Icon::Back => {
            seg(sink, r, &[(14.5, 6.0), (8.5, 12.0), (14.5, 18.0)], color, w, false);
        }
        Icon::File => {
            seg(sink, r, &[(6.5, 3.5), (14.0, 3.5), (18.0, 7.5), (18.0, 20.5), (6.5, 20.5)], color, w, true);
            seg(sink, r, &[(14.0, 3.5), (14.0, 7.5), (18.0, 7.5)], color, w, false);
        }
        Icon::Items => {
            seg(sink, r, &[(12.0, 3.5), (20.0, 8.0), (12.0, 12.5), (4.0, 8.0)], color, w, true);
            seg(sink, r, &[(4.0, 12.5), (12.0, 17.0), (20.0, 12.5)], color, w, false);
            seg(sink, r, &[(4.0, 16.5), (12.0, 21.0), (20.0, 16.5)], color, w, false);
        }
        Icon::Bell => {
            seg(
                sink,
                r,
                &[(6.0, 16.5), (6.0, 11.0), (7.5, 7.5), (12.0, 5.5), (16.5, 7.5), (18.0, 11.0), (18.0, 16.5), (19.5, 18.5), (4.5, 18.5)],
                color,
                w,
                true,
            );
            seg(sink, r, &[(10.0, 21.0), (14.0, 21.0)], color, w, false);
        }
        Icon::Trash => {
            seg(sink, r, &[(4.5, 7.0), (19.5, 7.0)], color, w, false);
            seg(sink, r, &[(9.5, 7.0), (9.5, 4.8), (14.5, 4.8), (14.5, 7.0)], color, w, false);
            seg(sink, r, &[(7.0, 7.0), (7.8, 19.5), (16.2, 19.5), (17.0, 7.0)], color, w, false);
            seg(sink, r, &[(10.3, 10.5), (10.3, 16.0)], color, w, false);
            seg(sink, r, &[(13.7, 10.5), (13.7, 16.0)], color, w, false);
        }
        Icon::Check => {
            seg(sink, r, &[(5.0, 12.5), (9.5, 17.0), (19.0, 7.0)], color, w, false);
        }
        Icon::Warn => {
            seg(sink, r, &[(12.0, 3.5), (2.5, 20.5), (21.5, 20.5)], color, w, true);
            seg(sink, r, &[(12.0, 9.5), (12.0, 14.5)], color, w, false);
            circle(sink, r, 12.0, 17.2, 0.7, Some(color), None);
        }
        Icon::Info => {
            circle(sink, r, 12.0, 12.0, 8.5, None, Some((color, w)));
            seg(sink, r, &[(12.0, 11.0), (12.0, 16.0)], color, w, false);
            circle(sink, r, 12.0, 7.8, 0.7, Some(color), None);
        }
        Icon::Send => {
            seg(sink, r, &[(12.0, 19.0), (12.0, 5.0)], color, w, false);
            seg(sink, r, &[(6.0, 11.0), (12.0, 5.0), (18.0, 11.0)], color, w, false);
        }
        Icon::Stop => {
            boxr(sink, r, 5.5, 5.5, 18.5, 18.5, Some(color), None, 2.5);
        }
        Icon::Copy => {
            boxr(sink, r, 8.5, 8.5, 19.5, 19.5, None, Some((color, w)), 2.0);
            seg(sink, r, &[(5.5, 15.5), (4.5, 15.5), (4.5, 4.5), (15.5, 4.5), (15.5, 5.5)], color, w, false);
        }
        Icon::Edit => {
            seg(sink, r, &[(4.0, 20.0), (5.0, 15.5), (16.5, 4.0), (20.0, 7.5), (8.5, 19.0)], color, w, true);
            seg(sink, r, &[(14.5, 6.0), (18.0, 9.5)], color, w, false);
        }
        Icon::Play => {
            seg(sink, r, &[(8.0, 5.5), (18.0, 12.0), (8.0, 18.5)], color, w, true);
        }
        Icon::Fork => {
            circle(sink, r, 6.5, 5.5, 2.2, None, Some((color, w)));
            circle(sink, r, 6.5, 18.5, 2.2, None, Some((color, w)));
            circle(sink, r, 17.5, 8.5, 2.2, None, Some((color, w)));
            seg(sink, r, &[(6.5, 7.7), (6.5, 16.3)], color, w, false);
            seg(sink, r, &[(6.5, 12.0), (10.5, 12.0), (14.5, 10.0), (15.3, 9.2)], color, w, false);
        }
        Icon::Rewind => {
            let pts: Vec<(f32, f32)> = (0..=24)
                .map(|i| {
                    let a = -2.6 + i as f32 / 24.0 * 5.2;
                    (12.0 + a.cos() * 7.5, 12.0 + a.sin() * 7.5)
                })
                .collect();
            seg(sink, r, &pts, color, w, false);
            seg(sink, r, &[(9.5, 3.8), (9.5, 8.0), (5.3, 8.0)], color, w, false);
        }
        Icon::Clock => {
            circle(sink, r, 12.0, 12.0, 8.5, None, Some((color, w)));
            seg(sink, r, &[(12.0, 7.5), (12.0, 12.0), (15.0, 13.8)], color, w, false);
        }
        Icon::Shield => {
            seg(sink, r, &[(12.0, 3.0), (20.0, 6.0), (20.0, 12.0), (17.0, 17.0), (12.0, 21.0), (7.0, 17.0), (4.0, 12.0), (4.0, 6.0)], color, w, true);
            seg(sink, r, &[(8.8, 12.2), (11.1, 14.5), (15.3, 10.1)], color, w, false);
        }
        Icon::Code => {
            seg(sink, r, &[(8.5, 8.0), (4.5, 12.0), (8.5, 16.0)], color, w, false);
            seg(sink, r, &[(15.5, 8.0), (19.5, 12.0), (15.5, 16.0)], color, w, false);
            seg(sink, r, &[(13.5, 6.0), (10.5, 18.0)], color, w, false);
        }
        Icon::Menu => {
            seg(sink, r, &[(4.5, 7.0), (19.5, 7.0)], color, w, false);
            seg(sink, r, &[(4.5, 12.0), (19.5, 12.0)], color, w, false);
            seg(sink, r, &[(4.5, 17.0), (19.5, 17.0)], color, w, false);
        }
        Icon::More => {
            circle(sink, r, 6.0, 12.0, 1.3, Some(color), None);
            circle(sink, r, 12.0, 12.0, 1.3, Some(color), None);
            circle(sink, r, 18.0, 12.0, 1.3, Some(color), None);
        }
        Icon::Sliders => {
            seg(sink, r, &[(4.0, 7.0), (11.0, 7.0)], color, w, false);
            seg(sink, r, &[(16.0, 7.0), (20.0, 7.0)], color, w, false);
            circle(sink, r, 13.5, 7.0, 2.2, None, Some((color, w)));
            seg(sink, r, &[(4.0, 17.0), (6.0, 17.0)], color, w, false);
            seg(sink, r, &[(11.0, 17.0), (20.0, 17.0)], color, w, false);
            circle(sink, r, 8.5, 17.0, 2.2, None, Some((color, w)));
        }
    }
}

/// Borderless hand-written "Tea" brand wordmark: size of its painted **ink box** when the
/// ink is `height` points tall (measured from the live script font layout, so platforms
/// that fall back to a different font adapt automatically).
pub fn brand_wordmark_size(painter: &Painter, height: f32) -> Vec2 {
    let probe = brand_galley(painter, 100.0, Color32::PLACEHOLDER);
    let ink = probe.mesh_bounds;
    if !height.is_finite() || height <= 0.0 || ink.height() <= 0.0 {
        return Vec2::ZERO;
    }
    ink.size() * (height / ink.height())
}

/// Paint the borderless hand-written "Tea" brand wordmark — no background tile, no border
/// ring — with its ink box centred on `center`, `height` points tall, in the theme's brand
/// ink colour (`pal.brand_ink`). Placement uses the glyph **ink box** (`mesh_bounds`, which
/// includes the script's overhangs), not the advance box, so the word stays centred and
/// never crosses the edge of its reserved rect. Returns the painted ink rect.
pub fn brand_wordmark(painter: &Painter, center: Pos2, height: f32, pal: &crate::theme::Palette) -> Rect {
    let probe = brand_galley(painter, 100.0, pal.brand_ink);
    let ink = probe.mesh_bounds;
    if !height.is_finite() || height <= 0.0 || ink.height() <= 0.0 {
        return Rect::from_center_size(center, Vec2::ZERO);
    }
    let em = 100.0 * height / ink.height();
    let galley = brand_galley(painter, em, pal.brand_ink);
    let laid_out = galley.mesh_bounds;
    // `Painter::galley` positions the galley's layout origin; shift it so the ink box is
    // centred on `center`.
    let origin = center - laid_out.center().to_vec2();
    let rect = laid_out.translate(origin.to_vec2());
    painter.galley(origin, galley, pal.brand_ink);
    rect
}

/// Lay out the "Tea" wordmark at `em` px (egui font size = em) in the script `brand` font.
fn brand_galley(painter: &Painter, em: f32, color: Color32) -> std::sync::Arc<eframe::egui::Galley> {
    painter.layout_no_wrap("Tea".to_owned(), eframe::egui::FontId::new(em, crate::fonts::brand_family()), color)
}
