use crate::domain::SessionKey;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum AttentionItem {
    Waiting(String),
    Completed(String),
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct AttentionTarget {
    pub(crate) session: SessionKey,
    pub(crate) item: AttentionItem,
}

#[derive(Debug)]
pub(crate) struct AttentionSelection {
    target: AttentionTarget,
    cycle: u64,
    starts_cycle: bool,
}

impl AttentionSelection {
    pub(crate) fn target(&self) -> &AttentionTarget {
        &self.target
    }
}

#[derive(Default)]
pub(crate) struct AttentionQueue {
    sessions: BTreeMap<SessionKey, SessionAttention>,
    cycle: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Waiting,
    Completed,
}

#[derive(Default)]
struct SessionAttention {
    current: Option<Kind>,
    waiting: Option<ItemState>,
    completed: Option<ItemState>,
}

struct ItemState {
    item: AttentionItem,
    waiting_since: Instant,
    visited_cycle: Option<u64>,
    acknowledged: bool,
}

impl SessionAttention {
    fn slot(&mut self, kind: Kind) -> &mut Option<ItemState> {
        match kind {
            Kind::Waiting => &mut self.waiting,
            Kind::Completed => &mut self.completed,
        }
    }

    fn current(&self) -> Option<(Kind, &ItemState)> {
        let kind = self.current?;
        let entry = match kind {
            Kind::Waiting => self.waiting.as_ref(),
            Kind::Completed => self.completed.as_ref(),
        }?;
        (!entry.acknowledged).then_some((kind, entry))
    }
}

impl AttentionItem {
    fn kind(&self) -> Kind {
        match self {
            Self::Waiting(_) => Kind::Waiting,
            Self::Completed(_) => Kind::Completed,
        }
    }
}

impl AttentionQueue {
    /// Publish the currently actionable item with a host-local monotonic time.
    /// The same item keeps its original timestamp, visit, and acknowledgement.
    pub(crate) fn publish(
        &mut self,
        session: &SessionKey,
        item: AttentionItem,
        waiting_since: Instant,
    ) {
        let state = self.sessions.entry(session.clone()).or_default();
        let kind = item.kind();
        let slot = state.slot(kind);
        if slot.as_ref().is_none_or(|entry| entry.item != item) {
            *slot = Some(ItemState {
                item,
                waiting_since,
                visited_cycle: None,
                acknowledged: false,
            });
        }
        state.current = Some(kind);
    }

    /// Clear eligibility when the session has no actionable item. Reachability
    /// changes alone should leave publication state intact.
    pub(crate) fn clear(&mut self, session: &SessionKey) {
        if let Some(state) = self.sessions.get_mut(session) {
            state.current = None;
        }
    }

    /// Retain state for all hosted sessions, including those without a reachable view.
    pub(crate) fn retain_sessions(&mut self, mut is_hosted: impl FnMut(&SessionKey) -> bool) {
        self.sessions.retain(|session, _| is_hosted(session));
    }

    /// Acknowledge the latest published completion, even when it is no longer
    /// actionable. A review of an older turn cannot acknowledge a newer one.
    pub(crate) fn acknowledge_completed(&mut self, session: &SessionKey, turn_id: &str) -> bool {
        let Some(entry) = self
            .sessions
            .get_mut(session)
            .and_then(|state| state.completed.as_mut())
        else {
            return false;
        };
        if !matches!(&entry.item, AttentionItem::Completed(id) if id == turn_id) {
            return false;
        }
        entry.acknowledged = true;
        true
    }

    /// Choose among reachable controllers. The caller supplies the session
    /// controlled by the source view and excludes failed targets for this request.
    pub(crate) fn select<'a>(
        &self,
        reachable: impl IntoIterator<Item = &'a SessionKey>,
        current: Option<&SessionKey>,
        excluded: &BTreeSet<AttentionTarget>,
    ) -> Option<AttentionSelection> {
        let mut has_unvisited = false;
        let (_, target) = reachable
            .into_iter()
            .filter_map(|session| {
                let (kind, entry) = self.sessions.get(session)?.current()?;
                let visited = entry.visited_cycle == Some(self.cycle);
                // A reachable item skipped by this request still belongs to the cycle.
                has_unvisited |= !visited;
                if Some(session) == current {
                    return None;
                }
                let target = AttentionTarget {
                    session: session.clone(),
                    item: entry.item.clone(),
                };
                (!excluded.contains(&target))
                    .then_some(((visited, kind, entry.waiting_since, session), target))
            })
            .min_by(|left, right| left.0.cmp(&right.0))?;
        Some(AttentionSelection {
            target,
            cycle: self.cycle,
            starts_cycle: !has_unvisited,
        })
    }

    pub(crate) fn is_current(&self, target: &AttentionTarget) -> bool {
        self.sessions
            .get(&target.session)
            .and_then(SessionAttention::current)
            .is_some_and(|(_, entry)| entry.item == target.item)
    }

    /// Call only after revalidating the destination and successfully focusing it.
    /// Failed attempts leave every visit and the cycle unchanged.
    pub(crate) fn record_focus(&mut self, selection: AttentionSelection) -> bool {
        let target = selection.target;
        let Some(state) = self.sessions.get_mut(&target.session) else {
            return false;
        };
        let kind = target.item.kind();
        if state.current != Some(kind) {
            return false;
        }
        let Some(entry) = state
            .slot(kind)
            .as_mut()
            .filter(|entry| entry.item == target.item && !entry.acknowledged)
        else {
            return false;
        };
        if selection.starts_cycle && selection.cycle == self.cycle {
            self.cycle += 1;
        }
        entry.visited_cycle = Some(self.cycle);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{ProviderId, SourceId};
    use std::time::Duration;

    fn session(source: &str) -> SessionKey {
        SessionKey {
            provider: ProviderId("codex".into()),
            source_id: SourceId(source.into()),
            native_id: "same-native-id".into(),
        }
    }

    fn waiting(id: &str) -> AttentionItem {
        AttentionItem::Waiting(id.into())
    }

    fn completed(id: &str) -> AttentionItem {
        AttentionItem::Completed(id.into())
    }

    #[test]
    fn priority_age_and_exact_session_key_order_share_one_cycle() {
        let mut queue = AttentionQueue::default();
        let a = session("a");
        let b = session("b");
        let c = session("c");
        let d = session("d");
        let now = Instant::now();
        queue.publish(&a, completed("turn"), now);
        queue.publish(&b, waiting("request"), now + Duration::from_secs(2));
        queue.publish(&c, waiting("request"), now + Duration::from_secs(1));
        queue.publish(&d, waiting("request"), now + Duration::from_secs(1));

        let reachable = [&d, &b, &a, &c];
        let mut current = None;
        for expected in [&c, &d, &b, &a, &c] {
            let next = queue.select(reachable, current, &BTreeSet::new()).unwrap();
            assert_eq!(&next.target().session, expected);
            assert!(queue.record_focus(next));
            current = Some(expected);
        }
    }

    #[test]
    fn source_is_excluded_without_being_counted_as_a_visit() {
        let mut queue = AttentionQueue::default();
        let a = session("a");
        let b = session("b");
        let c = session("c");
        let now = Instant::now();
        queue.publish(&a, completed("a"), now);
        queue.publish(&b, waiting("b"), now);
        queue.publish(&c, waiting("c"), now);

        for (current, expected) in [(&a, &b), (&b, &c), (&c, &a), (&a, &b)] {
            let next = queue
                .select([&a, &b, &c], Some(current), &BTreeSet::new())
                .unwrap();
            assert_eq!(&next.target().session, expected);
            assert!(queue.record_focus(next));
        }
        assert!(queue.select([&a], Some(&a), &BTreeSet::new()).is_none());
        assert!(queue.select([], None, &BTreeSet::new()).is_none());
    }

    #[test]
    fn fresh_waiting_item_reenters_with_ordinary_priority() {
        let mut queue = AttentionQueue::default();
        let a = session("a");
        let b = session("b");
        let now = Instant::now();
        queue.publish(&a, waiting("first"), now);
        queue.publish(&b, completed("turn"), now);
        let old = queue.select([&a, &b], None, &BTreeSet::new()).unwrap();
        assert!(queue.record_focus(old));

        queue.publish(&a, waiting("second"), now + Duration::from_secs(1));
        let next = queue.select([&a, &b], None, &BTreeSet::new()).unwrap();
        assert_eq!(next.target().item, waiting("second"));
        assert!(queue.record_focus(next));
        let next = queue.select([&a, &b], None, &BTreeSet::new()).unwrap();
        assert_eq!(next.target().item, completed("turn"));
    }

    #[test]
    fn repeated_publication_preserves_age_and_visit_while_hosted() {
        let mut queue = AttentionQueue::default();
        let a = session("a");
        let b = session("b");
        let now = Instant::now();
        queue.publish(&a, waiting("a"), now);
        queue.clear(&a);
        queue.retain_sessions(|_| true);
        queue.publish(&b, waiting("b"), now + Duration::from_secs(1));
        queue.publish(&a, waiting("a"), now + Duration::from_secs(2));

        let next = queue.select([&a, &b], None, &BTreeSet::new()).unwrap();
        assert_eq!(next.target().session, a);
        assert!(queue.record_focus(next));
        queue.clear(&a);
        queue.publish(&a, waiting("a"), now);
        let next = queue.select([&a, &b], None, &BTreeSet::new()).unwrap();
        assert_eq!(next.target().session, b);
    }

    #[test]
    fn acknowledgement_survives_reachability_changes_until_replacement() {
        let mut queue = AttentionQueue::default();
        let a = session("a");
        let b = session("b");
        let now = Instant::now();
        queue.publish(&a, completed("first"), now);
        queue.publish(&b, completed("first"), now);
        queue.clear(&a);
        assert!(queue.acknowledge_completed(&a, "first"));
        queue.retain_sessions(|_| true);
        queue.publish(&a, completed("first"), now);
        assert!(queue.select([&a], None, &BTreeSet::new()).is_none());
        assert!(queue.select([&b], None, &BTreeSet::new()).is_some());

        queue.publish(&a, waiting("request"), now);
        assert!(queue.select([&a], None, &BTreeSet::new()).is_some());
        queue.publish(&a, completed("second"), now);
        assert!(!queue.acknowledge_completed(&a, "first"));
        assert!(queue.select([&a], None, &BTreeSet::new()).is_some());

        assert!(queue.acknowledge_completed(&a, "second"));
        queue.retain_sessions(|session| session != &a);
        queue.publish(&a, completed("second"), now);
        assert!(queue.select([&a], None, &BTreeSet::new()).is_some());
        assert_eq!(queue.sessions.len(), 2);
    }

    #[test]
    fn skipping_an_unvisited_item_does_not_start_a_new_cycle() {
        let mut queue = AttentionQueue::default();
        let a = session("a");
        let b = session("b");
        let c = session("c");
        let now = Instant::now();
        queue.publish(&a, waiting("a"), now);
        queue.publish(&b, waiting("b"), now);
        queue.publish(&c, completed("c"), now);
        let reachable = [&a, &b, &c];
        for expected in [&a, &b] {
            let next = queue.select(reachable, None, &BTreeSet::new()).unwrap();
            assert_eq!(&next.target().session, expected);
            assert!(queue.record_focus(next));
        }

        let failed = queue.select(reachable, None, &BTreeSet::new()).unwrap();
        assert_eq!(failed.target().session, c);
        let excluded = BTreeSet::from([failed.target().clone()]);
        let fallback = queue.select(reachable, None, &excluded).unwrap();
        assert_eq!(fallback.target().session, a);
        assert!(queue.record_focus(fallback));

        let from_c = queue.select(reachable, Some(&c), &BTreeSet::new()).unwrap();
        assert_eq!(from_c.target().session, a);
        assert!(queue.record_focus(from_c));

        let retry = queue.select(reachable, Some(&a), &BTreeSet::new()).unwrap();
        assert_eq!(retry.target().session, c);
    }

    #[test]
    fn failed_and_stale_selections_do_not_record_visits_or_roll_over() {
        let mut queue = AttentionQueue::default();
        let a = session("a");
        let b = session("b");
        let now = Instant::now();
        queue.publish(&a, waiting("first"), now);
        queue.publish(&b, completed("turn"), now);

        let failed = queue.select([&a, &b], None, &BTreeSet::new()).unwrap();
        let excluded = BTreeSet::from([failed.target().clone()]);
        let fallback = queue.select([&a, &b], None, &excluded).unwrap();
        assert_eq!(fallback.target().session, b);
        assert!(queue.record_focus(fallback));

        let retry = queue.select([&a, &b], None, &BTreeSet::new()).unwrap();
        assert_eq!(retry.target(), failed.target());
        queue.publish(&a, waiting("replacement"), now);
        assert!(!queue.is_current(retry.target()));
        assert!(!queue.record_focus(retry));
        let next = queue.select([&a, &b], None, &excluded).unwrap();
        assert_eq!(next.target().item, waiting("replacement"));
        assert!(queue.is_current(next.target()));
        assert!(queue.record_focus(next));

        let rollover = queue.select([&a, &b], None, &BTreeSet::new()).unwrap();
        assert!(rollover.starts_cycle);
        assert_eq!(queue.cycle, 0);
        queue.clear(&a);
        assert!(!queue.record_focus(rollover));
        assert_eq!(queue.cycle, 0);
        assert!(
            queue
                .select(
                    [&b],
                    None,
                    &BTreeSet::from([AttentionTarget {
                        session: b.clone(),
                        item: completed("turn"),
                    }]),
                )
                .is_none()
        );
    }
}
