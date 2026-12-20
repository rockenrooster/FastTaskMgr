//! Colors, fonts and sizes. Layout sizes in this app are written for 100% scaling and
//! converted per window DPI, so the window stays sharp when it moves between monitors.

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::{
    COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, CreateCompatibleDC, CreateFontIndirectW, CreateSolidBrush, DT_CALCRECT, DT_SINGLELINE, DeleteDC, DeleteObject,
    DrawTextW, FW_BOLD, FW_NORMAL, GetDC, GetSysColor, GetTextMetricsW, HBRUSH, HFONT, LOGFONTW, ReleaseDC, SelectObject, TEXTMETRICW,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::UI::Controls::SetWindowTheme;
use windows_sys::Win32::UI::HiDpi::{GetSystemMetricsForDpi, SystemParametersInfoForDpi};
use windows_sys::Win32::UI::WindowsAndMessaging::{NONCLIENTMETRICSW, SM_CXVSCROLL, SPI_GETNONCLIENTMETRICS};
use windows_sys::w;

use super::gdi::rgb;
use ftm_core::win::registry::{Hive, RegKey, View};

#[derive(Clone, Copy)]
pub struct Theme {
    pub dark: bool,
    /// Page background.
    pub back: u32,
    /// Background of lists, fields and buttons.
    pub panel: u32,
    pub fore: u32,
    /// Secondary text.
    pub dim: u32,
    pub border: u32,
    /// Table grid lines.
    pub grid: u32,
    /// Hovered row, tile or button.
    pub hover: u32,
    pub pressed: u32,
    /// Selected tile or navigation item.
    pub selected: u32,
    pub accent: u32,
    /// Selected table row: the system's selection colors.
    pub highlight: u32,
    pub highlight_text: u32,
    pub danger: u32,
    pub danger_hover: u32,
    pub danger_pressed: u32,
    pub back_brush: HBRUSH,
    pub panel_brush: HBRUSH,
}

impl Theme {
    /// Builds the theme for a setting of "System", "Light" or "Dark".
    pub fn resolve(setting: &str) -> Theme {
        let dark = setting.eq_ignore_ascii_case("Dark") || (setting.eq_ignore_ascii_case("System") && system_prefers_dark());
        let (back, panel) = if dark { (rgb(32, 32, 32), rgb(42, 42, 42)) } else { (rgb(255, 255, 255), rgb(247, 247, 247)) };
        Theme {
            dark,
            back,
            panel,
            fore: if dark { rgb(245, 245, 245) } else { rgb(24, 24, 24) },
            dim: if dark { rgb(160, 160, 160) } else { rgb(105, 105, 105) },
            border: if dark { rgb(78, 78, 78) } else { rgb(204, 204, 204) },
            grid: if dark { rgb(56, 56, 56) } else { rgb(236, 236, 236) },
            hover: if dark { rgb(56, 64, 76) } else { rgb(226, 238, 252) },
            pressed: if dark { rgb(30, 60, 96) } else { rgb(190, 218, 244) },
            selected: if dark { rgb(40, 78, 122) } else { rgb(204, 228, 247) },
            accent: rgb(0, 120, 215),
            highlight: unsafe { GetSysColor(COLOR_HIGHLIGHT) },
            highlight_text: unsafe { GetSysColor(COLOR_HIGHLIGHTTEXT) },
            danger: rgb(122, 28, 28),
            danger_hover: rgb(156, 38, 38),
            danger_pressed: rgb(92, 18, 18),
            back_brush: unsafe { CreateSolidBrush(back) },
            panel_brush: unsafe { CreateSolidBrush(panel) },
        }
    }

    /// Releases the brushes. Call only once nothing can still paint with them.
    pub fn destroy(self) {
        unsafe {
            DeleteObject(self.back_brush);
            DeleteObject(self.panel_brush);
        }
    }
}

// uxtheme exports these by ordinal only. They have been stable since Windows 10 1903 and
// are what makes menus, scroll bars and list headers follow dark mode; when any is missing
// the affected parts simply stay light.
struct DarkModeApi {
    should_apps_use_dark_mode: Option<unsafe extern "system" fn() -> u8>,
    allow_dark_mode_for_window: Option<unsafe extern "system" fn(HWND, u8) -> u8>,
    set_preferred_app_mode: Option<unsafe extern "system" fn(i32) -> i32>,
    flush_menu_themes: Option<unsafe extern "system" fn()>,
}

fn dark_mode_api() -> &'static DarkModeApi {
    static API: OnceLock<DarkModeApi> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let mut module = GetModuleHandleW(w!("uxtheme.dll"));
        if module.is_null() {
            module = LoadLibraryW(w!("uxtheme.dll"));
        }
        let by_ordinal = |ordinal: usize| if module.is_null() { None } else { GetProcAddress(module, ordinal as *const u8) };
        // SAFETY: the signatures are those of the functions behind these ordinals.
        DarkModeApi {
            should_apps_use_dark_mode: by_ordinal(132).map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, unsafe extern "system" fn() -> u8>(f)),
            allow_dark_mode_for_window: by_ordinal(133).map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, unsafe extern "system" fn(HWND, u8) -> u8>(f)),
            set_preferred_app_mode: by_ordinal(135).map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, unsafe extern "system" fn(i32) -> i32>(f)),
            flush_menu_themes: by_ordinal(136).map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, unsafe extern "system" fn()>(f)),
        }
    })
}

/// True when Windows is set to dark mode for apps.
pub fn system_prefers_dark() -> bool {
    if let Some(should) = dark_mode_api().should_apps_use_dark_mode {
        return unsafe { should() } != 0;
    }
    RegKey::open(Hive::CurrentUser, r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", View::Default, false)
        .and_then(|key| key.get_u32("AppsUseLightTheme"))
        == Some(0)
}

/// Tells Windows which mode popup menus (and other system-drawn parts) should use.
pub fn set_app_mode(setting: &str) {
    const ALLOW_DARK: i32 = 1; // follow the system
    const FORCE_DARK: i32 = 2;
    const FORCE_LIGHT: i32 = 3;
    let api = dark_mode_api();
    if let Some(set_mode) = api.set_preferred_app_mode {
        let mode = if setting.eq_ignore_ascii_case("Dark") {
            FORCE_DARK
        } else if setting.eq_ignore_ascii_case("Light") {
            FORCE_LIGHT
        } else {
            ALLOW_DARK
        };
        unsafe { set_mode(mode) };
        if let Some(flush) = api.flush_menu_themes {
            unsafe { flush() };
        }
    }
}

/// Dark or light title bar.
pub fn style_frame(hwnd: HWND, dark: bool) {
    let value = dark as i32;
    unsafe { DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE as u32, (&value as *const i32).cast::<c_void>(), 4) };
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ControlStyle {
    /// Lists, scroll bars, check boxes.
    Explorer,
    /// Text fields and drop-down lists.
    Field,
    /// List headers.
    Header,
}

/// Switches a system control between its light and dark visual style.
pub fn style_control(hwnd: HWND, dark: bool, style: ControlStyle) {
    if let Some(allow) = dark_mode_api().allow_dark_mode_for_window {
        unsafe { allow(hwnd, dark as u8) };
    }
    let name = match (style, dark) {
        (ControlStyle::Explorer, true) => w!("DarkMode_Explorer"),
        (ControlStyle::Explorer, false) => w!("Explorer"),
        (ControlStyle::Field, true) => w!("DarkMode_CFD"),
        (ControlStyle::Field, false) => std::ptr::null(),
        (ControlStyle::Header, true) => w!("DarkMode_ItemsView"),
        (ControlStyle::Header, false) => w!("ItemsView"),
    };
    unsafe { SetWindowTheme(hwnd, name, std::ptr::null()) };
}

/// Fonts and sizes for one DPI.
#[derive(Clone, Copy)]
pub struct Metrics {
    pub dpi: u32,
    /// The system's message font (Segoe UI 9 pt).
    pub font: HFONT,
    pub bold: HFONT,
    /// Page titles: 16 pt bold.
    pub title: HFONT,
    /// Performance detail titles: 20 pt.
    pub large: HFONT,
    /// Statistic values: 10 pt.
    pub value: HFONT,
    /// The system icon font (check marks).
    pub icon: HFONT,
    /// Line heights of the fonts above.
    pub line: i32,
    pub bold_line: i32,
    pub large_line: i32,
    pub value_line: i32,
    /// Width of a vertical scroll bar.
    pub scroll_bar: i32,
}

impl Metrics {
    pub fn create(dpi: u32) -> Metrics {
        let dpi = dpi.max(96);
        let mut metrics: NONCLIENTMETRICSW = unsafe { std::mem::zeroed() };
        metrics.cbSize = size_of::<NONCLIENTMETRICSW>() as u32;
        let mut base = if unsafe { SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS, metrics.cbSize, (&mut metrics as *mut NONCLIENTMETRICSW).cast(), 0, dpi) } != 0 {
            metrics.lfMessageFont
        } else {
            let mut fallback: LOGFONTW = unsafe { std::mem::zeroed() };
            fallback.lfHeight = -((9 * dpi as i32 + 36) / 72);
            for (slot, unit) in fallback.lfFaceName.iter_mut().zip("Segoe UI".encode_utf16()) {
                *slot = unit;
            }
            fallback
        };
        base.lfWeight = FW_NORMAL as i32;

        let make = |points: i32, bold: bool| {
            let mut font = base;
            // Sizes are relative to the 9 pt base, so they follow the system's own font size.
            font.lfHeight = (base.lfHeight * points - if base.lfHeight < 0 { 4 } else { -4 }) / 9;
            font.lfWeight = if bold { FW_BOLD as i32 } else { FW_NORMAL as i32 };
            unsafe { CreateFontIndirectW(&font) }
        };
        let (font, bold, title, large, value) = (make(9, false), make(9, true), make(16, true), make(20, false), make(10, false));
        let icon = {
            let mut icon_font = base;
            icon_font.lfHeight = (base.lfHeight * 10 - if base.lfHeight < 0 { 4 } else { -4 }) / 9;
            icon_font.lfWeight = FW_NORMAL as i32;
            icon_font.lfFaceName = [0; 32];
            for (slot, unit) in icon_font.lfFaceName.iter_mut().zip("Segoe MDL2 Assets".encode_utf16()) {
                *slot = unit;
            }
            unsafe { CreateFontIndirectW(&icon_font) }
        };

        let screen = unsafe { GetDC(null_mut()) };
        let line_height = |font: HFONT| {
            let mut text: TEXTMETRICW = unsafe { std::mem::zeroed() };
            unsafe {
                let previous = SelectObject(screen, font);
                GetTextMetricsW(screen, &mut text);
                SelectObject(screen, previous);
            }
            text.tmHeight.max(1)
        };
        let result = Metrics {
            dpi,
            font,
            bold,
            title,
            large,
            value,
            icon,
            line: line_height(font),
            bold_line: line_height(bold),
            large_line: line_height(large),
            value_line: line_height(value),
            scroll_bar: unsafe { GetSystemMetricsForDpi(SM_CXVSCROLL, dpi) },
        };
        unsafe { ReleaseDC(null_mut(), screen) };
        result
    }

    /// Releases the fonts. Call only after every control has been given the new ones.
    pub fn destroy(self) {
        for font in [self.font, self.bold, self.title, self.large, self.value, self.icon] {
            unsafe { DeleteObject(font) };
        }
    }

    /// A size written for 100% scaling, in pixels at this DPI.
    pub fn px(&self, value: i32) -> i32 {
        (value * self.dpi as i32 + 48) / 96
    }
}

/// Lays out one word in the UI font, on a device context of its own. The first DrawText of a
/// process maps the system's font cache and sets up text shaping, which takes about 3 ms.
pub fn warm_up_text() {
    let metrics = Metrics::create(96);
    let word = w!("Processes");
    let mut bounds = RECT { left: 0, top: 0, right: 200, bottom: 40 };
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        let previous = SelectObject(dc, metrics.font);
        DrawTextW(dc, word, -1, &mut bounds, DT_CALCRECT | DT_SINGLELINE);
        SelectObject(dc, previous);
        DeleteDC(dc);
    }
    metrics.destroy();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_scale_with_dpi() {
        let at = |dpi: u32, value: i32| Metrics { dpi, ..Metrics::create(96) }.px(value);
        assert_eq!(at(96, 180), 180);
        assert_eq!(at(120, 180), 225);
        assert_eq!(at(144, 34), 51);
        assert_eq!(at(192, 7), 14);
        assert_eq!(at(120, 1), 1);
    }

    #[test]
    fn fonts_grow_with_dpi_and_size() {
        let normal = Metrics::create(96);
        let scaled = Metrics::create(192);
        assert!(normal.line >= 12 && normal.line <= 24, "{}", normal.line);
        assert!(scaled.line > normal.line);
        assert!(normal.value_line >= normal.line);
        assert!(normal.large_line > normal.value_line);
        normal.destroy();
        scaled.destroy();
    }

    #[test]
    fn explicit_settings_do_not_depend_on_the_system() {
        let dark = Theme::resolve("Dark");
        let light = Theme::resolve("light");
        assert!(dark.dark && !light.dark);
        assert_ne!(dark.back, light.back);
        dark.destroy();
        light.destroy();
    }
}
