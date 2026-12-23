//! Host-interference detection for wall-clock timing gates.
//!
//! A timing assertion on a virtualized host cannot tell the engine's own
//! pauses from time the hypervisor took away: a busy loop can lose 10 ms at
//! a stroke while the guest thread never blocks. Raising a limit would hide
//! real regressions and skipping the gate would stop measuring, so a gate
//! instead brackets each measured span with [`ThreadCpuReading`]s and judges
//! the span only when the host left it alone, **at the grain of the thing
//! being measured**: a steal tick on another CPU during an unrelated moment
//! must not throw away a clean measurement.
//!
//! A reading carries, for the calling thread: the CPU it is scheduled on
//! (`/proc/thread-self/stat` field 39), that CPU's steal ticks and the
//! whole-system steal ticks (`/proc/stat`), and the thread's cumulative
//! scheduler run delay (`/proc/thread-self/schedstat`). A span is clean when
//! the thread stayed on one CPU, that CPU recorded no steal, and the run
//! delay stayed within the caller's budget; whole-system steal is reported
//! so a gate can also guard a window in which it blocks on another thread.
//! Steal counters are coarse (one tick is typically 10 ms), so a caller
//! sampling consecutive spans should also drop a span's neighbours within
//! one tick of an increment — see [`STEAL_TICK`].
//!
//! On platforms without these counters (macOS developer machines run on
//! bare metal) interference is not observable and spans stand as run. A
//! valid span still has to meet the gate's unchanged limit: this module
//! only decides whether the measurement is attributable to the engine.

use std::fmt;
use std::fs;
use std::time::Duration;

/// One kernel steal tick: the granularity of the `/proc/stat` steal
/// counters. An increment observed now may describe steal up to one tick in
/// the past, so measurements neighbouring an increment within this margin
/// are not attributable either way.
pub const STEAL_TICK: Duration = Duration::from_millis(10);

/// The counters the clean-span judgement reads, behind an injectable source
/// so the module's tests can feed it readings.
trait CounterSource {
    fn proc_stat(&self) -> Option<String>;
    fn thread_stat(&self) -> Option<String>;
    fn thread_schedstat(&self) -> Option<String>;
}

struct RealSource;

impl CounterSource for RealSource {
    fn proc_stat(&self) -> Option<String> {
        fs::read_to_string("/proc/stat").ok()
    }

    fn thread_stat(&self) -> Option<String> {
        fs::read_to_string("/proc/thread-self/stat").ok()
    }

    fn thread_schedstat(&self) -> Option<String> {
        fs::read_to_string("/proc/thread-self/schedstat").ok()
    }
}

/// One instant's host counters, taken on and about the calling thread.
#[derive(Debug, Clone, Copy)]
pub struct ThreadCpuReading {
    cpu: Option<u32>,
    cpu_steal_ticks: Option<u64>,
    total_steal_ticks: Option<u64>,
    run_delay_ns: Option<u64>,
}

impl ThreadCpuReading {
    /// Reads the counters now. A counter whose file is absent or malformed
    /// reads as unobservable rather than as an error.
    #[must_use]
    pub fn now() -> Self {
        Self::from_source(&RealSource)
    }

    fn from_source(source: &dyn CounterSource) -> Self {
        let cpu = source.thread_stat().and_then(|stat| parse_task_cpu(&stat));
        let stat = source.proc_stat();
        let cpu_steal_ticks = match (cpu, &stat) {
            (Some(cpu), Some(stat)) => parse_steal(stat, Some(cpu)),
            _ => None,
        };
        let total_steal_ticks = stat.as_deref().and_then(|stat| parse_steal(stat, None));
        let run_delay_ns = source
            .thread_schedstat()
            .and_then(|stat| stat.split_whitespace().nth(1)?.parse().ok());
        Self {
            cpu,
            cpu_steal_ticks,
            total_steal_ticks,
            run_delay_ns,
        }
    }
}

/// What the host did to the calling thread between two readings of one
/// measured span.
#[derive(Debug, Clone, Copy)]
pub struct SpanVerdict {
    /// The thread moved to another CPU, so its steal column cannot be
    /// attributed across the span.
    pub migrated: bool,
    /// Steal ticks on the thread's own CPU across the span.
    pub cpu_steal_ticks: u64,
    /// Steal ticks on every CPU across the span — for windows in which the
    /// measuring thread blocks on another thread, whose CPU is unknown.
    pub total_steal_ticks: u64,
    /// Time the calling thread sat runnable but off-CPU, in nanoseconds.
    pub run_delay_ns: u64,
    /// False when the platform exposes none of the counters, so nothing
    /// about the host can be observed.
    pub counters_observed: bool,
}

impl SpanVerdict {
    /// Whether the span is attributable to the engine at thread grain: no
    /// migration, no steal tick on the thread's own CPU, and a run delay
    /// within `run_delay_budget`. Unobservable counters count as clean —
    /// there is nothing to attribute to the host. Whole-system steal is
    /// deliberately not judged here; gates that block on other threads
    /// inside a measured window check [`SpanVerdict::total_steal_ticks`]
    /// over that window themselves.
    #[must_use]
    pub fn clean(&self, run_delay_budget: Duration) -> bool {
        if !self.counters_observed {
            return true;
        }
        !self.migrated
            && self.cpu_steal_ticks == 0
            && u128::from(self.run_delay_ns) <= run_delay_budget.as_nanos()
    }
}

impl fmt::Display for SpanVerdict {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.counters_observed {
            return write!(formatter, "host counters unobservable");
        }
        write!(
            formatter,
            "{} own-cpu steal ticks, {} total steal ticks, {} ns run delay{}",
            self.cpu_steal_ticks,
            self.total_steal_ticks,
            self.run_delay_ns,
            if self.migrated { ", migrated" } else { "" }
        )
    }
}

/// The host's work between `before` and `after`, which must be two readings
/// taken on the same thread in that order.
#[must_use]
pub fn verdict_between(before: &ThreadCpuReading, after: &ThreadCpuReading) -> SpanVerdict {
    let migrated = match (before.cpu, after.cpu) {
        (Some(a), Some(b)) => a != b,
        _ => false,
    };
    let cpu_steal = match (before.cpu_steal_ticks, after.cpu_steal_ticks) {
        // A migrated thread's two readings come from different columns; the
        // delta is meaningless, and `migrated` already dirties the span.
        (Some(a), Some(b)) if !migrated => Some(b.saturating_sub(a)),
        _ => None,
    };
    let total_steal = match (before.total_steal_ticks, after.total_steal_ticks) {
        (Some(a), Some(b)) => Some(b.saturating_sub(a)),
        _ => None,
    };
    let run_delay = match (before.run_delay_ns, after.run_delay_ns) {
        (Some(a), Some(b)) => Some(b.saturating_sub(a)),
        _ => None,
    };
    SpanVerdict {
        migrated,
        cpu_steal_ticks: cpu_steal.unwrap_or(0),
        total_steal_ticks: total_steal.unwrap_or(0),
        run_delay_ns: run_delay.unwrap_or(0),
        counters_observed: migrated
            || cpu_steal.is_some()
            || total_steal.is_some()
            || run_delay.is_some(),
    }
}

/// No clean measurement was reached: every attempt saw host interference.
pub struct HostUnfitForTiming {
    /// How many rounds ran.
    pub rounds: usize,
    /// The last round's verdict.
    pub last: SpanVerdict,
}

impl fmt::Debug for HostUnfitForTiming {
    /// The test harness prints errors with `Debug`, and the words
    /// "host unfit for timing" are the contract a failing gate reports, so
    /// `Debug` carries the same message as [`fmt::Display`].
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}

impl fmt::Display for HostUnfitForTiming {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "host unfit for timing: {} rounds each saw interference (last: {})",
            self.rounds, self.last
        )
    }
}

impl std::error::Error for HostUnfitForTiming {}

/// Runs `round` up to `max_rounds` times and returns the first outcome whose
/// bracketing readings show a clean span at thread grain, with that span's
/// verdict. The caller asserts its unchanged limit on the returned outcome;
/// an interfered round is discarded and repeated, never judged.
///
/// # Errors
/// [`HostUnfitForTiming`] when every round saw interference.
pub fn valid_timing_round<T>(
    max_rounds: usize,
    run_delay_budget: Duration,
    round: impl FnMut() -> T,
) -> Result<(T, SpanVerdict), HostUnfitForTiming> {
    valid_timing_round_from(&RealSource, max_rounds, run_delay_budget, round)
}

fn valid_timing_round_from<T>(
    source: &dyn CounterSource,
    max_rounds: usize,
    run_delay_budget: Duration,
    mut round: impl FnMut() -> T,
) -> Result<(T, SpanVerdict), HostUnfitForTiming> {
    let rounds = max_rounds.max(1);
    let mut last = SpanVerdict {
        migrated: false,
        cpu_steal_ticks: 0,
        total_steal_ticks: 0,
        run_delay_ns: 0,
        counters_observed: false,
    };
    for _ in 0..rounds {
        let before = ThreadCpuReading::from_source(source);
        let outcome = round();
        let after = ThreadCpuReading::from_source(source);
        let verdict = verdict_between(&before, &after);
        if verdict.clean(run_delay_budget) {
            return Ok((outcome, verdict));
        }
        last = verdict;
    }
    Err(HostUnfitForTiming { rounds, last })
}

/// The CPU the calling thread is scheduled on: field 39 of
/// `/proc/thread-self/stat`. The comm field may contain spaces, so fields
/// are counted after its closing parenthesis (state is field 3).
fn parse_task_cpu(stat: &str) -> Option<u32> {
    let after_comm = &stat[stat.rfind(')')? + 1..];
    after_comm.split_whitespace().nth(36)?.parse().ok()
}

/// Steal ticks from `/proc/stat`: the aggregate `cpu` line, or one `cpuN`
/// line. Steal is the 8th value after the label
/// (`user nice system idle iowait irq softirq steal ...`).
fn parse_steal(stat: &str, cpu: Option<u32>) -> Option<u64> {
    let label = cpu.map_or_else(|| "cpu".to_owned(), |n| format!("cpu{n}"));
    let line = stat
        .lines()
        .find(|line| line.split_whitespace().next() == Some(label.as_str()))?;
    line.split_whitespace().nth(8)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// A source the tests feed with queued `/proc` texts.
    struct FakeSource {
        proc_stat: RefCell<Vec<String>>,
        thread_stat: String,
        schedstat: RefCell<Vec<String>>,
    }

    impl CounterSource for FakeSource {
        fn proc_stat(&self) -> Option<String> {
            let mut queue = self.proc_stat.borrow_mut();
            Some(if queue.len() > 1 {
                queue.remove(0)
            } else {
                queue.first()?.clone()
            })
        }

        fn thread_stat(&self) -> Option<String> {
            Some(self.thread_stat.clone())
        }

        fn thread_schedstat(&self) -> Option<String> {
            let mut queue = self.schedstat.borrow_mut();
            Some(if queue.len() > 1 {
                queue.remove(0)
            } else {
                queue.first()?.clone()
            })
        }
    }

    fn thread_stat_on_cpu(cpu: u32) -> String {
        let mut fields = vec!["0".to_owned(); 50];
        fields[36] = cpu.to_string();
        format!("1234 (a comm) {}", fields.join(" "))
    }

    fn proc_stat(total_steal: u64, cpu2_steal: u64) -> String {
        format!(
            "cpu  10 0 10 100 0 0 0 {total_steal} 0 0\n\
             cpu0 1 0 1 10 0 0 0 0 0 0\n\
             cpu2 1 0 1 10 0 0 0 {cpu2_steal} 0 0\n\
             intr 0\n"
        )
    }

    #[test]
    fn the_proc_files_parse_field_by_field() {
        assert_eq!(parse_task_cpu(&thread_stat_on_cpu(2)), Some(2));
        let stat = proc_stat(7, 3);
        assert_eq!(parse_steal(&stat, None), Some(7));
        assert_eq!(parse_steal(&stat, Some(2)), Some(3));
        assert_eq!(parse_steal(&stat, Some(1)), None);
    }

    #[test]
    fn a_still_thread_with_no_steal_is_clean_and_each_disturbance_dirties() {
        let budget = Duration::from_millis(1);
        let source = FakeSource {
            proc_stat: RefCell::new(vec![proc_stat(5, 1)]),
            thread_stat: thread_stat_on_cpu(2),
            schedstat: RefCell::new(vec!["100 2000 1".to_owned()]),
        };
        let a = ThreadCpuReading::from_source(&source);
        let verdict = verdict_between(&a, &ThreadCpuReading::from_source(&source));
        assert!(verdict.clean(budget), "{verdict}");

        // Own-CPU steal dirties.
        let source = FakeSource {
            proc_stat: RefCell::new(vec![proc_stat(5, 1), proc_stat(6, 2)]),
            thread_stat: thread_stat_on_cpu(2),
            schedstat: RefCell::new(vec!["100 2000 1".to_owned()]),
        };
        let a = ThreadCpuReading::from_source(&source);
        let verdict = verdict_between(&a, &ThreadCpuReading::from_source(&source));
        assert!(!verdict.clean(budget));
        assert_eq!(verdict.cpu_steal_ticks, 1);

        // Steal on another CPU alone leaves the thread-grain span clean but
        // reports the total for window checks.
        let source = FakeSource {
            proc_stat: RefCell::new(vec![proc_stat(5, 1), proc_stat(9, 1)]),
            thread_stat: thread_stat_on_cpu(2),
            schedstat: RefCell::new(vec!["100 2000 1".to_owned()]),
        };
        let a = ThreadCpuReading::from_source(&source);
        let verdict = verdict_between(&a, &ThreadCpuReading::from_source(&source));
        assert!(verdict.clean(budget));
        assert_eq!(verdict.total_steal_ticks, 4);

        // Run delay beyond the budget dirties.
        let source = FakeSource {
            proc_stat: RefCell::new(vec![proc_stat(5, 1)]),
            thread_stat: thread_stat_on_cpu(2),
            schedstat: RefCell::new(vec!["100 2000 1".to_owned(), "100 4000000 1".to_owned()]),
        };
        let a = ThreadCpuReading::from_source(&source);
        let verdict = verdict_between(&a, &ThreadCpuReading::from_source(&source));
        assert!(!verdict.clean(budget));
        assert!(verdict.run_delay_ns > 1_000_000);
    }

    #[test]
    fn an_always_interfered_host_is_reported_unfit() -> Result<(), String> {
        // Every round sees one more own-CPU steal tick, so no round is ever
        // clean and the helper must say the host is unfit.
        let stats: Vec<String> = (0..64).map(|i| proc_stat(i, i)).collect();
        let source = FakeSource {
            proc_stat: RefCell::new(stats),
            thread_stat: thread_stat_on_cpu(2),
            schedstat: RefCell::new(vec!["100 0 1".to_owned()]),
        };
        let outcome = valid_timing_round_from(&source, 5, Duration::from_millis(1), || 7_u32);
        let Err(unfit) = outcome else {
            return Err("an always-stolen host must be unfit".to_owned());
        };
        assert_eq!(unfit.rounds, 5);
        assert!(unfit.to_string().contains("host unfit for timing"));
        assert!(format!("{unfit:?}").contains("host unfit for timing"));
        Ok(())
    }

    #[test]
    fn probes_read_the_real_counters_where_the_platform_has_them() {
        let before = ThreadCpuReading::now();
        let verdict = verdict_between(&before, &ThreadCpuReading::now());
        if cfg!(target_os = "linux") {
            assert!(verdict.counters_observed);
        }
    }
}
