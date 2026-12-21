//! The "Images only" queue: games whose own art (art.rs) is fetched with no play.
//! Kept on this computer (images-queue.json), apart from the server's play queue, so a
//! game can have both: its images now, its full run (play, repairs) whenever it is
//! picked for one. A game stays listed after its images until its full run is done
//! here or it is removed. Run by `Runner::image_lane` in worker.rs.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Waiting,
    Running,
    Done,
    /// no image list (no Ren'Py web build with one, no Twine, no RPG Maker game): only a
    /// full run can fill its gallery
    NoImages,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Item {
    pub id: u64,
    pub name: String,
    pub status: Status,
    #[serde(default)]
    pub note: String,
    /// sent to the play queue for its full run
    #[serde(default)]
    pub full_queued: bool,
    /// shots in its gallery after its images were uploaded (or the better one it kept)
    #[serde(default)]
    pub shots: u32,
    /// added by the header's Images only, not picked by hand: skipped once approved
    #[serde(default)]
    pub auto: bool,
    /// its full run is done: off the list shown, kept so the header's button does not
    /// fetch the same images again
    #[serde(default)]
    pub full_done: bool,
}

/// A gallery with this many shots needs no more: its game is played for repairs only.
/// The server's screens.queue.min_shots too: the header's Images only takes games below it.
pub const ENOUGH: u32 = 8;

pub struct ImageQueue {
    path: PathBuf,
    items: Mutex<Vec<Item>>,
}

impl ImageQueue {
    /// The saved queue; a game the app was quit in the middle of waits again.
    pub fn load(path: PathBuf) -> Self {
        let mut items: Vec<Item> = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| {
                // kept aside, not overwritten by the next save
                tracing::warn!("images queue unreadable ({e}): starting an empty one");
                let _ = std::fs::rename(&path, path.with_extension("json.bad"));
                Vec::new()
            }),
            Err(_) => Vec::new(),
        };
        for i in items.iter_mut().filter(|i| i.status == Status::Running) {
            i.status = Status::Waiting;
        }
        ImageQueue { path, items: Mutex::new(items) }
    }

    fn change<R>(&self, f: impl FnOnce(&mut Vec<Item>) -> R) -> R {
        let mut items = self.items.lock().unwrap();
        let r = f(&mut items);
        // written beside and renamed: a crash never leaves half a file
        let tmp = self.path.with_extension("json.tmp");
        let saved = serde_json::to_vec(&*items).map_err(std::io::Error::from).and_then(|b| std::fs::write(&tmp, b)).and_then(|_| std::fs::rename(&tmp, &self.path));
        if let Err(e) = saved {
            tracing::warn!("images queue not saved: {e}");
        }
        r
    }

    /// The games to show (not the ones whose full run is done).
    pub fn list(&self) -> Vec<Item> {
        self.items.lock().unwrap().iter().filter(|i| !i.full_done).cloned().collect()
    }

    /// Adds games, or puts listed ones back to waiting. How many wait anew.
    pub fn add(&self, games: Vec<(u64, String)>) -> usize {
        self.change(|items| {
            let mut n = 0;
            for (id, name) in games {
                match items.iter_mut().find(|i| i.id == id) {
                    Some(i) if matches!(i.status, Status::Waiting | Status::Running) => continue,
                    Some(i) => {
                        i.status = Status::Waiting;
                        i.note.clear();
                        (i.auto, i.full_done, i.full_queued, i.shots) = (false, false, false, 0);
                    }
                    None => items.push(Item { id, name, status: Status::Waiting, note: String::new(), full_queued: false, shots: 0, auto: false, full_done: false }),
                }
                n += 1;
            }
            n
        })
    }

    /// Adds the games never listed before (the header's Images only). How many.
    pub fn add_new(&self, games: Vec<(u64, String)>) -> usize {
        self.change(|items| {
            let had: std::collections::HashSet<u64> = items.iter().map(|i| i.id).collect();
            let before = items.len();
            items.extend(games.into_iter().filter(|(id, _)| !had.contains(id)).map(|(id, name)| Item {
                id, name, status: Status::Waiting, note: String::new(), full_queued: false, shots: 0, auto: true, full_done: false,
            }));
            items.len() - before
        })
    }

    /// Its images filled its gallery: a play of it is only for its repairs.
    pub fn has_enough(&self, id: u64) -> bool {
        self.items.lock().unwrap().iter().any(|i| i.id == id && i.status == Status::Done && !i.full_done && i.shots >= ENOUGH)
    }

    /// Off the list (not the ones being fetched now).
    pub fn remove(&self, ids: &[u64]) {
        self.change(|items| items.retain(|i| i.status == Status::Running || !ids.contains(&i.id)));
    }

    pub fn set_full_queued(&self, ids: &[u64]) {
        self.change(|items| items.iter_mut().filter(|i| ids.contains(&i.id)).for_each(|i| i.full_queued = true));
    }

    /// The game's full run is done: nothing left to do for it (its images, if still
    /// waiting, are fetched all the same: they were asked for).
    pub fn full_run_done(&self, id: u64) {
        if self.items.lock().unwrap().iter().any(|i| i.id == id) {
            self.change(|items| items.iter_mut().filter(|i| i.id == id && !matches!(i.status, Status::Waiting | Status::Running)).for_each(|i| i.full_done = true));
        }
    }

    pub fn has_waiting(&self) -> bool {
        self.items.lock().unwrap().iter().any(|i| i.status == Status::Waiting)
    }

    /// The next waiting game that `ok` lets through, now running.
    pub fn take(&self, ok: impl Fn(u64) -> bool) -> Option<Item> {
        if !self.has_waiting() {
            return None;
        }
        self.change(|items| {
            let i = items.iter_mut().find(|i| i.status == Status::Waiting && ok(i.id))?;
            i.status = Status::Running;
            Some(i.clone())
        })
    }

    pub fn finish(&self, id: u64, status: Status, note: String, shots: u32) {
        self.change(|items| {
            if let Some(i) = items.iter_mut().find(|i| i.id == id) {
                i.status = status;
                i.note = note;
                i.shots = shots;
            }
        });
    }

    /// Raises `stop` when no game waits or runs and `play` is off: decided under the
    /// queue's lock, so a game added meanwhile either is seen here or sees the stop.
    pub fn stop_if_idle(&self, play: &AtomicBool, stop: &AtomicBool) {
        let items = self.items.lock().unwrap();
        if !play.load(Ordering::SeqCst) && !items.iter().any(|i| matches!(i.status, Status::Waiting | Status::Running)) {
            stop.store(true, Ordering::SeqCst);
        }
    }

    /// Turns play on for a runner fetching images only. False: it has stopped already.
    pub fn start_play(&self, play: &AtomicBool, stop: &AtomicBool) -> bool {
        let _items = self.items.lock().unwrap();
        play.store(true, Ordering::SeqCst);
        !stop.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(name: &str) -> (PathBuf, ImageQueue) {
        let p = std::env::temp_dir().join(format!("images-queue-{}-{name}.json", std::process::id()));
        let _ = std::fs::remove_file(&p);
        (p.clone(), ImageQueue::load(p))
    }

    #[test]
    fn a_game_waits_runs_and_stays_listed_until_its_full_run() {
        let (p, q) = queue("flow");
        assert_eq!(q.add(vec![(1, "A".into()), (2, "B".into()), (1, "A".into())]), 2);
        // a game playing now is passed over, not lost
        assert_eq!(q.take(|id| id != 1).unwrap().id, 2);
        assert!(q.take(|id| id != 1).is_none());
        // quit in the middle: it waits again
        let q = ImageQueue::load(p.clone());
        assert!(q.list().iter().all(|i| i.status == Status::Waiting));
        q.take(|id| id == 2).unwrap();
        q.finish(2, Status::Done, "15 uploaded".into(), 15);
        assert!(q.has_enough(2) && !q.has_enough(1));
        // its full run leaves a game whose images still wait
        q.full_run_done(1);
        assert_eq!(q.list().len(), 2);
        q.full_run_done(2);
        assert_eq!(q.list().iter().map(|i| i.id).collect::<Vec<_>>(), vec![1]);
        // the header's button takes neither again; picked by hand, it is fetched again
        assert_eq!(q.add_new(vec![(1, "A".into()), (2, "B".into()), (3, "C".into())]), 1);
        assert!(!q.has_enough(2));
        assert_eq!(q.add(vec![(2, "B".into())]), 1);
        assert_eq!(q.list().len(), 3);
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn it_stops_only_when_idle_and_not_playing() {
        let (p, q) = queue("stop");
        let (play, stop) = (AtomicBool::new(false), AtomicBool::new(false));
        q.add(vec![(1, "A".into())]);
        q.stop_if_idle(&play, &stop);
        assert!(!stop.load(Ordering::SeqCst));
        q.take(|_| true).unwrap();
        q.stop_if_idle(&play, &stop);
        assert!(!stop.load(Ordering::SeqCst));
        q.finish(1, Status::Done, String::new(), 0);
        assert!(q.start_play(&play, &stop));
        q.stop_if_idle(&play, &stop);
        assert!(!stop.load(Ordering::SeqCst));
        play.store(false, Ordering::SeqCst);
        q.stop_if_idle(&play, &stop);
        assert!(stop.load(Ordering::SeqCst));
        assert!(!q.start_play(&play, &stop));
        let _ = std::fs::remove_file(p);
    }
}
