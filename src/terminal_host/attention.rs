use super::{Destination, Host, Reply};
use crate::{
    attention_queue::{AttentionItem, AttentionQueue, AttentionSelection, AttentionTarget},
    domain::SessionKey,
    inline_terminal::{Manager, monotonic_ns},
    session_focus,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    time::{Duration, Instant},
};

pub(crate) const MAX_ATTENTION_EXCLUSIONS: usize = super::MAX_CLIENTS;
pub(crate) const FLAG_WAITING_PREFIX: &str = "flags:";
const MAX_ITEM_BYTES: usize = 1024;
const MAX_KEY_COMPONENT_BYTES: usize = 1024;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct AttentionObservation {
    pub item: AttentionItem,
    /// CLOCK_MONOTONIC nanoseconds on this machine, if known.
    pub first_observed_ns: Option<u64>,
    /// Required when the item identity comes from a hosted waiting occurrence.
    pub hosted_waiting_sequence: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct AttentionDestination {
    pub target: AttentionTarget,
    pub destination: Destination,
    pub(crate) ticket: u64,
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Command {
    Publish {
        terminal: u64,
        control: u64,
        key: SessionKey,
        observation: Option<AttentionObservation>,
    },
    Select(Vec<AttentionTarget>),
    Revalidate(u64),
    Finish {
        ticket: u64,
        focused: bool,
    },
    Acknowledge {
        terminal: u64,
        control: u64,
        key: SessionKey,
        turn_id: String,
    },
}

#[derive(Default)]
pub(super) struct HostAttention {
    queue: AttentionQueue,
    published: BTreeMap<SessionKey, Publication>,
    next_ticket: u64,
    monotonic_anchor: Option<(u64, Instant)>,
}

struct Publication {
    terminal: u64,
    hosted_waiting_sequence: Option<u64>,
    flag_waiting: Option<AttentionItem>,
}

pub(super) struct PendingAttention {
    ticket: u64,
    destination: Destination,
    selection: AttentionSelection,
    validated: bool,
}

impl HostAttention {
    fn waiting_since(&mut self, first_observed_ns: Option<u64>) -> Instant {
        let now = Instant::now();
        let Some(first) = first_observed_ns else {
            return now;
        };
        let Some(monotonic_now) = monotonic_ns() else {
            return now;
        };
        let (ref_ns, ref_instant) = *self.monotonic_anchor.get_or_insert((monotonic_now, now));
        let first = first.min(monotonic_now);
        // A shared anchor keeps equal observations equal across publications.
        if first <= ref_ns {
            ref_instant
                .checked_sub(Duration::from_nanos(ref_ns - first))
                .unwrap_or(now)
        } else {
            ref_instant + Duration::from_nanos(first - ref_ns)
        }
    }

    pub(super) fn prune(&mut self, manager: &Manager) {
        if self.published.is_empty() {
            return;
        }
        let hosted: BTreeSet<_> = manager.host_attention_keys().collect();
        self.published.retain(|key, _| hosted.contains(key));
        self.queue.retain_sessions(|key| hosted.contains(key));
    }

    fn applies_to(&self, manager: &Manager, destination: &Destination) -> bool {
        destination
            .key
            .as_ref()
            .and_then(|key| self.published.get(key))
            .is_some_and(|publication| {
                publication.terminal == destination.terminal
                    && publication.hosted_waiting_sequence.is_none_or(|sequence| {
                        manager
                            .host_waiting(destination.terminal)
                            .is_some_and(|occurrence| occurrence.sequence == sequence)
                    })
            })
    }
}

impl Host {
    pub(super) fn attention_request(&mut self, client: u64, command: Command) -> io::Result<Reply> {
        match command {
            Command::Publish {
                terminal,
                control,
                key,
                observation,
            } if valid_key(&key) && observation.as_ref().is_none_or(valid_observation) => {
                Ok(Reply::Validated(self.publish_attention(
                    client,
                    terminal,
                    control,
                    key,
                    observation,
                )))
            }
            Command::Select(excluded)
                if excluded.len() <= MAX_ATTENTION_EXCLUSIONS
                    && excluded.iter().all(valid_target) =>
            {
                Ok(Reply::AttentionSelection(
                    self.select_attention(client, excluded).map(Box::new),
                ))
            }
            Command::Revalidate(ticket) => {
                Ok(Reply::Validated(self.revalidate_attention(client, ticket)))
            }
            Command::Finish { ticket, focused } => Ok(Reply::Validated(
                self.finish_attention(client, ticket, focused),
            )),
            Command::Acknowledge {
                terminal,
                control,
                key,
                turn_id,
            } if valid_key(&key) && valid_item_id(&turn_id) => Ok(Reply::Validated(
                self.attention_authority(client, terminal, control, &key)
                    && self.attention.queue.acknowledge_completed(&key, &turn_id),
            )),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid terminal attention request",
            )),
        }
    }

    fn attention_authority(
        &self,
        client: u64,
        terminal: u64,
        control: u64,
        key: &SessionKey,
    ) -> bool {
        self.destination(terminal).is_some_and(|destination| {
            destination.view == client
                && destination.control == control
                && destination.key.as_ref() == Some(key)
        })
    }

    fn publish_attention(
        &mut self,
        client: u64,
        terminal: u64,
        control: u64,
        key: SessionKey,
        observation: Option<AttentionObservation>,
    ) -> bool {
        if !self.attention_authority(client, terminal, control, &key) {
            return false;
        }
        let Some(observation) = observation else {
            if self
                .attention
                .published
                .get(&key)
                .is_some_and(|publication| publication.terminal == terminal)
            {
                self.attention.queue.clear(&key);
            }
            return true;
        };
        let first_observed_ns = match observation.hosted_waiting_sequence {
            Some(sequence) => {
                let Some(occurrence) = self
                    .manager
                    .host_waiting(terminal)
                    .filter(|occurrence| occurrence.sequence == sequence)
                else {
                    return false;
                };
                occurrence.first_observed_ns
            }
            None => observation.first_observed_ns,
        };
        let mut item = observation.item;
        let flag_waiting = matches!(&item, AttentionItem::Waiting(id)
            if id.starts_with(FLAG_WAITING_PREFIX))
            && observation.hosted_waiting_sequence.is_none();
        if flag_waiting
            && let Some(previous) = self.attention.published.get(&key)
            && previous.terminal == terminal
            && let Some(previous_item) = &previous.flag_waiting
            && self.attention.queue.is_current(&AttentionTarget {
                session: key.clone(),
                item: previous_item.clone(),
            })
        {
            // A new controller observing identical flags has no proof of a new request.
            item = previous_item.clone();
        }
        self.attention.published.insert(
            key.clone(),
            Publication {
                terminal,
                hosted_waiting_sequence: observation.hosted_waiting_sequence,
                flag_waiting: flag_waiting.then(|| item.clone()),
            },
        );
        let waiting_since = self.attention.waiting_since(first_observed_ns);
        self.attention.queue.publish(&key, item, waiting_since);
        true
    }

    fn attention_destinations(&self) -> BTreeMap<SessionKey, Destination> {
        self.clients
            .values()
            .filter_map(|state| {
                let destination = self.destination(state.view.as_ref()?.display.terminal?)?;
                let platform = destination.platform.as_ref()?;
                if !session_focus::supports_registration(platform.version, &platform.payload)
                    || !self.attention.applies_to(&self.manager, &destination)
                {
                    return None;
                }
                Some((destination.key.clone()?, destination))
            })
            .collect()
    }

    fn select_attention(
        &mut self,
        client: u64,
        excluded: Vec<AttentionTarget>,
    ) -> Option<AttentionDestination> {
        let state = self.clients.get_mut(&client)?;
        state.pending_attention = None;
        state.view.as_ref()?;
        let mut destinations = self.attention_destinations();
        let current = destinations
            .values()
            .find(|destination| destination.view == client)
            .and_then(|destination| destination.key.as_ref());
        let selection = self.attention.queue.select(
            destinations.keys(),
            current,
            &excluded.into_iter().collect(),
        )?;
        let target = selection.target().clone();
        let destination = destinations.remove(&target.session)?;
        self.attention.next_ticket += 1;
        let ticket = self.attention.next_ticket;
        self.clients.get_mut(&client)?.pending_attention = Some(PendingAttention {
            ticket,
            destination: destination.clone(),
            selection,
            validated: false,
        });
        Some(AttentionDestination {
            target,
            destination,
            ticket,
        })
    }

    fn attention_current(&self, pending: &PendingAttention) -> bool {
        self.attention.queue.is_current(pending.selection.target())
            && self
                .attention
                .applies_to(&self.manager, &pending.destination)
            && self.destination(pending.destination.terminal).as_ref() == Some(&pending.destination)
    }

    fn attention_pending(&mut self, client: u64, ticket: u64) -> Option<&mut PendingAttention> {
        self.clients
            .get_mut(&client)?
            .pending_attention
            .as_mut()
            .filter(|pending| pending.ticket == ticket)
    }

    fn revalidate_attention(&mut self, client: u64, ticket: u64) -> bool {
        let Some(pending) = self
            .clients
            .get(&client)
            .and_then(|state| state.pending_attention.as_ref())
            .filter(|pending| pending.ticket == ticket)
        else {
            return false;
        };
        let valid = self.attention_current(pending);
        if let Some(pending) = self.attention_pending(client, ticket) {
            pending.validated = valid;
        }
        valid
    }

    fn finish_attention(&mut self, client: u64, ticket: u64, focused: bool) -> bool {
        let Some(state) = self.clients.get_mut(&client) else {
            return false;
        };
        if state
            .pending_attention
            .as_ref()
            .is_none_or(|pending| pending.ticket != ticket)
        {
            return false;
        }
        let pending = state.pending_attention.take().expect("matched ticket");
        focused
            && pending.validated
            && self.attention_current(&pending)
            && self.attention.queue.record_focus(pending.selection)
    }
}

fn valid_key(key: &SessionKey) -> bool {
    [&key.provider.0, &key.source_id.0, &key.native_id]
        .into_iter()
        .all(|part| !part.is_empty() && part.len() <= MAX_KEY_COMPONENT_BYTES)
}

fn valid_item_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_ITEM_BYTES
}

fn valid_item(item: &AttentionItem) -> bool {
    match item {
        AttentionItem::Waiting(id) | AttentionItem::Completed(id) => valid_item_id(id),
    }
}

fn valid_observation(observation: &AttentionObservation) -> bool {
    valid_item(&observation.item)
        && (observation.hosted_waiting_sequence.is_none()
            || matches!(observation.item, AttentionItem::Waiting(_)))
}

fn valid_target(target: &AttentionTarget) -> bool {
    valid_key(&target.session) && valid_item(&target.item)
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
