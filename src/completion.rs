//! Shared attention state for observed turns. Provider runtime status stays independent.
use crate::domain::{ProviderId, RuntimeStatus, SessionKey, SourceId};
use rusqlite::{Connection, params};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::{Duration, Instant},
};

pub(crate) struct Completions {
    db: Connection,
    // A window can finish only the running turn it actually observed.
    running: BTreeMap<SessionKey, i64>,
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
            version: None,
            checked: None,
        })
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
        let ended: Vec<_> = self
            .running
            .keys()
            .filter(|key| states.get(*key) == Some(&RuntimeStatus::Idle))
            .cloned()
            .collect();
        for key in ended {
            let unseen = visible != Some(&key);
            self.db.execute("UPDATE turns SET running=0, unseen=?5 WHERE provider=?1 AND source=?2 AND session=?3 AND generation=?4 AND running=1",
                params![key.provider.0,key.source_id.0,key.native_id,self.running[&key],unseen])?;
            self.running.remove(&key);
            self.version = None;
        }
        Ok(())
    }

    pub fn refresh(
        &mut self,
        unseen: &mut BTreeSet<SessionKey>,
        visible: Option<&SessionKey>,
    ) -> rusqlite::Result<bool> {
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
                let mut query = self
                    .db
                    .prepare("SELECT provider,source,session FROM turns WHERE unseen=1")?;
                let next = query
                    .query_map([], |row| {
                        Ok(SessionKey {
                            provider: ProviderId(row.get(0)?),
                            source_id: SourceId(row.get(1)?),
                            native_id: row.get(2)?,
                        })
                    })?
                    .collect::<rusqlite::Result<BTreeSet<_>>>()?;
                changed = *unseen != next;
                *unseen = next;
                self.version = Some(version);
            }
            self.checked = Some(Instant::now());
        }
        if let Some(key) = visible.filter(|key| unseen.contains(*key)) {
            self.db.execute("UPDATE turns SET unseen=0 WHERE provider=?1 AND source=?2 AND session=?3 AND unseen=1",
                params![key.provider.0,key.source_id.0,key.native_id])?;
            unseen.remove(key);
            changed = true;
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let mut unseen = BTreeSet::new();
        first.observe(states(RuntimeStatus::Idle), None).unwrap();
        first.refresh(&mut unseen, None).unwrap();
        assert!(unseen.is_empty());
        for store in [&mut first, &mut second] {
            store.observe(states(RuntimeStatus::Running), None).unwrap();
        }
        first.observe(states(RuntimeStatus::Idle), None).unwrap();
        first.refresh(&mut unseen, None).unwrap();
        assert_eq!(unseen, BTreeSet::from([key.clone()]));

        let mut restarted = open();
        let mut restored = BTreeSet::new();
        restarted.refresh(&mut restored, None).unwrap();
        assert_eq!(restored, unseen);
        restarted.refresh(&mut restored, Some(&key)).unwrap();
        assert!(restored.is_empty());
        second.observe(states(RuntimeStatus::Idle), None).unwrap();
        first.checked = None;
        first.refresh(&mut unseen, None).unwrap();
        assert!(unseen.is_empty());

        for visible in [Some(&key), None] {
            first.observe(states(RuntimeStatus::Running), None).unwrap();
            first.observe(states(RuntimeStatus::Idle), visible).unwrap();
            first.refresh(&mut unseen, None).unwrap();
            assert_eq!(unseen.contains(&key), visible.is_none());
        }
        first.observe(states(RuntimeStatus::Running), None).unwrap();
        first.refresh(&mut unseen, None).unwrap();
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
        first.refresh(&mut unseen, None).unwrap();
        assert!(unseen.is_empty());
        first.observe(states(RuntimeStatus::Idle), None).unwrap();
        first.refresh(&mut unseen, None).unwrap();
        assert!(unseen.contains(&key));
    }
}
