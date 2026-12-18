//! Watch only the child that this recorder started and its observed descendants.
use std::collections::BTreeMap;
use sysinfo::{Pid, Process, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System};

pub(crate) struct Watch {
    pid: Pid,
    born: Option<u64>,
    descendants: BTreeMap<Pid, u64>,
}
fn alive(p: &Process) -> bool {
    !matches!(p.status(), ProcessStatus::Zombie | ProcessStatus::Dead)
}
fn snapshot() -> Option<System> {
    // Use a fresh view. An entry left over from an unsuccessful refresh must
    // never turn into an extra RSS sample or a false clean shutdown.
    let mut system = System::new();
    let count = system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().without_tasks().with_memory(),
    );
    (count > 0 && system.process(Pid::from_u32(std::process::id())).is_some()).then_some(system)
}
impl Watch {
    pub(crate) fn new(pid: u32) -> Self {
        Self {
            pid: Pid::from_u32(pid),
            born: None,
            descendants: BTreeMap::new(),
        }
    }
    pub(crate) fn sample(&mut self) -> Option<f64> {
        let sys = snapshot()?;
        let root = sys.process(self.pid)?;
        if !alive(root)
            || root.start_time() == 0
            || *self.born.get_or_insert(root.start_time()) != root.start_time()
        {
            return None;
        }
        loop {
            let before = self.descendants.len();
            for (&id, p) in sys.processes() {
                let Some(parent) = p.parent() else { continue };
                if id == self.pid || !alive(p) {
                    continue;
                }
                if parent == self.pid
                    || self.descendants.get(&parent).is_some_and(|birth| {
                        sys.process(parent)
                            .is_some_and(|q| q.start_time() == *birth)
                    })
                {
                    self.descendants.insert(id, p.start_time());
                }
            }
            if self.descendants.len() == before {
                break;
            }
        }
        (root.memory() > 0).then(|| root.memory() as f64 / 1048576.)
    }
    pub(crate) fn remaining(&self) -> Option<usize> {
        self.born?;
        let sys = snapshot()?;
        Some(
            self.descendants
                .iter()
                .filter(|(id, birth)| {
                    sys.process(**id)
                        .is_some_and(|p| alive(p) && p.start_time() == **birth)
                })
                .count(),
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn current_rss_and_reused_identity() {
        let mut w = Watch::new(std::process::id());
        assert_eq!(w.remaining(), None);
        assert!(w.sample().is_some_and(|rss| rss > 0.));
        w.born = Some(1);
        assert_eq!(w.sample(), None);
    }
}
