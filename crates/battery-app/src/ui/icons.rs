//! Чистые векторные иконки Direct2D (единый 16/20px геометрический стандарт со скруглениями).

use crate::ui::d2d::{D2DContext, Surface};
use battery_core::DeviceKind;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_BEZIER_SEGMENT, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW,
    D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::ID2D1GeometrySink;
use windows_numerics::Vector2;

fn pt(x: f32, y: f32, ox: f32, oy: f32, scale: f32) -> Vector2 {
    Vector2 {
        X: ox + x * scale,
        Y: oy + y * scale,
    }
}

fn draw_path<F>(
    ctx: &D2DContext,
    surface: &Surface,
    color: D2D1_COLOR_F,
    stroke_px: f32,
    fill: bool,
    build: F,
) where
    F: FnOnce(&ID2D1GeometrySink),
{
    let Ok(path) = ctx.create_path() else { return };
    let Ok(sink) = (unsafe { path.Open() }) else { return };
    build(&sink);
    if unsafe { sink.Close() }.is_err() {
        return;
    }
    surface.draw_geometry_path(&path, color, stroke_px, fill);
}

/// Рисует векторную иконку устройства в квадрате `rect` (единый минималистичный контур 16×16 -> `rect`).
pub fn draw_device_icon(
    ctx: &D2DContext,
    surface: &Surface,
    kind: DeviceKind,
    rect: D2D_RECT_F,
    color: D2D1_COLOR_F,
) {
    let w = rect.right - rect.left;
    let h = rect.bottom - rect.top;
    let side = w.min(h);
    let ox = rect.left + (w - side) * 0.5;
    let oy = rect.top + (h - side) * 0.5;
    let s = side / 16.0;
    let stroke = (1.4 * s).max(1.1);

    match kind {
        DeviceKind::Earbuds => draw_earbuds(ctx, surface, ox, oy, s, stroke, color),
        DeviceKind::Headset => draw_headset(ctx, surface, ox, oy, s, stroke, color),
        DeviceKind::Mouse => draw_mouse(surface, ox, oy, s, stroke, color),
        DeviceKind::Keyboard => draw_keyboard(surface, ox, oy, s, stroke, color),
        DeviceKind::Gamepad => draw_gamepad(surface, ox, oy, s, stroke, color),
        DeviceKind::Other => draw_generic_wave(surface, ox, oy, s, stroke, color),
    }
}

fn draw_earbuds(
    ctx: &D2DContext,
    surface: &Surface,
    ox: f32,
    oy: f32,
    s: f32,
    stroke: f32,
    color: D2D1_COLOR_F,
) {
    // Два симметричных вкладыша с выраженными головками и ножками
    for mirror in [false, true] {
        let map_x = |x: f32| if mirror { 16.0 - x } else { x };
        draw_path(ctx, surface, color, stroke, false, |sink| unsafe {
            sink.BeginFigure(pt(map_x(4.6), 2.5, ox, oy, s), D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: pt(map_x(2.2), 2.5, ox, oy, s),
                point2: pt(map_x(1.3), 4.0, ox, oy, s),
                point3: pt(map_x(1.5), 6.1, ox, oy, s),
            });
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: pt(map_x(1.6), 7.4, ox, oy, s),
                point2: pt(map_x(2.4), 8.1, ox, oy, s),
                point3: pt(map_x(3.0), 8.4, ox, oy, s),
            });
            sink.AddLine(pt(map_x(2.6), 13.0, ox, oy, s));
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: pt(map_x(2.5), 14.0, ox, oy, s),
                point2: pt(map_x(4.4), 14.1, ox, oy, s),
                point3: pt(map_x(4.5), 13.1, ox, oy, s),
            });
            sink.AddLine(pt(map_x(5.0), 8.2, ox, oy, s));
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: pt(map_x(6.3), 8.0, ox, oy, s),
                point2: pt(map_x(6.9), 6.5, ox, oy, s),
                point3: pt(map_x(6.8), 4.8, ox, oy, s),
            });
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: pt(map_x(6.7), 3.3, ox, oy, s),
                point2: pt(map_x(5.7), 2.5, ox, oy, s),
                point3: pt(map_x(4.6), 2.5, ox, oy, s),
            });
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        });
    }
}

fn draw_headset(
    ctx: &D2DContext,
    surface: &Surface,
    ox: f32,
    oy: f32,
    s: f32,
    stroke: f32,
    color: D2D1_COLOR_F,
) {
    // Оголовье
    draw_path(ctx, surface, color, stroke, false, |sink| unsafe {
        sink.BeginFigure(pt(2.6, 9.2, ox, oy, s), D2D1_FIGURE_BEGIN_HOLLOW);
        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
            point1: pt(2.6, 4.2, ox, oy, s),
            point2: pt(5.0, 2.2, ox, oy, s),
            point3: pt(8.0, 2.2, ox, oy, s),
        });
        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
            point1: pt(11.0, 2.2, ox, oy, s),
            point2: pt(13.4, 4.2, ox, oy, s),
            point3: pt(13.4, 9.2, ox, oy, s),
        });
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
    });
    // Левая и правая чашки
    for (l, r) in [(2.0, 4.7), (11.3, 14.0)] {
        let rr = D2D_RECT_F {
            left: ox + l * s,
            top: oy + 8.3 * s,
            right: ox + r * s,
            bottom: oy + 13.5 * s,
        };
        surface.stroke_rounded_rect(rr, 1.3 * s, color, stroke);
    }
}

fn draw_mouse(
    surface: &Surface,
    ox: f32,
    oy: f32,
    s: f32,
    stroke: f32,
    color: D2D1_COLOR_F,
) {
    let body = D2D_RECT_F {
        left: ox + 3.6 * s,
        top: oy + 1.8 * s,
        right: ox + 12.4 * s,
        bottom: oy + 14.2 * s,
    };
    surface.stroke_rounded_rect(body, 4.4 * s, color, stroke);
    // Колесо прокрутки
    surface.draw_line(
        pt(8.0, 4.2, ox, oy, s),
        pt(8.0, 6.8, ox, oy, s),
        color,
        stroke * 1.15,
    );
}

fn draw_keyboard(
    surface: &Surface,
    ox: f32,
    oy: f32,
    s: f32,
    stroke: f32,
    color: D2D1_COLOR_F,
) {
    let body = D2D_RECT_F {
        left: ox + 1.4 * s,
        top: oy + 4.0 * s,
        right: ox + 14.6 * s,
        bottom: oy + 12.2 * s,
    };
    surface.stroke_rounded_rect(body, 2.0 * s, color, stroke);
    // Пробел и клавиши-точки
    for x in [3.5, 6.0, 8.5, 11.0] {
        surface.fill_rounded_rect(
            D2D_RECT_F {
                left: ox + x * s,
                top: oy + 6.3 * s,
                right: ox + (x + 1.4) * s,
                bottom: oy + 7.5 * s,
            },
            0.4 * s,
            color,
        );
    }
    surface.fill_rounded_rect(
        D2D_RECT_F {
            left: ox + 4.5 * s,
            top: oy + 9.2 * s,
            right: ox + 11.5 * s,
            bottom: oy + 10.3 * s,
        },
        0.5 * s,
        color,
    );
}

fn draw_gamepad(
    surface: &Surface,
    ox: f32,
    oy: f32,
    s: f32,
    stroke: f32,
    color: D2D1_COLOR_F,
) {
    let body = D2D_RECT_F {
        left: ox + 1.6 * s,
        top: oy + 4.2 * s,
        right: ox + 14.4 * s,
        bottom: oy + 11.8 * s,
    };
    surface.stroke_rounded_rect(body, 3.6 * s, color, stroke);
    surface.draw_line(pt(4.6, 6.5, ox, oy, s), pt(4.6, 9.5, ox, oy, s), color, stroke * 0.9);
    surface.draw_line(pt(3.1, 8.0, ox, oy, s), pt(6.1, 8.0, ox, oy, s), color, stroke * 0.9);
    for (cx, cy) in [(10.8, 7.0), (12.2, 8.6)] {
        surface.fill_ellipse(pt(cx, cy, ox, oy, s), 0.75 * s, 0.75 * s, color);
    }
}

fn draw_generic_wave(
    surface: &Surface,
    ox: f32,
    oy: f32,
    s: f32,
    stroke: f32,
    color: D2D1_COLOR_F,
) {
    let body = D2D_RECT_F {
        left: ox + 2.5 * s,
        top: oy + 4.0 * s,
        right: ox + 12.8 * s,
        bottom: oy + 12.0 * s,
    };
    surface.stroke_rounded_rect(body, 2.0 * s, color, stroke);
    surface.draw_line(pt(13.8, 6.5, ox, oy, s), pt(13.8, 9.5, ox, oy, s), color, stroke);
}

/// Рисует молнию зарядки в `rect`.
pub fn draw_bolt(ctx: &D2DContext, surface: &Surface, rect: D2D_RECT_F, color: D2D1_COLOR_F) {
    let w = rect.right - rect.left;
    let h = rect.bottom - rect.top;
    let side = w.min(h);
    let ox = rect.left + (w - side) * 0.5;
    let oy = rect.top + (h - side) * 0.5;
    let s = side / 12.0;

    draw_path(ctx, surface, color, 1.0, true, |sink| unsafe {
        sink.BeginFigure(pt(6.8, 0.8, ox, oy, s), D2D1_FIGURE_BEGIN_FILLED);
        sink.AddLine(pt(2.4, 6.6, ox, oy, s));
        sink.AddLine(pt(5.7, 6.6, ox, oy, s));
        sink.AddLine(pt(4.7, 11.2, ox, oy, s));
        sink.AddLine(pt(9.6, 5.2, ox, oy, s));
        sink.AddLine(pt(6.2, 5.2, ox, oy, s));
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
    });
}

/// Иконка глаза (показать/скрыть устройство на панели задач).
pub fn draw_eye(
    ctx: &D2DContext,
    surface: &Surface,
    rect: D2D_RECT_F,
    hidden: bool,
    color: D2D1_COLOR_F,
) {
    let w = rect.right - rect.left;
    let h = rect.bottom - rect.top;
    let side = w.min(h);
    let ox = rect.left + (w - side) * 0.5;
    let oy = rect.top + (h - side) * 0.5;
    let s = side / 16.0;
    let stroke = (1.35 * s).max(1.0);

    draw_path(ctx, surface, color, stroke, false, |sink| unsafe {
        sink.BeginFigure(pt(1.5, 8.0, ox, oy, s), D2D1_FIGURE_BEGIN_HOLLOW);
        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
            point1: pt(4.0, 3.6, ox, oy, s),
            point2: pt(12.0, 3.6, ox, oy, s),
            point3: pt(14.5, 8.0, ox, oy, s),
        });
        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
            point1: pt(12.0, 12.4, ox, oy, s),
            point2: pt(4.0, 12.4, ox, oy, s),
            point3: pt(1.5, 8.0, ox, oy, s),
        });
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
    });

    if !hidden {
        surface.fill_ellipse(pt(8.0, 8.0, ox, oy, s), 1.9 * s, 1.9 * s, color);
    } else {
        surface.draw_line(pt(2.6, 13.4, ox, oy, s), pt(13.4, 2.6, ox, oy, s), color, stroke);
    }
}

/// Иконка обновления (дуга со стрелкой).
pub fn draw_refresh(ctx: &D2DContext, surface: &Surface, rect: D2D_RECT_F, color: D2D1_COLOR_F) {
    let w = rect.right - rect.left;
    let h = rect.bottom - rect.top;
    let side = w.min(h);
    let ox = rect.left + (w - side) * 0.5;
    let oy = rect.top + (h - side) * 0.5;
    let s = side / 16.0;
    let stroke = (1.45 * s).max(1.1);

    draw_path(ctx, surface, color, stroke, false, |sink| unsafe {
        sink.BeginFigure(pt(13.2, 6.2, ox, oy, s), D2D1_FIGURE_BEGIN_HOLLOW);
        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
            point1: pt(11.8, 2.8, ox, oy, s),
            point2: pt(6.5, 2.1, ox, oy, s),
            point3: pt(3.8, 4.9, ox, oy, s),
        });
        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
            point1: pt(1.5, 7.6, ox, oy, s),
            point2: pt(2.5, 12.6, ox, oy, s),
            point3: pt(7.2, 13.5, ox, oy, s),
        });
        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
            point1: pt(10.6, 14.1, ox, oy, s),
            point2: pt(13.0, 11.9, ox, oy, s),
            point3: pt(13.5, 9.6, ox, oy, s),
        });
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
    });
    surface.draw_line(pt(10.3, 6.4, ox, oy, s), pt(13.4, 6.5, ox, oy, s), color, stroke);
    surface.draw_line(pt(13.3, 3.3, ox, oy, s), pt(13.4, 6.5, ox, oy, s), color, stroke);
}
