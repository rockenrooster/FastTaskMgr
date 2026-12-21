//! What the Processes and Details pages both do to the processes selected on them.

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{IDYES, MB_ICONERROR, MB_ICONQUESTION, MB_ICONWARNING, MB_OK, MB_YESNO};

use ftm_core::proc::ProcRow;
use ftm_core::proc::actions::{self, is_critical};
use ftm_core::win::window;

use super::{Grid, GridModel};
use crate::app::app;
use crate::ui::menu::Menu;
use crate::ui::win::message_box;

/// "notepad (1234)", or how many.
fn describe(rows: &[ProcRow], selected: &[usize]) -> String {
    if let [index] = *selected { format!("{} ({})", rows[index].name(), rows[index].pid) } else { format!("{} processes", selected.len()) }
}

/// What could not be done, in one box: after selecting everything there can be hundreds.
fn failure_text(what: &str, failed: &[&ProcRow]) -> Option<String> {
    const LISTED: usize = 10;
    match failed {
        [] => None,
        [row] => Some(format!("Could not {what} {}. Access may be denied.", row.name())),
        _ => {
            let mut text = format!("Could not {what} {} processes. Access may be denied.\n", failed.len());
            for row in failed.iter().take(LISTED) {
                text += &format!("\n{} ({})", row.name(), row.pid);
            }
            if failed.len() > LISTED {
                text += &format!("\nand {} more", failed.len() - LISTED);
            }
            Some(text)
        }
    }
}

fn report(page: HWND, title: &str, what: &str, failed: &[&ProcRow]) {
    if let Some(text) = failure_text(what, failed) {
        message_box(page, &text, title, MB_OK | MB_ICONERROR);
    }
}

/// Ends the selected processes. The pages call it by different names.
pub fn end_selected<M: GridModel<Row = ProcRow>>(page: HWND, grid: &Grid<M>, title: &str) {
    let (rows, selected) = grid.selection();
    if selected.is_empty() {
        return;
    }

    let has_critical = selected.iter().any(|index| is_critical(rows[*index].name()));
    let confirm = app().settings.borrow().confirm_before_end_process;
    if (confirm || has_critical) && message_box(page, &format!("End {}?", describe(&rows, &selected)), title, MB_YESNO | MB_ICONWARNING) != IDYES {
        return;
    }

    // This app comes last, or the others would survive it. It exits rather than being cut off, and
    // so gives the programs on the background cores all cores again.
    let own_pid = std::process::id();
    let failed: Vec<&ProcRow> = selected.iter().map(|index| &rows[*index]).filter(|row| row.pid != own_pid && !actions::end_process(row)).collect();
    report(page, title, "end", &failed);
    if selected.iter().any(|index| rows[*index].pid == own_pid) {
        app().window().exit();
        return;
    }
    app().window().request_refresh();
}

pub fn end_selected_tree<M: GridModel<Row = ProcRow>>(page: HWND, grid: &Grid<M>) {
    let Some((rows, index)) = grid.first_selected() else {
        return;
    };
    let row = &rows[index];
    let question = format!("End {} ({}) and all processes it started?", row.name(), row.pid);
    if message_box(page, &question, "End process tree", MB_YESNO | MB_ICONWARNING) != IDYES {
        return;
    }

    let failed = actions::end_process_tree(row, &rows);
    if !failed.is_empty() {
        message_box(page, &format!("Could not end {} process(es). Access may be denied.", failed.len()), "End process tree", MB_OK | MB_ICONERROR);
    }
    app().window().request_refresh();
}

/// Runs `action` on the first selected process and shows what went wrong.
pub fn with_selected<M: GridModel<Row = ProcRow>>(page: HWND, grid: &Grid<M>, title: &str, action: impl FnOnce(&ProcRow) -> ftm_core::Result<()>) {
    let Some((rows, index)) = grid.first_selected() else {
        return;
    };
    if let Err(error) = action(&rows[index]) {
        message_box(page, &error.message, title, MB_OK | MB_ICONERROR);
    }
}

/// Adds "Efficiency mode" for the first selected process, checked when it has it. Windows' own
/// critical processes are left alone, as in Task Manager.
pub fn add_efficiency_item(menu: &Menu, id: u32, row: Option<&ProcRow>) {
    let offered = row.is_some_and(|row| row.identity.is_accessible() && !is_critical(row.name()));
    menu.check(id, "Efficiency mode", offered && row.is_some_and(|row| actions::is_in_efficiency_mode(row.pid)), offered);
}

/// Turns efficiency mode on for the selected processes, or off when the first one has it.
pub fn toggle_efficiency<M: GridModel<Row = ProcRow>>(page: HWND, grid: &Grid<M>) {
    const TITLE: &str = "Efficiency mode";
    let (rows, selected) = grid.selection();
    let Some(first) = selected.first() else {
        return;
    };
    let on = !actions::is_in_efficiency_mode(rows[*first].pid);
    if on && app().settings.borrow().confirm_before_efficiency_mode {
        let question = format!(
            "Turn on efficiency mode for {}?\n\nIt then runs at idle priority and saves power. Whatever waits for it can become slow.",
            describe(&rows, &selected)
        );
        if message_box(page, &question, TITLE, MB_YESNO | MB_ICONQUESTION) != IDYES {
            return;
        }
    }

    let allowed = selected.iter().map(|index| &rows[*index]).filter(|row| !is_critical(row.name()));
    let failed: Vec<&ProcRow> = allowed.filter(|row| actions::set_efficiency_mode(row.pid, row.create_time, on).is_err()).collect();
    app().window().refresh_processes(selected.iter().map(|index| rows[*index].pid));
    report(page, TITLE, "change", &failed);
}

/// Adds "Switch to", for a process with a window.
pub fn add_switch_item(menu: &Menu, id: u32, row: Option<&ProcRow>) {
    let has_window = row.is_some_and(|row| row.pid != std::process::id() && window::main_window(row.pid).is_some());
    menu.item(id, "Switch to", has_window);
}

/// Brings the process's window forward, and gets this one out of the way if the user wants that.
pub fn switch_to(row: &ProcRow) {
    let Some(target) = window::main_window(row.pid) else {
        return;
    };
    if window::bring_to_front(target) && app().settings.borrow().minimize_on_use {
        app().window().minimize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ftm_core::proc::{ProcessSampler, SampleOptions};

    #[test]
    fn many_failures_make_one_message() {
        let mut rows = Vec::new();
        ProcessSampler::new().sample(SampleOptions::default(), &mut rows);
        assert!(rows.len() > 12);
        let failed: Vec<&ProcRow> = rows.iter().collect();
        assert_eq!(failure_text("end", &[]), None);
        assert_eq!(failure_text("end", &failed[1..2]), Some(format!("Could not end {}. Access may be denied.", rows[1].name())));
        let text = failure_text("end", &failed[..12]).expect("text");
        assert!(text.starts_with("Could not end 12 processes. Access may be denied.\n\n") && text.ends_with("\nand 2 more"), "{text}");
        assert_eq!(text.lines().count(), 13);
        assert!(!failure_text("end", &failed[..10]).expect("text").contains("more"));
    }

    #[test]
    fn a_question_names_one_process_and_counts_more() {
        let mut rows = Vec::new();
        ProcessSampler::new().sample(SampleOptions::default(), &mut rows);
        assert_eq!(describe(&rows, &[1]), format!("{} ({})", rows[1].name(), rows[1].pid));
        assert_eq!(describe(&rows, &[1, 2, 3]), "3 processes");
    }
}
