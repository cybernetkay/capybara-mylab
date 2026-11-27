use crate::ui::lcd_panel::contour_oeuf;
use eframe::egui::{lerp, pos2, vec2, Color32, Mesh, Painter, Pos2, Rect, Rgba, Shape, Stroke};

pub(super) const SIDE: f32 = 29.0;
pub(super) const TOP: f32 = 70.0;
pub(super) const BOTTOM: f32 = 52.0;

pub(super) fn draw(painter: &Painter, lcd: Rect, scale: f32) {
    let body = Rect::from_min_max(
        lcd.min - vec2(SIDE, TOP) * scale,
        lcd.max + vec2(SIDE, BOTTOM) * scale,
    );
    let center = body.center();
    let silhouette = contour_oeuf(center, body.width(), body.height(), 96);
    painter.add(Shape::convex_polygon(
        silhouette
            .iter()
            .map(|point| *point + vec2(0.0, 4.0))
            .collect(),
        Color32::from_black_alpha(104),
        Stroke::NONE,
    ));
    fill_surface(
        painter,
        &silhouette,
        center,
        Color32::from_rgb(249, 252, 254),
        Color32::from_rgb(176, 190, 200),
    );
    let arc = &silhouette[..=13];
    let tip = arc[13];
    let width = tip.x - center.x;
    let crack: Vec<_> = [-1.0_f32, -0.81, -0.54, -0.27, 0.0, 0.27, 0.54, 0.81, 1.0]
        .into_iter()
        .enumerate()
        .map(|(index, offset)| {
            let jag = if index % 2 == 0 { 0.0 } else { 6.0 };
            pos2(
                center.x + offset * width,
                tip.y + (2.0 * (1.0 - offset.abs()) + jag * 0.6) * scale,
            )
        })
        .collect();
    let cap: Vec<_> = arc
        .iter()
        .rev()
        .map(|point| pos2(2.0 * center.x - point.x, point.y))
        .chain(arc.iter().copied().skip(1))
        .chain(crack[1..crack.len() - 1].iter().copied().rev())
        .collect();
    fill_surface(
        painter,
        &cap,
        pos2(center.x, body.top() + 17.0 * scale),
        Color32::from_rgb(137, 237, 239),
        Color32::from_rgb(67, 173, 187),
    );
    painter.add(Shape::line(
        crack,
        Stroke::new(1.2, Color32::from_rgb(66, 149, 164)),
    ));
    painter.add(Shape::closed_line(
        silhouette,
        Stroke::new(1.0, Color32::from_rgb(153, 172, 185)),
    ));

    let bezel = lcd.expand(5.1 * scale);
    let x = |t| lerp(bezel.x_range(), t);
    let y = |t| lerp(bezel.y_range(), t);
    let bezel_points = vec![
        bezel.left_top(),
        pos2(x(0.22), bezel.top()),
        pos2(x(0.32), bezel.top() - 3.5 * scale),
        pos2(x(0.51), bezel.top()),
        pos2(x(0.72), bezel.top() - 3.0 * scale),
        bezel.right_top(),
        pos2(bezel.right(), y(0.31)),
        pos2(bezel.right() + 4.5 * scale, y(0.53)),
        pos2(bezel.right(), y(0.72)),
        bezel.right_bottom(),
        pos2(x(0.72), bezel.bottom()),
        pos2(x(0.52), bezel.bottom() + 4.0 * scale),
        pos2(x(0.33), bezel.bottom()),
        pos2(x(0.19), bezel.bottom() + 2.5 * scale),
        bezel.left_bottom(),
        pos2(bezel.left(), y(0.73)),
        pos2(bezel.left() - 4.0 * scale, y(0.56)),
        pos2(bezel.left(), y(0.34)),
    ];
    fill_surface(
        painter,
        &bezel_points,
        lcd.center(),
        Color32::from_rgb(197, 234, 244),
        Color32::from_rgb(116, 172, 195),
    );
    painter.add(Shape::closed_line(
        bezel_points,
        Stroke::new(1.2, Color32::from_rgb(119, 158, 176)),
    ));
    painter.rect_filled(lcd.expand(4.0), 5.0, Color32::from_rgb(29, 52, 64));
}

fn fill_surface(painter: &Painter, points: &[Pos2], hub: Pos2, top: Color32, bottom: Color32) {
    let bounds = Rect::from_points(points);
    let mut mesh = Mesh::default();
    for point in std::iter::once(hub).chain(points.iter().copied()) {
        let t = ((point.y - bounds.top()) / bounds.height()).clamp(0.0, 1.0);
        mesh.colored_vertex(point, lerp(Rgba::from(top)..=Rgba::from(bottom), t).into());
    }
    let len = points.len() as u32;
    for index in 0..len {
        mesh.add_triangle(0, index + 1, (index + 1) % len + 1);
    }
    painter.add(Shape::mesh(mesh));
}

pub(super) fn button(painter: &Painter, center: Pos2, radius: f32, hovered: bool, pressed: bool) {
    painter.circle_filled(
        center + vec2(0.0, 1.7),
        radius + 1.9,
        Color32::from_rgb(130, 164, 174),
    );
    painter.circle_filled(center, radius + 0.7, Color32::from_rgb(33, 103, 116));
    let center = center + vec2(0.0, if pressed { 1.7 } else { -0.5 });
    let plastic = if pressed {
        Color32::from_rgb(68, 177, 190)
    } else if hovered {
        Color32::from_rgb(119, 232, 237)
    } else {
        Color32::from_rgb(92, 213, 222)
    };
    painter.circle(
        center,
        radius - 0.6,
        plastic,
        Stroke::new(0.8, Color32::from_rgb(58, 165, 182)),
    );
    painter.add(Shape::ellipse_filled(
        center + vec2(-radius * 0.13, -radius * 0.31),
        vec2(radius * 0.63, radius * 0.33),
        Color32::from_white_alpha(if pressed { 22 } else { 53 }),
    ));
}
