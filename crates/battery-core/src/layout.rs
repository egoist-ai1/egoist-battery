//! Чистая геометрия позиционирования всплывающих окон, форматирование давности и цветовые тона.

use crate::model::DeviceSnapshot;

/// Прямоугольник в экранных координатах (физические пиксели).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RectI {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl RectI {
    fn width(self) -> i32 {
        (self.right - self.left).max(0)
    }

    fn height(self) -> i32 {
        (self.bottom - self.top).max(0)
    }
}

/// Размеры всплывающего окна.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SizeI {
    pub width: i32,
    pub height: i32,
}

/// Вычисленная позиция и размеры всплывающего окна.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PopupRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Визуальный тон отображения уровня заряда.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatteryTone {
    /// Активная зарядка — фирменный лайм `#B8FF2C`.
    Charging,
    /// Критически низкий заряд — красный `#FF5A4E`.
    Low,
    /// Пониженный заряд — янтарный `#FFB020`.
    Medium,
    /// Нормальный заряд — чистый белый `#F3F5F7`.
    Normal,
    /// Сон / отсутствие данных — приглушённый `#8B94A3`.
    Muted,
}

/// Возвращает цветовой тон устройства с учётом порога низкого заряда.
pub fn tone_for_device(dev: &DeviceSnapshot, low_threshold: u8) -> BatteryTone {
    if dev.battery_cached() { return BatteryTone::Muted; }
    if dev.charging {
        return BatteryTone::Charging;
    }
    match dev.percent {
        Some(p) if p <= low_threshold => BatteryTone::Low,
        Some(p) if p <= 35 => BatteryTone::Medium,
        Some(_) => BatteryTone::Normal,
        None => BatteryTone::Muted,
    }
}

/// Вычисляет левую координату виджета в клиентских координатах `Shell_TrayWnd`:
/// при активном якоре капсулы (`EgoistTrayDock_Anchor`) прижимает правый край к нему,
/// иначе встаёт слева от `TrayNotifyWnd` с зазором `fallback_gap_px`.
pub fn calc_taskbar_left(
    tray_left_client: i32,
    dock_anchor_left_client: Option<i32>,
    widget_w: i32,
    fallback_gap_px: i32,
) -> i32 {
    match dock_anchor_left_client {
        Some(anchor_left) => (anchor_left - widget_w).max(0),
        None => (tray_left_client - widget_w - fallback_gap_px.max(0)).max(0),
    }
}

/// Подбирает сколько устройств показать на панели задач в рамках доступного бюджета ширины `budget_px`
/// (но не больше `max_items`). Если часть устройств не помещается, резервирует место под индикатор `+N`.
/// Возвращает `(shown_count, overflow_count)`.
pub fn fit_visible_device_count(
    item_widths: &[i32],
    item_gap: i32,
    pad_x_total: i32,
    overflow_badge_w: i32,
    max_items: usize,
    budget_px: i32,
) -> (usize, usize) {
    let total = item_widths.len();
    if total == 0 {
        return (0, 0);
    }
    let gap = item_gap.max(0);
    let cap = max_items.max(1).min(total);

    let width_for = |shown: usize, has_overflow: bool| -> i32 {
        let mut w = pad_x_total.max(0);
        for (idx, &iw) in item_widths.iter().take(shown).enumerate() {
            if idx > 0 {
                w += gap;
            }
            w += iw.max(0);
        }
        if has_overflow {
            w += gap + overflow_badge_w.max(0);
        }
        w
    };

    if budget_px <= 0 {
        return (cap, total - cap);
    }

    // Сначала пробуем уместить все до cap; если не лезет — уменьшаем с учётом бейджа `+N`.
    for shown in (1..=cap).rev() {
        let overflow = total - shown;
        if width_for(shown, overflow > 0) <= budget_px {
            return (shown, overflow);
        }
    }

    // Минимум одно устройство показываем всегда, даже на очень узкой панели.
    (1, total - 1)
}

/// Позиционирует всплывающее окно (`tooltip` или `flyout`) над или под якорем (виджетом/точкой трея),
/// жёстко зажимая его внутри `work_area` с отступом `margin` от краёв, чтобы ничего не обрезалось.
pub fn clamp_popup_rect(anchor: RectI, popup: SizeI, work_area: RectI, margin: i32) -> PopupRect {
    let max_w = (work_area.width() - margin * 2).max(1);
    let max_h = (work_area.height() - margin * 2).max(1);
    let width = popup.width.min(max_w);
    let height = popup.height.min(max_h);

    let anchor_center_x = anchor.left + anchor.width() / 2;
    let ideal_x = anchor_center_x - width / 2;
    let min_x = work_area.left + margin;
    let max_x = (work_area.right - margin - width).max(min_x);
    let x = ideal_x.clamp(min_x, max_x);

    // По умолчанию размещаем над панелью задач; если сверху не помещается — под якорем.
    let gap = margin / 2 + 4;
    let above_y = anchor.top - height - gap;
    let below_y = anchor.bottom + gap;
    let min_y = work_area.top + margin;
    let max_y = (work_area.bottom - margin - height).max(min_y);

    let y = if above_y >= min_y {
        above_y
    } else if below_y + height <= work_area.bottom - margin {
        below_y
    } else {
        above_y.clamp(min_y, max_y)
    };

    PopupRect {
        x,
        y,
        width,
        height,
    }
}

/// Человекочитаемая метка давности показания.
pub fn format_age_ru(age_secs: u64, asleep: bool) -> String {
    if asleep {
        return "сон · сохранённое".to_string();
    }
    if age_secs < 20 {
        "сейчас".to_string()
    } else if age_secs < 60 {
        format!("{age_secs} с назад")
    } else {
        let mins = age_secs / 60;
        format!("{mins} мин назад")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_right_edge_without_clipping() {
        let work = RectI {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1392,
        };
        // Виджет прямо у правого края трея — без зажима центр вышел бы за правый край
        let anchor = RectI {
            left: 2420,
            top: 1392,
            right: 2520,
            bottom: 1440,
        };
        let popup = SizeI {
            width: 360,
            height: 220,
        };
        let r = clamp_popup_rect(anchor, popup, work, 12);
        assert_eq!(r.x + r.width, 2560 - 12);
        assert!(r.y + r.height < 1392);
    }

    #[test]
    fn handles_negative_secondary_monitor_coords() {
        let work = RectI {
            left: -1440,
            top: 0,
            right: 0,
            bottom: 2512,
        };
        let anchor = RectI {
            left: -1435,
            top: 2512,
            right: -1300,
            bottom: 2560,
        };
        let r = clamp_popup_rect(
            anchor,
            SizeI {
                width: 320,
                height: 180,
            },
            work,
            12,
        );
        assert_eq!(r.x, -1440 + 12);
    }

    #[test]
    fn taskbar_left_supports_dock_anchor_and_multi_device_growth() {
        // Без якоря — штатно слева от TrayNotifyWnd с зазором 1 px
        assert_eq!(calc_taskbar_left(2200, None, 58, 1), 2141);
        // С якорем капсулы — правый край прижат к anchor_left при 1, 2 и 3 устройствах
        assert_eq!(calc_taskbar_left(2000, Some(2290), 58, 1), 2232);
        assert_eq!(calc_taskbar_left(1940, Some(2290), 116, 1), 2174);
        assert_eq!(calc_taskbar_left(1880, Some(2290), 174, 1), 2116);
        // Узкий экран не уходит в отрицательные координаты
        assert_eq!(calc_taskbar_left(100, Some(40), 120, 1), 0);
    }

    #[test]
    fn fits_multiple_devices_and_emits_overflow_when_tight() {
        // 0 устройств
        assert_eq!(fit_visible_device_count(&[], 11, 16, 22, 6, 400), (0, 0));
        // 4 устройства свободно помещаются в 400 px
        let four = [52, 52, 52, 52];
        assert_eq!(fit_visible_device_count(&four, 11, 16, 22, 6, 400), (4, 0));
        // 6 устройств помещаются в 600 px
        let six = [52; 6];
        assert_eq!(fit_visible_device_count(&six, 11, 16, 22, 6, 600), (6, 0));
        // 8 устройств при лимите 6 показывают 6 и +2
        let eight = [52; 8];
        assert_eq!(fit_visible_device_count(&eight, 11, 16, 22, 6, 800), (6, 2));
        // Жёсткий бюджет 220 px: 3*52 + 2*11 + 16 = 194 (без бейджа), но с +3 нужно 194+11+22=227 > 220 -> 2 устройства +4 (16+52+11+52+11+22=164 <= 220)
        assert_eq!(fit_visible_device_count(&six, 11, 16, 22, 6, 220), (2, 4));
        // Сверхтесный бюджет всё равно показывает хотя бы 1 устройство
        assert_eq!(fit_visible_device_count(&six, 11, 16, 22, 6, 40), (1, 5));
    }
}
