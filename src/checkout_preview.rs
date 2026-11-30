//! Configure and control approved checkout previews.
mod dialogs;
pub(crate) mod execution;
mod markdown;
mod review;
pub(crate) mod settings;

use self::{
    dialogs::{Action, Confirmation, Dialog, Editor, Failure},
    execution::{Execution, ExecutionRecipe, ExecutionStatus, Location},
    review::Review,
    settings::{Change, Checkout, Settings},
};
use crate::domain::{RuntimeStatus, SessionKey};
use crossterm::event::Event;
use ratatui::Frame;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{task::JoinHandle, time::Instant};

const COMPLETION_TIME: Duration = Duration::from_secs(4);

/// Save a checkout-specific preview command and return the resolved checkout root.
pub async fn set_override(
    folder: &Path,
    config: &Path,
    command: Vec<String>,
) -> Result<PathBuf, String> {
    settings::validate(&command)?;
    let checkout = Checkout::resolve(folder).await?;
    let saved = Settings::read(checkout, Some(config))
        .write(&Change::Command(settings::Scope::Local, command))?;
    Ok(saved.checkout.root().to_owned())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Owner {
    pub id: u64,
    pub key: Option<SessionKey>,
    pub folder: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Approval {
    Shared(PathBuf, Vec<String>),
    Override(PathBuf, Vec<String>),
}

struct Recipe {
    locations: [Location; 3],
    command: Vec<String>,
    approval: Approval,
}

impl Recipe {
    fn root(&self) -> &Path {
        &self.locations[0].path
    }

    fn into_execution(self) -> ExecutionRecipe {
        ExecutionRecipe {
            locations: self.locations,
            command: self.command,
        }
    }
}

#[derive(Default)]
pub struct Controller {
    config: Option<PathBuf>,
    approved: HashSet<Approval>,
    state: Option<State>,
    errors: HashMap<u64, (Owner, String)>,
    next: Option<(Owner, Start)>,
    completion: Option<Completion>,
    pending_review: Option<(Owner, Review)>,
}

struct Completion {
    owner: Owner,
    expires: Option<Instant>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Start {
    Launch,
    Review,
    Edit,
    ApprovedOnly,
}

enum State {
    Resolving(Owner, Start, JoinHandle<Result<Settings, String>>),
    Dialog(Owner, Dialog),
    Saving(
        Owner,
        Option<Box<Editor>>,
        Option<(Change, bool)>,
        JoinHandle<Result<Settings, String>>,
    ),
    Running {
        owner: Owner,
        root: PathBuf,
        execution: Execution,
        status: RuntimeStatus,
        catalog_in_checkout: bool,
        review: Review,
    },
}

impl Controller {
    pub fn set_config(&mut self, config: Option<PathBuf>) {
        self.config = config;
    }

    pub(crate) fn press(&mut self, owner: Owner, edit: bool) {
        self.request(owner, if edit { Start::Edit } else { Start::Launch });
    }

    pub(crate) fn start_approved(&mut self, owner: Owner) {
        self.request(owner, Start::ApprovedOnly);
    }

    pub(crate) fn prepare_review(&mut self, owner: Owner) {
        self.clear_pending_review();
        self.pending_review = Some((owner.clone(), Review::default()));
        self.request(owner, Start::Review);
    }

    pub(crate) fn clear_pending_review(&mut self) {
        if let Some((_, mut review)) = self.pending_review.take() {
            review.stop_loading();
        }
    }

    pub(crate) fn leave_review(&mut self) {
        if matches!(self.next, Some((_, Start::Review))) {
            self.next = None;
        }
        let pending = self.pending_review.as_ref().map(|(owner, _)| owner);
        if matches!(&self.state, Some(State::Resolving(owner, _, _) | State::Dialog(owner, _))
            if Some(owner) == pending)
        {
            if let Some(State::Resolving(_, _, task)) = self.state.take() {
                task.abort();
            }
        }
        if let Some(State::Saving(owner, editor, _, _)) = &mut self.state
            && Some(&*owner) == pending
        {
            // Finish the write without reopening the editor or launching the preview.
            editor.take();
        }
        if let Some(State::Running {
            execution, review, ..
        }) = &mut self.state
        {
            execution.stop();
            review.stop_loading();
        }
        self.clear_pending_review();
    }

    pub(crate) fn preparing_review(&self) -> bool {
        matches!(&self.state, Some(State::Resolving(_, Start::Review, _)))
    }

    fn request(&mut self, owner: Owner, start: Start) {
        self.completion = None;
        match &mut self.state {
            Some(State::Running {
                owner: previous,
                execution,
                review,
                ..
            }) if start != Start::Edit => {
                // The running state retains the slot through process cleanup.
                execution.stop();
                review.stop_loading();
                if *previous != owner || start == Start::Review {
                    self.next = Some((owner, start));
                }
            }
            Some(State::Resolving(previous, Start::ApprovedOnly, task))
                if *previous != owner || start != Start::ApprovedOnly =>
            {
                task.abort();
                self.resolve(owner, start);
            }
            Some(_) => {}
            None => self.resolve(owner, start),
        }
    }

    fn resolve(&mut self, owner: Owner, start: Start) {
        self.errors.remove(&owner.id);
        let folder = owner.folder.clone();
        let config = self.config.clone();
        let task = tokio::spawn(async move {
            let checkout = Checkout::resolve(&folder).await?;
            tokio::task::spawn_blocking(move || Settings::read(checkout, config.as_deref()))
                .await
                .map_err(|error| error.to_string())
        });
        self.state = Some(State::Resolving(owner, start, task));
    }

    pub(crate) fn needs_poll(&self) -> bool {
        self.state.is_some() || self.completion.is_some() || !self.errors.is_empty()
    }

    pub(crate) fn has_dialog(&self) -> bool {
        matches!(
            self.state,
            Some(State::Dialog(..) | State::Saving(_, Some(_), ..))
        )
    }

    pub(crate) fn owns_review(&self, terminal: Option<u64>) -> bool {
        matches!(&self.state, Some(State::Running { owner, .. }) if terminal == Some(owner.id))
    }

    pub(crate) fn shows_review(&self, terminal: Option<u64>) -> bool {
        matches!(&self.state, Some(State::Running { owner, execution, .. }) if terminal == Some(owner.id) && execution.can_stop())
    }

    pub(crate) fn attention_branch<'a>(
        &self,
        browser: &'a crate::browser::Browser,
    ) -> Option<&'a str> {
        let root = match &self.state {
            Some(State::Dialog(_, Dialog::Confirm(dialog))) => dialog.recipe.root(),
            Some(State::Running { root, .. }) => root,
            _ => return None,
        };
        browser
            .repositories
            .values()
            .flat_map(|repo| &repo.worktrees)
            .find(|tree| tree.path == root)?
            .branch
            .as_deref()?
            .strip_prefix("refs/heads/")
    }

    pub(crate) fn draw_review(&self, frame: &mut Frame<'_>, title: &str, branch: Option<&str>) {
        if let Some(State::Running {
            execution, review, ..
        }) = &self.state
            && execution.can_stop()
        {
            review.draw(frame, title, branch);
        }
    }

    pub(crate) fn review_input(&mut self, event: Event) {
        if let Some(State::Running {
            execution, review, ..
        }) = &mut self.state
            && execution.can_stop()
            && review.input(event)
        {
            execution.stop();
            review.stop_loading();
        }
    }

    pub(crate) async fn poll_review(&mut self, browser: &crate::browser::Browser) -> bool {
        match &mut self.state {
            Some(State::Running {
                owner,
                execution,
                review,
                ..
            }) if execution.can_stop() => review.poll(browser, owner.key.as_ref()).await,
            _ => match &mut self.pending_review {
                Some((owner, review)) => review.poll(browser, owner.key.as_ref()).await,
                None => false,
            },
        }
    }

    pub(crate) fn draw_dialog(&self, frame: &mut Frame<'_>, keys: &dyn Fn(&str) -> String) {
        match &self.state {
            Some(State::Dialog(_, dialog)) => dialog.draw(frame, keys),
            Some(State::Saving(_, Some(editor), ..)) => editor.draw(frame, true, keys),
            _ => {}
        }
    }

    pub(crate) fn draw_attention_dialog(
        &self,
        frame: &mut Frame<'_>,
        title: &str,
        branch: Option<&str>,
        keys: &dyn Fn(&str) -> String,
    ) {
        if let Some(State::Dialog(owner, dialog)) = &self.state
            && let Some((target, review)) = &self.pending_review
            && target == owner
        {
            let approved = matches!(dialog, Dialog::Confirm(confirmation)
                if self.approved.contains(&confirmation.recipe.approval));
            dialog.draw_review(frame, title, branch, review, approved, keys);
        } else {
            self.draw_dialog(frame, keys);
        }
    }

    pub fn label(&self, terminal: u64) -> &'static str {
        match &self.state {
            Some(State::Resolving(owner, ..)) if owner.id == terminal => "Preparing preview…",
            Some(State::Running {
                owner, execution, ..
            }) if owner.id == terminal && !execution.can_stop() => "Stopping preview…",
            None if self.completed_recently(terminal) => "Preview complete · F5 Preview",
            _ => "F5 Preview · Shift+F5 Edit",
        }
    }

    pub(crate) fn completed_recently(&self, terminal: u64) -> bool {
        self.completion.as_ref().is_some_and(|completion| {
            completion.owner.id == terminal && completion.expires.is_some()
        })
    }

    pub(crate) fn focus_mouse_control(&mut self, control: &crate::modal::Control) -> bool {
        if let Some(State::Dialog(_, dialog)) = &mut self.state {
            dialog.mouse_focus(control)
        } else {
            false
        }
    }

    pub(crate) fn scroll_to(&mut self, top: u16) {
        match &mut self.state {
            Some(State::Dialog(_, dialog)) => dialog.scroll_to(top),
            Some(State::Running { review, .. }) => review.scroll = top,
            _ => {}
        }
    }

    pub(crate) fn input(&mut self, event: Event, status: impl FnOnce(&Owner) -> RuntimeStatus) {
        let Some(State::Dialog(_, dialog)) = &mut self.state else {
            return;
        };
        let Some(action) = dialog.input(event) else {
            return;
        };
        let Some(State::Dialog(owner, dialog)) = self.state.take() else {
            unreachable!("dialog owns input");
        };
        match (action, dialog) {
            (Action::Launch, Dialog::Confirm(confirmation)) => {
                let runtime = status(&owner);
                self.approved.insert(confirmation.recipe.approval.clone());
                self.launch(owner, confirmation.recipe, runtime);
            }
            (Action::Retry, _) => {
                let start = if self.pending_review.is_some() {
                    Start::Review
                } else {
                    Start::Launch
                };
                self.resolve(owner, start);
            }
            (Action::Edit, _) => self.resolve(owner, Start::Edit),
            (Action::Save(change, launch), Dialog::Edit(editor)) => {
                let settings = editor.settings.clone();
                let requested = change.clone();
                let task = tokio::task::spawn_blocking(move || settings.write(&requested));
                self.state = Some(State::Saving(
                    owner,
                    Some(editor),
                    Some((change, launch)),
                    task,
                ));
            }
            (Action::Reload, Dialog::Edit(editor)) => {
                let settings = editor.settings.clone();
                let task = tokio::task::spawn_blocking(move || Ok(settings.reload()));
                self.state = Some(State::Saving(owner, Some(editor), None, task));
            }
            _ => {}
        }
    }

    fn configure(&mut self, owner: Owner, settings: Settings) {
        self.state = Some(State::Dialog(
            owner,
            Dialog::Edit(Box::new(Editor::new(settings))),
        ));
    }

    fn launch(&mut self, owner: Owner, recipe: Recipe, status: RuntimeStatus) {
        let recipe = recipe.into_execution();
        let root = recipe.root().to_owned();
        let execution = Execution::start(recipe);
        let review = match self.pending_review.take() {
            Some((target, review)) if target == owner => review,
            Some((_, mut review)) => {
                review.stop_loading();
                Review::default()
            }
            None => Review::default(),
        };
        self.state = Some(State::Running {
            owner,
            root,
            execution,
            status,
            catalog_in_checkout: false,
            review,
        });
    }

    pub(crate) async fn update(
        &mut self,
        active: Option<&Owner>,
        interactive: bool,
        focused: bool,
        status_for: impl Fn(&Owner) -> RuntimeStatus,
        catalog_in_checkout: impl Fn(&Owner, &Path) -> Option<bool>,
    ) -> bool {
        let visible = interactive && focused;
        let now = Instant::now();
        let completion_changed = self.update_completion(active, visible, now);
        match &mut self.state {
            Some(State::Resolving(owner, start, task))
                if active != Some(owner)
                    || !interactive
                    || (*start == Start::ApprovedOnly
                        && (!focused || status_for(owner) != RuntimeStatus::Idle)) =>
            {
                task.abort();
                self.state = None;
            }
            Some(State::Resolving(_, _, task)) if task.is_finished() => {
                let Some(State::Resolving(owner, start, task)) = self.state.take() else {
                    unreachable!("finished resolution must own the task");
                };
                match task.await {
                    Ok(Ok(settings)) => {
                        if start != Start::Edit
                            && let Ok(Some((scope, command))) = settings.effective()
                        {
                            let recipe = settings.checkout.recipe(scope, command);
                            if start != Start::Review && self.approved.contains(&recipe.approval) {
                                let status = status_for(&owner);
                                self.launch(owner, recipe, status);
                            } else if start != Start::ApprovedOnly {
                                self.state = Some(State::Dialog(
                                    owner,
                                    Dialog::Confirm(Confirmation::new(recipe)),
                                ));
                            }
                        } else if start != Start::ApprovedOnly {
                            self.configure(owner, settings);
                        }
                    }
                    Err(_) | Ok(Err(_)) if start == Start::ApprovedOnly => {}
                    Ok(Err(error)) => self.record(owner, error),
                    Err(error) => self.record(owner, format!("Preview setup failed: {error}")),
                }
            }
            Some(State::Dialog(owner, _)) if active != Some(owner) || !interactive => {
                self.state = None;
            }
            Some(State::Dialog(_, Dialog::Edit(editor))) => {
                return editor.poll_copy().await || completion_changed;
            }
            Some(State::Saving(_, _, _, task)) if task.is_finished() => {
                let Some(State::Saving(owner, editor, change, task)) = self.state.take() else {
                    unreachable!("finished save must own the task");
                };
                let result = match task.await {
                    Ok(result) => result,
                    Err(error) => Err(format!("Preview save failed: {error}")),
                };
                if let Some(mut editor) = editor
                    && active == Some(&owner)
                    && interactive
                {
                    match (result, change) {
                        (Ok(settings), Some((Change::Command(scope, command), true))) => {
                            if settings
                                .effective()
                                .is_ok_and(|effective| effective == Some((scope, command.clone())))
                            {
                                let recipe = settings.checkout.recipe(scope, command);
                                self.approved.insert(recipe.approval.clone());
                                let status = status_for(&owner);
                                self.launch(owner, recipe, status);
                            } else {
                                editor.refresh(settings, false);
                                editor.error("Preview settings changed after the save. Review the draft before launching.".into());
                                self.state = Some(State::Dialog(owner, Dialog::Edit(editor)));
                            }
                        }
                        (Ok(_), Some((Change::Command(..), false))) => {}
                        (Ok(settings), change) => {
                            editor.refresh(settings, change.is_some());
                            self.state = Some(State::Dialog(owner, Dialog::Edit(editor)));
                        }
                        (Err(error), _) => {
                            editor.error(error);
                            self.state = Some(State::Dialog(owner, Dialog::Edit(editor)));
                        }
                    }
                } else if let Err(error) = result {
                    self.record(owner, error);
                }
            }
            Some(State::Running { execution, .. }) if execution.is_finished() => {
                let Some(State::Running {
                    owner, execution, ..
                }) = self.state.take()
                else {
                    unreachable!("finished command must own the task");
                };
                match execution.wait().await {
                    ExecutionStatus::Completed
                        if execution.can_stop() && active == Some(&owner) =>
                    {
                        self.completion = Some(Completion {
                            owner,
                            expires: visible.then_some(now + COMPLETION_TIME),
                        });
                    }
                    ExecutionStatus::Failed(error) => {
                        let snapshot = execution.snapshot();
                        let error = if snapshot.output.is_empty() {
                            error
                        } else {
                            format!("{error}\n\n{}", snapshot.output)
                        };
                        self.record(owner, error);
                    }
                    _ => {}
                }
                if let Some((next, start)) = self.next.take()
                    && active == Some(&next)
                    && interactive
                    && (start != Start::ApprovedOnly
                        || (focused && status_for(&next) == RuntimeStatus::Idle))
                {
                    self.request(next, start);
                }
            }
            Some(State::Running {
                owner,
                root,
                status,
                execution,
                catalog_in_checkout: previous_catalog_match,
                review,
                ..
            }) if execution.can_stop() => {
                let next = status_for(owner);
                let resumed = next == RuntimeStatus::Running
                    && matches!(*status, RuntimeStatus::Idle | RuntimeStatus::Waiting { .. });
                *status = next;
                // Inventory can disagree with the resolved terminal directory
                // before launch. Only react to a change away from this checkout.
                let catalog_match = catalog_in_checkout(owner, root);
                let relocated = *previous_catalog_match && catalog_match == Some(false);
                *previous_catalog_match |= catalog_match == Some(true);
                if active == Some(owner) && !resumed && !relocated {
                    return completion_changed;
                }
                execution.stop();
                review.stop_loading();
            }
            _ => {
                if interactive
                    && self.state.is_none()
                    && let Some(active) = active
                    && let Some((owner, error)) = self.errors.remove(&active.id)
                    && &owner == active
                {
                    self.state = Some(State::Dialog(owner, Dialog::Failure(Failure::new(error))));
                    return true;
                }
                return completion_changed;
            }
        }
        true
    }

    fn update_completion(&mut self, active: Option<&Owner>, visible: bool, now: Instant) -> bool {
        let Some(completion) = &mut self.completion else {
            return false;
        };
        if active != Some(&completion.owner) || completion.expires.is_some_and(|end| now >= end) {
            self.completion = None;
            true
        } else if visible && completion.expires.is_none() {
            completion.expires = Some(now + COMPLETION_TIME);
            true
        } else {
            false
        }
    }

    fn record(&mut self, owner: Owner, error: String) {
        self.errors.insert(owner.id, (owner, error));
    }

    pub async fn shutdown(&mut self) {
        self.clear_pending_review();
        match self.state.take() {
            Some(State::Resolving(_, _, task)) => task.abort(),
            Some(State::Saving(_, _, _, task)) => {
                let _ = task.await;
            }
            Some(State::Running { mut execution, .. }) => {
                execution.stop();
                let _ = execution.wait().await;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[tokio::test]
    async fn leaving_review_during_a_save_clears_the_editor_and_skips_launch() {
        let temp = tempfile::tempdir().unwrap();
        let owner = Owner {
            id: 1,
            key: None,
            folder: temp.path().into(),
        };
        std::fs::write(
            temp.path().join(".tracr-preview.toml"),
            "command = [\"false\"]",
        )
        .unwrap();
        let settings = Settings::read(settings::test_checkout(temp.path()), None);
        let (scope, command) = settings.effective().unwrap().unwrap();
        let editor = Editor::new(settings.clone());
        let task = tokio::spawn(async { Ok(settings) });
        let mut controller = Controller {
            pending_review: Some((owner.clone(), Review::default())),
            state: Some(State::Saving(
                owner.clone(),
                Some(Box::new(editor)),
                Some((Change::Command(scope, command), true)),
                task,
            )),
            ..Controller::default()
        };

        controller.leave_review();
        assert!(!controller.has_dialog());
        tokio::task::yield_now().await;
        assert!(
            controller
                .update(
                    Some(&owner),
                    true,
                    true,
                    |_| RuntimeStatus::Idle,
                    |_, _| None
                )
                .await
        );
        assert!(controller.state.is_none());
    }

    #[test]
    fn completion_waits_for_focus_and_expires_or_clears_on_switch() {
        let owner = Owner {
            id: 1,
            key: None,
            folder: PathBuf::from("/checkout"),
        };
        let mut controller = Controller {
            completion: Some(Completion {
                owner: owner.clone(),
                expires: None,
            }),
            ..Controller::default()
        };
        let focused_at = Instant::now() + Duration::from_secs(10);
        assert!(!controller.update_completion(Some(&owner), false, focused_at));
        assert!(controller.update_completion(Some(&owner), true, focused_at));
        assert_eq!(controller.label(owner.id), "Preview complete · F5 Preview");
        assert!(controller.update_completion(Some(&owner), true, focused_at + COMPLETION_TIME));
        assert!(controller.completion.is_none());

        controller.completion = Some(Completion {
            owner,
            expires: None,
        });
        assert!(controller.update_completion(None, false, focused_at));
        assert!(controller.completion.is_none());
    }

    fn git(path: &Path, args: &[&str]) {
        let output = Command::new("git")
            .current_dir(path)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}: {:?}", args, output);
    }

    #[tokio::test]
    async fn automatic_preview_cancels_setup_on_focus_change_or_resumed_work() {
        let owner = Owner {
            id: 1,
            key: None,
            folder: PathBuf::from("/checkout"),
        };
        let mut controller = Controller::default();
        for (active, focused, status) in [
            (None, true, RuntimeStatus::Idle),
            (Some(&owner), false, RuntimeStatus::Idle),
            (Some(&owner), true, RuntimeStatus::Running),
        ] {
            let task = tokio::spawn(std::future::pending());
            let pending = task.abort_handle();
            controller.state = Some(State::Resolving(owner.clone(), Start::ApprovedOnly, task));
            assert!(
                controller
                    .update(active, true, focused, |_| status, |_, _| None)
                    .await
            );
            assert!(controller.state.is_none());
            tokio::task::yield_now().await;
            assert!(pending.is_finished());
        }
    }

    #[tokio::test]
    async fn replacement_waits_for_cleanup_and_reuses_shared_approval() {
        let temp = tempfile::tempdir().unwrap();
        let main = temp.path().join("main");
        std::fs::create_dir(&main).unwrap();
        git(&main, &["init", "-q"]);
        std::fs::write(
            main.join(".tracr-preview.toml"),
            "command = [\"/bin/sh\", \"./preview.sh\"]",
        )
        .unwrap();
        std::fs::write(
            main.join("preview.sh"),
            "echo $$ > preview.pid\ntrap '' TERM\nwhile :; do sleep 1; done\n",
        )
        .unwrap();
        git(&main, &["add", "."]);
        git(
            &main,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.test",
                "commit",
                "-qm",
                "Preview",
            ],
        );
        let linked = temp.path().join("linked");
        git(
            &main,
            &["worktree", "add", "-qb", "review", linked.to_str().unwrap()],
        );

        let owner = |id, folder| Owner {
            id,
            key: None,
            folder,
        };
        let first = owner(1, main.clone());
        let second = owner(2, linked.clone());
        let mut controller = Controller::default();
        let mut ticks = tokio::time::interval(Duration::from_millis(10));

        let checkout = Checkout::resolve(&main).await.unwrap();
        let settings = Settings::read(checkout, None);
        let (scope, command) = settings.effective().unwrap().unwrap();
        let recipe = settings.checkout.recipe(scope, command.clone());
        let override_recipe = settings.checkout.recipe(settings::Scope::Local, command);
        assert_ne!(recipe.approval, override_recipe.approval);
        controller.approved.insert(recipe.approval.clone());
        controller.launch(first, recipe, RuntimeStatus::Idle);
        let pid_file = main.join("preview.pid");
        let pid: u32 = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(contents) = std::fs::read_to_string(&pid_file)
                    && let Ok(pid) = contents.trim().parse()
                {
                    break pid;
                }
                ticks.tick().await;
            }
        })
        .await
        .unwrap();

        controller.press(second.clone(), false);
        let linked_pid = linked.join("preview.pid");
        tokio::time::timeout(Duration::from_secs(5), async {
            while !linked_pid.exists() {
                controller
                    .update(
                        Some(&second),
                        true,
                        true,
                        |_| RuntimeStatus::Idle,
                        |_, _| None,
                    )
                    .await;
                assert!(!controller.has_dialog());
                ticks.tick().await;
            }
        })
        .await
        .unwrap();
        assert!(!Path::new("/proc").join(pid.to_string()).exists());
        controller.shutdown().await;
    }
}
