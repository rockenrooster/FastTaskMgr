//! One look at the running programs: who started whom, and who shows a window.

use std::collections::{HashMap, HashSet};

use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT};
use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GWL_STYLE, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW, GetWindowThreadProcessId, IsWindowVisible, WS_CAPTION};

use super::engine::Id;
use crate::proc::snapshot::Snapshot;
use crate::win::from_wide;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, PartialOrd, Ord)]
pub(super) enum Window {
    #[default]
    None,
    /// A proper window, but not shown: the program waits in the notification area.
    Hidden,
    Visible,
}

#[derive(Clone, Debug)]
pub(super) struct Node {
    pub id: Id,
    /// The file name, in lower case.
    pub name: String,
    /// Kernel plus user time, in 100 ns units.
    pub cpu_time: u64,
    pub session: u32,
    pub window: Window,
    /// It shows a window, or something it has started does.
    pub leads_to_window: bool,
    parent: Option<usize>,
}

#[derive(Default)]
pub(super) struct Tree {
    nodes: Vec<Node>,
    /// The names of programs that show a window, or have started one that does.
    with_window: HashSet<String>,
}

impl Tree {
    pub fn read(snapshot: &Snapshot) -> Tree {
        let windows = read_windows();
        let mut parents = Vec::new();
        let mut nodes: Vec<Node> = Vec::new();
        let mut by_pid: HashMap<u32, usize> = HashMap::new();
        for process in snapshot.processes().filter(|process| process.pid > 4 && process.thread_count > 0) {
            by_pid.insert(process.pid, nodes.len());
            parents.push(process.parent_pid);
            nodes.push(Node {
                id: (process.pid, process.create_time),
                name: from_wide(process.name).to_lowercase(),
                cpu_time: process.cpu_time,
                session: process.session_id,
                window: windows.get(&process.pid).copied().unwrap_or_default(),
                leads_to_window: false,
                parent: None,
            });
        }
        for index in 0..nodes.len() {
            // A parent PID outlives the parent and may have a new owner, which is younger.
            let born = nodes[index].id.1;
            nodes[index].parent = by_pid.get(&parents[index]).copied().filter(|parent| *parent != index && nodes[*parent].id.1 <= born);
        }
        Tree::finish(nodes)
    }

    fn finish(mut nodes: Vec<Node>) -> Tree {
        for index in 0..nodes.len() {
            if nodes[index].window != Window::Visible {
                continue;
            }
            let mut next = Some(index);
            while let Some(index) = next.filter(|index| !nodes[*index].leads_to_window) {
                nodes[index].leads_to_window = true;
                next = nodes[index].parent;
            }
        }
        let with_window = nodes.iter().filter(|node| node.leads_to_window).map(|node| node.name.clone()).collect();
        Tree { nodes, with_window }
    }

    /// Whether some copy of this program shows a window.
    pub fn shows_window(&self, name: &str) -> bool {
        self.with_window.contains(name)
    }

    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    pub fn node(&self, index: usize) -> &Node {
        &self.nodes[index]
    }

    pub fn parent(&self, index: usize) -> Option<usize> {
        self.nodes[index].parent
    }

    #[cfg(test)]
    pub fn made_of(processes: Vec<(String, Option<usize>, Window, u32)>) -> Tree {
        let node = |(index, (name, parent, window, session)): (usize, (String, Option<usize>, Window, u32))| Node {
            id: (index as u32 + 100, index as i64),
            name,
            cpu_time: 0,
            session,
            window,
            leads_to_window: false,
            parent,
        };
        Tree::finish(processes.into_iter().enumerate().map(node).collect())
    }

    #[cfg(test)]
    pub fn set_cpu_time(&mut self, index: usize, cpu_time: u64) {
        self.nodes[index].cpu_time = cpu_time;
    }
}

/// The best window each process has. Windows on another virtual desktop count as visible.
fn read_windows() -> HashMap<u32, Window> {
    unsafe extern "system" fn visit(hwnd: HWND, found: LPARAM) -> i32 {
        let (mut pid, mut bounds) = (0, RECT { left: 0, top: 0, right: 0, bottom: 0 });
        // SAFETY: `found` is the map passed to EnumWindows below, alive for the call.
        let found = unsafe { &mut *(found as *mut HashMap<u32, Window>) };
        let (titled, visible, style) = unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
            GetWindowRect(hwnd, &mut bounds);
            (GetWindowTextLengthW(hwnd) > 0, IsWindowVisible(hwnd) != 0, GetWindowLongPtrW(hwnd, GWL_STYLE) as u32)
        };
        // Programs keep all sorts of invisible helper windows: tiny, or without a title bar.
        let proper = titled && bounds.right - bounds.left > 60 && bounds.bottom - bounds.top > 40;
        let window = match (proper, visible) {
            (true, true) => Window::Visible,
            (true, false) if style & WS_CAPTION == WS_CAPTION => Window::Hidden,
            _ => Window::None,
        };
        let best = found.entry(pid).or_default();
        *best = (*best).max(window);
        1
    }

    let mut found = HashMap::new();
    unsafe { EnumWindows(Some(visit), &mut found as *mut HashMap<u32, Window> as LPARAM) };
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_look_finds_this_process_and_its_parent() {
        let mut snapshot = Snapshot::new();
        assert!(snapshot.read());
        let tree = Tree::read(&snapshot);
        let own = tree.nodes().iter().position(|node| node.id.0 == std::process::id()).expect("own process");
        assert!(tree.node(own).name.ends_with(".exe") && tree.node(own).cpu_time > 0);
        assert!(tree.parent(own).is_some_and(|parent| tree.node(parent).id.1 <= tree.node(own).id.1));
        // Lines of parents end.
        for mut index in 0..tree.nodes().len() {
            let mut steps = 0;
            while let Some(parent) = tree.parent(index).filter(|_| steps < 1000) {
                (index, steps) = (parent, steps + 1);
            }
            assert!(steps < 1000);
        }
    }
}
