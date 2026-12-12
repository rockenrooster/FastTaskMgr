//! Flicker-free painting for the custom-drawn windows.
//!
//! A window's client area is painted in horizontal strips into one shared off-screen
//! bitmap, each strip copied to the screen when done. The bitmap is sized by a pixel
//! budget rather than by the window, so even a maximized window on a 4K screen paints with
//! about a megabyte of buffer. Drawing code works in window coordinates and is clipped to
//! the current strip; pixels are written directly (backgrounds, graphs) and text goes
//! through GDI into the same bitmap.

use std::cell::RefCell;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, RECT, SIZE};
use windows_sys::Win32::Graphics::Gdi::{
    DT_BOTTOM, DT_CALCRECT, DT_CENTER, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, DrawTextW, ETO_CLIPPED, ExtTextOutW, GdiFlush,
    GetTextExtentExPointW, GetTextExtentPoint32W, HDC, HFONT, SelectObject, SetBkMode, SetTextColor, SetViewportOrgEx, TRANSPARENT,
};

use super::gdi::{Canvas, Paint, to_pixel, with_wide};
use super::win::client_size;

/// Pixels per strip. 256K pixels is one megabyte of 32-bit buffer.
const STRIP_PIXELS: usize = 256 * 1024;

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
        // At least 16 rows per strip, but never more than the dirty area, which can be shorter
        // (clamp would panic on a dirty area under 16 rows).
        let strip = ((STRIP_PIXELS / width as usize) as i32).max(16).min(bottom - top);
        if !canvas.ensure(width, strip) {
            return;
        }

        let back_pixel = to_pixel(back);
        while top < bottom {
            let rows = strip.min(bottom - top);
            let dc = canvas.dc();
            let stride = canvas.stride();
            unsafe { SetViewportOrgEx(dc, 0, -top, null_mut()) };
            {
                let pixels = canvas.pixels();
                let used = (rows as usize * stride).min(pixels.len());
                pixels[..used].fill(back_pixel);
                let mut surface = Surface { dc, pixels, stride, top, bottom: top + rows, width, gdi_pending: false };
                draw(&mut surface);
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

/// Releases the shared buffer (after a burst of painting, or when the app is hidden).
pub fn release_buffer() {
    CANVAS.with(|canvas| {
        if let Ok(mut canvas) = canvas.try_borrow_mut() {
            canvas.release();
        }
    });
}

fn blend_pixel(pixel: u32, color: u32, alpha: u32) -> u32 {
    if alpha >= 255 {
        return color;
    }
    let inverse = 255 - alpha;
    let channel = |shift: u32| ((((pixel >> shift) & 0xFF) * inverse + ((color >> shift) & 0xFF) * alpha + 127) / 255) << shift;
    channel(16) | channel(8) | channel(0)
}

impl Surface<'_> {
    /// True when any part of `bounds` falls in this strip.
    pub fn visible(&self, bounds: &RECT) -> bool {
        bounds.bottom > self.top && bounds.top < self.bottom && bounds.right > 0 && bounds.left < self.width && bounds.right > bounds.left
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

    /// The area under a polyline, down to `floor`, blended with `alpha`. Points must be in
    /// increasing x; the top edge is anti-aliased.
    pub fn fill_under(&mut self, points: &[(f32, f32)], floor: i32, clip: &RECT, color: u32, alpha: u32) {
        crate::dev::time("fill_under", || self.fill_under_now(points, floor, clip, color, alpha))
    }

    fn fill_under_now(&mut self, points: &[(f32, f32)], floor: i32, clip: &RECT, color: u32, alpha: u32) {
        let (Some(first), Some(last)) = (points.first(), points.last()) else {
            return;
        };
        let bounds = RECT { left: clip.left.max(first.0.floor() as i32), top: clip.top, right: clip.right.min(last.0.ceil() as i32 + 1), bottom: clip.bottom.min(floor) };
        let Some((left, top, right, bottom)) = self.clip(&bounds) else {
            return;
        };
        self.flush();
        let pixel = to_pixel(color);
        let mut segment = 0usize;
        for x in left..right {
            let center = x as f32 + 0.5;
            if center < first.0 || center > last.0 {
                continue;
            }
            while segment + 2 < points.len() && points[segment + 1].0 < center {
                segment += 1;
            }
            let (a, b) = (points[segment], points[(segment + 1).min(points.len() - 1)]);
            let y = if b.0 > a.0 { a.1 + (b.1 - a.1) * (center - a.0) / (b.0 - a.0) } else { a.1.min(b.1) };
            let start = (y.floor() as i32).max(top);
            for row in start..bottom {
                let coverage = (row as f32 + 1.0 - y).clamp(0.0, 1.0);
                if coverage > 0.0 {
                    self.blend_at(x, row, pixel, (coverage * alpha as f32) as u32);
                }
            }
        }
    }

    /// An anti-aliased polyline of the given half width, clipped to `clip`. Each pixel takes
    /// the strongest coverage of any segment, so joints are not drawn twice.
    pub fn polyline(&mut self, points: &[(f32, f32)], half_width: f32, clip: &RECT, color: u32, coverage: &mut Vec<u8>) {
        crate::dev::time("polyline", || self.polyline_now(points, half_width, clip, color, coverage))
    }

    fn polyline_now(&mut self, points: &[(f32, f32)], half_width: f32, clip: &RECT, color: u32, coverage: &mut Vec<u8>) {
        if points.len() < 2 {
            return;
        }
        let Some((left, top, right, bottom)) = self.clip(clip) else {
            return;
        };
        self.flush();

        let width = (right - left) as usize;
        let height = (bottom - top) as usize;
        coverage.clear();
        coverage.resize(width * height, 0);
        let reach = half_width + 1.5;

        for pair in points.windows(2) {
            let ((ax, ay), (bx, by)) = (pair[0], pair[1]);
            let (min_x, max_x) = (ax.min(bx), ax.max(bx));
            let (min_y, max_y) = (ay.min(by), ay.max(by));
            if max_y + reach < top as f32 || min_y - reach > bottom as f32 || max_x + reach < left as f32 || min_x - reach > right as f32 {
                continue;
            }

            let (dx, dy) = (bx - ax, by - ay);
            let length_squared = dx * dx + dy * dy;
            let column_start = ((min_x - reach).floor() as i32).max(left);
            let column_end = ((max_x + reach).ceil() as i32 + 1).min(right);
            for x in column_start..column_end {
                let center_x = x as f32 + 0.5;
                // The segment's y range near this column bounds the rows worth testing.
                let near_start = (center_x - reach).max(min_x);
                let near_end = (center_x + reach).min(max_x);
                let y_at = |at: f32| if dx.abs() > f32::EPSILON { ay + dy * ((at - ax) / dx).clamp(0.0, 1.0) } else { ay };
                let (y0, y1) = if near_start <= near_end { (y_at(near_start), y_at(near_end)) } else if center_x < min_x { (y_at(min_x), y_at(min_x)) } else { (y_at(max_x), y_at(max_x)) };
                let (low, high) = if dx.abs() > f32::EPSILON { (y0.min(y1), y0.max(y1)) } else { (min_y, max_y) };
                let row_start = ((low - reach).floor() as i32).max(top);
                let row_end = ((high + reach).ceil() as i32 + 1).min(bottom);
                for y in row_start..row_end {
                    let center_y = y as f32 + 0.5;
                    let t = if length_squared > 0.0 { (((center_x - ax) * dx + (center_y - ay) * dy) / length_squared).clamp(0.0, 1.0) } else { 0.0 };
                    let (qx, qy) = (ax + t * dx - center_x, ay + t * dy - center_y);
                    let value = ((half_width + 0.5 - (qx * qx + qy * qy).sqrt()).clamp(0.0, 1.0) * 255.0) as u8;
                    let slot = &mut coverage[(y - top) as usize * width + (x - left) as usize];
                    if value > *slot {
                        *slot = value;
                    }
                }
            }
        }

        let pixel = to_pixel(color);
        for y in 0..height {
            for x in 0..width {
                let value = coverage[y * width + x];
                if value > 0 {
                    self.blend_at(left + x as i32, top + y as i32, pixel, value as u32);
                }
            }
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
}
