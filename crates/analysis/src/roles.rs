//! Thread role classification by name (Unreal, Unity, generic fallback).

use model::ThreadStat;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Main,
    Render,
    Rhi,
    Worker,
    Physics,
    Other,
}

fn kind(t: &ThreadStat) -> Kind {
    let Some(n) = t.name.as_deref() else {
        return Kind::Other;
    };
    let n = n.trim().to_ascii_lowercase();
    if n.starts_with("gamethread") {
        Kind::Main
    } else if n.starts_with("renderthread") || n.starts_with("unitygfxdeviceworker") {
        Kind::Render
    } else if n.starts_with("rhithread") || n.starts_with("rhisubmissionthread") {
        Kind::Rhi
    } else if n.starts_with("foreground worker")
        || n.starts_with("background worker")
        || n.starts_with("taskgraphthread")
        || n.starts_with("job.worker")
    {
        Kind::Worker
    } else if n.starts_with("chaos") {
        Kind::Physics
    } else {
        Kind::Other
    }
}

/// Roles of the target's threads.
#[derive(Debug, Clone, Default)]
pub struct Roles<'a> {
    /// The game's main (game logic) thread.
    pub main: Option<&'a ThreadStat>,
    /// Render thread (or the presenter when it is not the main thread).
    pub render: Option<&'a ThreadStat>,
    /// Graphics-API submission thread (RHI), if the engine has one.
    pub rhi: Option<&'a ThreadStat>,
    /// Job/worker threads, busiest first.
    pub workers: Vec<&'a ThreadStat>,
    /// Physics threads, busiest first.
    pub physics: Vec<&'a ThreadStat>,
}

fn busiest<'a>(it: impl Iterator<Item = &'a ThreadStat>) -> Option<&'a ThreadStat> {
    it.max_by(|a, b| a.busy.total_cmp(&b.busy))
}

fn by_busy_desc(v: &mut [&ThreadStat]) {
    v.sort_by(|a, b| b.busy.total_cmp(&a.busy));
}

pub fn classify_threads(threads: &[ThreadStat]) -> Roles<'_> {
    let of = |k: Kind| threads.iter().filter(move |t| kind(t) == k);
    let mut workers: Vec<&ThreadStat> = of(Kind::Worker).collect();
    let mut physics: Vec<&ThreadStat> = of(Kind::Physics).collect();
    by_busy_desc(&mut workers);
    by_busy_desc(&mut physics);

    let main = busiest(of(Kind::Main))
        .or_else(|| busiest(of(Kind::Other)))
        .or_else(|| threads.iter().find(|t| t.is_presenter))
        .or_else(|| busiest(threads.iter()));
    let same = |t: &ThreadStat| main.is_some_and(|m| m.tid == t.tid);
    let render = busiest(of(Kind::Render).filter(|t| !same(t))).or_else(|| {
        threads
            .iter()
            .find(|t| t.is_presenter && !same(t) && matches!(kind(t), Kind::Other | Kind::Render))
    });
    let rhi = busiest(of(Kind::Rhi).filter(|t| !same(t)));
    Roles {
        main,
        render,
        rhi,
        workers,
        physics,
    }
}

impl<'a> Roles<'a> {
    /// Longest (busiest) helper thread: workers and physics together.
    pub fn longest_worker(&self) -> Option<&'a ThreadStat> {
        busiest(self.workers.iter().chain(self.physics.iter()).copied())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(tid: u32, name: Option<&str>, busy: f32, presenter: bool) -> ThreadStat {
        ThreadStat {
            tid,
            name: name.map(String::from),
            busy,
            is_presenter: presenter,
            ..Default::default()
        }
    }

    #[test]
    fn unreal_names() {
        let v = vec![
            t(1, Some("RenderThread 0"), 0.28, true),
            t(2, Some("Foreground Worker #1"), 0.57, false),
            t(3, Some("GameThread"), 0.45, false),
            t(4, Some("RHIThread"), 0.2, false),
            t(5, Some("Chaos Physics"), 0.1, false),
            t(6, Some("Background Worker #0"), 0.17, false),
        ];
        let r = classify_threads(&v);
        assert_eq!(r.main.unwrap().tid, 3);
        assert_eq!(r.render.unwrap().tid, 1);
        assert_eq!(r.rhi.unwrap().tid, 4);
        assert_eq!(r.workers.len(), 2);
        assert_eq!(r.physics.len(), 1);
        assert_eq!(r.longest_worker().unwrap().tid, 2);
    }

    #[test]
    fn unity_names() {
        let v = vec![
            t(1, None, 0.6, false),
            t(2, Some("UnityGfxDeviceWorker"), 0.4, true),
            t(3, Some("Job.Worker 0"), 0.5, false),
        ];
        let r = classify_threads(&v);
        assert_eq!(r.main.unwrap().tid, 1);
        assert_eq!(r.render.unwrap().tid, 2);
        assert_eq!(r.workers[0].tid, 3);
    }

    #[test]
    fn generic_fallback() {
        // Busiest non-worker wins over the presenter.
        let v = vec![
            t(1, None, 0.9, false),
            t(2, None, 0.3, true),
            t(3, Some("Job.Worker 1"), 0.95, false),
        ];
        let r = classify_threads(&v);
        assert_eq!(r.main.unwrap().tid, 1);
        assert_eq!(r.render.unwrap().tid, 2);
        // Only workers and a presenter: presenter is main.
        let v = vec![
            t(3, Some("Job.Worker 1"), 0.95, false),
            t(2, None, 0.3, true),
        ];
        assert_eq!(classify_threads(&v).main.unwrap().tid, 2);
        // Single thread.
        let v = vec![t(7, None, 0.5, true)];
        let r = classify_threads(&v);
        assert_eq!(r.main.unwrap().tid, 7);
        assert!(r.render.is_none());
        assert!(classify_threads(&[]).main.is_none());
    }
}
