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
    if dev.charging {
        return BatteryTone::Charging;
    }
    match dev.percent {
        Some(p) if p <= low_threshold => BatteryTone::Low,
        Some(p) if p <= 35 => BatteryTone::Medium,
        Some(_) if dev.asleep => BatteryTone::Muted,
        Some(_) => BatteryTone::Normal,
        None => BatteryTone::Muted,
    }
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
}
