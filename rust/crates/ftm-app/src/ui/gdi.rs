//! GDI helpers: colors, text, and the shared off-screen bitmap custom-painted windows
//! compose into before one blit to the screen (flicker-free without a buffer per window).

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, RECT, SIZE};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DT_NOPREFIX, DeleteDC, DeleteObject,
    DrawTextW, ETO_CLIPPED, ETO_OPAQUE, EndPaint, ExtTextOutW, GetTextExtentExPointW, GetTextExtentPoint32W, HBITMAP, HDC, HGDIOBJ, PAINTSTRUCT,
    SRCCOPY, SelectObject, SetBkColor, SetBkMode, SetTextColor, TRANSPARENT,
};

pub const fn rgb(red: u8, green: u8, blue: u8) -> u32 {
    red as u32 | (green as u32) << 8 | (blue as u32) << 16
}

fn channels(color: u32) -> (u32, u32, u32) {
    (color & 0xFF, (color >> 8) & 0xFF, (color >> 16) & 0xFF)
}

/// `over` drawn onto `base` with the given opacity (0 to 255).
pub fn mix(base: u32, over: u32, alpha: u32) -> u32 {
    let (br, bg, bb) = channels(base);
    let (or, og, ob) = channels(over);
    let blend = |b: u32, o: u32| (b * (255 - alpha) + o * alpha + 127) / 255;
    blend(br, or) | blend(bg, og) << 8 | blend(bb, ob) << 16
}

/// A COLORREF (0x00BBGGRR) as a pixel of a 32-bit bitmap (0x00RRGGBB).
pub const fn to_pixel(color: u32) -> u32 {
    (color & 0xFF) << 16 | (color & 0xFF00) | (color >> 16) & 0xFF
}

/// BeginPaint/EndPaint as a scope.
pub struct Paint {
    hwnd: HWND,
    info: PAINTSTRUCT,
    pub hdc: HDC,
}

impl Paint {
    pub fn begin(hwnd: HWND) -> Self {
        let mut info: PAINTSTRUCT = unsafe { std::mem::zeroed() };
        let hdc = unsafe { BeginPaint(hwnd, &mut info) };
        Self { hwnd, info, hdc }
    }

    /// The part of the window that needs painting.
    pub fn dirty(&self) -> RECT {
        self.info.rcPaint
    }
}

impl Drop for Paint {
    fn drop(&mut self) {
        unsafe { EndPaint(self.hwnd, &self.info) };
    }
}

/// Fills a rectangle with a solid color (the classic opaque-text trick: one call, no brush).
pub fn fill(hdc: HDC, bounds: &RECT, color: u32) {
    if bounds.right <= bounds.left || bounds.bottom <= bounds.top {
        return;
    }
    unsafe {
        SetBkColor(hdc, color);
        ExtTextOutW(hdc, 0, 0, ETO_OPAQUE, bounds, null(), 0, null());
    }
}

/// A one-pixel outline just inside `bounds`.
pub fn frame(hdc: HDC, bounds: &RECT, color: u32) {
    let RECT { left, top, right, bottom } = *bounds;
    fill(hdc, &RECT { left, top, right, bottom: top + 1 }, color);
    fill(hdc, &RECT { left, top: bottom - 1, right, bottom }, color);
    fill(hdc, &RECT { left, top, right: left + 1, bottom }, color);
    fill(hdc, &RECT { left: right - 1, top, right, bottom }, color);
}

thread_local! {
    static WIDE: RefCell<Vec<u16>> = const { RefCell::new(Vec::new()) };
}

/// Runs `body` with `text` as UTF-16, reusing one conversion buffer per thread.
///
/// The slice handed out is followed by a NUL in memory, so its pointer is valid even for
/// empty text: some text APIs read the string even when told its length is zero.
pub fn with_wide<R>(text: &str, body: impl FnOnce(&[u16]) -> R) -> R {
    WIDE.with(|buffer| match buffer.try_borrow_mut() {
        Ok(mut buffer) => {
            buffer.clear();
            buffer.extend(text.encode_utf16());
            buffer.push(0);
            let length = buffer.len() - 1;
            body(&buffer[..length])
        }
        // Re-entered while a conversion is in use: fall back to a temporary.
        Err(_) => {
            let wide = ftm_core::win::to_wide(text);
            body(&wide[..wide.len() - 1])
        }
    })
}

pub fn set_text_style(hdc: HDC, color: u32) {
    unsafe {
        SetBkMode(hdc, TRANSPARENT as i32);
        SetTextColor(hdc, color);
    }
}

/// Fills `cell` with `back` and draws `wide` clipped to it, in a single call, so the cell
/// never shows a half-painted state.
pub fn text_cell(hdc: HDC, cell: &RECT, x: i32, y: i32, wide: &[u16], back: u32) {
    unsafe {
        SetBkColor(hdc, back);
        ExtTextOutW(hdc, x, y, ETO_OPAQUE | ETO_CLIPPED, cell, wide.as_ptr(), wide.len() as u32, null());
    }
}

/// DrawText with the given DT_ flags (prefix characters are never interpreted).
pub fn draw_text(hdc: HDC, text: &str, bounds: &RECT, flags: u32) -> i32 {
    let mut bounds = *bounds;
    with_wide(text, |wide| unsafe { DrawTextW(hdc, wide.as_ptr(), wide.len() as i32, &mut bounds, flags | DT_NOPREFIX) })
}

pub fn text_width(hdc: HDC, text: &str) -> i32 {
    with_wide(text, |wide| wide_width(hdc, wide))
}

pub fn wide_width(hdc: HDC, wide: &[u16]) -> i32 {
    let mut size = SIZE { cx: 0, cy: 0 };
    unsafe { GetTextExtentPoint32W(hdc, wide.as_ptr(), wide.len() as i32, &mut size) };
    size.cx
}

/// How many leading characters of `wide` fit in `width` pixels.
pub fn fit_count(hdc: HDC, wide: &[u16], width: i32) -> usize {
    let mut fit = 0i32;
    let mut size = SIZE { cx: 0, cy: 0 };
    unsafe { GetTextExtentExPointW(hdc, wide.as_ptr(), wide.len() as i32, width.max(0), &mut fit, null_mut(), &mut size) };
    (fit.max(0) as usize).min(wide.len())
}

/// A top-down 32-bit bitmap with its own device context. It only grows, so painting the
/// same windows again allocates nothing; `release` gives the memory back.
pub struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    bits: *mut u32,
    width: i32,
    height: i32,
}

impl Default for Canvas {
    fn default() -> Self {
        Self::new()
    }
}

impl Canvas {
    pub const fn new() -> Self {
        Self { dc: null_mut(), bitmap: null_mut(), previous: null_mut(), bits: null_mut(), width: 0, height: 0 }
    }

    /// Makes the canvas at least `width` by `height`. Returns false if that failed.
    pub fn ensure(&mut self, width: i32, height: i32) -> bool {
        if width <= self.width && height <= self.height && !self.bitmap.is_null() {
            return true;
        }

        let (width, height) = (width.max(self.width).max(1), height.max(self.height).max(1));
        self.release();
        let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            let mut bits: *mut c_void = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if dc.is_null() || bitmap.is_null() || bits.is_null() {
                if !bitmap.is_null() {
                    DeleteObject(bitmap);
                }
                if !dc.is_null() {
                    DeleteDC(dc);
                }
                return false;
            }
            self.previous = SelectObject(dc, bitmap);
            self.dc = dc;
            self.bitmap = bitmap;
            self.bits = bits.cast();
        }
        self.width = width;
        self.height = height;
        true
    }

    pub fn dc(&self) -> HDC {
        self.dc
    }

    /// Pixels per row of the underlying bitmap (at least the width last asked for).
    pub fn stride(&self) -> usize {
        self.width as usize
    }

    /// The bitmap's pixels as 0x00RRGGBB, row by row from the top.
    pub fn pixels(&mut self) -> &mut [u32] {
        if self.bits.is_null() {
            return &mut [];
        }
        // SAFETY: the bitmap holds exactly width * height 32-bit pixels and lives until release().
        unsafe { std::slice::from_raw_parts_mut(self.bits, self.width as usize * self.height as usize) }
    }

    /// Copies the canvas's top-left `width` by `height` pixels to `target` at (x, y).
    pub fn blit(&self, target: HDC, x: i32, y: i32, width: i32, height: i32) {
        unsafe { BitBlt(target, x, y, width, height, self.dc, 0, 0, SRCCOPY) };
    }

    pub fn release(&mut self) {
        unsafe {
            if !self.dc.is_null() {
                SelectObject(self.dc, self.previous);
                DeleteDC(self.dc);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
        }
        // Field by field: assigning a whole new Canvas would drop this one, and its Drop
        // calls release() again.
        self.dc = std::ptr::null_mut();
        self.bitmap = std::ptr::null_mut();
        self.previous = std::ptr::null_mut();
        self.bits = std::ptr::null_mut();
        self.width = 0;
        self.height = 0;
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_helpers() {
        assert_eq!(rgb(1, 2, 3), 0x0003_0201);
        assert_eq!(to_pixel(rgb(0x11, 0x22, 0x33)), 0x0011_2233);
        assert_eq!(mix(rgb(0, 0, 0), rgb(255, 255, 255), 255), rgb(255, 255, 255));
        assert_eq!(mix(rgb(10, 20, 30), rgb(200, 100, 50), 0), rgb(10, 20, 30));
        assert_eq!(mix(rgb(0, 0, 0), rgb(255, 255, 255), 128), rgb(128, 128, 128));
    }

    #[test]
    fn canvas_grows_and_keeps_its_size() {
        let mut canvas = Canvas::new();
        assert!(canvas.pixels().is_empty());
        assert!(canvas.ensure(40, 20));
        assert_eq!(canvas.pixels().len(), 800);
        canvas.pixels()[0] = 0x00AB_CDEF;
        assert!(canvas.ensure(10, 10));
        assert_eq!(canvas.stride(), 40);
        assert_eq!(canvas.pixels()[0], 0x00AB_CDEF);
        assert!(canvas.ensure(50, 10));
        assert_eq!((canvas.stride(), canvas.pixels().len()), (50, 1000));
        canvas.release();
        assert!(canvas.pixels().is_empty());
    }
}
