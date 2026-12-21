//! Utilization graphs: the history recorded so far, stretched across the whole width with
//! the newest sample at the right edge, as the .NET app draws them. Once the history is
//! full, every sample keeps a fixed slot.

use std::cell::RefCell;

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::{DT_END_ELLIPSIS, DT_LEFT, DT_RIGHT, DT_SINGLELINE, DT_TOP};

use super::gdi::mix;
use super::paint::{Scratch, Surface};
use super::theme::{Metrics, Theme};
use ftm_core::format;
use ftm_core::perf::Series;

thread_local! {
    static POINTS: RefCell<Vec<(f32, f32)>> = const { RefCell::new(Vec::new()) };
    static SCRATCH: RefCell<Scratch> = const { RefCell::new(Scratch::new()) };
}

/// What the top edge of a graph stands for.
#[derive(Clone, PartialEq, Debug)]
pub struct Top {
    pub percent: f32,
    /// Shown in the corner, where it is not simply 100%.
    pub label: String,
}

impl Top {
    pub const FULL: Top = Top { percent: 100.0, label: String::new() };

    /// Most traffic is a tiny part of what the link could carry, and drawn to that scale it is a
    /// flat line. So the top is the first round figure above the busiest moment on the graph, as in
    /// Task Manager.
    pub fn of_network(series: Option<&Series>, link_bits_per_second: i64) -> Top {
        const LOWEST: i64 = 100_000;
        if link_bits_per_second <= 0 {
            return Top::FULL;
        }
        let busiest = series.map_or(0.0, |series| series.iter().fold(0.0, f32::max)) as f64 / 100.0 * link_bits_per_second as f64;
        let mut steps = (0..).flat_map(|zeros| [1, 2, 5].map(|digit| LOWEST.saturating_mul(10i64.saturating_pow(zeros)).saturating_mul(digit)));
        let top = steps.find(|step| *step as f64 >= busiest).unwrap_or(i64::MAX).min(link_bits_per_second);
        Top { percent: (top as f64 / link_bits_per_second as f64 * 100.0) as f32, label: format::bits_per_second(top).replace(".0 ", " ") }
    }
}

/// Draws one graph into `bounds`, over a background the caller already painted.
/// Compact graphs (sidebar tiles) have no grid and no texts.
#[allow(clippy::too_many_arguments)]
pub fn draw(surface: &mut Surface, bounds: RECT, series: Option<&Series>, top: &Top, line_color: u32, back: u32, compact: bool, caption: &str, theme: &Theme, metrics: &Metrics) {
    if !surface.visible(&bounds) || bounds.right - bounds.left < 4 || bounds.bottom - bounds.top < 4 {
        return;
    }

    surface.frame(&bounds, mix(back, theme.fore, 130));
    let inner = RECT { left: bounds.left + 1, top: bounds.top + 1, right: bounds.right - 1, bottom: bounds.bottom - 1 };
    let (width, height) = (bounds.right - bounds.left, bounds.bottom - bounds.top);

    if !compact {
        let grid = mix(back, theme.fore, 35);
        for index in 1..4 {
            let y = bounds.top + height * index / 4;
            surface.fill(&RECT { left: inner.left, top: y, right: inner.right, bottom: y + 1 }, grid);
        }
        for index in 1..8 {
            let x = bounds.left + width * index / 8;
            surface.fill(&RECT { left: x, top: inner.top, right: x + 1, bottom: inner.bottom }, grid);
        }
    }

    if let Some(series) = series.filter(|series| series.len() >= 2) {
        POINTS.with(|points| {
            SCRATCH.with(|scratch| {
                let (Ok(mut points), Ok(mut scratch)) = (points.try_borrow_mut(), scratch.try_borrow_mut()) else {
                    return;
                };
                points.clear();
                let count = series.len();
                let floor = (bounds.bottom - 1) as f32;
                for (index, value) in series.iter().enumerate() {
                    let y = floor - (value / top.percent).min(1.0) * (height - 1) as f32;
                    points.push((sample_x(&bounds, index, count), y));
                }

                // The fill's top edge sits under the line, so it needs little precision.
                surface.fill_under(&points, &inner, line_color, 48, &mut scratch);
                let half_width = (metrics.px(2) as f32 / 2.0).max(1.0);
                surface.polyline(&points, half_width, &bounds, line_color, &mut scratch);
            });
        });
    }

    if !compact {
        let inset = metrics.px(8);
        // One line high, so only the strip that shows them draws the texts.
        let line = bounds.top + inset;
        let texts = RECT { left: bounds.left + inset, top: line, right: bounds.right - 1, bottom: (line + metrics.line).min(bounds.bottom - 1) };
        surface.draw_text(&texts, caption, metrics.font, theme.fore, DT_LEFT | DT_TOP | DT_SINGLELINE | DT_END_ELLIPSIS);
        surface.draw_text(&RECT { right: bounds.right - inset, ..texts }, &top.label, metrics.font, theme.dim, DT_RIGHT | DT_TOP | DT_SINGLELINE);
    }
}

/// Where sample `index` of `count` sits: the oldest at the left edge, the newest at the right,
/// evenly spaced, so a graph is full width from its first two samples on.
fn sample_x(bounds: &RECT, index: usize, count: usize) -> f32 {
    let span = (bounds.right - bounds.left - 1) as f32;
    bounds.left as f32 + span * index as f32 / count.saturating_sub(1).max(1) as f32
}

/// Columns for a grid of `count` graphs: the divisor of `count` closest to a square layout
/// with at least as many columns as rows, at most eight.
pub fn grid_columns(count: usize) -> usize {
    let max_columns = count.clamp(1, 8);
    let mut best = None;
    for columns in 1..=max_columns {
        if count % columns != 0 {
            continue;
        }
        let rows = count / columns;
        if columns < rows {
            continue;
        }
        let score = columns - rows;
        if best.is_none_or(|(best_score, _)| score < best_score) {
            best = Some((score, columns));
        }
    }
    best.map_or_else(|| max_columns.min((count as f64).sqrt().ceil() as usize).max(1), |(_, columns)| columns)
}

/// Cell `index` of a grid laid out in `bounds`: equal cells, the last column and row take
/// the leftover pixels, and each graph keeps a margin.
pub fn grid_cell(bounds: &RECT, index: usize, count: usize, columns: usize, margin: i32) -> RECT {
    let columns = columns.max(1);
    let rows = count.div_ceil(columns).max(1);
    let (column, row) = (index % columns, index / columns);
    let cell_width = (bounds.right - bounds.left) / columns as i32;
    let cell_height = (bounds.bottom - bounds.top) / rows as i32;
    let left = bounds.left + column as i32 * cell_width;
    let top = bounds.top + row as i32 * cell_height;
    let right = if column == columns - 1 { bounds.right } else { left + cell_width };
    let bottom = if row == rows - 1 { bounds.bottom } else { top + cell_height };
    RECT { left: left + margin, top: top + margin, right: right - margin, bottom: bottom - margin }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_grids_prefer_wide_balanced_layouts() {
        assert_eq!(grid_columns(1), 1);
        assert_eq!(grid_columns(2), 2);
        assert_eq!(grid_columns(4), 2);
        assert_eq!(grid_columns(6), 3);
        assert_eq!(grid_columns(8), 4);
        assert_eq!(grid_columns(12), 4);
        assert_eq!(grid_columns(16), 4);
        assert_eq!(grid_columns(24), 6);
        assert_eq!(grid_columns(32), 8);
        assert_eq!(grid_columns(64), 8);
        // No divisor fits: fall back to a square-ish grid.
        assert_eq!(grid_columns(7), 7);
        assert_eq!(grid_columns(13), 4);
    }

    #[test]
    fn a_short_history_is_stretched_across_the_whole_graph() {
        let bounds = RECT { left: 10, top: 0, right: 111, bottom: 50 };
        // Two samples already span the width, as in the .NET app.
        assert_eq!(sample_x(&bounds, 0, 2), 10.0);
        assert_eq!(sample_x(&bounds, 1, 2), 110.0);
        assert_eq!(sample_x(&bounds, 1, 3), 60.0);
        // A full history keeps the same ends: oldest at the left edge, newest at the right.
        let full = ftm_core::perf::HISTORY_LENGTH;
        assert_eq!(sample_x(&bounds, 0, full), 10.0);
        assert_eq!(sample_x(&bounds, full - 1, full), 110.0);
    }

    #[test]
    fn a_network_graph_grows_with_the_traffic() {
        let top = |link: i64, busiest_bits: &[f64]| {
            let mut series = Series::default();
            busiest_bits.iter().for_each(|bits| series.push(bits / link as f64 * 100.0));
            Top::of_network(Some(&series), link)
        };
        const GBIT: i64 = 1_000_000_000;
        assert_eq!(top(GBIT, &[0.0, 0.0]), Top { percent: 0.01, label: "100 Kbps".into() });
        assert_eq!(top(GBIT, &[90e3, 9.3e6, 2e6]), Top { percent: 1.0, label: "10 Mbps".into() });
        assert_eq!(top(GBIT, &[450e6]).label, "500 Mbps");
        // Never above what the link can carry, which need not be a round figure.
        assert_eq!(top(GBIT, &[999e6]), Top { percent: 100.0, label: "1 Gbps".into() });
        assert_eq!(top(2 * GBIT + GBIT / 2, &[2.2e9]), Top { percent: 100.0, label: "2.5 Gbps".into() });
        assert_eq!(top(54_000, &[1e3]), Top { percent: 100.0, label: "54 Kbps".into() });
        // The busiest moment always fits.
        for busiest in 1..2000 {
            let busiest = busiest as f64 * 497e3;
            assert!(top(GBIT, &[busiest]).percent as f64 * 1.000_001 >= busiest / 1e7, "{busiest}");
        }
        assert_eq!((Top::of_network(None, 0), Top::of_network(None, GBIT).label.as_str()), (Top::FULL, "100 Kbps"));
    }

    #[test]
    fn grid_cells_cover_the_area() {
        let bounds = RECT { left: 0, top: 0, right: 101, bottom: 50 };
        let first = grid_cell(&bounds, 0, 4, 2, 0);
        let last = grid_cell(&bounds, 3, 4, 2, 0);
        assert_eq!((first.left, first.top, first.right, first.bottom), (0, 0, 50, 25));
        assert_eq!((last.left, last.top, last.right, last.bottom), (50, 25, 101, 50));
        let with_margin = grid_cell(&bounds, 0, 4, 2, 2);
        assert_eq!((with_margin.left, with_margin.top, with_margin.right, with_margin.bottom), (2, 2, 48, 23));
    }
}
