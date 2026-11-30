//! Authorization and lifetime for previews belonging to reviewed hosted sessions.
use super::{Host, Reply, Request, Shared, ViewDisplay};
use crate::{
    checkout_preview::{
        ReviewStep, ReviewTransfer,
        execution::{Environment, Execution, ExecutionRecipe, ExecutionSnapshot},
    },
    domain::SessionKey,
};
use serde::{Deserialize, Serialize};
use std::{io, path::PathBuf};

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Access {
    pub terminal: u64,
    pub key: SessionKey,
    pub epoch: u64,
    pub control: u64,
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Command {
    Start(Access, ExecutionRecipe, Environment),
    Observe(Access),
    Stop(Access),
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Observation {
    #[serde(with = "super::path_codec")]
    pub root: PathBuf,
    pub snapshot: ExecutionSnapshot,
    pub can_stop: bool,
}

#[derive(Clone)]
pub(crate) struct Channel {
    pub connection: Shared,
    pub access: Access,
}

impl Channel {
    pub(crate) fn call(
        &self,
        command: impl FnOnce(Access) -> Command,
    ) -> io::Result<Option<Observation>> {
        let access = self.access.clone();
        match self
            .connection
            .borrow_mut()
            .call(Request::CheckoutPreview(Box::new(command(access))))?
        {
            Reply::CheckoutPreview(observation) => Ok(observation.map(|result| *result)),
            _ => Err(io::Error::other("Unexpected checkout preview reply")),
        }
    }
}

pub(super) struct HostedExecution {
    key: SessionKey,
    recipe: ExecutionRecipe,
    execution: Execution,
}

impl HostedExecution {
    fn observe(&self) -> Observation {
        Observation {
            root: self.recipe.root().to_owned(),
            snapshot: self.execution.snapshot(),
            can_stop: self.execution.can_stop(),
        }
    }
}

impl ViewDisplay {
    pub(super) fn review_for(
        &self,
        terminal: u64,
        key: Option<&SessionKey>,
    ) -> Option<ReviewTransfer> {
        self.review
            .as_ref()
            .filter(|review| review.terminal == terminal && Some(&review.key) == key)
            .cloned()
    }
}

impl Host {
    pub(super) fn reconcile_checkout_previews(&mut self) {
        self.checkout_previews.retain(|terminal, preview| {
            let displayed = self
                .manager
                .host_session_controller(*terminal)
                .filter(|(_, _, key)| *key == Some(&preview.key))
                .and_then(|(client, _, _)| self.clients.get(&client)?.view.as_ref())
                .is_some_and(|view| view.display.terminal == Some(*terminal));
            if !displayed {
                preview.execution.stop();
            }
            displayed || !preview.execution.is_finished()
        });
    }

    pub(super) async fn shutdown_checkout_previews(&mut self) {
        for preview in self.checkout_previews.values_mut() {
            preview.execution.stop();
        }
        for preview in self.checkout_previews.values() {
            preview.execution.wait().await;
        }
    }

    pub(super) fn checkout_preview_request(
        &mut self,
        client: u64,
        command: Command,
    ) -> io::Result<Reply> {
        let access = match &command {
            Command::Start(access, ..) | Command::Observe(access) | Command::Stop(access) => access,
        };
        let terminal = access.terminal;
        let stale = || io::Error::other("This view no longer controls the reviewed session.");
        if self.manager.host_session_controller(terminal)
            != Some((client, access.control, Some(&access.key)))
        {
            return Err(stale());
        }
        let view = self
            .clients
            .get_mut(&client)
            .and_then(|state| state.view.as_mut())
            .filter(|view| {
                view.display.terminal == Some(terminal) && view.display.swap_epoch == access.epoch
            })
            .ok_or_else(stale)?;
        let result = match command {
            Command::Start(access, recipe, environment) => {
                let review = view
                    .display
                    .review
                    .as_mut()
                    .filter(|review| review.terminal == terminal && review.key == access.key)
                    .ok_or_else(stale)?;
                let existing = self.checkout_previews.get(&terminal);
                if existing.is_some_and(|preview| !preview.execution.is_finished()) {
                    return Err(io::Error::other(
                        "A preview is already running for this session.",
                    ));
                }
                match &review.step {
                    ReviewStep::Confirm(approved, _) if approved.matches_execution(&recipe) => {}
                    // Save & launch has already performed the editor's checked write
                    // and verified that the exact saved command remains effective.
                    ReviewStep::Edit(_) => {}
                    ReviewStep::Preparing | ReviewStep::Failure(..)
                        if existing.is_some_and(|preview| {
                            preview.key == access.key && preview.recipe == recipe
                        }) => {}
                    _ => {
                        return Err(io::Error::other(
                            "Review the checkout preview command before launching.",
                        ));
                    }
                }
                let folder = self
                    .manager
                    .host_session_entry(client, terminal)?
                    .folder
                    .path();
                let root = recipe.root();
                if !folder.starts_with(root)
                    && !std::fs::canonicalize(&folder).is_ok_and(|folder| folder.starts_with(root))
                {
                    return Err(io::Error::other(
                        "The preview checkout does not contain the reviewed session.",
                    ));
                }
                let execution = Execution::start_in_environment(recipe.clone(), Some(environment));
                let preview = HostedExecution {
                    key: access.key,
                    recipe,
                    execution,
                };
                let result = preview.observe();
                self.checkout_previews.insert(terminal, preview);
                review.step = ReviewStep::Running;
                Some(result)
            }
            Command::Observe(access) => self
                .checkout_previews
                .get(&terminal)
                .filter(|preview| preview.key == access.key)
                .map(HostedExecution::observe),
            Command::Stop(access) => self
                .checkout_previews
                .get_mut(&terminal)
                .filter(|preview| preview.key == access.key)
                .map(|preview| {
                    preview.execution.stop();
                    preview.observe()
                }),
        };
        Ok(Reply::CheckoutPreview(result.map(Box::new)))
    }
}
