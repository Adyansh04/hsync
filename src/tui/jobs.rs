//! Scans and syncs, off the UI thread.
use crate::base;
use crate::engine::{self, Ctx, ItemScan, Progress, Report, Stop};
use crate::plan::{Action, Change};
use crate::scan::Meta;
use crate::state::State;
use crate::util::under;
use std::collections::BTreeMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

pub enum Msg {
    Scanned(String, Result<ItemScan, String>),
    Progress(Progress),
    Synced(Result<Report, String>),
}

/// Items scanned at the same time, so that a huge one doesn't hold up the others.
const SCANNERS: usize = 3;

#[derive(Clone)]
pub struct Jobs {
    pub ctx: Arc<Ctx>,
    pub state: Arc<Mutex<State>>,
    scans: Sender<String>,
    msgs: Sender<Msg>,
}

impl Jobs {
    pub fn start(ctx: Ctx, state: State) -> (Jobs, Receiver<Msg>) {
        let (scans, queue) = channel::<String>();
        let (msgs, inbox) = channel();
        let jobs = Jobs { ctx: Arc::new(ctx), state: Arc::new(Mutex::new(state)), scans, msgs };
        let queue = Arc::new(Mutex::new(queue));
        for _ in 0..SCANNERS {
            let (jobs, queue) = (jobs.clone(), queue.clone());
            std::thread::spawn(move || {
                loop {
                    let next = queue.lock().unwrap().recv();
                    let Ok(item) = next else { return };
                    let result = jobs.scan_item(&item);
                    jobs.tell(Msg::Scanned(item, result));
                }
            });
        }
        (jobs, inbox)
    }

    pub fn scan(&self, item: &str) {
        let _ = self.scans.send(item.to_string());
    }

    /// Apply the changes, then rescan the items they belong to and record the new baseline.
    pub fn sync(&self, changes: Arc<Vec<Change>>, items: Vec<String>, stop: Arc<Stop>) {
        let jobs = self.clone();
        std::thread::spawn(move || {
            let refs: Vec<&Change> = changes.iter().collect();
            let mut result = engine::apply(&jobs.ctx, &refs, &|p| jobs.tell(Msg::Progress(p)), &stop).map_err(|e| format!("{e:#}"));
            jobs.tell(Msg::Progress(Progress::Phase("rescanning".into())));
            for item in items {
                let scan = jobs.scan_item(&item);
                if let Ok(s) = &scan
                    && let Err(e) = jobs.record(&item, s, &changes)
                    && let Ok(rep) = &mut result
                {
                    rep.warnings.push(format!("sync done, but saving sync state failed: {e:#}"));
                }
                jobs.tell(Msg::Scanned(item, scan));
            }
            jobs.tell(Msg::Synced(result));
        });
    }

    fn record(&self, item: &str, scan: &ItemScan, changes: &[Change]) -> anyhow::Result<()> {
        let copied = changes.iter().filter(|c| matches!(c.action, Action::Push | Action::Pull | Action::Merge));
        base::keep(copied.filter_map(|c| {
            let (l, r) = (scan.local.get(&c.path)?, scan.remote.get(&c.path)?);
            l.same_as(r).then_some((c.path.as_str(), l))
        }));
        let (fresh, ()) = State::update(&self.ctx.peer, |st| engine::refresh_baseline(&self.ctx, st, item, scan))?;
        *self.state.lock().unwrap() = fresh;
        Ok(())
    }

    fn scan_item(&self, item: &str) -> Result<ItemScan, String> {
        let baseline = baseline_for(&self.state.lock().unwrap(), item);
        engine::scan_item(&self.ctx, item, &baseline).map_err(|e| format!("{e:#}"))
    }

    fn tell(&self, m: Msg) {
        let _ = self.msgs.send(m);
    }
}

fn baseline_for(state: &State, item: &str) -> BTreeMap<String, BTreeMap<String, Meta>> {
    state
        .baseline
        .range(item.to_string()..)
        .take_while(|(p, _)| p.starts_with(item))
        .filter(|(p, _)| under(p, item))
        .map(|(p, m)| (p.clone(), m.clone()))
        .collect()
}
