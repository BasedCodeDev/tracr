//! Shared attention state for observed turns. Provider runtime status stays independent.
use crate::domain::{ProviderId, RuntimeStatus, SessionKey, SourceId};
use rusqlite::{Connection, params};
use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, Instant},
};

struct VisibleTurn {
    key: SessionKey,
    running_on_entry: bool,
}

pub(crate) struct Completions {
    db: Connection,
    // A window can finish only the running turn it actually observed.
    running: BTreeMap<SessionKey, i64>,
    visible: Option<VisibleTurn>,
    version: Option<i64>,
    checked: Option<Instant>,
}

impl Completions {
    pub fn open(state: Option<&Path>) -> Result<Self, Box<dyn std::error::Error>> {
        let db = if let Some(path) = state {
            let path = path.with_file_name("session-completions.sqlite3");
            std::fs::create_dir_all(path.parent().unwrap())?;
            Connection::open(path)?
        } else {
            Connection::open_in_memory()?
        };
        db.busy_timeout(Duration::from_millis(100))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS turns (
            provider TEXT NOT NULL, source TEXT NOT NULL, session TEXT NOT NULL,
            generation INTEGER NOT NULL, running INTEGER NOT NULL, unseen INTEGER NOT NULL,
            PRIMARY KEY(provider,source,session))",
        )?;
        Ok(Self {
            db,
            running: BTreeMap::new(),
            visible: None,
            version: None,
            checked: None,
        })
    }

    // A window can switch into a locally running session after another
    // window has already recorded its completion. Check once on entry.
    pub fn watch(&mut self, visible: Option<&SessionKey>) -> rusqlite::Result<()> {
        if self.visible.as_ref().map(|turn| &turn.key) == visible {
            return Ok(());
        }
        self.visible = None;
        if let Some(key) = visible
            && let Some(generation) = self.running.get(key)
        {
            let running_on_entry = self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM turns WHERE provider=?1 AND source=?2
                 AND session=?3 AND generation=?4 AND running=1)",
                params![key.provider.0, key.source_id.0, key.native_id, generation],
                |row| row.get::<_, bool>(0),
            )?;
            self.visible = Some(VisibleTurn {
                key: key.clone(),
                running_on_entry,
            });
        }
        Ok(())
    }

    pub fn observe(
        &mut self,
        states: BTreeMap<SessionKey, RuntimeStatus>,
        visible: Option<&SessionKey>,
    ) -> rusqlite::Result<()> {
        for (key, status) in &states {
            if *status == RuntimeStatus::Running && !self.running.contains_key(key) {
                let generation = self.db.query_row(
                    "INSERT INTO turns VALUES (?1,?2,?3,1,1,0)
                    ON CONFLICT(provider,source,session) DO UPDATE SET
                    generation=generation+(1-running), running=1, unseen=0 RETURNING generation",
                    params![key.provider.0, key.source_id.0, key.native_id],
                    |row| row.get(0),
                )?;
                self.running.insert(key.clone(), generation);
                self.version = None;
            }
        }
        self.watch(visible)?;
        let ended: Vec<_> = self
            .running
            .keys()
            .filter(|key| states.get(*key) == Some(&RuntimeStatus::Idle))
            .cloned()
            .collect();
        for key in ended {
            let unseen = visible != Some(&key);
            // A continuously visible conversation wins over a background
            // poll of the same turn. Late observers cannot rearm it.
            let watched = !unseen
                && self
                    .visible
                    .as_ref()
                    .is_some_and(|turn| turn.running_on_entry);
            self.db.execute(
                "UPDATE turns SET running=0, unseen=?5 WHERE provider=?1 AND source=?2
                 AND session=?3 AND generation=?4 AND (running=1 OR (?6 AND unseen=1))",
                params![
                    key.provider.0,
                    key.source_id.0,
                    key.native_id,
                    self.running[&key],
                    unseen,
                    watched
                ],
            )?;
            if !unseen {
                self.visible = None;
            }
            self.running.remove(&key);
            self.version = None;
        }
        Ok(())
    }

    pub fn refresh(&mut self, unseen: &mut BTreeMap<SessionKey, i64>) -> rusqlite::Result<bool> {
        let mut changed = false;
        if self.version.is_none()
            || self
                .checked
                .is_none_or(|t| t.elapsed() >= Duration::from_millis(250))
        {
            let version = self
                .db
                .query_row("PRAGMA data_version", [], |row| row.get(0))?;
            if self.version != Some(version) {
                let mut query = self.db.prepare(
                    "SELECT provider,source,session,generation FROM turns WHERE unseen=1",
                )?;
                let next = query
                    .query_map([], |row| {
                        Ok((
                            SessionKey {
                                provider: ProviderId(row.get(0)?),
                                source_id: SourceId(row.get(1)?),
                                native_id: row.get(2)?,
                            },
                            row.get(3)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
                changed = *unseen != next;
                *unseen = next;
                self.version = Some(version);
            }
            self.checked = Some(Instant::now());
        }
        Ok(changed)
    }

    pub fn acknowledge(&mut self, key: &SessionKey, generation: i64) -> rusqlite::Result<bool> {
        // Another window may already have started or completed a newer turn.
        let changed = self.db.execute(
            "UPDATE turns SET unseen=0 WHERE provider=?1 AND source=?2 AND session=?3
             AND generation=?4 AND unseen=1",
            params![key.provider.0, key.source_id.0, key.native_id, generation],
        )?;
        self.version = None;
        Ok(changed == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watched_turn_wins_in_either_poll_order_but_late_focus_preserves_finished() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("browser-state.json");
        let key = SessionKey {
            provider: ProviderId("codex".into()),
            source_id: SourceId("primary".into()),
            native_id: "session".into(),
        };
        let states = |status| [(key.clone(), status)].into();
        let mut foreground = Completions::open(Some(&path)).unwrap();
        let mut background = Completions::open(Some(&path)).unwrap();
        let mut unseen = BTreeMap::new();
        for background_first in [true, false] {
            for window in [&mut foreground, &mut background] {
                window
                    .observe(states(RuntimeStatus::Running), None)
                    .unwrap();
            }
            foreground.watch(Some(&key)).unwrap();
            if background_first {
                background
                    .observe(states(RuntimeStatus::Idle), None)
                    .unwrap();
            }
            foreground
                .observe(states(RuntimeStatus::Idle), Some(&key))
                .unwrap();
            if !background_first {
                background
                    .observe(states(RuntimeStatus::Idle), None)
                    .unwrap();
            }
            background.refresh(&mut unseen).unwrap();
            assert!(unseen.is_empty());
        }
        foreground
            .observe(states(RuntimeStatus::Running), Some(&key))
            .unwrap();
        foreground.watch(None).unwrap();
        background
            .observe(states(RuntimeStatus::Running), None)
            .unwrap();
        background
            .observe(states(RuntimeStatus::Idle), None)
            .unwrap();
        foreground.watch(Some(&key)).unwrap();
        foreground
            .observe(states(RuntimeStatus::Idle), Some(&key))
            .unwrap();
        foreground.refresh(&mut unseen).unwrap();
        assert_eq!(unseen.get(&key), Some(&3));
    }

    #[test]
    fn finished_turns_are_shared_acknowledged_and_independently_rearmed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("browser-state.json");
        let key = SessionKey {
            provider: ProviderId("codex".into()),
            source_id: SourceId("primary".into()),
            native_id: "session".into(),
        };
        let other = SessionKey {
            source_id: SourceId("other".into()),
            ..key.clone()
        };
        let states = |status| [(key.clone(), status), (other.clone(), RuntimeStatus::Idle)].into();
        let open = || Completions::open(Some(&path)).unwrap();
        let mut first = open();
        let mut second = open();
        let mut unseen = BTreeMap::new();
        first.observe(states(RuntimeStatus::Idle), None).unwrap();
        first.refresh(&mut unseen).unwrap();
        assert!(unseen.is_empty());
        for store in [&mut first, &mut second] {
            store.observe(states(RuntimeStatus::Running), None).unwrap();
        }
        first.observe(states(RuntimeStatus::Idle), None).unwrap();
        first.refresh(&mut unseen).unwrap();
        assert_eq!(unseen, BTreeMap::from([(key.clone(), 1)]));

        let mut restarted = open();
        let mut restored = BTreeMap::new();
        restarted.refresh(&mut restored).unwrap();
        assert_eq!(restored, unseen);
        assert!(restarted.acknowledge(&key, restored[&key]).unwrap());
        restarted.refresh(&mut restored).unwrap();
        assert!(restored.is_empty());
        second.observe(states(RuntimeStatus::Idle), None).unwrap();
        first.checked = None;
        first.refresh(&mut unseen).unwrap();
        assert!(unseen.is_empty());

        for visible in [Some(&key), None] {
            first.observe(states(RuntimeStatus::Running), None).unwrap();
            first.observe(states(RuntimeStatus::Idle), visible).unwrap();
            first.refresh(&mut unseen).unwrap();
            assert_eq!(unseen.contains_key(&key), visible.is_none());
        }
        first.observe(states(RuntimeStatus::Running), None).unwrap();
        first.refresh(&mut unseen).unwrap();
        assert!(unseen.is_empty());
        first
            .observe(
                states(RuntimeStatus::Waiting {
                    approval: true,
                    input: false,
                }),
                None,
            )
            .unwrap();
        first.observe(BTreeMap::new(), None).unwrap();
        first.refresh(&mut unseen).unwrap();
        assert!(unseen.is_empty());
        first.observe(states(RuntimeStatus::Idle), None).unwrap();
        first.refresh(&mut unseen).unwrap();
        assert!(!restarted.acknowledge(&key, 1).unwrap());
        restarted.refresh(&mut restored).unwrap();
        assert!(unseen.contains_key(&key));
        assert_eq!(restored, unseen);
    }
}
