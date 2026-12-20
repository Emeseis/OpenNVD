use eframe::egui::{Pos2, Rect, Vec2};

use crate::config::preset::{AspectRatioMode, LayoutKind};

/// Computes responsive bounding rectangles for each camera slot inside `container`.
pub fn compute_slot_rects(container: Rect, layout: LayoutKind, gap: f32) -> Vec<Rect> {
    let min = container.min;
    let w = container.width().max(0.0);
    let h = container.height().max(0.0);

    match layout {
        LayoutKind::Single => vec![container],
        LayoutKind::TwoSideBySide => {
            let cell_w = ((w - gap) / 2.0).max(0.0);
            vec![
                Rect::from_min_size(min, Vec2::new(cell_w, h)),
                Rect::from_min_size(Pos2::new(min.x + cell_w + gap, min.y), Vec2::new(cell_w, h)),
            ]
        }
        LayoutKind::ThreeFeatured => {
            // Left primary camera takes 2/3 width; right column splits vertically into 2 cameras.
            let left_w = ((w - gap) * (2.0 / 3.0)).max(0.0);
            let right_w = (w - gap - left_w).max(0.0);
            let right_h = ((h - gap) / 2.0).max(0.0);
            let right_x = min.x + left_w + gap;

            vec![
                Rect::from_min_size(min, Vec2::new(left_w, h)),
                Rect::from_min_size(Pos2::new(right_x, min.y), Vec2::new(right_w, right_h)),
                Rect::from_min_size(
                    Pos2::new(right_x, min.y + right_h + gap),
                    Vec2::new(right_w, right_h),
                ),
            ]
        }
        LayoutKind::Quad => {
            let cell_w = ((w - gap) / 2.0).max(0.0);
            let cell_h = ((h - gap) / 2.0).max(0.0);
            let col2_x = min.x + cell_w + gap;
            let row2_y = min.y + cell_h + gap;

            vec![
                Rect::from_min_size(min, Vec2::new(cell_w, cell_h)),
                Rect::from_min_size(Pos2::new(col2_x, min.y), Vec2::new(cell_w, cell_h)),
                Rect::from_min_size(Pos2::new(min.x, row2_y), Vec2::new(cell_w, cell_h)),
                Rect::from_min_size(Pos2::new(col2_x, row2_y), Vec2::new(cell_w, cell_h)),
            ]
        }
    }
}

/// Fits a video frame inside `slot` according to the preset's [`AspectRatioMode`].
///
/// `source_aspect` is used only when `mode == AspectRatioMode::Original` (width / height).
pub fn fit_aspect_ratio(slot: Rect, mode: AspectRatioMode, source_aspect: Option<f32>) -> Rect {
    let target_ratio = match mode {
        AspectRatioMode::Fill => return slot,
        AspectRatioMode::Original => match source_aspect {
            Some(r) if r > 0.0 => r,
            _ => return slot,
        },
        other => match other.fixed_ratio() {
            Some(r) => r,
            None => return slot,
        },
    };

    let slot_w = slot.width().max(1.0);
    let slot_h = slot.height().max(1.0);
    let slot_ratio = slot_w / slot_h;

    let (fitted_w, fitted_h) = if slot_ratio > target_ratio {
        // Slot is wider than target ratio: pillarbox left/right.
        (slot_h * target_ratio, slot_h)
    } else {
        // Slot is taller than target ratio: letterbox top/bottom.
        (slot_w, slot_w / target_ratio)
    };

    Rect::from_center_size(slot.center(), Vec2::new(fitted_w, fitted_h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_counts_match_layout_definitions() {
        let container = Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0));
        for layout in LayoutKind::ALL {
            let rects = compute_slot_rects(container, layout, 8.0);
            assert_eq!(rects.len(), layout.slot_count());
            for rect in rects {
                assert!(rect.width() > 0.0);
                assert!(rect.height() > 0.0);
            }
        }
    }

    #[test]
    fn sixteen_by_nine_fits_inside_square_slot_centered() {
        let slot = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 800.0));
        let fitted = fit_aspect_ratio(slot, AspectRatioMode::SixteenByNine, None);
        assert!((fitted.width() - 800.0).abs() < 0.01);
        assert!((fitted.height() - 450.0).abs() < 0.01);
        assert!((fitted.center().x - 400.0).abs() < 0.01);
        assert!((fitted.center().y - 400.0).abs() < 0.01);
    }

    #[test]
    fn fill_returns_entire_slot() {
        let slot = Rect::from_min_size(Pos2::new(10.0, 20.0), Vec2::new(640.0, 480.0));
        assert_eq!(fit_aspect_ratio(slot, AspectRatioMode::Fill, Some(16.0 / 9.0)), slot);
    }
}
