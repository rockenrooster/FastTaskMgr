//! GDI helpers: colors, text, and the shared off-screen bitmap custom-painted windows
//! compose into before one blit to the screen (flicker-free without a buffer per window).

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, INVALID_HANDLE_VALUE, RECT, SIZE};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DT_NOPREFIX, DeleteDC, DeleteObject,
    DrawTextW, ETO_CLIPPED, ETO_OPAQUE, EndPaint, ExtTextOutW, GetTextExtentExPointW, GetTextExtentPoint32W, HBITMAP, HDC, HGDIOBJ, PAINTSTRUCT,
    SRCCOPY, SelectObject, SetBkColor, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::System::Memory::{CreateFileMappingW, PAGE_READWRITE};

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

/// One block of pixel memory seen through a few top-down 32-bit bitmaps, one per window
/// width. Windows paint in turn, so they can share the memory, and each still gets as many
/// rows at a time as its own width leaves room for: one bitmap for all of them would have to
/// be as wide as the widest window and as tall as the narrowest one needs. `release` gives
/// the memory back.
pub struct Canvas {
    memory: HANDLE,
    dc: HDC,
    previous: HGDIOBJ,
    /// The one selected into `dc` is last.
    bitmaps: Vec<Strip>,
}

struct Strip {
    bitmap: HBITMAP,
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
    /// 256K pixels are one megabyte.
    pub const PIXELS: i32 = 256 * 1024;
    /// Enough for the main window and the custom windows of one page.
    const MAX_BITMAPS: usize = 5;

    pub const fn new() -> Self {
        Self { memory: null_mut(), dc: null_mut(), previous: null_mut(), bitmaps: Vec::new() }
    }

    /// Switches to a bitmap exactly `width` pixels wide and returns its height, or None when
    /// it cannot be created. What was drawn before is lost.
    pub fn select(&mut self, width: i32) -> Option<i32> {
        if !(1..=Self::PIXELS).contains(&width) {
            return None;
        }
        if let Some(index) = self.bitmaps.iter().position(|strip| strip.width == width) {
            self.bitmaps[index..].rotate_left(1);
        } else if let Some(strip) = self.create(width) {
            if self.bitmaps.len() == Self::MAX_BITMAPS {
                // The least recently used one. It is not selected: the last one is.
                unsafe { DeleteObject(self.bitmaps.remove(0).bitmap) };
            }
            self.bitmaps.push(strip);
        } else {
            self.release();
            return None;
        }

        let strip = self.bitmaps.last()?;
        let replaced = unsafe { SelectObject(self.dc, strip.bitmap) };
        if self.previous.is_null() {
            self.previous = replaced;
        }
        Some(strip.height)
    }

    fn create(&mut self, width: i32) -> Option<Strip> {
        let height = Self::PIXELS / width;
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
            if self.memory.is_null() {
                self.memory = CreateFileMappingW(INVALID_HANDLE_VALUE, null(), PAGE_READWRITE, 0, Self::PIXELS as u32 * 4, null());
            }
            if self.dc.is_null() {
                self.dc = CreateCompatibleDC(null_mut());
            }
            if self.memory.is_null() || self.dc.is_null() {
                return None;
            }
            let mut bits: *mut c_void = null_mut();
            let bitmap = CreateDIBSection(self.dc, &info, DIB_RGB_COLORS, &mut bits, self.memory, 0);
            if bitmap.is_null() {
                return None;
            }
            if bits.is_null() {
                DeleteObject(bitmap);
                return None;
            }
            Some(Strip { bitmap, bits: bits.cast(), width, height })
        }
    }

    pub fn dc(&self) -> HDC {
        self.dc
    }

    /// The selected bitmap's pixels as 0x00RRGGBB, row by row from the top, without gaps.
    pub fn pixels(&mut self) -> &mut [u32] {
        match self.bitmaps.last() {
            // SAFETY: the bitmap holds exactly width * height 32-bit pixels and lives until it
            // leaves the list. The other bitmaps' views of the memory are not used meanwhile.
            Some(strip) => unsafe { std::slice::from_raw_parts_mut(strip.bits, strip.width as usize * strip.height as usize) },
            None => &mut [],
        }
    }

    /// Copies the canvas's top-left `width` by `height` pixels to `target` at (x, y).
    pub fn blit(&self, target: HDC, x: i32, y: i32, width: i32, height: i32) {
        unsafe { BitBlt(target, x, y, width, height, self.dc, 0, 0, SRCCOPY) };
    }

    pub fn release(&mut self) {
        unsafe {
            if !self.dc.is_null() {
                if !self.previous.is_null() {
                    SelectObject(self.dc, self.previous);
                }
                DeleteDC(self.dc);
            }
            for strip in self.bitmaps.drain(..) {
                DeleteObject(strip.bitmap);
            }
            if !self.memory.is_null() {
                CloseHandle(self.memory);
            }
        }
        self.memory = null_mut();
        self.dc = null_mut();
        self.previous = null_mut();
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
    fn every_width_gets_the_whole_canvas_memory() {
        let mut canvas = Canvas::new();
        assert!(canvas.pixels().is_empty());
        assert_eq!(canvas.select(0), None);
        for width in [2542, 200, 2142, 1, 30_000, 7, 8, 9, 200, Canvas::PIXELS] {
            let height = canvas.select(width).expect("a bitmap");
            assert_eq!(height, Canvas::PIXELS / width);
            assert_eq!(canvas.pixels().len(), (width * height) as usize);
            assert!(canvas.bitmaps.len() <= Canvas::MAX_BITMAPS);
            // GDI draws where the slice says the pixels are.
            canvas.pixels().fill(0);
            fill(canvas.dc(), &RECT { left: width - 1, top: height - 1, right: width, bottom: height }, rgb(1, 2, 3));
            unsafe { windows_sys::Win32::Graphics::Gdi::GdiFlush() };
            assert_eq!(canvas.pixels().last(), Some(&0x0001_0203));
            assert_eq!(canvas.pixels().iter().filter(|pixel| **pixel != 0).count(), 1);
        }
        assert_eq!(canvas.select(Canvas::PIXELS + 1), None);
        canvas.release();
        assert!(canvas.pixels().is_empty());
        assert!(canvas.select(100).is_some());
    }
}
