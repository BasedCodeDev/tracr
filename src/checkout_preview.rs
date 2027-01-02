//! Configure and control approved checkout previews.
mod dialogs;
pub(crate) mod execution;
mod markdown;
mod review;
pub(crate) mod settings;
use self::{
    dialogs::{Action, Confirmation, Dialog, Editor, Failure},
    execution::{Execution, ExecutionRecipe, ExecutionStatus, Location},
    settings::{Change, Checkout, Settings},
};
use crate::domain::SessionKey;
use crossterm::event::{Event, KeyCode, KeyEventKind};
use ratatui::Frame;
pub(crate) use review::Review;
use std::{
    collections::HashSet,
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
    pub key: Option<SessionKey>,
    pub folder: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Approval {
    Shared(PathBuf, Vec<String>),
    Override(PathBuf, Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Recipe {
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
    show_checkout_run: bool,
    suspended: bool,
    started: bool,
    completion: Option<Completion>,
    pending_review: Option<(Owner, Review)>,
    switching: Option<SwitchRequest>,
}

struct SwitchRequest {
    target: Owner,
    start: Start,
    review: Review,
    // After confirmation, wait for the old process group to exit.
    dialog: Option<Dialog>,
}

struct Completion {
    expires: Option<Instant>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Start {
    Launch,
    Review,
    Edit,
}

enum State {
    Resolving(Owner, Start, JoinHandle<Result<Settings, String>>),
    Dialog(Owner, Dialog),
    Saving(
        Owner,
        Box<Editor>,
        Option<(Change, bool)>,
        JoinHandle<Result<Settings, String>>,
    ),
    Running {
        owner: Owner,
        root: PathBuf,
        execution: Execution,
        review: Review,
    },
}

impl Controller {
    pub fn set_config(&mut self, config: Option<PathBuf>) {
        self.config = config;
    }

    pub(crate) fn different_checkout(
        &self,
        browser: &crate::browser::Browser,
        target: &Owner,
    ) -> bool {
        matches!(&self.state, Some(State::Running { owner, root, .. })
            if owner.folder != target.folder && browser.checkout_root(&target.folder).unwrap_or(&target.folder) != root)
    }

    pub(crate) fn can_preview_finished(
        &self,
        browser: &crate::browser::Browser,
        target: &Owner,
        edit: bool,
    ) -> bool {
        match &self.state {
            None => true,
            Some(State::Running {
                owner, execution, ..
            }) => {
                self.switching.is_none()
                    && execution.running_pid().is_some()
                    && (self.different_checkout(browser, target) || (!edit && owner == target))
            }
            _ => false,
        }
    }

    pub(crate) fn press_checkout(
        &mut self,
        browser: &crate::browser::Browser,
        owner: Owner,
        finished: Option<Review>,
        edit: bool,
    ) {
        if self.switching.is_some() {
            return;
        }
        if self.different_checkout(browser, &owner)
            && let Some(State::Running {
                root, execution, ..
            }) = &self.state
        {
            let dialog = execution
                .can_stop()
                .then(|| Dialog::Switch(dialogs::Switch::new(root, &owner.folder)));
            self.switching = Some(SwitchRequest {
                target: owner,
                start: if edit { Start::Edit } else { Start::Review },
                review: finished.unwrap_or_default(),
                dialog,
            });
            return;
        }
        if self.show_running_checkout() {
            if let Some(review) = finished
                && let Some(State::Running {
                    review: current, ..
                }) = &mut self.state
            {
                *current = review;
            }
            return;
        }
        let start = if edit {
            Start::Edit
        } else if finished.is_some() {
            Start::Launch
        } else {
            Start::Review
        };
        self.begin(owner, start, finished.unwrap_or_default());
    }

    fn begin(&mut self, owner: Owner, start: Start, review: Review) {
        if self.state.is_some() {
            return;
        }
        self.show_checkout_run = true;
        self.completion = None;
        self.clear_pending_review();
        if start != Start::Edit {
            self.pending_review = Some((owner.clone(), review));
        }
        self.resolve(owner, start);
    }

    fn state_owner(&self) -> Option<&Owner> {
        match &self.state {
            Some(
                State::Resolving(owner, ..)
                | State::Dialog(owner, _)
                | State::Saving(owner, ..)
                | State::Running { owner, .. },
            ) => Some(owner),
            None => None,
        }
    }

    pub(crate) fn checkout_dialog(&self) -> bool {
        self.has_dialog()
    }

    fn checkout_running(&self) -> bool {
        matches!(&self.state, Some(State::Running { .. }))
    }

    pub(crate) fn show_running_checkout(&mut self) -> bool {
        if !self.show_checkout_run
            && !self.suspended
            && let Some(State::Running { execution, .. }) = &self.state
            && let Some(pid) = execution.running_pid()
        {
            tokio::task::spawn_blocking(move || crate::preview_focus::focus(pid));
        }
        self.show_checkout_run = self.checkout_running();
        self.show_checkout_run
    }

    /// A blocking prompt covers the review without ending the user's intent to review.
    pub(crate) fn reviewing(&self) -> Option<(&SessionKey, u32)> {
        let State::Running {
            owner, execution, ..
        } = self.state.as_ref()?
        else {
            return None;
        };
        self.show_checkout_run
            .then_some((owner.key.as_ref()?, execution.running_pid()?))
    }

    pub(crate) fn checkout_run_visible(&self) -> bool {
        self.show_checkout_run
            && !self.suspended
            && self.started
            && matches!(&self.state,
            Some(State::Running { execution, .. }) if execution.can_stop())
    }

    pub(crate) fn hide_checkout_run(&mut self) {
        self.show_checkout_run = false;
    }

    pub(crate) fn checkout_owner(&self) -> Option<&Owner> {
        self.state_owner()
    }

    pub(crate) fn checkout_root(&self) -> Option<&Path> {
        match &self.state {
            Some(State::Running { root, .. }) => Some(root),
            _ => None,
        }
    }

    fn clear_pending_review(&mut self) {
        if let Some((_, mut review)) = self.pending_review.take() {
            review.stop_loading();
        }
    }

    fn resolve(&mut self, owner: Owner, start: Start) {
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
        self.state.is_some() || self.completion.is_some()
    }

    pub(crate) fn command_field_focused(&self) -> bool {
        matches!(&self.state, Some(State::Dialog(_, Dialog::Edit(editor))) if editor.command_field_focused())
    }

    pub(crate) fn has_dialog(&self) -> bool {
        self.switching
            .as_ref()
            .is_some_and(|request| request.dialog.is_some())
            || matches!(self.state, Some(State::Dialog(..) | State::Saving(..)))
    }

    pub(crate) fn checkout_branch<'a>(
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
            review.draw(frame, title, branch, true);
        }
    }

    pub(crate) fn review_input(&mut self, event: Event) {
        if self.checkout_run_visible()
            && matches!(&event, Event::Key(key)
                if key.kind == KeyEventKind::Press && key.code == KeyCode::Esc)
        {
            self.hide_checkout_run();
            return;
        }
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
        let status = self
            .state_owner()
            .and_then(|owner| owner.key.as_ref())
            .map(|key| browser.runtime_status(key));
        let changed = self.refresh_review(status);
        let notes_changed = match &mut self.state {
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
        };
        changed || notes_changed
    }

    fn refresh_review(&mut self, status: Option<crate::domain::RuntimeStatus>) -> bool {
        use crate::domain::RuntimeStatus;
        let started = matches!(&self.state, Some(State::Running { execution, .. }) if execution.running_pid().is_some());
        let suspended = started
            && matches!(
                status,
                Some(RuntimeStatus::Waiting { .. } | RuntimeStatus::Error)
            );
        let changed = (self.started, self.suspended) != (started, suspended);
        (self.started, self.suspended) = (started, suspended);
        changed
    }

    pub(crate) fn draw_dialog(&self, frame: &mut Frame<'_>, keys: &dyn Fn(&str) -> String) {
        if let Some(dialog) = self
            .switching
            .as_ref()
            .and_then(|request| request.dialog.as_ref())
        {
            return dialog.draw(frame, keys);
        }
        match &self.state {
            Some(State::Dialog(_, dialog)) => dialog.draw(frame, keys),
            Some(State::Saving(_, editor, ..)) => editor.draw(frame, true, keys),
            _ => {}
        }
    }

    pub(crate) fn draw_review_dialog(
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

    pub fn label(&self) -> &'static str {
        match &self.state {
            Some(State::Resolving(..)) => "Preparing preview…",
            Some(State::Running { execution, .. }) if !execution.can_stop() => "Stopping preview…",
            Some(State::Running { .. }) => "F5 Preview",
            None if self
                .completion
                .as_ref()
                .is_some_and(|completion| completion.expires.is_some()) =>
            {
                "Preview complete · F5 Preview"
            }
            _ => "F5 Preview · Shift+F5 Edit",
        }
    }

    pub(crate) fn focus_mouse_control(&mut self, control: &crate::modal::Control) -> bool {
        self.dialog_mut()
            .is_some_and(|dialog| dialog.mouse_focus(control))
    }

    fn dialog_mut(&mut self) -> Option<&mut Dialog> {
        if let Some(request) = &mut self.switching {
            return request.dialog.as_mut();
        }
        match &mut self.state {
            Some(State::Dialog(_, dialog)) => Some(dialog),
            _ => None,
        }
    }

    pub(crate) fn is_output_area(&self, area: ratatui::layout::Rect) -> bool {
        matches!(&self.state, Some(State::Running { review, .. }) if review.is_output(area))
    }

    pub(crate) fn scroll_to(&mut self, top: u16, output: bool) {
        if let Some(dialog) = self.dialog_mut() {
            dialog.scroll_to(top);
        } else if let Some(State::Running { review, .. }) = &mut self.state {
            review.scroll_to(output, top);
        }
    }

    pub(crate) fn input(&mut self, event: Event) {
        let Some(action) = self.dialog_mut().and_then(|dialog| dialog.input(event)) else {
            return;
        };
        if let Some(request) = &mut self.switching {
            if matches!(action, Action::Switch)
                && let Some(State::Running {
                    execution, review, ..
                }) = &mut self.state
            {
                request.dialog = None;
                execution.stop();
                review.stop_loading();
            } else {
                request.review.stop_loading();
                self.switching = None;
            }
            return;
        }
        let Some(State::Dialog(owner, dialog)) = self.state.take() else {
            unreachable!("dialog owns input");
        };
        match (action, dialog) {
            (Action::Launch, Dialog::Confirm(confirmation)) => {
                self.launch(owner, confirmation.recipe);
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
                self.state = Some(State::Saving(owner, editor, Some((change, launch)), task));
            }
            (Action::Reload, Dialog::Edit(editor)) => {
                let settings = editor.settings.clone();
                let task = tokio::task::spawn_blocking(move || Ok(settings.reload()));
                self.state = Some(State::Saving(owner, editor, None, task));
            }
            _ => self.clear_pending_review(),
        }
    }

    fn configure(&mut self, owner: Owner, settings: Settings) {
        self.state = Some(State::Dialog(
            owner,
            Dialog::Edit(Box::new(Editor::new(settings))),
        ));
    }

    fn launch(&mut self, owner: Owner, recipe: Recipe) {
        self.started = false;
        self.suspended = false;
        self.approved.insert(recipe.approval.clone());
        let recipe = recipe.into_execution();
        let root = recipe.root().to_owned();
        let review = match self.pending_review.take() {
            Some((target, review)) if target == owner => review,
            _ => Review::default(),
        };
        self.state = Some(State::Running {
            owner,
            root,
            execution: Execution::start(recipe),
            review,
        });
    }

    pub(crate) async fn update(&mut self, focused: bool) -> bool {
        let now = Instant::now();
        let completion_changed = self.update_completion(focused, now);
        match &mut self.state {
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
                            if start == Start::Launch && self.approved.contains(&recipe.approval) {
                                self.launch(owner, recipe);
                            } else {
                                self.state = Some(State::Dialog(
                                    owner,
                                    Dialog::Confirm(Box::new(Confirmation::new(recipe))),
                                ));
                            }
                        } else {
                            self.configure(owner, settings);
                        }
                    }
                    Ok(Err(error)) => self.show_failure(owner, error),
                    Err(error) => {
                        self.show_failure(owner, format!("Preview setup failed: {error}"))
                    }
                }
            }
            Some(State::Dialog(_, Dialog::Edit(editor))) => {
                return editor.poll_copy().await || completion_changed;
            }
            Some(State::Saving(_, _, _, task)) if task.is_finished() => {
                let Some(State::Saving(owner, mut editor, change, task)) = self.state.take() else {
                    unreachable!("finished save must own the task");
                };
                let result = match task.await {
                    Ok(result) => result,
                    Err(error) => Err(format!("Preview save failed: {error}")),
                };
                match (result, change) {
                    (Ok(settings), Some((Change::Command(scope, command), true))) => {
                        if settings
                            .effective()
                            .is_ok_and(|effective| effective == Some((scope, command.clone())))
                        {
                            self.launch(owner, settings.checkout.recipe(scope, command));
                        } else {
                            editor.refresh(settings, false);
                            editor.error("Preview settings changed after the save. Review the draft before launching.".into());
                            self.state = Some(State::Dialog(owner, Dialog::Edit(editor)));
                        }
                    }
                    (Ok(_), Some((Change::Command(..), false))) => self.clear_pending_review(),
                    (Ok(settings), change) => {
                        editor.refresh(settings, change.is_some());
                        self.state = Some(State::Dialog(owner, Dialog::Edit(editor)));
                    }
                    (Err(error), _) => {
                        editor.error(error);
                        self.state = Some(State::Dialog(owner, Dialog::Edit(editor)));
                    }
                }
            }
            Some(State::Running { execution, .. }) if execution.is_finished() => {
                let Some(State::Running {
                    owner, execution, ..
                }) = self.state.take()
                else {
                    unreachable!("finished command must own the task");
                };
                execution.wait().await;
                if let Some(request) = self.switching.take() {
                    self.begin(request.target, request.start, request.review);
                    return true;
                }
                let snapshot = execution.snapshot();
                match snapshot.status {
                    ExecutionStatus::Completed if execution.can_stop() => {
                        self.completion = Some(Completion {
                            expires: focused.then_some(now + COMPLETION_TIME),
                        });
                    }
                    ExecutionStatus::Failed(error) => {
                        let error = if snapshot.output.is_empty() {
                            error
                        } else {
                            format!("{error}\n\n{}", snapshot.output)
                        };
                        self.show_failure(owner, error);
                    }
                    _ => {}
                }
            }
            Some(State::Running {
                root,
                execution,
                review,
                ..
            }) => {
                if execution.can_stop() && !root.is_dir() {
                    execution.stop();
                    review.stop_loading();
                    return true;
                }
                if self.show_checkout_run {
                    let output = execution.snapshot().output;
                    if output != review.output {
                        review.output = output;
                        return true;
                    }
                }
                return completion_changed;
            }
            _ => return completion_changed,
        }
        true
    }

    fn update_completion(&mut self, focused: bool, now: Instant) -> bool {
        let Some(completion) = &mut self.completion else {
            return false;
        };
        if completion.expires.is_some_and(|end| now >= end) {
            self.completion = None;
            true
        } else if focused && completion.expires.is_none() {
            completion.expires = Some(now + COMPLETION_TIME);
            true
        } else {
            false
        }
    }

    fn show_failure(&mut self, owner: Owner, error: String) {
        self.state = Some(State::Dialog(owner, Dialog::Failure(Failure::new(error))));
    }

    pub async fn shutdown(&mut self) {
        if let Some(mut request) = self.switching.take() {
            request.review.stop_loading();
        }
        self.clear_pending_review();
        match self.state.take() {
            Some(State::Resolving(_, _, task)) => task.abort(),
            Some(State::Saving(_, _, _, task)) => {
                let _ = task.await;
            }
            Some(State::Running { mut execution, .. }) => {
                execution.stop();
                execution.wait().await;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_waits_for_focus_and_expires() {
        let mut controller = Controller {
            completion: Some(Completion { expires: None }),
            ..Controller::default()
        };
        let focused_at = Instant::now() + Duration::from_secs(10);
        assert!(!controller.update_completion(false, focused_at));
        assert!(controller.update_completion(true, focused_at));
        assert_eq!(controller.label(), "Preview complete · F5 Preview");
        assert!(controller.update_completion(true, focused_at + COMPLETION_TIME));
        assert!(controller.completion.is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reviewing_tracks_live_owner_across_interruptions_and_dismissal() {
        use crate::domain::{ProviderId, RuntimeStatus, SourceId};
        let temp = tempfile::tempdir().unwrap();
        let checkout = settings::test_checkout(temp.path());
        let key = SessionKey {
            provider: ProviderId("codex".into()),
            source_id: SourceId("local".into()),
            native_id: "example".into(),
        };
        let owner = Owner {
            key: Some(key.clone()),
            folder: temp.path().to_owned(),
        };
        let mut controller = Controller {
            show_checkout_run: true,
            ..Default::default()
        };
        assert!(controller.reviewing().is_none());
        controller.launch(
            owner,
            checkout.recipe(
                settings::Scope::Shared,
                vec!["/bin/sleep".into(), "60".into()],
            ),
        );
        tokio::time::timeout(Duration::from_secs(4), async {
            while controller.reviewing().is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let pid = controller.reviewing().unwrap().1;
        for status in [
            RuntimeStatus::Waiting {
                approval: false,
                input: true,
            },
            RuntimeStatus::Error,
        ] {
            controller.refresh_review(Some(status));
            assert!(!controller.checkout_run_visible());
            assert_eq!(controller.reviewing(), Some((&key, pid)));
            controller.refresh_review(Some(RuntimeStatus::Running));
            assert!(controller.checkout_run_visible());
        }
        controller.review_input(Event::Key(KeyCode::Esc.into()));
        assert!(controller.reviewing().is_none());
        assert!(controller.show_running_checkout());
        assert_eq!(controller.reviewing(), Some((&key, pid)));
        controller.review_input(Event::Key(KeyCode::F(5).into()));
        assert!(controller.reviewing().is_none());
        controller.shutdown().await;
    }

    #[tokio::test]
    async fn removing_the_checkout_stops_its_standalone_preview() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("checkout");
        std::fs::create_dir(&root).unwrap();
        let owner = Owner {
            key: None,
            folder: root.clone(),
        };
        let checkout = settings::test_checkout(&root);
        std::fs::write(
            root.join(".aiproj/launcher"),
            r#"command = ["/bin/sh", "-c", "touch running; exec /bin/sleep 60"]"#,
        )
        .unwrap();
        let settings = Settings::read(checkout, None);
        let (scope, command) = settings.effective().unwrap().unwrap();
        let recipe = settings.checkout.recipe(scope, command);
        let mut controller = Controller::default();
        controller.launch(owner, recipe);
        assert!(controller.checkout_running());
        tokio::time::timeout(Duration::from_secs(4), async {
            while !root.join("running").is_file() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        std::fs::rename(&root, temp.path().join("removed")).unwrap();
        assert!(controller.update(true).await);
        assert_eq!(controller.label(), "Stopping preview…");
        tokio::time::timeout(Duration::from_secs(4), async {
            while controller.checkout_running() {
                controller.update(true).await;
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }
}
