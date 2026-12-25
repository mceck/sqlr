//! The connections one Connection opens to the other databases of its server.

use std::collections::VecDeque;
use std::sync::{Arc, Weak};

use parking_lot::{Mutex, MutexGuard};

/// How many connections to other databases stay open while nothing uses them.
pub const IDLE_DATABASES: usize = 3;

/// Connections by database name: those in use, and the few used last. A server allows a
/// limited number of connections for all its clients, so one per database is too many.
pub struct OtherDatabases<C: ?Sized> {
    keep: usize,
    state: Mutex<State<C>>,
}

struct State<C: ?Sized> {
    /// Most recent last.
    recent: VecDeque<(String, Arc<C>)>,
    /// Every connection someone may still hold.
    open: Vec<(String, Weak<C>)>,
}

impl<C: ?Sized> Default for OtherDatabases<C> {
    fn default() -> Self {
        Self::keeping(IDLE_DATABASES)
    }
}

impl<C: ?Sized> OtherDatabases<C> {
    /// Keeps the last `keep` connections open instead of [`IDLE_DATABASES`].
    pub fn keeping(keep: usize) -> Self {
        Self {
            keep,
            state: Mutex::new(State {
                recent: VecDeque::new(),
                open: Vec::new(),
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, State<C>> {
        self.state.lock()
    }

    /// The open connection to `database`, which becomes the most recent one.
    pub fn get(&self, database: &str) -> Option<Arc<C>> {
        let conn = self
            .state()
            .open
            .iter()
            .find(|(name, _)| name == database)
            .and_then(|(_, conn)| conn.upgrade())?;
        self.insert(database, conn.clone());
        Some(conn)
    }

    /// Keeps `conn` as the most recent one. The least recent one past the limit
    /// closes as soon as nothing uses it.
    pub fn insert(&self, database: &str, conn: Arc<C>) {
        let mut state = self.state();
        state
            .open
            .retain(|(name, open)| name != database && open.strong_count() > 0);
        state
            .open
            .push((database.to_string(), Arc::downgrade(&conn)));
        let replaced = state
            .recent
            .iter()
            .position(|(name, _)| name == database)
            .and_then(|at| state.recent.remove(at));
        state.recent.push_back((database.to_string(), conn));
        let oldest = (state.recent.len() > self.keep)
            .then(|| state.recent.pop_front())
            .flatten();
        // A connection may close as it is dropped: not under the lock.
        drop(state);
        drop((replaced, oldest));
    }

    /// Every connection that is open now.
    pub fn open(&self) -> Vec<Arc<C>> {
        self.state()
            .open
            .iter()
            .filter_map(|(_, conn)| conn.upgrade())
            .collect()
    }

    /// Lets every connection go.
    pub fn clear(&self) {
        let recent = {
            let mut state = self.state();
            state.open.clear();
            std::mem::take(&mut state.recent)
        };
        drop(recent);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_last_used_stay_open() {
        let databases = OtherDatabases::<String>::default();
        for name in ["a", "b", "c"] {
            databases.insert(name, Arc::new(name.to_string()));
        }
        assert_eq!(databases.open().len(), IDLE_DATABASES);
        // Used again: "b" is now the oldest.
        assert!(databases.get("a").is_some());
        databases.insert("d", Arc::new("d".into()));
        assert!(databases.get("b").is_none());
        assert_eq!(databases.open().len(), IDLE_DATABASES);
    }

    #[test]
    fn one_in_use_is_found_again_however_old() {
        let databases = OtherDatabases::<String>::default();
        let used = Arc::new("a".to_string());
        databases.insert("a", used.clone());
        for name in ["b", "c", "d", "e"] {
            databases.insert(name, Arc::new(name.to_string()));
        }
        assert!(Arc::ptr_eq(&databases.get("a").unwrap(), &used));
        databases.clear();
        assert!(databases.open().is_empty());
        assert!(databases.get("a").is_none());
    }
}
