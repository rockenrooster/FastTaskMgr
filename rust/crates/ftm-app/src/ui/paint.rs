//! Flicker-free painting for the custom-drawn windows.
//!
//! A window's client area is painted in horizontal strips into one shared off-screen
//! canvas, each strip copied to the screen when done. The canvas is sized by a pixel
//! budget rather than by the window, so even a maximized window on a 4K screen paints with
//! about a megabyte of buffer. Drawing code works in window coordinates and is clipped to
//! the current strip; pixels are written directly (backgrounds, graphs) and text goes
//! through GDI into the same bitmap.
//!
//! The release build optimizes for size, which rules out automatic vectorization, so the
//! loops that run over many pixels are written to be cheap as they stand.

use std::cell::RefCell;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, RECT, SIZE};
use windows_sys::Win32::Graphics::Gdi::{
    DT_BOTTOM, DT_CALCRECT, DT_CENTER, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, DrawTextW, ETO_CLIPPED, ExtTextOutW, GdiFlush,
    GetTextExtentExPointW, GetTextExtentPoint32W, HDC, HFONT, RectVisible, SelectObject, SetBkMode, SetTextColor, SetViewportOrgEx, TRANSPARENT,
};

use super::gdi::{Canvas, Paint, to_pixel, with_wide};
use super::win::client_size;

thread_local! {
    static CANVAS: RefCell<Canvas> = const { RefCell::new(Canvas::new()) };
}

/// One strip of a window being painted.
pub struct Surface<'a> {
    dc: HDC,
    pixels: &'a mut [u32],
    stride: usize,
    top: i32,
    bottom: i32,
    width: i32,
    gdi_pending: bool,
    /// The window's own DC, whose clip region is the part that needs painting.
    window: HDC,
}

/// Memory for [`Surface::fill_under`] and [`Surface::polyline`], reused from call to call.
pub struct Scratch {
    /// The line's coverage of each pixel, column by column. All zero between calls.
    coverage: Vec<u8>,
    /// The rows of each column the line touches.
    spans: Vec<(i32, i32)>,
    /// The first row of each column entirely under the line.
    tops: Vec<i32>,
}

impl Scratch {
    pub const fn new() -> Self {
        Self { coverage: Vec::new(), spans: Vec::new(), tops: Vec::new() }
    }
}

/// Paints `hwnd`'s invalid area through the shared buffer. Each strip starts filled with
/// `back`; `draw` is called once per strip and draws the whole window (clipping is cheap).
pub fn paint_buffered(hwnd: HWND, back: u32, mut draw: impl FnMut(&mut Surface)) {
    let paint = Paint::begin(hwnd);
    let (width, height) = client_size(hwnd);
    if width <= 0 || height <= 0 {
        return;
    }

    let dirty = paint.dirty();
    let mut top = dirty.top.max(0);
    let bottom = dirty.bottom.min(height);
    if top >= bottom {
        return;
    }

    CANVAS.with(|canvas| {
        let Ok(mut canvas) = canvas.try_borrow_mut() else {
            return; // painting re-entered (cannot happen in practice); skip rather than panic
        };
        let Some(strip) = canvas.select(width) else {
            return;
        };
        CANVAS_USED.set(true);

        let back_pixel = to_pixel(back);
        let (dc, stride) = (canvas.dc(), width as usize);
        while top < bottom {
            let rows = strip.min(bottom - top);
            unsafe { SetViewportOrgEx(dc, 0, -top, null_mut()) };
            {
                let pixels = &mut canvas.pixels()[..rows as usize * stride];
                // Copying a filled row is much faster than filling every row: see the top.
                let (first, rest) = pixels.split_at_mut(stride);
                first.fill(back_pixel);
                for row in rest.chunks_exact_mut(stride) {
                    row.copy_from_slice(first);
                }
                draw(&mut Surface { dc, pixels, stride, top, bottom: top + rows, width, gdi_pending: false, window: paint.hdc });
            }
            unsafe {
                GdiFlush();
                SetViewportOrgEx(dc, 0, 0, null_mut());
            }
            canvas.blit(paint.hdc, 0, top, width, rows);
            top += rows;
        }
    });
}

thread_local! {
    /// Painted with since the last [`release_idle_buffer`].
    static CANVAS_USED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Called once per tick: releases the shared buffer when nothing was painted with it since the
/// last call. Only the Performance page uses it every second; on the table pages it is needed
/// for the title row now and then.
pub fn release_idle_buffer() {
    if !CANVAS_USED.replace(false) {
        release_buffer();
    }
}

/// Releases the shared buffer (after a burst of painting, or when the app is hidden).
pub fn release_buffer() {
    CANVAS.with(|canvas| {
        if let Ok(mut canvas) = canvas.try_borrow_mut() {
            canvas.release();
        }
    });
}

/// `color` over `pixel` with opacity `alpha` (0 to 255), rounded to nearest. Red and blue
/// share one multiplication.
fn blend_pixel(pixel: u32, color: u32, alpha: u32) -> u32 {
    const LANES: u32 = 0x00FF_00FF;
    let inverse = 255 - alpha;
    // value / 255 in both 16-bit lanes; exact below 65535.
    let divide = |value: u32| ((value + 0x0001_0001 + ((value >> 8) & LANES)) >> 8) & LANES;
    let red_blue = divide((pixel & LANES) * inverse + (color & LANES) * alpha + 0x007F_007F);
    let green = divide(((pixel >> 8) & 0xFF) * inverse + ((color >> 8) & 0xFF) * alpha + 0x7F);
    red_blue | green << 8
}

/// `value` rounded down. The baseline x86-64 target has no instruction for it, so f32::floor
/// is a library call.
fn floor(value: f32) -> i32 {
    let whole = value as i32;
    if whole as f32 > value { whole.saturating_sub(1) } else { whole }
}

impl Surface<'_> {
    /// True when any part of `bounds` falls in this strip and needs painting.
    pub fn visible(&self, bounds: &RECT) -> bool {
        bounds.bottom > self.top
            && bounds.top < self.bottom
            && bounds.right > 0
            && bounds.left < self.width
            && bounds.right > bounds.left
            && unsafe { RectVisible(self.window, bounds) } != 0
    }

    // Pixels are about to be written directly: let GDI finish its batched drawing first.
    fn flush(&mut self) {
        if self.gdi_pending {
            unsafe { GdiFlush() };
            self.gdi_pending = false;
        }
    }

    /// `bounds` clipped to the strip, as (left, top, right, bottom) in window coordinates.
    fn clip(&self, bounds: &RECT) -> Option<(i32, i32, i32, i32)> {
        let left = bounds.left.max(0);
        let right = bounds.right.min(self.width);
        let top = bounds.top.max(self.top);
        let bottom = bounds.bottom.min(self.bottom);
        (left < right && top < bottom).then_some((left, top, right, bottom))
    }

    fn row(&mut self, y: i32) -> &mut [u32] {
        let start = (y - self.top) as usize * self.stride;
        &mut self.pixels[start..start + self.width as usize]
    }

    pub fn fill(&mut self, bounds: &RECT, color: u32) {
        let Some((left, top, right, bottom)) = self.clip(bounds) else {
            return;
        };
        self.flush();
        let pixel = to_pixel(color);
        for y in top..bottom {
            self.row(y)[left as usize..right as usize].fill(pixel);
        }
    }

    /// A one-pixel outline just inside `bounds`.
    pub fn frame(&mut self, bounds: &RECT, color: u32) {
        let RECT { left, top, right, bottom } = *bounds;
        self.fill(&RECT { left, top, right, bottom: top + 1 }, color);
        self.fill(&RECT { left, top: bottom - 1, right, bottom }, color);
        self.fill(&RECT { left, top, right: left + 1, bottom }, color);
        self.fill(&RECT { left: right - 1, top, right, bottom }, color);
    }

    /// Blends one pixel; `x`/`y` must already be inside the strip.
    fn blend_at(&mut self, x: i32, y: i32, pixel: u32, alpha: u32) {
        let index = (y - self.top) as usize * self.stride + x as usize;
        if let Some(value) = self.pixels.get_mut(index) {
            *value = blend_pixel(*value, pixel, alpha);
        }
    }

    /// An anti-aliased filled circle.
    pub fn circle(&mut self, center_x: f32, center_y: f32, radius: f32, color: u32, alpha: u32) {
        let bounds = RECT {
            left: (center_x - radius - 1.0).floor() as i32,
            top: (center_y - radius - 1.0).floor() as i32,
            right: (center_x + radius + 1.0).ceil() as i32 + 1,
            bottom: (center_y + radius + 1.0).ceil() as i32 + 1,
        };
        let Some((left, top, right, bottom)) = self.clip(&bounds) else {
            return;
        };
        self.flush();
        let pixel = to_pixel(color);
        for y in top..bottom {
            for x in left..right {
                let distance = ((x as f32 + 0.5 - center_x).powi(2) + (y as f32 + 0.5 - center_y).powi(2)).sqrt();
                let coverage = (radius + 0.5 - distance).clamp(0.0, 1.0);
                if coverage > 0.0 {
                    self.blend_at(x, y, pixel, (coverage * alpha as f32) as u32);
                }
            }
        }
    }

    /// The area under a polyline, down to the bottom of `clip`, blended with `alpha`. Points
    /// must be in increasing x; the top edge is anti-aliased.
    pub fn fill_under(&mut self, points: &[(f32, f32)], clip: &RECT, color: u32, alpha: u32, scratch: &mut Scratch) {
        crate::dev::time("fill_under", || self.fill_under_now(points, clip, color, alpha, &mut scratch.tops))
    }

    fn fill_under_now(&mut self, points: &[(f32, f32)], clip: &RECT, color: u32, alpha: u32, tops: &mut Vec<i32>) {
        let (Some(first), Some(last)) = (points.first(), points.last()) else {
            return;
        };
        let Some((left, top, right, bottom)) = self.clip(clip) else {
            return;
        };
        self.flush();
        let pixel = to_pixel(color);
        tops.clear();
        let mut segment = 0usize;
        for x in left..right {
            let center = x as f32 + 0.5;
            if center < first.0 || center > last.0 {
                tops.push(bottom);
                continue;
            }
            while segment + 2 < points.len() && points[segment + 1].0 < center {
                segment += 1;
            }
            let (a, b) = (points[segment], points[(segment + 1).min(points.len() - 1)]);
            let y = if b.0 > a.0 { a.1 + (b.1 - a.1) * (center - a.0) / (b.0 - a.0) } else { a.1.min(b.1) };
            let edge = floor(y);
            if (top..bottom).contains(&edge) {
                let coverage = (edge as f32 + 1.0 - y).clamp(0.0, 1.0);
                self.blend_at(x, edge, pixel, (coverage * alpha as f32) as u32);
            }
            tops.push(edge.saturating_add(1).clamp(top, bottom));
        }

        // The rest has one opacity. It goes in blocks of a few columns: walking down single
        // columns would touch a new cache line (and page) for every pixel. Nearly all pixels
        // here have one of a few colors, so the last result is kept.
        const BLOCK: usize = 8;
        let (mut seen, mut blended) = (0, blend_pixel(0, pixel, alpha));
        for (index, tops) in tops.chunks(BLOCK).enumerate() {
            let start = left as usize + index * BLOCK;
            let highest = tops.iter().copied().min().unwrap_or(bottom);
            for y in highest..bottom {
                for (slot, top) in self.row(y)[start..start + tops.len()].iter_mut().zip(tops) {
                    if y >= *top {
                        if *slot != seen {
                            seen = *slot;
                            blended = blend_pixel(seen, pixel, alpha);
                        }
                        *slot = blended;
                    }
                }
            }
        }
    }

    /// An anti-aliased polyline of the given half width, clipped to `clip`. Each pixel takes
    /// the strongest coverage of any segment, so joints are not drawn twice.
    pub fn polyline(&mut self, points: &[(f32, f32)], half_width: f32, clip: &RECT, color: u32, scratch: &mut Scratch) {
        crate::dev::time("polyline", || self.polyline_now(points, half_width, clip, color, scratch))
    }

    fn polyline_now(&mut self, points: &[(f32, f32)], half_width: f32, clip: &RECT, color: u32, scratch: &mut Scratch) {
        if points.len() < 2 {
            return;
        }
        let Some((left, top, right, bottom)) = self.clip(clip) else {
            return;
        };
        self.flush();

        // Pixels are covered when their center is closer than this to a segment.
        let reach = half_width + 0.5;
        // The first pixel, and the end of the pixels, whose centers are within reach of
        // low..high. The slack absorbs float rounding.
        let first = |low: f32| floor(low - reach - 0.51).saturating_add(1);
        let end = |high: f32| floor(high + reach - 0.49).saturating_add(1);

        // Coverage is kept column by column, so the pixels a segment covers in one column lie
        // side by side, and only the rows the line touched are visited afterwards. Rows are
        // covered in groups, which can run past the end of a column.
        let width = (right - left) as usize;
        let pitch = (bottom - top) as usize + GROUP - 1;
        let Scratch { coverage, spans, .. } = scratch;
        if coverage.len() < width * pitch {
            coverage.resize(width * pitch, 0);
        }
        spans.clear();
        spans.resize(width, (bottom, top));

        for pair in points.windows(2) {
            let ((ax, ay), (bx, by)) = (pair[0], pair[1]);
            let (min_x, max_x) = (ax.min(bx), ax.max(bx));
            let (min_y, max_y) = (ay.min(by), ay.max(by));
            let (segment_start, segment_end) = (first(min_y).max(top), end(max_y).min(bottom));
            if segment_start >= segment_end {
                continue; // in another strip
            }

            let (dx, dy) = (bx - ax, by - ay);
            for x in first(min_x).max(left)..end(max_x).min(right) {
                let center_x = x as f32 + 0.5;
                // The segment's y range within reach of this column bounds the rows worth testing.
                let (row_start, row_end) = if dx.abs() > f32::EPSILON {
                    let y_at = |x: f32| (ay + dy / dx * (x - ax)).clamp(min_y, max_y);
                    let (y0, y1) = (y_at(center_x - reach), y_at(center_x + reach));
                    (first(y0.min(y1)).max(top), end(y0.max(y1)).min(bottom))
                } else {
                    (segment_start, segment_end)
                };
                if row_start >= row_end {
                    continue;
                }
                let index = (x - left) as usize;
                spans[index] = (spans[index].0.min(row_start), spans[index].1.max(row_end));
                let start = index * pitch + (row_start - top) as usize;
                let rows = ((row_end - row_start) as usize).next_multiple_of(GROUP);
                // SAFETY: every x86-64 processor has SSE2.
                unsafe { cover_column(&mut coverage[start..start + rows], center_x, row_start, pair[0], (dx, dy), reach) };
            }
        }

        let pixel = to_pixel(color);
        for (index, (start, end)) in spans.iter().copied().enumerate() {
            if start >= end {
                continue;
            }
            let column = &mut coverage[index * pitch..][(start - top) as usize..(end - top) as usize + GROUP - 1];
            let offset = (start - self.top) as usize * self.stride + left as usize + index;
            for (slot, value) in self.pixels[offset..].iter_mut().step_by(self.stride).zip(&column[..(end - start) as usize]) {
                *slot = blend_pixel(*slot, pixel, *value as u32);
            }
            column.fill(0);
        }
    }

    /// One line of text at a point.
    pub fn text(&mut self, x: i32, y: i32, text: &str, font: HFONT, color: u32) {
        if y > self.bottom || text.is_empty() {
            return;
        }
        self.gdi_pending = true;
        unsafe {
            let previous = SelectObject(self.dc, font);
            SetBkMode(self.dc, TRANSPARENT as i32);
            SetTextColor(self.dc, color);
            with_wide(text, |wide| ExtTextOutW(self.dc, x, y, 0, null(), wide.as_ptr(), wide.len() as u32, null()));
            SelectObject(self.dc, previous);
        }
    }

    /// Text on up to two lines, broken at spaces; the second line ends with "..." when the
    /// text does not fit. Much cheaper than DrawText's word wrapping, and the same result
    /// for the short texts tiles show.
    pub fn two_lines(&mut self, bounds: &RECT, text: &str, font: HFONT, color: u32, line_height: i32) {
        if !self.visible(bounds) || text.is_empty() {
            return;
        }
        self.gdi_pending = true;
        let width = (bounds.right - bounds.left).max(0);
        unsafe {
            let previous = SelectObject(self.dc, font);
            SetBkMode(self.dc, TRANSPARENT as i32);
            SetTextColor(self.dc, color);
            with_wide(text, |wide| {
                let draw = |line: &[u16], y: i32| {
                    let clip = RECT { left: bounds.left, top: y, right: bounds.right, bottom: y + line_height };
                    ExtTextOutW(self.dc, bounds.left, y, ETO_CLIPPED, &clip, line.as_ptr(), line.len() as u32, null());
                };
                let fits = fit_count(self.dc, wide, width);
                if fits >= wide.len() {
                    draw(wide, bounds.top);
                    return;
                }

                // Break at the last space that keeps the first line inside; a word longer than
                // the line is cut instead. No-break spaces never break.
                const SPACE: u16 = b' ' as u16;
                let (first_end, second_start) = match wide[..=fits.min(wide.len() - 1)].iter().rposition(|unit| *unit == SPACE) {
                    Some(space) if space > 0 => (space, space + 1),
                    _ => (fits.max(1), fits.max(1)),
                };
                let first = trim_spaces(&wide[..first_end]);
                draw(first, bounds.top);

                let second = trim_spaces(&wide[second_start.min(wide.len())..]);
                if second.is_empty() {
                    return;
                }
                let second_top = bounds.top + line_height;
                if fit_count(self.dc, second, width) >= second.len() {
                    draw(second, second_top);
                    return;
                }
                const ELLIPSIS: [u16; 3] = [b'.' as u16; 3];
                let mut size = SIZE { cx: 0, cy: 0 };
                GetTextExtentPoint32W(self.dc, ELLIPSIS.as_ptr(), 3, &mut size);
                let keep = fit_count(self.dc, second, width - size.cx);
                let mut line: Vec<u16> = trim_spaces(&second[..keep]).to_vec();
                line.extend_from_slice(&ELLIPSIS);
                draw(&line, second_top);
            });
            SelectObject(self.dc, previous);
        }
    }

    /// DrawText into `bounds` with DT_ `flags`; returns the text height.
    pub fn draw_text(&mut self, bounds: &RECT, text: &str, font: HFONT, color: u32, flags: u32) -> i32 {
        if !self.visible(bounds) || text.is_empty() {
            return 0;
        }
        crate::dev::time("text", || self.draw_text_now(bounds, text, font, color, flags))
    }

    fn draw_text_now(&mut self, bounds: &RECT, text: &str, font: HFONT, color: u32, flags: u32) -> i32 {
        self.gdi_pending = true;
        let mut bounds = *bounds;
        unsafe {
            let previous = SelectObject(self.dc, font);
            SetBkMode(self.dc, TRANSPARENT as i32);
            SetTextColor(self.dc, color);
            let height = with_wide(text, |wide| {
                // A single line that fits needs no layout: measuring it and drawing it with
                // ExtTextOut costs a fraction of DrawText, which lays the line out again.
                if flags & DT_SINGLELINE != 0 && flags & (DT_WORDBREAK | DT_CALCRECT) == 0 {
                    let mut size = SIZE { cx: 0, cy: 0 };
                    let width = bounds.right - bounds.left;
                    let height = bounds.bottom - bounds.top;
                    if GetTextExtentPoint32W(self.dc, wide.as_ptr(), wide.len() as i32, &mut size) != 0 && size.cx <= width {
                        let x = if flags & DT_CENTER != 0 {
                            bounds.left + (width - size.cx) / 2
                        } else if flags & DT_RIGHT != 0 {
                            bounds.right - size.cx
                        } else {
                            bounds.left
                        };
                        let y = if flags & DT_VCENTER != 0 {
                            bounds.top + (height - size.cy) / 2
                        } else if flags & DT_BOTTOM != 0 {
                            bounds.bottom - size.cy
                        } else {
                            bounds.top
                        };
                        ExtTextOutW(self.dc, x, y, ETO_CLIPPED, &bounds, wide.as_ptr(), wide.len() as u32, null());
                        return size.cy;
                    }
                }
                DrawTextW(self.dc, wide.as_ptr(), wide.len() as i32, &mut bounds, flags | DT_NOPREFIX)
            });
            SelectObject(self.dc, previous);
            height
        }
    }
}

/// Rows [`cover_column`] works on at once.
const GROUP: usize = 4;

/// Raises the coverage of one column of pixels, from `row` down, to that of the segment from
/// `a` along `d`. The column's length is a multiple of [`GROUP`].
#[target_feature(enable = "sse2")]
fn cover_column(column: &mut [u8], center_x: f32, row: i32, a: (f32, f32), d: (f32, f32), reach: f32) {
    use std::arch::x86_64::*;
    let length_squared = d.0 * d.0 + d.1 * d.1;
    let (zero, one, all) = (_mm_setzero_ps(), _mm_set1_ps(1.0), _mm_set1_ps(255.0));
    let (ax, ay, dx, dy) = (_mm_set1_ps(a.0), _mm_set1_ps(a.1), _mm_set1_ps(d.0), _mm_set1_ps(d.1));
    let along_x = _mm_set1_ps((center_x - a.0) * d.0);
    // A segment of no length is a point: t is 0 whatever it is divided by.
    let divisor = _mm_set1_ps(if length_squared > 0.0 { length_squared } else { 1.0 });
    let (reach, center_x) = (_mm_set1_ps(reach), _mm_set1_ps(center_x));
    let mut center_y = _mm_add_ps(_mm_set1_ps(row as f32 + 0.5), _mm_set_ps(3.0, 2.0, 1.0, 0.0));
    for slots in column.as_chunks_mut::<GROUP>().0 {
        // The nearest point of the segment is at a + t * d.
        let along = _mm_add_ps(along_x, _mm_mul_ps(_mm_sub_ps(center_y, ay), dy));
        let t = _mm_min_ps(_mm_max_ps(_mm_div_ps(along, divisor), zero), one);
        let x = _mm_sub_ps(_mm_add_ps(ax, _mm_mul_ps(t, dx)), center_x);
        let y = _mm_sub_ps(_mm_add_ps(ay, _mm_mul_ps(t, dy)), center_y);
        let distance = _mm_sqrt_ps(_mm_add_ps(_mm_mul_ps(x, x), _mm_mul_ps(y, y)));
        let value = _mm_mul_ps(_mm_min_ps(_mm_max_ps(_mm_sub_ps(reach, distance), zero), one), all);
        let words = _mm_packs_epi32(_mm_cvttps_epi32(value), _mm_setzero_si128());
        let bytes = _mm_packus_epi16(words, words);
        *slots = _mm_cvtsi128_si32(_mm_max_epu8(bytes, _mm_cvtsi32_si128(i32::from_ne_bytes(*slots)))).to_ne_bytes();
        center_y = _mm_add_ps(center_y, _mm_set1_ps(GROUP as f32));
    }
}

/// How many leading characters of `wide` fit in `width` pixels.
fn fit_count(dc: HDC, wide: &[u16], width: i32) -> usize {
    let mut fit = 0i32;
    let mut size = SIZE { cx: 0, cy: 0 };
    unsafe { GetTextExtentExPointW(dc, wide.as_ptr(), wide.len() as i32, width.max(0), &mut fit, std::ptr::null_mut(), &mut size) };
    (fit.max(0) as usize).min(wide.len())
}

fn trim_spaces(text: &[u16]) -> &[u16] {
    let start = text.iter().position(|unit| *unit != b' ' as u16).unwrap_or(text.len());
    let end = text.iter().rposition(|unit| *unit != b' ' as u16).map_or(start, |end| end + 1);
    &text[start..end.max(start)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blending() {
        assert_eq!(blend_pixel(0x0000_0000, 0x00FF_FFFF, 255), 0x00FF_FFFF);
        assert_eq!(blend_pixel(0x0012_3456, 0x00FF_FFFF, 0), 0x0012_3456);
        assert_eq!(blend_pixel(0x0000_0000, 0x00FF_FFFF, 128), 0x0080_8080);
    }

    /// The plain formula per channel.
    fn blend_reference(pixel: u32, color: u32, alpha: u32) -> u32 {
        let channel = |shift: u32| ((((pixel >> shift) & 0xFF) * (255 - alpha) + ((color >> shift) & 0xFF) * alpha + 127) / 255) << shift;
        channel(16) | channel(8) | channel(0)
    }

    #[test]
    fn blending_rounds_to_nearest_for_every_value() {
        for alpha in 0..=255 {
            for pixel in 0..=255u32 {
                for color in 0..=255u32 {
                    let (under, over) = (pixel << 16 | (255 - pixel) << 8 | pixel, color << 16 | color << 8 | (255 - color));
                    assert_eq!(blend_pixel(under, over, alpha), blend_reference(under, over, alpha), "{under:06x} {over:06x} {alpha}");
                }
            }
        }
    }

    const STRIDE: usize = 80;
    const ROWS: usize = 70;

    fn surface(pixels: &mut [u32], top: i32) -> Surface<'_> {
        Surface { dc: null_mut(), pixels, stride: STRIDE, top, bottom: top + ROWS as i32, width: STRIDE as i32, gdi_pending: false, window: null_mut() }
    }

    /// Graphs drawn pixel by pixel from the definitions: the distance to every segment, and
    /// the height of the line above every pixel.
    fn graph_reference(pixels: &mut [u32], strip_top: i32, points: &[(f32, f32)], half_width: f32, clip: &RECT, color: u32, alpha: u32) {
        for row in 0..ROWS {
            for x in clip.left.max(0)..clip.right.min(STRIDE as i32) {
                let y = strip_top + row as i32;
                if y < clip.top || y >= clip.bottom {
                    continue;
                }
                let slot = &mut pixels[row * STRIDE + x as usize];
                let (center_x, center_y) = (x as f32 + 0.5, y as f32 + 0.5);
                if center_x >= points[0].0 && center_x <= points[points.len() - 1].0 {
                    let segment = points[1..points.len() - 1].iter().position(|point| point.0 >= center_x).unwrap_or(points.len() - 2);
                    let (a, b) = (points[segment], points[segment + 1]);
                    let line = if b.0 > a.0 { a.1 + (b.1 - a.1) * (center_x - a.0) / (b.0 - a.0) } else { a.1.min(b.1) };
                    let coverage = (y as f32 + 1.0 - line).clamp(0.0, 1.0);
                    *slot = blend_reference(*slot, color, (coverage * alpha as f32) as u32);
                }
                let coverage = points.windows(2).map(|pair| {
                    let ((ax, ay), (bx, by)) = (pair[0], pair[1]);
                    let (dx, dy) = (bx - ax, by - ay);
                    let length_squared = dx * dx + dy * dy;
                    let t = if length_squared > 0.0 { (((center_x - ax) * dx + (center_y - ay) * dy) / length_squared).clamp(0.0, 1.0) } else { 0.0 };
                    let (qx, qy) = (ax + t * dx - center_x, ay + t * dy - center_y);
                    ((half_width + 0.5 - (qx * qx + qy * qy).sqrt()).clamp(0.0, 1.0) * 255.0) as u8
                });
                *slot = blend_reference(*slot, color, coverage.max().unwrap_or(0) as u32);
            }
        }
    }

    #[test]
    fn graphs_match_the_reference_pixel_for_pixel() {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut random = |limit: u32| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 33) as u32 % limit
        };
        let mut scratch = Scratch::new();
        for round in 0..300 {
            let top = random(2000) as i32;
            let clip = RECT { left: random(60) as i32 - 10, top: top + random(60) as i32 - 20, right: 30 + random(70) as i32, bottom: top + 30 + random(60) as i32 };
            let count = 2 + random(60) as usize;
            let (left, span) = (random(40) as f32 - 10.0, random(110) as f32);
            let points: Vec<(f32, f32)> = (0..count)
                .map(|index| {
                    let y = if round % 5 == 0 { 20.0 } else { random(4000) as f32 / 20.0 - 60.0 };
                    (left + span * index as f32 / (count - 1) as f32, top as f32 + y)
                })
                .collect();
            let before: Vec<u32> = (0..STRIDE * ROWS).map(|_| [0x0020_2020, 0x0038_3838, 0x00FF_FFFF, 0x0012_3456][random(4) as usize]).collect();
            let half_width = [1.0, 1.0, 1.5, 2.0, 3.0][random(5) as usize];
            let (mut drawn, mut expected) = (before.clone(), before);
            let mut target = surface(&mut drawn, top);
            target.fill_under(&points, &clip, 0x00AA_7800, 48, &mut scratch);
            target.polyline(&points, half_width, &clip, 0x00AA_7800, &mut scratch);
            graph_reference(&mut expected, top, &points, half_width, &clip, 0x0000_78AA, 48);
            assert!(drawn == expected, "round {round}: {count} points in {:?}", (clip.left, clip.top, clip.right, clip.bottom));
            assert!(scratch.coverage.iter().all(|value| *value == 0));
        }
    }

    #[test]
    fn impossible_points_draw_nothing_outside_the_strip() {
        let mut scratch = Scratch::new();
        let mut pixels = vec![0u32; STRIDE * ROWS];
        let clip = RECT { left: -5, top: -5, right: 500, bottom: 500 };
        let values = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX, f32::MIN, 0.0, 3.5, 1.0e9, -1.0e9];
        for a in values {
            for b in values {
                for c in values {
                    let mut target = surface(&mut pixels, 0);
                    target.fill_under(&[(a, b), (b, c), (c, a)], &clip, 0x00FF_FFFF, 48, &mut scratch);
                    target.polyline(&[(a, b), (b, c), (c, a)], 1.0, &clip, 0x00FF_FFFF, &mut scratch);
                }
            }
        }
    }
}
