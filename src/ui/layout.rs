use eframe::egui::{Pos2, Rect, Vec2};

use crate::config::preset::{AspectRatioMode, LayoutKind};

pub const MIN_SPLIT_RATIO: f32 = 0.15;
pub const MAX_SPLIT_RATIO: f32 = 0.85;

/// Effective horizontal (`x`) and vertical (`y`) split fractions for a layout.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SplitRatios {
    /// Left column fraction (`MIN_SPLIT_RATIO..=MAX_SPLIT_RATIO`).
    pub x: f32,
    /// Top row fraction (`MIN_SPLIT_RATIO..=MAX_SPLIT_RATIO`).
    pub y: f32,
}

impl SplitRatios {
    /// Resolves effective split ratios for a layout, falling back to sensible defaults.
    pub fn for_layout(layout: LayoutKind, split_x: Option<f32>, split_y: Option<f32>) -> Self {
        let default_x = match layout {
            LayoutKind::ThreeFeatured => 2.0 / 3.0,
            _ => 0.5,
        };
        let default_y = 0.5;

        Self {
            x: clamp_split_ratio(split_x.unwrap_or(default_x)),
            y: clamp_split_ratio(split_y.unwrap_or(default_y)),
        }
    }
}

/// Clamps and rounds a split ratio to 3 decimal places for clean TOML persistence.
pub fn clamp_split_ratio(ratio: f32) -> f32 {
    let clamped = if ratio.is_finite() {
        ratio.clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO)
    } else {
        0.5
    };
    (clamped * 1000.0).round() / 1000.0
}

/// Orientation of a draggable divider between camera slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DividerAxis {
    /// Vertical line dividing left and right columns (dragged horizontally).
    Vertical,
    /// Horizontal line dividing top and bottom rows (dragged vertically).
    Horizontal,
}

/// Interactive divider metadata emitted alongside slot rectangles.
#[derive(Debug, Clone, Copy)]
pub struct LayoutDivider {
    pub axis: DividerAxis,
    /// Visual gap rectangle occupied by the divider.
    pub rect: Rect,
    /// Start coordinate along the drag axis (`left` for Vertical, `top` for Horizontal).
    pub span_min: f32,
    /// Usable span size along the drag axis (container extent minus gap).
    pub span_size: f32,
}

/// Full geometry result for a camera grid layout.
#[derive(Debug, Clone)]
pub struct ComputedLayout {
    pub slots: Vec<Rect>,
    pub dividers: Vec<LayoutDivider>,
}

/// Computes responsive camera slot rectangles and draggable dividers inside `container`.
pub fn compute_layout(
    container: Rect,
    layout: LayoutKind,
    gap: f32,
    splits: SplitRatios,
) -> ComputedLayout {
    let min = container.min;
    let w = container.width().max(0.0);
    let h = container.height().max(0.0);
    let usable_w = (w - gap).max(0.0);
    let usable_h = (h - gap).max(0.0);

    match layout {
        LayoutKind::Single => ComputedLayout {
            slots: vec![container],
            dividers: Vec::new(),
        },
        LayoutKind::TwoSideBySide => {
            let left_w = usable_w * splits.x;
            let right_w = (usable_w - left_w).max(0.0);
            let div_x = min.x + left_w;

            ComputedLayout {
                slots: vec![
                    Rect::from_min_size(min, Vec2::new(left_w, h)),
                    Rect::from_min_size(Pos2::new(div_x + gap, min.y), Vec2::new(right_w, h)),
                ],
                dividers: vec![LayoutDivider {
                    axis: DividerAxis::Vertical,
                    rect: Rect::from_min_size(Pos2::new(div_x, min.y), Vec2::new(gap, h)),
                    span_min: min.x,
                    span_size: usable_w,
                }],
            }
        }
        LayoutKind::ThreeFeatured => {
            // Left primary camera takes `splits.x` width; right column splits vertically by `splits.y`.
            let left_w = usable_w * splits.x;
            let right_w = (usable_w - left_w).max(0.0);
            let top_h = usable_h * splits.y;
            let bottom_h = (usable_h - top_h).max(0.0);
            let div_x = min.x + left_w;
            let right_x = div_x + gap;
            let div_y = min.y + top_h;

            ComputedLayout {
                slots: vec![
                    Rect::from_min_size(min, Vec2::new(left_w, h)),
                    Rect::from_min_size(Pos2::new(right_x, min.y), Vec2::new(right_w, top_h)),
                    Rect::from_min_size(
                        Pos2::new(right_x, div_y + gap),
                        Vec2::new(right_w, bottom_h),
                    ),
                ],
                dividers: vec![
                    LayoutDivider {
                        axis: DividerAxis::Vertical,
                        rect: Rect::from_min_size(Pos2::new(div_x, min.y), Vec2::new(gap, h)),
                        span_min: min.x,
                        span_size: usable_w,
                    },
                    LayoutDivider {
                        axis: DividerAxis::Horizontal,
                        rect: Rect::from_min_size(Pos2::new(right_x, div_y), Vec2::new(right_w, gap)),
                        span_min: min.y,
                        span_size: usable_h,
                    },
                ],
            }
        }
        LayoutKind::Quad => {
            let left_w = usable_w * splits.x;
            let right_w = (usable_w - left_w).max(0.0);
            let top_h = usable_h * splits.y;
            let bottom_h = (usable_h - top_h).max(0.0);
            let div_x = min.x + left_w;
            let col2_x = div_x + gap;
            let div_y = min.y + top_h;
            let row2_y = div_y + gap;

            ComputedLayout {
                slots: vec![
                    Rect::from_min_size(min, Vec2::new(left_w, top_h)),
                    Rect::from_min_size(Pos2::new(col2_x, min.y), Vec2::new(right_w, top_h)),
                    Rect::from_min_size(Pos2::new(min.x, row2_y), Vec2::new(left_w, bottom_h)),
                    Rect::from_min_size(
                        Pos2::new(col2_x, row2_y),
                        Vec2::new(right_w, bottom_h),
                    ),
                ],
                dividers: vec![
                    LayoutDivider {
                        axis: DividerAxis::Vertical,
                        rect: Rect::from_min_size(Pos2::new(div_x, min.y), Vec2::new(gap, h)),
                        span_min: min.x,
                        span_size: usable_w,
                    },
                    LayoutDivider {
                        axis: DividerAxis::Horizontal,
                        rect: Rect::from_min_size(Pos2::new(min.x, div_y), Vec2::new(w, gap)),
                        span_min: min.y,
                        span_size: usable_h,
                    },
                ],
            }
        }
    }
}

/// Computes responsive bounding rectangles using default split ratios.
#[allow(dead_code)]
pub fn compute_slot_rects(container: Rect, layout: LayoutKind, gap: f32) -> Vec<Rect> {
    let splits = SplitRatios::for_layout(layout, None, None);
    compute_layout(container, layout, gap, splits).slots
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
    fn three_featured_respects_custom_splits_and_emits_two_dividers() {
        let container = Rect::from_min_size(Pos2::ZERO, Vec2::new(1008.0, 608.0));
        let splits = SplitRatios::for_layout(LayoutKind::ThreeFeatured, Some(0.5), Some(0.4));
        let computed = compute_layout(container, LayoutKind::ThreeFeatured, 8.0, splits);

        assert_eq!(computed.slots.len(), 3);
        assert_eq!(computed.dividers.len(), 2);
        assert!((computed.slots[0].width() - 500.0).abs() < 0.01);
        assert!((computed.slots[1].width() - 500.0).abs() < 0.01);
        assert!((computed.slots[1].height() - 240.0).abs() < 0.01);
        assert!((computed.slots[2].height() - 360.0).abs() < 0.01);
        assert_eq!(computed.dividers[0].axis, DividerAxis::Vertical);
        assert_eq!(computed.dividers[1].axis, DividerAxis::Horizontal);
    }

    #[test]
    fn split_ratios_clamp_to_safe_bounds() {
        assert_eq!(clamp_split_ratio(0.01), MIN_SPLIT_RATIO);
        assert_eq!(clamp_split_ratio(0.99), MAX_SPLIT_RATIO);
        assert_eq!(clamp_split_ratio(f32::NAN), 0.5);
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
