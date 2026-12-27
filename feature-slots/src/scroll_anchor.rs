//! Pure subpixel scroll-anchoring math for scaled workspace viewports.
//!
//! Explicitly scoped as the single pure scroll-math helper permitted alongside contract types in
//! `feature-slots` (not a general utilities dumping ground). Core `thread.rs` invokes these
//! helpers ONLY while `DisplayMountHost::active_viewport_is_scaled()` is `true`; when no scaled
//! display adapter is active, core scrolling runs unchanged.

/// Top padding of `.thread-body` (`py-4` = 16 px) above row 0.
pub const THREAD_TOP_PAD: f64 = 16.0;

/// Approximate height of the "earlier messages above" banner when `has_more || loading`.
pub const EARLIER_BANNER_PX: f64 = 24.0;

/// Bottom-edge tolerance (px) for treating a nearly scrolled-past row (e.g.
/// `scrollTop = row1.top - 2`) as above the top of the viewport, while leaving rows deep inside
/// the viewport undisturbed.
pub const ABOVE_TOLERANCE_PX: f64 = 8.0;

/// Compute the scroll-top delta needed to keep the reader's visible row anchored when row `i`
/// (occupying `[row_top_before, row_top_before + old_h]` in `.thread` scroll coordinates *before*
/// updating the row-height table) changes height `old_h -> new_h` while not following the bottom.
///
/// - Above the viewport (`row_top_before < scroll_top && row_top_before + old_h <= scroll_top + ABOVE_TOLERANCE_PX`):
///   shift by full `new_h - old_h`. Because `row_top_before` and `old_h` are measured *before*
///   mutating the height table, the condition is symmetric across repeated wide <-> narrow
///   transitions (zero cumulative ratchet drift) and order-independent across multi-row resizes.
/// - Straddling deep inside or below the viewport: `0.0` (preserves raw `scrollTop` when floating
///   a split pane or reflowing a single tall row mid-viewport).
pub fn resize_scroll_delta(scroll_top: f64, row_top_before: f64, old_h: f64, new_h: f64) -> f64 {
    if !scroll_top.is_finite()
        || !row_top_before.is_finite()
        || !old_h.is_finite()
        || !new_h.is_finite()
    {
        return 0.0;
    }
    let delta = new_h - old_h;
    if delta.abs() < 0.5 || old_h < 1.0 || scroll_top <= 0.0 {
        return 0.0;
    }
    let row_bot_before = row_top_before + old_h;
    if row_top_before < scroll_top && row_bot_before <= scroll_top + ABOVE_TOLERANCE_PX {
        delta
    } else {
        0.0
    }
}

/// Apply `delta` to integer `cur` using subpixel remainder `frac` (`[-0.5, 0.5]`), returning
/// `(next_int_scroll_top, next_frac)`. Zero cumulative drift over arbitrary `.5` round-trips.
pub fn apply_scroll_delta(cur: i32, frac: f64, delta: f64) -> (i32, f64) {
    let safe_frac = if frac.is_finite() { frac } else { 0.0 };
    let safe_delta = if delta.is_finite() { delta } else { 0.0 };
    let exact = (cur as f64) + safe_frac + safe_delta;
    let clamped = exact.max(0.0);
    let target = clamped.round() as i32;
    let next_frac = if clamped <= 0.0 {
        0.0
    } else {
        clamped - (target as f64)
    };
    (target, next_frac)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_wide_narrow_cycles_hold_row_offset_with_zero_drift() {
        let mut heights = [751.5f64, 600.5f64];
        let mut cur = 766i32; // row 1 top = 16 + 751.5 - 766 = +1.5 px
        let mut frac = 0.0f64;

        let apply = |heights: &mut [f64; 2], cur: &mut i32, frac: &mut f64, i: usize, new_h: f64| {
            let old_h = heights[i];
            let prefix: f64 = heights[..i].iter().sum();
            let row_top_before = THREAD_TOP_PAD + prefix;
            heights[i] = new_h;
            let d = resize_scroll_delta(*cur as f64, row_top_before, old_h, new_h);
            if d.abs() >= 0.5 {
                let (next_cur, next_frac) = apply_scroll_delta(*cur, *frac, d);
                *cur = next_cur;
                *frac = next_frac;
            }
        };

        for cycle in 0..10 {
            if cycle % 2 == 0 {
                apply(&mut heights, &mut cur, &mut frac, 0, 1082.0);
                apply(&mut heights, &mut cur, &mut frac, 1, 850.0);
            } else {
                apply(&mut heights, &mut cur, &mut frac, 1, 850.0);
                apply(&mut heights, &mut cur, &mut frac, 0, 1082.0);
            }
            let row1_top_narrow = THREAD_TOP_PAD + heights[0] - (cur as f64);
            assert!(
                (row1_top_narrow - 1.5).abs() <= 1.0,
                "cycle {cycle} narrow row1_top={row1_top_narrow} cur={cur} frac={frac}"
            );

            apply(&mut heights, &mut cur, &mut frac, 0, 751.5);
            apply(&mut heights, &mut cur, &mut frac, 1, 600.5);
            assert_eq!(cur, 766, "cycle {cycle} must return to exact starting scrollTop");
            assert!(frac.abs() < 1e-9, "cycle {cycle} frac={frac}");
        }
    }

    #[test]
    fn strictly_above_below_and_mid_viewport_rows_behave_exactly() {
        assert_eq!(resize_scroll_delta(1200.0, 16.0, 751.0, 1082.0), 331.0);
        assert_eq!(resize_scroll_delta(1200.0, 16.0, 1082.0, 751.0), -331.0);
        assert_eq!(resize_scroll_delta(765.0, 767.0, 600.0, 850.0), 0.0);
        // Deep mid-viewport row preserves raw scrollTop.
        assert_eq!(resize_scroll_delta(799.0, 16.0, 1200.0, 1305.0), 0.0);
        assert_eq!(resize_scroll_delta(799.0, 16.0, 1305.0, 1200.0), 0.0);
        // Nearly scrolled-past row anchors cleanly & symmetrically.
        assert_eq!(resize_scroll_delta(765.0, 16.0, 751.0, 1082.0), 331.0);
        assert_eq!(resize_scroll_delta(1096.0, 16.0, 1082.0, 751.0), -331.0);
        // Non-finite inputs fail safely to 0.0.
        assert_eq!(resize_scroll_delta(f64::NAN, 16.0, 100.0, 200.0), 0.0);
        assert_eq!(resize_scroll_delta(500.0, 16.0, 100.0, f64::INFINITY), 0.0);
    }

    #[test]
    fn fractional_half_pixel_round_trips_have_zero_cumulative_drift() {
        let mut cur = 1097i32;
        let mut frac = 0.0f64;
        for _ in 0..100 {
            (cur, frac) = apply_scroll_delta(cur, frac, -331.5);
            assert_eq!(cur, 766);
            (cur, frac) = apply_scroll_delta(cur, frac, 331.5);
            assert_eq!(cur, 1097);
            assert!(frac.abs() < 1e-9);
        }
    }
}
