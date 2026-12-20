//! Background cores: keeps chosen programs, and everything they start, on one half of the
//! processor while the PC is in use, and gives them the rest while nobody is there. The reasons
//! and measurements are in docs/background-cores.md.
//!
//! The limit is a processor affinity mask, because child processes inherit it. The mask is also
//! the only record of what is limited: while nobody is at the PC, the programs get not the full
//! mask but one that leaves out a single thread, and their children inherit that too. Following
//! the process tree instead would lose every process whose parent has already ended.

mod engine;
mod presence;
mod rules;
mod suggest;
mod topology;
mod tree;
mod usage;

pub use engine::{Engine, release_all};
pub use presence::{Signals, foreground_fills_screen, idle_time, is_away, program_in_front, program_of};
pub use rules::{Rules, is_refused, program_for};
pub use suggest::Kind;
pub use topology::{Halves, cpu_ranges};
pub use usage::{Candidate, Usage, candidates};
