//! Performance: a tile per resource on the left, the selected one's graphs and figures on
//! the right. Everything is painted by the page into four windows (page, sidebar, detail,
//! stats) rather than one window per label and graph.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::{Rc, Weak};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE, DT_TOP, DT_VCENTER, GetDC, ReleaseDC, ScreenToClient, SelectObject};
use windows_sys::Win32::UI::Controls::{
    NMHDR, NMTTDISPINFOW, SetScrollInfo, TOOLTIPS_CLASSW, WM_MOUSELEAVE, TTF_SUBCLASS, TTM_ADDTOOLW, TTM_NEWTOOLRECTW, TTM_POP, TTM_SETMAXTIPWIDTH, TTN_GETDISPINFOW, TTS_ALWAYSTIP, TTS_NOPREFIX,
    TTTOOLINFOW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, GetScrollInfo, HTCLIENT, IDC_HAND, IDC_SIZEWE, LoadCursorW, SB_BOTTOM, SB_LINEDOWN, SB_LINEUP, SB_PAGEDOWN, SB_PAGEUP, SB_THUMBTRACK, SB_TOP,
    SB_VERT, SCROLLINFO, SIF_ALL, SIF_PAGE, SIF_POS, SIF_RANGE, SPI_GETWHEELSCROLLLINES, SetCursor, SystemParametersInfoW, WHEEL_DELTA,
    WM_CAPTURECHANGED, WM_CONTEXTMENU, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NOTIFY, WM_PAINT, WM_SETCURSOR, WM_SIZE,
    WM_VSCROLL, WS_CHILD, WS_CLIPCHILDREN, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE, WS_VSCROLL,
};

use ftm_core::format;
use ftm_core::perf::{DiskSample, GpuSample, HardwareReadings, NetSample, PerfSample};
use ftm_core::settings::UpdateSpeed;
use ftm_core::win::to_wide;

use super::{Change, Page, PageKind, common_message};
use crate::app::app;
use crate::ui::gdi::{rgb, text_width};
use crate::ui::graph::{self, Top, grid_cell, grid_columns};
use crate::ui::menu::Menu;
use crate::ui::paint::{Surface, paint_buffered};
use crate::ui::theme::{ControlStyle, style_control};
use crate::ui::win::{self, PANEL_CLASS, WindowProc, client_size, hiword, instance, invalidate, move_window, rect, send, x_of, y_of};

const CPU_COLOR: u32 = rgb(0, 120, 170);
const MEMORY_COLOR: u32 = rgb(125, 70, 170);
const DISK_COLOR: u32 = rgb(80, 140, 45);
const NETWORK_COLOR: u32 = rgb(200, 40, 105);
const GPU_COLOR: u32 = rgb(120, 65, 220);
const READING: &str = "Reading...";

const MENU_HIDE: u32 = 1;
const MENU_SHOW_ALL: u32 = 2;
const MENU_SHOW_BASE: u32 = 100;

/// Sizes at 100%.
const SPLITTER: i32 = 6;
const SPLIT_DEFAULT: i32 = 200;
const SPLIT_MIN: i32 = 170;
const SPLIT_MAX: i32 = 260;
const DETAIL_MIN: i32 = 220;

#[derive(PartialEq)]
struct Item {
    key: String,
    /// Another key a hidden tile is remembered by, when `key` may not last (`NetSample::name_key`).
    name_key: Option<String>,
    title: String,
    subtitle: String,
    color: u32,
    /// Bits per second a network adapter can carry; 0 for everything else.
    link_speed: i64,
}

impl Item {
    fn keys(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.key).chain(&self.name_key)
    }

    fn is_hidden(&self, hidden: &[String]) -> bool {
        self.keys().any(|key| hidden.contains(key))
    }
}

/// The names of tiles that `hidden` only knows by a key that may not last.
fn missing_name_keys(items: &[Item], hidden: &[String]) -> Vec<String> {
    items.iter().filter(|item| item.is_hidden(hidden)).filter_map(|item| item.name_key.clone()).filter(|key| !hidden.contains(key)).collect()
}

#[derive(Default, PartialEq)]
enum DetailGraph {
    #[default]
    None,
    Single {
        key: String,
        caption: String,
        color: u32,
        link_speed: i64,
    },
    Cores {
        count: usize,
    },
    Members {
        /// (history key, caption)
        members: Vec<(String, String)>,
    },
}

#[derive(Default)]
struct State {
    items: Vec<Item>,
    /// Indexes into `items` of the tiles shown.
    visible: Vec<usize>,
    selected: String,
    /// Index into `visible` of the tile under the mouse.
    hover: Option<usize>,
    sidebar_scroll: i32,
    title: String,
    subtitle: String,
    graph: DetailGraph,
    stats: Vec<(String, String)>,
    stats_scroll: i32,
    /// Index of the stat block under the mouse, for its tooltip.
    stats_hover: Option<usize>,
    tracking_sidebar: bool,
    tracking_stats: bool,
}

/// Why the page is rendered, which decides what can have changed on screen.
#[derive(Clone, Copy, PartialEq)]
enum Refresh {
    /// Another selection, other tiles, or the page comes on screen: everything.
    All,
    /// A new sample: the graphs, and the texts that differ.
    Sample,
    /// New temperatures or drive health: the texts that differ.
    Readings,
}

#[derive(Clone, Copy)]
enum Part {
    Sidebar,
    Detail,
    Stats,
}

struct PartProc {
    page: Weak<PerformancePage>,
    part: Part,
}

impl WindowProc for PartProc {
    fn message(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        let page = self.page.upgrade()?;
        page.part_message(self.part, hwnd, msg, wparam, lparam)
    }
}

struct Windows {
    sidebar: HWND,
    detail: HWND,
    stats: HWND,
    tooltip: HWND,
}

pub struct PerformancePage {
    me: Weak<PerformancePage>,
    hwnd: Cell<HWND>,
    windows: OnceCell<Windows>,
    state: RefCell<State>,
    /// Sidebar width in pixels: what the user chose, and what fits right now. Kept apart,
    /// because a minimized window has no room at all.
    chosen_split: Cell<i32>,
    split: Cell<i32>,
    /// While dragging the splitter: the grab offset from the splitter's left edge.
    drag: Cell<Option<i32>>,
    active: Cell<bool>,
    suspended: Cell<bool>,
}

impl PerformancePage {
    pub fn create(parent: HWND) -> Rc<PerformancePage> {
        let page = Rc::new_cyclic(|me| PerformancePage {
            me: me.clone(),
            hwnd: Cell::new(std::ptr::null_mut()),
            windows: OnceCell::new(),
            state: RefCell::new(State { selected: "cpu".into(), ..State::default() }),
            chosen_split: Cell::new(app().metrics.get().px(SPLIT_DEFAULT)),
            split: Cell::new(app().metrics.get().px(SPLIT_DEFAULT)),
            drag: Cell::new(None),
            active: Cell::new(false),
            suspended: Cell::new(false),
        });
        let hwnd = win::create(PANEL_CLASS, "", WS_CHILD | WS_CLIPCHILDREN, 0, rect(0, 0, 0, 0), parent, page.clone());
        page.hwnd.set(hwnd);

        let part = |part: Part, scrolls: bool| {
            let style = WS_CHILD | WS_VISIBLE | if scrolls { WS_VSCROLL } else { 0 };
            win::create(PANEL_CLASS, "", style, 0, rect(0, 0, 0, 0), hwnd, Rc::new(PartProc { page: page.me.clone(), part }))
        };
        let sidebar = part(Part::Sidebar, true);
        let detail = part(Part::Detail, false);
        let stats = part(Part::Stats, true);
        let tooltip = create_tooltip(hwnd, stats);
        let _ = page.windows.set(Windows { sidebar, detail, stats, tooltip });
        page.apply_theme();
        page
    }

    /// Rebuilds what is shown from the newest sample and readings, and repaints what differs.
    fn render(&self, refresh: Refresh) {
        let app = app();
        let Some(sample) = app.perf.borrow().clone() else {
            return;
        };
        let readings = app.sensors.latest();
        let hidden = app.settings.borrow().hidden_performance_items.clone();
        let (missing, layout_changed, changed_stats, changed_tiles, header_changed, graph_changed) = {
            let mut state = self.state.borrow_mut();
            let previous_stats = std::mem::take(&mut state.stats);
            let previous_visible = std::mem::take(&mut state.visible);
            let previous_selected = state.selected.clone();
            let previous_header = (std::mem::take(&mut state.title), std::mem::take(&mut state.subtitle));
            let previous_graph = std::mem::take(&mut state.graph);
            let previous_items = std::mem::replace(&mut state.items, build_items(&sample, &readings));
            let visible: Vec<usize> = (0..state.items.len()).filter(|index| !state.items[*index].is_hidden(&hidden)).collect();
            if !visible.iter().any(|index| state.items[*index].key == state.selected) {
                state.selected = visible.first().map_or_else(|| "cpu".to_string(), |index| state.items[*index].key.clone());
            }
            state.visible = visible;
            if state.hover.is_some_and(|hover| hover >= state.visible.len()) {
                state.hover = None;
            }
            build_detail(&mut state, &sample, &readings);
            // Two network adapters can trade places when Windows changes which one it prefers.
            let reordered = previous_items.iter().map(|item| &item.key).ne(state.items.iter().map(|item| &item.key));
            let layout_changed =
                refresh == Refresh::All || reordered || state.visible != previous_visible || state.selected != previous_selected || state.stats.len() != previous_stats.len();
            let changed_stats: Vec<usize> = (0..state.stats.len()).filter(|index| previous_stats.get(*index) != state.stats.get(*index)).collect();
            let changed_tiles: Vec<usize> = (0..state.visible.len()).filter(|position| previous_items.get(state.visible[*position]) != state.items.get(state.visible[*position])).collect();
            let header_changed = previous_header.0 != state.title || previous_header.1 != state.subtitle;
            (missing_name_keys(&state.items, &hidden), layout_changed, changed_stats, changed_tiles, header_changed, previous_graph != state.graph)
        };
        // Hidden by an earlier version, or renamed since.
        if !missing.is_empty() {
            app.settings.borrow_mut().hidden_performance_items.extend(missing);
            app.settings.borrow().save_later();
        }

        let Some(windows) = self.windows.get() else {
            return;
        };
        if layout_changed {
            self.update_sidebar_scroll();
            self.layout_right();
            invalidate(windows.stats);
            invalidate(windows.sidebar);
            invalidate(windows.detail);
            return;
        }

        // Most texts stay the same from one second to the next; repaint the others.
        let state = self.state.borrow();
        let (width, _) = client_size(windows.stats);
        for index in changed_stats {
            win::invalidate_rect(windows.stats, &self.stat_rect(index, width, state.stats.len(), state.stats_scroll));
        }
        let (width, _) = client_size(windows.sidebar);
        for position in 0..state.visible.len() {
            let tile = self.tile_rect(position, width, state.sidebar_scroll);
            let graph = self.tile_graph(&tile);
            if refresh == Refresh::Sample {
                win::invalidate_rect(windows.sidebar, &graph);
            }
            if changed_tiles.contains(&position) {
                win::invalidate_rect(windows.sidebar, &rect(graph.right, tile.top, tile.right, tile.bottom));
            }
        }
        let (width, height) = client_size(windows.detail);
        let header = self.header_height();
        if header_changed {
            win::invalidate_rect(windows.detail, &rect(0, 0, width, header));
        }
        if refresh == Refresh::Sample || graph_changed {
            win::invalidate_rect(windows.detail, &rect(0, header, width, height));
        }
    }

    fn on_screen(&self) -> bool {
        self.active.get() && !self.suspended.get()
    }

    fn update_sensor_polling(&self) {
        let continuous = app().settings.borrow().update_speed != UpdateSpeed::Paused;
        // Readings without history are only taken while they are on screen.
        app().sensors.set_active(self.on_screen(), continuous);
    }

    // ---- layout ---------------------------------------------------------------------

    fn layout(&self) {
        let Some(windows) = self.windows.get() else {
            return;
        };
        let (width, height) = client_size(self.hwnd.get());
        let split = self.clamp_split(self.chosen_split.get(), width);
        self.split.set(split);
        move_window(windows.sidebar, 0, 0, split, height);
        self.layout_right();
        self.update_sidebar_scroll();
    }

    fn clamp_split(&self, split: i32, width: i32) -> i32 {
        let metrics = app().metrics.get();
        let low = metrics.px(SPLIT_MIN);
        let high = metrics.px(SPLIT_MAX).min(width - metrics.px(DETAIL_MIN)).max(low);
        split.clamp(low, high)
    }

    fn header_height(&self) -> i32 {
        let metrics = app().metrics.get();
        let title = metrics.px(34).max(metrics.large_line);
        let subtitle = metrics.px(22).max(metrics.line);
        metrics.px(62).max(title + metrics.px(2) + subtitle + metrics.px(4))
    }

    fn stats_block(&self) -> (i32, i32) {
        let metrics = app().metrics.get();
        (metrics.px(82), metrics.px(38).max(metrics.line + metrics.value_line + metrics.px(2)))
    }

    /// (columns, block width) for the stats in a client `width` wide.
    fn stats_columns(&self, width: i32, count: usize) -> (usize, i32) {
        let metrics = app().metrics.get();
        let columns = ((width / metrics.px(104)).max(1) as usize).clamp(1, count.clamp(1, 6));
        let block_width = (width / columns as i32 - metrics.px(8)).max(self.stats_block().0);
        (columns, block_width)
    }

    fn stats_content_height(&self, width: i32, count: usize) -> i32 {
        let metrics = app().metrics.get();
        let (columns, _) = self.stats_columns(width, count);
        let rows = count.div_ceil(columns) as i32;
        metrics.px(6) + rows * (self.stats_block().1 + metrics.px(2))
    }

    fn layout_right(&self) {
        let Some(windows) = self.windows.get() else {
            return;
        };
        let metrics = app().metrics.get();
        let (width, height) = client_size(self.hwnd.get());
        let left = self.split.get() + metrics.px(SPLITTER) + metrics.px(8);
        let right = width - metrics.px(8);
        let top = metrics.px(6);
        let bottom = height - metrics.px(6);
        let inner_height = (bottom - top).max(0);

        // Stats take what they need, from 150 px up to half the pane; past that they scroll.
        let count = self.state.borrow().stats.len();
        let needed = self.stats_content_height((right - left - metrics.scroll_bar).max(1), count);
        let minimum = metrics.px(150);
        let stats_height = needed.clamp(minimum, minimum.max(inner_height / 2)).min(inner_height);
        move_window(windows.detail, left, top, right - left, inner_height - stats_height);
        move_window(windows.stats, left, top + inner_height - stats_height, right - left, stats_height);
        self.update_stats_scroll();
        let (stats_width, stats_client_height) = client_size(windows.stats);
        let mut tool = tool_info(windows.stats);
        tool.rect = rect(0, 0, stats_width, stats_client_height);
        send(windows.tooltip, TTM_NEWTOOLRECTW, 0, &tool as *const TTTOOLINFOW as isize);
    }

    // ---- sidebar --------------------------------------------------------------------

    fn tile_metrics(&self) -> (i32, i32, i32, i32, i32) {
        let metrics = app().metrics.get();
        let title = metrics.px(22).max(metrics.bold_line);
        let subtitle = metrics.px(32).max(metrics.line * 2);
        let height = metrics.px(66).max(metrics.px(7) + title + subtitle + metrics.px(4));
        // (padding, tile height, gap, title height, subtitle height)
        (metrics.px(6), height, metrics.px(8), title, subtitle)
    }

    fn tile_rect(&self, index: usize, width: i32, scroll: i32) -> RECT {
        let (padding, height, gap, _, _) = self.tile_metrics();
        let top = padding + index as i32 * (height + gap) - scroll;
        rect(padding, top, width - padding, top + height)
    }

    /// The graph in a tile's left part; the text is right of it.
    fn tile_graph(&self, tile: &RECT) -> RECT {
        let metrics = app().metrics.get();
        let width = ((tile.right - tile.left) / 4).clamp(metrics.px(42), metrics.px(58));
        let (left, top) = (tile.left + metrics.px(4), tile.top + metrics.px(8));
        rect(left, top, left + width, top + metrics.px(48))
    }

    fn sidebar_content_height(&self) -> i32 {
        let (padding, height, gap, _, _) = self.tile_metrics();
        let count = self.state.borrow().visible.len() as i32;
        if count == 0 { 0 } else { padding * 2 + count * height + (count - 1) * gap }
    }

    fn update_sidebar_scroll(&self) {
        let Some(windows) = self.windows.get() else {
            return;
        };
        let (_, height) = client_size(windows.sidebar);
        let content = self.sidebar_content_height();
        let scroll = {
            let mut state = self.state.borrow_mut();
            state.sidebar_scroll = state.sidebar_scroll.clamp(0, (content - height).max(0));
            state.sidebar_scroll
        };
        set_scroll(windows.sidebar, content, height, scroll);
    }

    fn sidebar_tile_at(&self, x: i32, y: i32) -> Option<usize> {
        let windows = self.windows.get()?;
        let (width, _) = client_size(windows.sidebar);
        let state = self.state.borrow();
        (0..state.visible.len()).find(|index| win::contains(&self.tile_rect(*index, width, state.sidebar_scroll), x, y))
    }

    /// Moves the highlight to the tile under the mouse, and repaints only the two it concerns.
    fn set_hover(&self, sidebar: HWND, hover: Option<usize>) {
        let (previous, scroll) = {
            let mut state = self.state.borrow_mut();
            (std::mem::replace(&mut state.hover, hover), state.sidebar_scroll)
        };
        if previous != hover {
            let (width, _) = client_size(sidebar);
            for tile in [previous, hover].into_iter().flatten() {
                win::invalidate_rect(sidebar, &self.tile_rect(tile, width, scroll));
            }
        }
    }

    fn paint_sidebar(&self, hwnd: HWND) {
        let app = app();
        let theme = app.theme.get();
        let metrics = app.metrics.get();
        let (width, _) = client_size(hwnd);
        let state = self.state.borrow();
        let history = app.history.borrow();
        let (_, _, _, title_height, subtitle_height) = self.tile_metrics();
        paint_buffered(hwnd, theme.back, |surface| {
            for (position, item_index) in state.visible.iter().enumerate() {
                let tile = self.tile_rect(position, width, state.sidebar_scroll);
                if !surface.visible(&tile) {
                    continue;
                }
                let item = &state.items[*item_index];
                let back = if item.key == state.selected {
                    theme.selected
                } else if state.hover == Some(position) {
                    theme.hover
                } else {
                    theme.back
                };
                surface.fill(&tile, back);

                let graph_bounds = self.tile_graph(&tile);
                let series = history.series(&item.key);
                graph::draw(surface, graph_bounds, series, &Top::of_network(series, item.link_speed), item.color, back, true, "", &theme, &metrics);

                let text_left = graph_bounds.right + metrics.px(10);
                let title = rect(text_left, tile.top + metrics.px(7), tile.right - metrics.px(4), tile.top + metrics.px(7) + title_height);
                surface.draw_text(&title, &item.title, metrics.bold, theme.fore, DT_LEFT | DT_TOP | DT_SINGLELINE | DT_END_ELLIPSIS);
                let subtitle = rect(text_left, title.bottom, title.right, title.bottom + subtitle_height);
                surface.two_lines(&subtitle, &item.subtitle, metrics.font, theme.fore, metrics.line);
            }
        });
    }

    fn select(&self, key: &str) {
        {
            let mut state = self.state.borrow_mut();
            if state.selected == key {
                return;
            }
            state.selected = key.to_string();
            state.stats_scroll = 0;
        }
        self.render(Refresh::All);
    }

    fn sidebar_menu(&self, screen_x: i32, screen_y: i32) {
        let Some(windows) = self.windows.get() else {
            return;
        };
        let mut point = POINT { x: screen_x, y: screen_y };
        let keyboard = screen_x == -1 && screen_y == -1;
        if keyboard {
            let (x, y) = win::cursor_screen();
            point = POINT { x, y };
        }
        let mut client = point;
        unsafe { ScreenToClient(windows.sidebar, &mut client) };

        let (target, hidden_items, visible_count) = {
            let target_index = if keyboard { None } else { self.sidebar_tile_at(client.x, client.y) };
            let state = self.state.borrow();
            let hidden = app().settings.borrow().hidden_performance_items.clone();
            let target = target_index.map(|index| {
                let item = &state.items[state.visible[index]];
                (item.keys().cloned().collect::<Vec<_>>(), item.title.clone())
            });
            let hidden_items: Vec<(Vec<String>, String)> =
                state.items.iter().filter(|item| item.is_hidden(&hidden)).map(|item| (item.keys().cloned().collect(), item.title.clone())).collect();
            (target, hidden_items, state.visible.len())
        };

        let menu = Menu::new();
        if let Some((_, title)) = &target {
            // Never hide the last tile.
            menu.item(MENU_HIDE, &format!("Hide {title}"), visible_count > 1);
            menu.separator();
        }
        let show = Menu::new();
        for (index, (_, title)) in hidden_items.iter().enumerate() {
            show.item(MENU_SHOW_BASE + index as u32, title, true);
        }
        if hidden_items.len() > 1 {
            show.separator();
            show.item(MENU_SHOW_ALL, "Show all", true);
        }
        menu.submenu("Show hidden items", show, !hidden_items.is_empty());

        let chosen = menu.track(self.hwnd.get(), point.x, point.y);
        match chosen {
            MENU_HIDE => {
                if let Some((keys, _)) = target {
                    self.set_hidden(&keys, true);
                }
            }
            MENU_SHOW_ALL => {
                app().settings.borrow_mut().hidden_performance_items.clear();
                self.save_hidden();
            }
            id if id >= MENU_SHOW_BASE => {
                if let Some((keys, _)) = hidden_items.get((id - MENU_SHOW_BASE) as usize) {
                    self.set_hidden(keys, false);
                }
            }
            _ => {}
        }
    }

    /// `keys`: all the keys of one tile.
    fn set_hidden(&self, keys: &[String], hidden: bool) {
        {
            let mut settings = app().settings.borrow_mut();
            let known = &mut settings.hidden_performance_items;
            known.retain(|key| !keys.contains(key));
            if hidden {
                known.extend_from_slice(keys);
            }
        }
        self.save_hidden();
    }

    fn save_hidden(&self) {
        app().settings.borrow().save_later();
        self.render(Refresh::All);
    }

    fn scroll_sidebar(&self, delta: i32) {
        let Some(windows) = self.windows.get() else {
            return;
        };
        let (_, height) = client_size(windows.sidebar);
        let maximum = (self.sidebar_content_height() - height).max(0);
        {
            let mut state = self.state.borrow_mut();
            let next = (state.sidebar_scroll + delta).clamp(0, maximum);
            if next == state.sidebar_scroll {
                return;
            }
            state.sidebar_scroll = next;
        }
        self.update_sidebar_scroll();
        invalidate(windows.sidebar);
    }

    // ---- detail and stats ---------------------------------------------------------

    fn paint_detail(&self, hwnd: HWND) {
        let app = app();
        let theme = app.theme.get();
        let metrics = app.metrics.get();
        let (width, height) = client_size(hwnd);
        let state = self.state.borrow();
        let history = app.history.borrow();
        let header = self.header_height();
        let title_height = metrics.px(34).max(metrics.large_line);
        paint_buffered(hwnd, theme.back, |surface| {
            surface.draw_text(&rect(0, 0, width, title_height), &state.title, metrics.large, theme.fore, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            let subtitle_top = title_height + metrics.px(2);
            surface.draw_text(
                &rect(metrics.px(2), subtitle_top, width, subtitle_top + metrics.px(22).max(metrics.line)),
                &state.subtitle,
                metrics.font,
                theme.fore,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );

            let area = rect(0, header, width, height);
            draw_graphs(surface, &state.graph, &area, &history, &theme, &metrics);
        });
    }

    fn update_stats_scroll(&self) {
        let Some(windows) = self.windows.get() else {
            return;
        };
        let (width, height) = client_size(windows.stats);
        let count = self.state.borrow().stats.len();
        // Laid out for the width left once a scroll bar shows, so the layout does not jump.
        let content = self.stats_content_height(width, count);
        let scroll = {
            let mut state = self.state.borrow_mut();
            state.stats_scroll = state.stats_scroll.clamp(0, (content - height).max(0));
            state.stats_scroll
        };
        set_scroll(windows.stats, content, height, scroll);
    }

    fn stat_rect(&self, index: usize, width: i32, count: usize, scroll: i32) -> RECT {
        let metrics = app().metrics.get();
        let (columns, block_width) = self.stats_columns(width, count);
        let (_, block_height) = self.stats_block();
        let left = (index % columns) as i32 * (block_width + metrics.px(8));
        let top = metrics.px(6) + (index / columns) as i32 * (block_height + metrics.px(2)) - scroll;
        rect(left, top, left + block_width, top + block_height)
    }

    fn paint_stats(&self, hwnd: HWND) {
        let app = app();
        let theme = app.theme.get();
        let metrics = app.metrics.get();
        let (width, _) = client_size(hwnd);
        let state = self.state.borrow();
        paint_buffered(hwnd, theme.back, |surface| {
            for (index, (label, value)) in state.stats.iter().enumerate() {
                let block = self.stat_rect(index, width, state.stats.len(), state.stats_scroll);
                if !surface.visible(&block) {
                    continue;
                }
                let label_bounds = rect(block.left, block.top, block.right, block.top + metrics.line);
                surface.draw_text(&label_bounds, label, metrics.font, theme.dim, DT_LEFT | DT_TOP | DT_SINGLELINE | DT_END_ELLIPSIS);
                let value_bounds = rect(block.left, label_bounds.bottom, block.right, label_bounds.bottom + metrics.value_line);
                surface.draw_text(&value_bounds, value, metrics.value, theme.fore, DT_LEFT | DT_TOP | DT_SINGLELINE | DT_END_ELLIPSIS);
            }
        });
    }

    fn stat_at(&self, x: i32, y: i32) -> Option<usize> {
        let windows = self.windows.get()?;
        let (width, _) = client_size(windows.stats);
        let state = self.state.borrow();
        (0..state.stats.len()).find(|index| win::contains(&self.stat_rect(*index, width, state.stats.len(), state.stats_scroll), x, y))
    }

    /// The tooltip for the stat under the mouse: its full text when the block cuts it off.
    fn stat_tooltip(&self) -> Option<String> {
        let windows = self.windows.get()?;
        let metrics = app().metrics.get();
        let state = self.state.borrow();
        let index = state.stats_hover?;
        let (label, value) = state.stats.get(index)?;
        let (width, _) = client_size(windows.stats);
        let block = self.stat_rect(index, width, state.stats.len(), state.stats_scroll);
        let available = block.right - block.left;
        let (label_width, value_width) = unsafe {
            let hdc = GetDC(windows.stats);
            let previous = SelectObject(hdc, metrics.font);
            let label_width = text_width(hdc, label);
            SelectObject(hdc, metrics.value);
            let value_width = text_width(hdc, value);
            SelectObject(hdc, previous);
            ReleaseDC(windows.stats, hdc);
            (label_width, value_width)
        };
        (label_width > available || value_width > available).then(|| format!("{label}: {value}"))
    }

    fn scroll_stats(&self, delta: i32) {
        let Some(windows) = self.windows.get() else {
            return;
        };
        let (width, height) = client_size(windows.stats);
        let count = self.state.borrow().stats.len();
        let maximum = (self.stats_content_height(width, count) - height).max(0);
        {
            let mut state = self.state.borrow_mut();
            let next = (state.stats_scroll + delta).clamp(0, maximum);
            if next == state.stats_scroll {
                return;
            }
            state.stats_scroll = next;
        }
        self.update_stats_scroll();
        invalidate(windows.stats);
    }

    // ---- messages ----------------------------------------------------------------

    fn part_message(&self, part: Part, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_ERASEBKGND => Some(1),
            WM_PAINT => {
                match part {
                    Part::Sidebar => crate::dev::time("paint_sidebar", || self.paint_sidebar(hwnd)),
                    Part::Detail => crate::dev::time("paint_detail", || self.paint_detail(hwnd)),
                    Part::Stats => crate::dev::time("paint_stats", || self.paint_stats(hwnd)),
                }
                Some(0)
            }
            WM_SIZE => {
                match part {
                    Part::Sidebar => self.update_sidebar_scroll(),
                    Part::Stats => self.update_stats_scroll(),
                    Part::Detail => {}
                }
                invalidate(hwnd);
                Some(0)
            }
            WM_VSCROLL => {
                let line = app().metrics.get().px(40);
                let (_, page) = client_size(hwnd);
                let current = match part {
                    Part::Stats => self.state.borrow().stats_scroll,
                    _ => self.state.borrow().sidebar_scroll,
                };
                let target = match (wparam & 0xFFFF) as i32 {
                    SB_LINEUP => current - line,
                    SB_LINEDOWN => current + line,
                    SB_PAGEUP => current - page,
                    SB_PAGEDOWN => current + page,
                    SB_TOP => 0,
                    SB_BOTTOM => i32::MAX / 2,
                    SB_THUMBTRACK => {
                        let mut info: SCROLLINFO = unsafe { std::mem::zeroed() };
                        info.cbSize = size_of::<SCROLLINFO>() as u32;
                        info.fMask = SIF_ALL;
                        unsafe { GetScrollInfo(hwnd, SB_VERT, &mut info) };
                        info.nTrackPos
                    }
                    _ => current,
                };
                match part {
                    Part::Stats => self.scroll_stats(target - current),
                    _ => self.scroll_sidebar(target - current),
                }
                Some(0)
            }
            WM_MOUSEWHEEL => {
                let delta = hiword(wparam) as u16 as i16 as i32;
                let mut lines = 3u32;
                unsafe { SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, (&mut lines as *mut u32).cast(), 0) };
                let step = -delta * lines.clamp(1, 10) as i32 * app().metrics.get().line / WHEEL_DELTA as i32;
                match part {
                    Part::Stats => self.scroll_stats(step),
                    Part::Sidebar => self.scroll_sidebar(step),
                    Part::Detail => return None,
                }
                Some(0)
            }
            WM_MOUSEMOVE => {
                match part {
                    Part::Sidebar => {
                        self.set_hover(hwnd, self.sidebar_tile_at(x_of(lparam), y_of(lparam)));
                        if !std::mem::replace(&mut self.state.borrow_mut().tracking_sidebar, true) {
                            track_leave(hwnd);
                        }
                    }
                    Part::Stats => {
                        let hover = self.stat_at(x_of(lparam), y_of(lparam));
                        let (changed, start_tracking) = {
                            let mut state = self.state.borrow_mut();
                            let changed = state.stats_hover != hover;
                            state.stats_hover = hover;
                            (changed, !std::mem::replace(&mut state.tracking_stats, true))
                        };
                        if start_tracking {
                            track_leave(hwnd);
                        }
                        if changed {
                            if let Some(windows) = self.windows.get() {
                                send(windows.tooltip, TTM_POP, 0, 0);
                            }
                        }
                    }
                    Part::Detail => {}
                }
                None
            }
            WM_MOUSELEAVE => {
                match part {
                    Part::Sidebar => {
                        self.state.borrow_mut().tracking_sidebar = false;
                        self.set_hover(hwnd, None);
                    }
                    Part::Stats => {
                        let mut state = self.state.borrow_mut();
                        state.tracking_stats = false;
                        state.stats_hover = None;
                    }
                    Part::Detail => {}
                }
                Some(0)
            }
            WM_LBUTTONDOWN if matches!(part, Part::Sidebar) => {
                if let Some(position) = self.sidebar_tile_at(x_of(lparam), y_of(lparam)) {
                    let key = {
                        let state = self.state.borrow();
                        state.items[state.visible[position]].key.clone()
                    };
                    self.select(&key);
                }
                Some(0)
            }
            WM_SETCURSOR if matches!(part, Part::Sidebar) && (lparam & 0xFFFF) as u32 == HTCLIENT => {
                let (x, y) = win::cursor_client(hwnd);
                if self.sidebar_tile_at(x, y).is_some() {
                    unsafe { SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_HAND)) };
                    return Some(1);
                }
                None
            }
            WM_CONTEXTMENU if matches!(part, Part::Sidebar) => {
                self.sidebar_menu(x_of(lparam), y_of(lparam));
                Some(0)
            }
            WM_NOTIFY if matches!(part, Part::Stats) => {
                // SAFETY: WM_NOTIFY carries an NMHDR, and TTN_GETDISPINFOW an NMTTDISPINFOW.
                let header = unsafe { &*(lparam as *const NMHDR) };
                if header.code == TTN_GETDISPINFOW {
                    let info = unsafe { &mut *(lparam as *mut NMTTDISPINFOW) };
                    let text = self.stat_tooltip().unwrap_or_default();
                    TOOLTIP_TEXT.with(|buffer| {
                        let mut buffer = buffer.borrow_mut();
                        *buffer = to_wide(&text);
                        info.lpszText = buffer.as_mut_ptr();
                    });
                    return Some(0);
                }
                None
            }
            _ => None,
        }
    }

    fn splitter_hit(&self, x: i32) -> bool {
        let split = self.split.get();
        x >= split && x < split + app().metrics.get().px(SPLITTER)
    }
}

thread_local! {
    // The text handed to the tooltip must outlive the notification.
    static TOOLTIP_TEXT: RefCell<Vec<u16>> = const { RefCell::new(Vec::new()) };
}

impl WindowProc for PerformancePage {
    fn message(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_PAINT => {
                let theme = app().theme.get();
                let metrics = app().metrics.get();
                let (_, height) = client_size(hwnd);
                let split = self.split.get();
                paint_buffered(hwnd, theme.back, |surface: &mut Surface| {
                    // A hairline in the middle of the splitter shows where it can be grabbed.
                    let middle = split + metrics.px(SPLITTER) / 2;
                    surface.fill(&rect(middle, metrics.px(6), middle + 1, height - metrics.px(6)), theme.border);
                });
                Some(0)
            }
            WM_SIZE => {
                self.layout();
                invalidate(hwnd);
                Some(0)
            }
            WM_SETCURSOR if (lparam & 0xFFFF) as u32 == HTCLIENT => {
                let (x, _) = win::cursor_client(hwnd);
                if self.splitter_hit(x) || self.drag.get().is_some() {
                    unsafe { SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_SIZEWE)) };
                    return Some(1);
                }
                None
            }
            WM_LBUTTONDOWN => {
                let x = x_of(lparam);
                if self.splitter_hit(x) {
                    self.drag.set(Some(x - self.split.get()));
                    unsafe { SetCapture(hwnd) };
                }
                Some(0)
            }
            WM_MOUSEMOVE => {
                const MK_LBUTTON: WPARAM = 1;
                if wparam & MK_LBUTTON == 0 {
                    self.drag.set(None); // released where this window was not told
                }
                if let Some(offset) = self.drag.get() {
                    let (width, _) = client_size(hwnd);
                    let split = self.clamp_split(x_of(lparam) - offset, width);
                    if split != self.split.get() {
                        self.chosen_split.set(split);
                        self.layout();
                        invalidate(hwnd);
                    }
                }
                Some(0)
            }
            WM_LBUTTONUP => {
                if self.drag.take().is_some() {
                    unsafe { ReleaseCapture() };
                }
                Some(0)
            }
            WM_CAPTURECHANGED => {
                // Also when another window takes the mouse mid-drag (Alt+Tab, a UAC prompt).
                self.drag.set(None);
                Some(0)
            }
            _ => common_message(hwnd, msg, wparam, lparam),
        }
    }
}

impl Page for PerformancePage {
    fn hwnd(&self) -> HWND {
        self.hwnd.get()
    }

    fn kind(&self) -> PageKind {
        PageKind::Performance
    }

    fn activate(&self) {
        self.active.set(true);
        self.update_sensor_polling();
        // Paint at once, with the history gathered in the background.
        self.render(Refresh::All);
    }

    fn deactivate(&self) {
        self.active.set(false);
        self.update_sensor_polling();
    }

    fn changed(&self, change: Change) {
        match change {
            Change::Perf if self.on_screen() => crate::dev::time("perf_render", || self.render(Refresh::Sample)),
            Change::Sensors if self.on_screen() => crate::dev::time("perf_render", || self.render(Refresh::Readings)),
            Change::Settings => self.update_sensor_polling(),
            _ => {}
        }
    }

    fn set_suspended(&self, suspended: bool) {
        self.suspended.set(suspended);
        self.update_sensor_polling();
        if !suspended && self.active.get() {
            // Catch up at once instead of showing the frame from before minimizing.
            self.render(Refresh::All);
        }
    }

    fn refresh(&self) {
        app().window().request_refresh();
    }

    fn apply_theme(&self) {
        if let Some(windows) = self.windows.get() {
            let dark = app().theme.get().dark;
            style_control(windows.sidebar, dark, ControlStyle::Explorer);
            style_control(windows.stats, dark, ControlStyle::Explorer);
            invalidate(windows.sidebar);
            invalidate(windows.detail);
            invalidate(windows.stats);
        }
        invalidate(self.hwnd.get());
    }

    fn apply_dpi(&self, old_dpi: u32, new_dpi: u32) {
        if old_dpi > 0 && old_dpi != new_dpi {
            self.chosen_split.set((self.chosen_split.get() * new_dpi as i32 + old_dpi as i32 / 2) / old_dpi as i32);
        }
        if let Some(windows) = self.windows.get() {
            send(windows.tooltip, TTM_SETMAXTIPWIDTH, 0, app().metrics.get().px(400) as isize);
        }
        self.layout();
    }
}

fn create_tooltip(owner: HWND, tool_window: HWND) -> HWND {
    let tooltip = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST,
            TOOLTIPS_CLASSW,
            std::ptr::null(),
            WS_POPUP | TTS_ALWAYSTIP | TTS_NOPREFIX,
            0,
            0,
            0,
            0,
            owner,
            std::ptr::null_mut(),
            instance(),
            std::ptr::null(),
        )
    };
    let tool = tool_info(tool_window);
    send(tooltip, TTM_ADDTOOLW, 0, &tool as *const TTTOOLINFOW as isize);
    send(tooltip, TTM_SETMAXTIPWIDTH, 0, app().metrics.get().px(400) as isize);
    tooltip
}

fn tool_info(tool_window: HWND) -> TTTOOLINFOW {
    let mut tool: TTTOOLINFOW = unsafe { std::mem::zeroed() };
    tool.cbSize = size_of::<TTTOOLINFOW>() as u32;
    tool.uFlags = TTF_SUBCLASS;
    tool.hwnd = tool_window;
    tool.uId = 1;
    // LPSTR_TEXTCALLBACKW: ask for the text when the tip is about to show.
    tool.lpszText = -1isize as *mut u16;
    tool
}

fn track_leave(hwnd: HWND) {
    let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
    unsafe { TrackMouseEvent(&mut track) };
}

fn set_scroll(hwnd: HWND, content: i32, page: i32, position: i32) {
    let info = SCROLLINFO {
        cbSize: size_of::<SCROLLINFO>() as u32,
        fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
        nMin: 0,
        nMax: (content - 1).max(0),
        nPage: page.max(0) as u32,
        nPos: position,
        nTrackPos: 0,
    };
    unsafe { SetScrollInfo(hwnd, SB_VERT, &info, 1) };
}

fn draw_graphs(surface: &mut Surface, graph: &DetailGraph, area: &RECT, history: &ftm_core::perf::History, theme: &crate::ui::theme::Theme, metrics: &crate::ui::theme::Metrics) {
    match graph {
        DetailGraph::None => {}
        DetailGraph::Single { key, caption, color, link_speed } => {
            let series = history.series(key);
            graph::draw(surface, *area, series, &Top::of_network(series, *link_speed), *color, theme.back, false, caption, theme, metrics);
        }
        DetailGraph::Cores { count } => {
            let columns = grid_columns(*count);
            let mut caption = String::new();
            for index in 0..*count {
                let cell = grid_cell(area, index, *count, columns, metrics.px(2));
                caption.clear();
                caption.push_str("CPU ");
                format::push_u64(&mut caption, index as u64);
                graph::draw(surface, cell, history.core(index), &Top::FULL, CPU_COLOR, theme.back, false, &caption, theme, metrics);
            }
        }
        DetailGraph::Members { members } => {
            let columns = if members.len() <= 2 { 1 } else { 2 };
            for (index, (key, caption)) in members.iter().enumerate() {
                let cell = grid_cell(area, index, members.len(), columns, metrics.px(2));
                graph::draw(surface, cell, history.series(key), &Top::FULL, DISK_COLOR, theme.back, false, caption, theme, metrics);
            }
        }
    }
}

// ---- text ---------------------------------------------------------------------------

fn whole(value: f64) -> String {
    format::fixed(value, 0)
}

fn rate(bytes_per_second: f64) -> String {
    format!("{}/s", format::bytes(bytes_per_second as i64))
}

/// Tiles are narrow and clip their second line, so this follows the main figure. The
/// no-break space keeps the value and unit together when the text wraps.
fn temperature_suffix(celsius: Option<f64>) -> String {
    celsius.map_or_else(String::new, |value| format!("  {}\u{00A0}°C", whole(value)))
}

fn temperature_text(celsius: Option<f64>) -> String {
    celsius.map_or_else(|| "Unavailable".to_string(), |value| format!("{} °C", whole(value)))
}

// ACPI thermal zones are not the CPU's own sensor, so the source is labeled.
fn cpu_temperature_text(readings: &HardwareReadings) -> String {
    if !readings.temperatures_read {
        return READING.into();
    }
    readings.cpu_temperature_celsius.map_or_else(|| "Unavailable".to_string(), |value| format!("{} °C (ACPI)", whole(value)))
}

fn hottest_disk_celsius(disk: &DiskSample, readings: &HardwareReadings) -> Option<f64> {
    std::iter::once(disk.disk_index)
        .chain(disk.members.iter().map(|member| member.disk_index))
        .filter_map(|index| readings.disks.get(&index).and_then(|health| health.temperature_celsius))
        .reduce(f64::max)
}

fn disk_health_suffix(disk: &DiskSample, readings: &HardwareReadings) -> String {
    let Some(health) = readings.disks.get(&disk.disk_index) else {
        return String::new();
    };
    let life = health.life_remaining_percent.map_or_else(String::new, |percent| format!("  {percent}% life"));
    temperature_suffix(health.temperature_celsius) + &life
}

fn gpu_celsius(gpu: &GpuSample, readings: &HardwareReadings) -> Option<f64> {
    readings.gpu_temperatures_celsius.get(&gpu.luid?).copied()
}

fn gpu_memory_text(gpu: &GpuSample) -> String {
    if gpu.dedicated_memory_total_bytes > 0 {
        format!("{} / {}", format::bytes(gpu.dedicated_memory_bytes), format::bytes(gpu.dedicated_memory_total_bytes))
    } else {
        format::bytes(gpu.dedicated_memory_bytes)
    }
}

fn network_subtitle(network: &NetSample) -> String {
    let ip = if network.ip_address.trim().is_empty() { "No IPv4" } else { &network.ip_address };
    format!("{ip}  {}", format::bits_per_second(network.link_speed_bits_per_second))
}

fn build_items(sample: &PerfSample, readings: &HardwareReadings) -> Vec<Item> {
    let mut items = vec![
        Item {
            key: "cpu".into(),
            name_key: None,
            title: "CPU".into(),
            subtitle: format!("{}%  {} GHz{}", whole(sample.cpu_percent), format::fixed(sample.cpu_speed_ghz, 2), temperature_suffix(readings.cpu_temperature_celsius)),
            color: CPU_COLOR,
            link_speed: 0,
        },
        Item {
            key: "memory".into(),
            name_key: None,
            title: "Memory".into(),
            subtitle: format!(
                "{} / {} ({}%)",
                format::bytes_u64(sample.memory_in_use_bytes()),
                format::bytes_u64(sample.total_memory_bytes),
                whole(sample.memory_percent())
            ),
            color: MEMORY_COLOR,
            link_speed: 0,
        },
    ];

    for disk in &sample.disks {
        items.push(Item {
            key: disk.key.clone(),
            name_key: None,
            title: disk.name.clone(),
            subtitle: format!(
                "Active {}%{}  R: {}  W: {}",
                whole(disk.active_percent),
                temperature_suffix(hottest_disk_celsius(disk, readings)),
                rate(disk.read_bytes_per_second),
                rate(disk.write_bytes_per_second)
            ),
            color: DISK_COLOR,
            link_speed: 0,
        });
    }
    for network in &sample.networks {
        items.push(Item {
            key: network.key.clone(),
            name_key: network.name_key.clone(),
            title: network.name.clone(),
            subtitle: network_subtitle(network),
            color: NETWORK_COLOR,
            link_speed: network.link_speed_bits_per_second,
        });
    }
    for gpu in &sample.gpus {
        items.push(Item {
            key: gpu.key.clone(),
            name_key: None,
            title: gpu.name.clone(),
            subtitle: format!("{}%{}  {}", whole(gpu.utilization_percent), temperature_suffix(gpu_celsius(gpu, readings)), gpu_memory_text(gpu)),
            color: GPU_COLOR,
            link_speed: 0,
        });
    }
    items
}

fn stat(label: &str, value: impl Into<String>) -> (String, String) {
    (label.to_string(), value.into())
}

fn build_detail(state: &mut State, sample: &PerfSample, readings: &HardwareReadings) {
    let Some(item) = state.items.iter().find(|item| item.key == state.selected) else {
        state.title.clear();
        state.subtitle.clear();
        state.graph = DetailGraph::None;
        state.stats.clear();
        return;
    };
    state.title = item.title.clone();
    state.subtitle = if item.key == "cpu" { sample.cpu_info.name.clone() } else { item.subtitle.clone() };
    let single = DetailGraph::Single { key: item.key.clone(), caption: item.title.clone(), color: item.color, link_speed: item.link_speed };
    let key = item.key.clone();

    if key == "cpu" {
        let info = &sample.cpu_info;
        state.graph = DetailGraph::Cores { count: sample.cpu_core_percents.len().max(1) };
        state.stats = vec![
            stat("Utilization", format!("{}%", whole(sample.cpu_percent))),
            stat("Speed", format!("{} GHz", format::fixed(sample.cpu_speed_ghz, 2))),
            stat("Base speed", format!("{} GHz", format::fixed(info.base_speed_ghz, 2))),
            stat("Temperature", cpu_temperature_text(readings)),
            stat("Virtualization", if info.virtualization_enabled { "Enabled" } else { "Disabled" }),
            stat("Sockets", info.sockets.to_string()),
            stat("Cores", info.cores.to_string()),
            stat("Logical processors", info.logical_processors.to_string()),
            stat("Processes", sample.process_count.to_string()),
            stat("Threads", sample.thread_count.to_string()),
            stat("Handles", sample.handle_count.to_string()),
            stat("Up time", format::duration(sample.uptime_ms)),
            stat("L1 cache", format::bytes_u64(info.l1_cache_bytes)),
            stat("L2 cache", format::bytes_u64(info.l2_cache_bytes)),
            stat("L3 cache", format::bytes_u64(info.l3_cache_bytes)),
        ];
        return;
    }

    if key == "memory" {
        let details = &sample.memory_details;
        state.graph = single;
        state.stats = vec![
            stat("In use", format::bytes_u64(sample.memory_in_use_bytes())),
            stat("Available", format::bytes_u64(sample.available_memory_bytes)),
            stat("Committed", format!("{} / {}", format::bytes_u64(sample.commit_total_bytes), format::bytes_u64(sample.commit_limit_bytes))),
            stat("Cached", format::bytes_u64(sample.system_cache_bytes)),
            stat("Paged pool", format::bytes_u64(details.paged_pool_bytes)),
            stat("Non-paged pool", format::bytes_u64(details.non_paged_pool_bytes)),
            stat("Compressed", details.compressed_bytes.map_or_else(|| "Unavailable".to_string(), format::bytes_u64)),
            stat("Speed", if details.speed_mtps == 0 { "Unknown".to_string() } else { format!("{} MT/s", details.speed_mtps) }),
            stat("Slots used", if details.slots_total == 0 { "Unknown".to_string() } else { format!("{} of {}", details.slots_used, details.slots_total) }),
            stat("Bandwidth R/W", "Unavailable"),
        ];
        return;
    }

    if let Some(disk) = sample.disks.iter().find(|disk| disk.key == key) {
        let used_percent = if disk.total_bytes <= 0 { 0.0 } else { disk.used_bytes as f64 / disk.total_bytes as f64 * 100.0 };
        let mut stats = vec![
            stat("Used", format::bytes(disk.used_bytes)),
            stat("Used %", format!("{}%", whole(used_percent))),
            stat("Free", format::bytes(disk.free_bytes)),
            stat("Capacity", format::bytes(disk.total_bytes)),
            stat("Active time", format!("{}%", whole(disk.active_percent))),
            stat("Read speed", rate(disk.read_bytes_per_second)),
            stat("Write speed", rate(disk.write_bytes_per_second)),
            stat("Format", disk.kind.clone()),
        ];
        if let Some(health) = readings.disks.get(&disk.disk_index) {
            stats.push(stat("Temperature", temperature_text(health.temperature_celsius)));
            stats.push(stat("Life remaining", health.life_remaining_percent.map_or_else(|| "Unavailable".to_string(), |life| format!("{life}%"))));
        }
        for member in &disk.members {
            stats.push(stat(
                &member.name,
                format!(
                    "{}%  R {}  W {}{}",
                    whole(member.active_percent),
                    rate(member.read_bytes_per_second),
                    rate(member.write_bytes_per_second),
                    disk_health_suffix(member, readings)
                ),
            ));
        }
        state.stats = stats;
        state.graph = if disk.members.is_empty() {
            single
        } else {
            DetailGraph::Members {
                members: disk
                    .members
                    .iter()
                    .map(|member| {
                        let caption = format!(
                            "{}   Active {}%   R: {}   W: {}{}",
                            member.name,
                            whole(member.active_percent),
                            rate(member.read_bytes_per_second),
                            rate(member.write_bytes_per_second),
                            disk_health_suffix(member, readings)
                        );
                        (member.key.clone(), caption)
                    })
                    .collect(),
            }
        };
        return;
    }

    if let Some(network) = sample.networks.iter().find(|network| network.key == key) {
        state.graph = single;
        state.stats = vec![
            stat("Send", rate(network.send_bytes_per_second)),
            stat("Receive", rate(network.receive_bytes_per_second)),
            stat("IPv4", if network.ip_address.trim().is_empty() { "None".to_string() } else { network.ip_address.clone() }),
            stat("Link speed", format::bits_per_second(network.link_speed_bits_per_second)),
            stat("Adapter", network.description.clone()),
        ];
        return;
    }

    if let Some(gpu) = sample.gpus.iter().find(|gpu| gpu.key == key) {
        state.graph = single;
        state.stats = vec![
            stat("Model", gpu.name.clone()),
            stat("Utilization", format!("{}%", whole(gpu.utilization_percent))),
            stat("Dedicated memory", gpu_memory_text(gpu)),
            stat("Shared memory", format::bytes(gpu.shared_memory_bytes)),
            stat("Temperature", if readings.temperatures_read { temperature_text(gpu_celsius(gpu, readings)) } else { READING.to_string() }),
            stat("Counters", gpu.description.clone()),
        ];
        return;
    }

    state.graph = single;
    state.stats.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_adapters_stay_hidden_with_another_guid() {
        let item = |key: &str, name_key: Option<&str>| Item {
            key: key.into(),
            name_key: name_key.map(Into::into),
            title: String::new(),
            subtitle: String::new(),
            color: 0,
            link_speed: 0,
        };
        let items = |guid, name_key| [item("cpu", None), item(guid, name_key)];
        let name = "net:vEthernet (Default Switch)";

        // Settings of an earlier version have the GUID only; the name is learned from it.
        let mut hidden = vec!["net:{A}".to_string()];
        let before = items("net:{A}", Some(name));
        assert!(before[1].is_hidden(&hidden) && !before[0].is_hidden(&hidden));
        hidden.extend(missing_name_keys(&before, &hidden));
        assert_eq!(hidden, ["net:{A}", name]);

        let after = items("net:{B}", Some(name));
        assert!(after[1].is_hidden(&hidden));
        assert!(missing_name_keys(&after, &hidden).is_empty());
        assert!(!items("net:{C}", Some("net:vEthernet (WSL)"))[1].is_hidden(&hidden));
        assert!(!items("net:{D}", None)[1].is_hidden(&hidden));
    }

    #[test]
    fn temperature_texts() {
        assert_eq!(temperature_suffix(Some(41.6)), "  42\u{00A0}°C");
        assert_eq!(temperature_suffix(None), "");
        assert_eq!(temperature_text(Some(58.85)), "59 °C");
        assert_eq!(temperature_text(None), "Unavailable");
        let mut readings = HardwareReadings::default();
        assert_eq!(cpu_temperature_text(&readings), READING);
        readings.temperatures_read = true;
        assert_eq!(cpu_temperature_text(&readings), "Unavailable");
        readings.cpu_temperature_celsius = Some(50.4);
        assert_eq!(cpu_temperature_text(&readings), "50 °C (ACPI)");
    }
}
