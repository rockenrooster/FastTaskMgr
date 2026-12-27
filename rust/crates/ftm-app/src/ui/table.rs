//! The virtual table every list page uses: a system list view in owner-data mode whose rows
//! are painted here with plain GDI.
//!
//! The list view's own (themed) row drawing costs several times more than the text output
//! itself, so rows are drawn from the custom-draw notification and the default drawing is
//! skipped. On refresh only the visible rows whose text changed are repainted: between
//! ticks most rows are identical, and repainting them was the bulk of the UI thread's work.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{GetDC, GetStockObject, HDC, InvalidateRect, ReleaseDC, SelectObject, SetTextColor, UpdateWindow, ValidateRect, WHITE_BRUSH};
use windows_sys::Win32::UI::Controls::{
    CDDS_ITEMPREPAINT, CDDS_PREPAINT, CDRF_DODEFAULT, CDRF_NOTIFYITEMDRAW, CDRF_SKIPDEFAULT, HDF_SORTDOWN, HDF_SORTUP, HDI_FORMAT, HDITEMW, HDM_GETITEMW,
    HDM_SETITEMW, LVCF_FMT, LVCF_TEXT, LVCF_WIDTH, LVCFMT_LEFT, LVCOLUMNW, LVFI_PARTIAL, LVFI_STRING, LVHITTESTINFO, LVIF_STATE, LVIF_TEXT, LVIR_BOUNDS, LVIS_FOCUSED, LVIS_SELECTED,
    LVITEMW, LVM_ENSUREVISIBLE, LVM_GETCOLUMNWIDTH, LVM_GETCOUNTPERPAGE, LVM_GETHEADER, LVM_GETITEMRECT, LVM_GETITEMSTATE, LVM_GETNEXTITEM, LVM_GETTOPINDEX,
    LVM_INSERTCOLUMNW, LVM_SCROLL, LVM_SETBKCOLOR, LVM_SETCOLUMNWIDTH, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMCOUNT, LVM_SETITEMSTATE, LVM_SETSELECTIONMARK, LVM_SETTEXTBKCOLOR,
    LVM_SETTEXTCOLOR, LVM_SUBITEMHITTEST, LVN_COLUMNCLICK, LVN_GETDISPINFOW, LVN_KEYDOWN, LVN_ODFINDITEMW, LVNI_SELECTED, LVS_EX_DOUBLEBUFFER,
    LVS_EX_FULLROWSELECT, LVS_OWNERDATA, LVS_REPORT, LVS_SHOWSELALWAYS, LVSICF_NOINVALIDATEALL, LVSICF_NOSCROLL, NM_CUSTOMDRAW, NMCUSTOMDRAW, NMHDR, NMLISTVIEW,
    NMLVCUSTOMDRAW, NMLVDISPINFOW, NMLVFINDITEMW, NMLVKEYDOWN, WM_MOUSELEAVE,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetDoubleClickTime, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_DELETE};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetScrollPos, PostMessageW, SB_HORZ, WM_APP, WM_HSCROLL, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_NCDESTROY, WM_NOTIFY, WM_RBUTTONDOWN, WM_WINDOWPOSCHANGED, WS_CHILD, WS_EX_CLIENTEDGE, WS_TABSTOP,
    WS_VISIBLE,
};
use windows_sys::w;

use super::gdi::{fill, fit_count, text_cell, wide_width};
use super::theme::{ControlStyle, style_control};
use super::win::{client_size, create_control, send, set_font, x_of, y_of};
use crate::app::app;
use ftm_core::win::{fold_case, from_wide_ptr, starts_with_folded, to_wide};

/// Sent by the list's own window procedure to itself.
const WM_RESTORE_SCROLL: u32 = WM_APP + 100;

pub struct Column {
    pub title: &'static str,
    /// Width at 100% scaling.
    pub width: i32,
    /// The first click sorts largest-first (numeric activity columns).
    pub descending_first: bool,
}

pub const fn column(title: &'static str, width: i32) -> Column {
    Column { title, width, descending_first: false }
}

pub const fn column_desc(title: &'static str, width: i32) -> Column {
    Column { title, width, descending_first: true }
}

/// The rows a table shows. Implemented by each page over its own (filtered, sorted) data.
pub trait TableSource {
    fn row_count(&self) -> usize;
    /// Appends the text of one cell.
    fn cell(&self, row: usize, column: usize, out: &mut String);
    /// An identity that survives re-sorting and refreshes, used to keep the selection.
    fn key(&self, row: usize) -> u64;
}

/// What a notification from the list view meant for the page.
pub enum TableNotify {
    /// Not a message this table handles.
    NotMine,
    /// Handled; return this from the window procedure.
    Result(LRESULT),
    /// The user clicked a header: re-sort, then call [`Table::refresh`].
    SortChanged,
    /// Delete was pressed with rows selected.
    DeletePressed,
}

pub struct Table {
    hwnd: HWND,
    header: HWND,
    columns: &'static [Column],
    sort_column: Cell<usize>,
    sort_descending: Cell<bool>,
    count: Cell<usize>,
    hot: Cell<i32>,
    tracking_leave: Cell<bool>,
    // The native list view occasionally scrolls itself while content churns, so the current
    // scroll position cannot be trusted as the user's intent. Track intent from real input
    // and re-assert it on refresh.
    user_horizontal_scroll: Cell<i32>,
    // After a click the list view waits out the double-click time and then scrolls the focused
    // row into view. When a refresh has moved the clicked row by then, the whole list would jump
    // after it, so the row is only given the focus again once that has passed.
    clicked: Cell<Option<Instant>>,
    focus_due: Cell<bool>,
    widths: RefCell<Vec<i32>>,
    /// First visible row at the last refresh, and a hash of each visible cell's text, row by row.
    painted: RefCell<(usize, Vec<u64>)>,
    text: RefCell<String>,
    wide: RefCell<Vec<u16>>,
    display: RefCell<Vec<u16>>,
}

impl Table {
    pub fn create(parent: HWND, id: i32, columns: &'static [Column]) -> Rc<Table> {
        // A border around the list, as in the .NET app (ListView's default Fixed3D border).
        // Grid lines are drawn with the rows.
        let hwnd = create_control(
            w!("SysListView32"),
            "",
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS,
            WS_EX_CLIENTEDGE,
            parent,
            id,
        );
        send(hwnd, LVM_SETEXTENDEDLISTVIEWSTYLE, 0, (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize);
        let metrics = app().metrics.get();
        set_font(hwnd, metrics.font);

        for (index, column) in columns.iter().enumerate() {
            let mut title = to_wide(column.title);
            let item = LVCOLUMNW {
                mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT,
                fmt: LVCFMT_LEFT,
                cx: metrics.px(column.width),
                pszText: title.as_mut_ptr(),
                ..unsafe { std::mem::zeroed() }
            };
            send(hwnd, LVM_INSERTCOLUMNW, index, &item as *const LVCOLUMNW as isize);
        }

        let table = Rc::new(Table {
            hwnd,
            header: send(hwnd, LVM_GETHEADER, 0, 0) as HWND,
            columns,
            sort_column: Cell::new(0),
            sort_descending: Cell::new(false),
            count: Cell::new(0),
            hot: Cell::new(-1),
            tracking_leave: Cell::new(false),
            user_horizontal_scroll: Cell::new(0),
            clicked: Cell::new(None),
            focus_due: Cell::new(false),
            widths: RefCell::new(vec![0; columns.len()]),
            painted: RefCell::new((0, Vec::new())),
            text: RefCell::new(String::new()),
            wide: RefCell::new(Vec::with_capacity(256)),
            display: RefCell::new(Vec::with_capacity(256)),
        });
        // The page that owns the table outlives the list view, so the pointer stays valid
        // for as long as the subclass is installed.
        unsafe { SetWindowSubclass(hwnd, Some(list_proc), 1, Rc::as_ptr(&table) as usize) };
        table.apply_theme();
        table.update_header_arrows();
        table
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn sort_column(&self) -> usize {
        self.sort_column.get()
    }

    pub fn sort_descending(&self) -> bool {
        self.sort_descending.get()
    }

    pub fn sort_column_title(&self) -> &'static str {
        self.columns[self.sort_column.get()].title
    }

    /// Restores a saved sort. Unknown column titles are ignored.
    pub fn set_sort(&self, column_title: &str, descending: bool) {
        if let Some(index) = self.columns.iter().position(|column| column.title.eq_ignore_ascii_case(column_title)) {
            self.sort_column.set(index);
            self.sort_descending.set(descending);
            self.update_header_arrows();
        }
    }

    fn update_header_arrows(&self) {
        for index in 0..self.columns.len() {
            let mut item: HDITEMW = unsafe { std::mem::zeroed() };
            item.mask = HDI_FORMAT;
            if send(self.header, HDM_GETITEMW, index, &mut item as *mut HDITEMW as isize) == 0 {
                continue;
            }
            item.fmt &= !(HDF_SORTUP | HDF_SORTDOWN);
            if index == self.sort_column.get() {
                item.fmt |= if self.sort_descending.get() { HDF_SORTDOWN } else { HDF_SORTUP };
            }
            send(self.header, HDM_SETITEMW, index, &item as *const HDITEMW as isize);
        }
    }

    /// Indexes of the selected rows, in order.
    pub fn selected_rows(&self) -> Vec<usize> {
        let mut rows = Vec::new();
        let mut index = -1isize;
        loop {
            index = send(self.hwnd, LVM_GETNEXTITEM, index as usize, LVNI_SELECTED as isize);
            if index < 0 {
                return rows;
            }
            rows.push(index as usize);
        }
    }

    pub fn first_selected(&self) -> Option<usize> {
        let index = send(self.hwnd, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize);
        (index >= 0).then_some(index as usize)
    }

    /// Keys of the selected rows. Call before the page replaces or re-sorts its data, then
    /// pass the result to [`Table::refresh`].
    pub fn selected_keys(&self, source: &dyn TableSource) -> Vec<u64> {
        let count = source.row_count();
        self.selected_rows().into_iter().filter(|row| *row < count).map(|row| source.key(row)).collect()
    }

    /// Shows the source's current rows: keeps the selection on the same items and the
    /// horizontal scroll where the user left it, and repaints only what changed.
    pub fn refresh(&self, source: &dyn TableSource, selected_keys: Vec<u64>) {
        let count = source.row_count();
        let horizontal_scroll = self.user_horizontal_scroll.get();
        // WM_SETREDRAW is not used to hold the control's own painting back: switching it on
        // again lays out and repaints the header and the frame, which costs more than the rows.
        if self.count.replace(count) != count {
            // NOSCROLL: otherwise a count change scrolls the focused item into view,
            // flashing the viewport back to the first column.
            send(self.hwnd, LVM_SETITEMCOUNT, count, (LVSICF_NOSCROLL | LVSICF_NOINVALIDATEALL) as isize);
        }
        let moved = self.restore_selection(source, selected_keys);
        self.restore_horizontal_scroll(horizontal_scroll);
        self.repaint_changed_cells(source, &moved);
    }

    /// Puts the selection back on the same items. Returns the rows that gained or lost it.
    fn restore_selection(&self, source: &dyn TableSource, selected_keys: Vec<u64>) -> Vec<usize> {
        let before = self.selected_rows();
        let after = selected_positions(source, selected_keys);
        let settled = self.clicked.get().is_none_or(|at| at.elapsed() > Duration::from_millis(unsafe { GetDoubleClickTime() } as u64 + 100));
        // Touch the native selection only when it moved; each change invalidates rows.
        if before == after {
            if settled {
                self.give_focus();
            }
            return Vec::new();
        }

        unsafe { UpdateWindow(self.hwnd) };
        self.set_item_state(usize::MAX, 0, LVIS_SELECTED | LVIS_FOCUSED);
        for row in &after {
            self.set_item_state(*row, LVIS_SELECTED, LVIS_SELECTED);
        }
        self.focus_due.set(true);
        if settled {
            self.give_focus();
        }
        // Shift+click and Shift+arrow select from the mark, which is a row index as well.
        send(self.hwnd, LVM_SETSELECTIONMARK, 0, after.first().map_or(-1, |row| *row as isize));
        // The caller repaints these rows, together with the others that changed.
        unsafe { ValidateRect(self.hwnd, std::ptr::null()) };
        let lost = before.iter().filter(|row| after.binary_search(row).is_err());
        lost.chain(after.iter().filter(|row| before.binary_search(row).is_err())).copied().collect()
    }

    /// Keyboard navigation continues from the first selected row.
    fn give_focus(&self) {
        if self.focus_due.replace(false) {
            if let Some(row) = self.first_selected() {
                self.set_item_state(row, LVIS_FOCUSED, LVIS_FOCUSED);
            }
        }
    }

    fn set_item_state(&self, row: usize, state: u32, mask: u32) {
        let item = LVITEMW { mask: LVIF_STATE, state, stateMask: mask, ..unsafe { std::mem::zeroed() } };
        send(self.hwnd, LVM_SETITEMSTATE, row, &item as *const LVITEMW as isize);
    }

    /// Forget the previous target even when a requested process no longer exists.
    pub fn clear_selection(&self) {
        self.set_item_state(usize::MAX, 0, LVIS_SELECTED | LVIS_FOCUSED);
        send(self.hwnd, LVM_SETSELECTIONMARK, 0, -1);
        self.focus_due.set(false);
    }

    /// Selects one row and scrolls it into view.
    pub fn select_row(&self, row: usize) {
        self.clear_selection();
        self.set_item_state(row, LVIS_SELECTED | LVIS_FOCUSED, LVIS_SELECTED | LVIS_FOCUSED);
        send(self.hwnd, LVM_SETSELECTIONMARK, 0, row as isize);
        self.reveal(row);
    }

    pub fn reveal(&self, row: usize) {
        send(self.hwnd, LVM_ENSUREVISIBLE, row, 0);
        self.user_horizontal_scroll.set(self.horizontal_scroll());
    }

    fn hash_cells(&self, source: &dyn TableSource, row: usize, hashes: &mut Vec<u64>) {
        let mut text = self.text.borrow_mut();
        for column in 0..self.columns.len() {
            text.clear();
            source.cell(row, column, &mut text);
            hashes.push(text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| (hash ^ byte as u64).wrapping_mul(0x0000_0100_0000_01b3)));
        }
    }

    /// Repaints the cells whose text changed since the last refresh, and the rows in `moved`
    /// whole (their background changed).
    fn repaint_changed_cells(&self, source: &dyn TableSource, moved: &[usize]) {
        let columns = self.columns.len();
        let top = send(self.hwnd, LVM_GETTOPINDEX, 0, 0).max(0) as usize;
        let per_page = send(self.hwnd, LVM_GETCOUNTPERPAGE, 0, 0).max(0) as usize;
        let end = source.row_count().min(top + per_page + 2).max(top);
        let mut hashes = Vec::with_capacity((end - top) * columns);
        (top..end).for_each(|row| self.hash_cells(source, row, &mut hashes));

        // Rows to draw, each with a bit set for every cell that is still right.
        let changes: Option<Vec<(usize, u64)>> = {
            let painted = self.painted.borrow();
            // Not comparable when the list moved under the window, or rows appeared or went away at its end.
            (painted.0 == top && painted.1.len() == hashes.len()).then(|| {
                let every = u64::MAX >> (64 - columns);
                let rows = painted.1.chunks_exact(columns).zip(hashes.chunks_exact(columns)).enumerate();
                rows.map(|(index, (before, now))| (top + index, before.iter().zip(now).enumerate().fold(0, |bits, (column, (a, b))| bits | ((a == b) as u64) << column)))
                    .map(|(row, same)| (row, if moved.contains(&row) { 0 } else { same }))
                    .filter(|(_, same)| *same != every)
                    .collect()
            })
        };
        self.painted.replace((top, hashes));
        let Some(changes) = changes else {
            unsafe { InvalidateRect(self.hwnd, std::ptr::null(), 0) };
            return;
        };

        // What the control invalidated itself comes first. The changed cells then go straight
        // to the window: a paint through the control costs as much as three rows before it
        // draws one. A cell is a single opaque text call, so nothing flickers.
        unsafe { UpdateWindow(self.hwnd) };
        if changes.is_empty() {
            return;
        }
        self.read_widths();
        let hdc = unsafe { GetDC(self.hwnd) };
        // The grid lines between the cells are there already, and stay as they are.
        crate::dev::time("table_cells", || changes.into_iter().for_each(|(row, same)| self.draw_row(hdc, row, source, same, false)));
        unsafe { ReleaseDC(self.hwnd, hdc) };
    }

    fn read_widths(&self) {
        for (index, width) in self.widths.borrow_mut().iter_mut().enumerate() {
            *width = send(self.hwnd, LVM_GETCOLUMNWIDTH, index, 0) as i32;
        }
    }

    fn row_rect(&self, row: usize) -> Option<RECT> {
        let mut bounds = RECT { left: LVIR_BOUNDS as i32, top: 0, right: 0, bottom: 0 };
        (send(self.hwnd, LVM_GETITEMRECT, row, &mut bounds as *mut RECT as isize) != 0).then_some(bounds)
    }

    fn invalidate_row(&self, row: i32) {
        if row >= 0 {
            if let Some(mut bounds) = self.row_rect(row as usize) {
                bounds.bottom -= 1; // with the grid line the control would paint the row below too
                unsafe { InvalidateRect(self.hwnd, &bounds, 0) };
            }
        }
    }

    fn horizontal_scroll(&self) -> i32 {
        unsafe { GetScrollPos(self.hwnd, SB_HORZ) }
    }

    fn restore_horizontal_scroll(&self, position: i32) {
        if position <= 0 {
            return;
        }
        let delta = position - self.horizontal_scroll();
        if delta != 0 {
            send(self.hwnd, LVM_SCROLL, delta as usize, 0);
        }
    }

    /// Handles a WM_NOTIFY the page received. `lparam` is the message's LPARAM.
    pub fn on_notify(&self, lparam: LPARAM, source: &dyn TableSource) -> TableNotify {
        // SAFETY: WM_NOTIFY always carries a pointer to a structure that starts with NMHDR.
        let header = unsafe { &*(lparam as *const NMHDR) };
        if header.hwndFrom != self.hwnd {
            return TableNotify::NotMine;
        }

        match header.code {
            NM_CUSTOMDRAW => {
                // SAFETY: the list view sends NMLVCUSTOMDRAW with this code.
                let draw = unsafe { &*(lparam as *const NMLVCUSTOMDRAW) };
                TableNotify::Result(self.custom_draw(&draw.nmcd, source))
            }
            LVN_GETDISPINFOW => {
                // SAFETY: as above for NMLVDISPINFOW; the control reads the text before it
                // asks for the next item, and `display` is not touched in between.
                let info = unsafe { &mut *(lparam as *mut NMLVDISPINFOW) };
                if info.item.mask & LVIF_TEXT != 0 {
                    let mut text = self.text.borrow_mut();
                    text.clear();
                    if (info.item.iItem as usize) < source.row_count() && (info.item.iSubItem as usize) < self.columns.len() {
                        source.cell(info.item.iItem as usize, info.item.iSubItem as usize, &mut text);
                    }
                    let mut display = self.display.borrow_mut();
                    display.clear();
                    display.extend(text.encode_utf16());
                    display.push(0);
                    info.item.pszText = display.as_mut_ptr();
                }
                TableNotify::Result(0)
            }
            LVN_COLUMNCLICK => {
                // SAFETY: as above for NMLISTVIEW.
                let clicked = unsafe { &*(lparam as *const NMLISTVIEW) }.iSubItem.max(0) as usize;
                if clicked >= self.columns.len() {
                    return TableNotify::Result(0);
                }
                if clicked == self.sort_column.get() {
                    self.sort_descending.set(!self.sort_descending.get());
                } else {
                    self.sort_column.set(clicked);
                    self.sort_descending.set(self.columns[clicked].descending_first);
                }
                self.update_header_arrows();
                TableNotify::SortChanged
            }
            LVN_KEYDOWN => {
                // SAFETY: as above for NMLVKEYDOWN.
                let key = unsafe { &*(lparam as *const NMLVKEYDOWN) }.wVKey;
                if key == VK_DELETE && self.first_selected().is_some() { TableNotify::DeletePressed } else { TableNotify::Result(0) }
            }
            // Typing goes to the next row whose first column starts with what was typed. The control
            // puts the letters together, and moves the selection.
            LVN_ODFINDITEMW => {
                // SAFETY: as above for NMLVFINDITEMW, whose text is NUL-terminated.
                let find = unsafe { &*(lparam as *const NMLVFINDITEMW) };
                let typed = if find.lvfi.flags & (LVFI_STRING | LVFI_PARTIAL) != 0 { unsafe { from_wide_ptr(find.lvfi.psz) } } else { String::new() };
                TableNotify::Result(find_row(source, find.iStart.max(0) as usize, &typed).map_or(-1, |row| row as LRESULT))
            }
            _ => TableNotify::NotMine,
        }
    }

    fn custom_draw(&self, draw: &NMCUSTOMDRAW, source: &dyn TableSource) -> LRESULT {
        match draw.dwDrawStage {
            CDDS_PREPAINT => {
                self.read_widths();
                CDRF_NOTIFYITEMDRAW as LRESULT
            }
            CDDS_ITEMPREPAINT => {
                crate::dev::time("table_row", || self.draw_row(draw.hdc, draw.dwItemSpec, source, 0, true));
                CDRF_SKIPDEFAULT as LRESULT
            }
            _ => CDRF_DODEFAULT as LRESULT,
        }
    }

    /// Draws a row, except for the cells with a bit in `skip`, and with its grid lines if `lines`.
    fn draw_row(&self, hdc: HDC, row: usize, source: &dyn TableSource, skip: u64, lines: bool) {
        let Some(bounds) = self.row_rect(row) else {
            return;
        };
        let theme = app().theme.get();
        let metrics = app().metrics.get();
        let selected = send(self.hwnd, LVM_GETITEMSTATE, row, LVIS_SELECTED as isize) as u32 & LVIS_SELECTED != 0;
        let back = if selected {
            theme.highlight
        } else if row as i32 == self.hot.get() {
            theme.hover
        } else {
            theme.panel
        };
        // A stale request from the control while the row count changes: just clear it.
        let in_range = row < source.row_count();

        let previous_font = unsafe { SelectObject(hdc, metrics.font) };
        let previous_color = unsafe { SetTextColor(hdc, if selected { theme.highlight_text } else { theme.fore }) };
        let text_top = bounds.top + (bounds.bottom - bounds.top - metrics.line) / 2;
        // Text starts a little inside the cell, as the system's own cell text does.
        let text_inset = metrics.px(4) + (metrics.line + 5) / 6;
        let right_padding = metrics.px(4);
        let client_width = client_size(self.hwnd).0;

        let widths = self.widths.borrow();
        let mut text = self.text.borrow_mut();
        let mut wide = self.wide.borrow_mut();
        let mut left = bounds.left;
        for (column, width) in widths.iter().copied().enumerate() {
            if skip >> column & 1 == 0 && left + width > 0 && left < client_width && width > 0 {
                text.clear();
                if in_range {
                    source.cell(row, column, &mut text);
                }
                wide.clear();
                let available = width - 1 - text_inset - right_padding;
                // A line break would otherwise draw as a box; show the first line, and no more
                // of it than can fit: command lines run to thousands of characters.
                let most = available.max(0) as usize + 1;
                wide.extend(text.encode_utf16().take_while(|unit| *unit != b'\r' as u16 && *unit != b'\n' as u16).take(most));

                // The bottom pixel row and the right pixel column are the grid.
                let cell = RECT { left, top: bounds.top, right: left + width - 1, bottom: bounds.bottom - 1 };
                // No glyph of the UI font is wider than a line is tall, so short text is
                // known to fit without measuring it.
                if wide.len() as i32 * metrics.line > available && wide_width(hdc, &wide) > available {
                    const ELLIPSIS: [u16; 3] = [b'.' as u16; 3];
                    let fit = fit_count(hdc, &wide, available - wide_width(hdc, &ELLIPSIS));
                    wide.truncate(fit);
                    wide.extend_from_slice(&ELLIPSIS);
                }
                text_cell(hdc, &cell, left + text_inset, text_top, &wide, back);
                if lines {
                    fill(hdc, &RECT { left: left + width - 1, top: bounds.top, right: left + width, bottom: bounds.bottom - 1 }, theme.grid);
                }
            }
            left += width;
        }
        if lines {
            fill(hdc, &RECT { left: bounds.left, top: bounds.bottom - 1, right: left.max(bounds.right), bottom: bounds.bottom }, theme.grid);
        }

        unsafe {
            SetTextColor(hdc, previous_color);
            SelectObject(hdc, previous_font);
        }
    }

    /// Applies the current theme's colors and visual style.
    pub fn apply_theme(&self) {
        let theme = app().theme.get();
        style_control(self.hwnd, theme.dark, ControlStyle::Explorer);
        style_control(self.header, theme.dark, ControlStyle::Header);
        send(self.hwnd, LVM_SETBKCOLOR, 0, theme.panel as isize);
        send(self.hwnd, LVM_SETTEXTBKCOLOR, 0, theme.panel as isize);
        send(self.hwnd, LVM_SETTEXTCOLOR, 0, theme.fore as isize);
        unsafe { InvalidateRect(self.hwnd, std::ptr::null(), 1) };
        unsafe { InvalidateRect(self.header, std::ptr::null(), 1) };
    }

    /// Applies new fonts and rescales the column widths after a DPI change.
    pub fn apply_dpi(&self, old_dpi: u32, new_dpi: u32) {
        set_font(self.hwnd, app().metrics.get().font);
        if old_dpi == new_dpi || old_dpi == 0 {
            return;
        }
        for index in 0..self.columns.len() {
            let width = send(self.hwnd, LVM_GETCOLUMNWIDTH, index, 0) as i32;
            send(self.hwnd, LVM_SETCOLUMNWIDTH, index, ((width as i64 * new_dpi as i64 + old_dpi as i64 / 2) / old_dpi as i64) as isize);
        }
    }

    fn hit_row(&self, x: i32, y: i32) -> i32 {
        let mut hit: LVHITTESTINFO = unsafe { std::mem::zeroed() };
        hit.pt = POINT { x, y };
        send(self.hwnd, LVM_SUBITEMHITTEST, 0, &mut hit as *mut LVHITTESTINFO as isize) as i32
    }

    fn set_hot(&self, row: i32) {
        let previous = self.hot.replace(row);
        if previous != row {
            self.invalidate_row(previous);
            self.invalidate_row(row);
        }
    }
}

/// Match in display order. For a large selection, sort the saved keys once instead of
/// scanning the entire selection again for each row on every tick.
fn selected_positions(source: &dyn TableSource, mut selected_keys: Vec<u64>) -> Vec<usize> {
    let rows = 0..source.row_count();
    match selected_keys.len() {
        0 => Vec::new(),
        1..=16 => rows.filter(|row| selected_keys.contains(&source.key(*row))).collect(),
        _ => {
            selected_keys.sort_unstable();
            rows.filter(|row| selected_keys.binary_search(&source.key(*row)).is_ok()).collect()
        }
    }
}

/// The first row from `start` on, and then from the top, whose first cell starts with `typed`.
fn find_row(source: &dyn TableSource, start: usize, typed: &str) -> Option<usize> {
    let (typed, count) = (fold_case(typed), source.row_count());
    let mut text = String::new();
    (0..count).filter(|_| !typed.is_empty()).map(|offset| (start + offset) % count).find(|row| {
        text.clear();
        source.cell(*row, 0, &mut text);
        starts_with_folded(&text, &typed)
    })
}

// Messages of the list view itself: hover tracking, the user's scroll intent, and the
// header's text color in dark mode (the header reports to the list view, not to the page).
unsafe extern "system" fn list_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, data: usize) -> LRESULT {
    unsafe {
        // SAFETY: `data` is the table that installed this subclass; see Table::create.
        let table = &*(data as *const Table);
        match msg {
            WM_NOTIFY => {
                let header = &*(lparam as *const NMHDR);
                if header.hwndFrom == table.header && header.code == NM_CUSTOMDRAW && app().theme.get().dark {
                    let draw = &*(lparam as *const NMCUSTOMDRAW);
                    match draw.dwDrawStage {
                        CDDS_PREPAINT => return CDRF_NOTIFYITEMDRAW as LRESULT,
                        CDDS_ITEMPREPAINT => {
                            SetTextColor(draw.hdc, app().theme.get().fore);
                            return CDRF_DODEFAULT as LRESULT;
                        }
                        _ => {}
                    }
                }
            }
            WM_MOUSEMOVE => {
                table.set_hot(table.hit_row(x_of(lparam), y_of(lparam)));
                if !table.tracking_leave.replace(true) {
                    let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    TrackMouseEvent(&mut track);
                }
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
                table.focus_due.set(false);
                table.clicked.set(Some(Instant::now()));
            }
            WM_KEYDOWN => table.give_focus(),
            WM_RESTORE_SCROLL => {
                table.restore_horizontal_scroll(table.user_horizontal_scroll.get());
                return 0;
            }
            WM_MOUSELEAVE => {
                table.tracking_leave.set(false);
                table.set_hot(-1);
            }
            WM_NCDESTROY => {
                RemoveWindowSubclass(hwnd, Some(list_proc), 1);
            }
            _ => {}
        }

        let result = DefSubclassProc(hwnd, msg, wparam, lparam);
        match msg {
            WM_HSCROLL | WM_MOUSEHWHEEL | WM_KEYDOWN => table.user_horizontal_scroll.set(table.horizontal_scroll()),
            // A window wide enough for every column (maximized, say) resets the position. The list
            // view is still working out its scroll range here, so put it back right after.
            WM_WINDOWPOSCHANGED if table.user_horizontal_scroll.get() > 0 => {
                PostMessageW(hwnd, WM_RESTORE_SCROLL, 0, 0);
            }
            _ => {}
        }
        result
    }
}

// Keeps the linker from discarding the stock-object import the list view's class relies on
// in some configurations; also documents that the control erases with its own back color.
#[allow(dead_code)]
fn _stock() {
    unsafe { GetStockObject(WHITE_BRUSH) };
}

/// FNV-1a over a string, for row keys built from names.
pub fn key_of(text: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in text.bytes() {
        hash = (hash ^ byte.to_ascii_lowercase() as u64).wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Names(&'static [&'static str]);

    impl TableSource for Names {
        fn row_count(&self) -> usize {
            self.0.len()
        }

        fn cell(&self, row: usize, column: usize, out: &mut String) {
            out.push_str(if column == 0 { self.0[row] } else { "claude" });
        }

        fn key(&self, row: usize) -> u64 {
            row as u64
        }
    }

    #[test]
    fn restored_selection_keeps_display_order_and_drops_missing_rows() {
        let names = Names(&["row"; 100]);
        for size in [0, 1, 2, 16, 17, 64, 100, 104] {
            let keys: Vec<u64> = (0..size).map(|i| (i * 37) % 107).rev().collect();
            let expected: Vec<_> = (0..names.row_count()).filter(|i| keys.contains(&names.key(*i))).collect();
            assert_eq!(selected_positions(&names, keys), expected, "{size} keys");
        }
    }

    #[test]
    fn typing_finds_the_next_name_and_starts_over_at_the_top() {
        let names = Names(&["svchost", "Claude", "cmd", "Explorer", "claude", "\u{e9}lan"]);
        assert_eq!(find_row(&names, 0, "c"), Some(1));
        assert_eq!(find_row(&names, 2, "C"), Some(2));
        assert_eq!(find_row(&names, 2, "cl"), Some(4));
        assert_eq!(find_row(&names, 5, "cl"), Some(1), "from the top");
        assert_eq!(find_row(&names, 6, "s"), Some(0), "past the end");
        assert_eq!(find_row(&names, 0, "\u{c9}"), Some(5));
        assert_eq!((find_row(&names, 0, "x"), find_row(&names, 0, ""), find_row(&Names(&[]), 0, "c")), (None, None, None));
    }
}
