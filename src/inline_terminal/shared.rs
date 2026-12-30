use super::*;

fn missing() -> io::Error {
    io::Error::other("The terminal has closed")
}

pub(super) fn host_size((rows, cols): (u16, u16)) -> (u16, u16) {
    (rows.clamp(1, 256), cols.clamp(1, 512))
}

impl Session {
    fn from_host(client: host::Shared, terminal: host::Terminal) -> Self {
        Self {
            id: terminal.id,
            key: terminal.key,
            codex_activity: terminal.codex_activity,
            codex_started_at: terminal.codex_started_at,
            codex_waiting: terminal.codex_waiting,
            waiting_sequence: 0,
            title: terminal.title,
            title_thread: terminal.title_thread,
            observed_threads: terminal.observed_threads,
            conversation_revision: 0,
            history_visit: None,
            tracks_title: terminal.tracks_title,
            switched_conversation: terminal.switched_conversation,
            folder: terminal.folder.path(),
            ownership: if terminal.preview {
                Ownership::Preview
            } else {
                Ownership::Owned
            },
            pty: None,
            remote: Some(Remote {
                group_pid: terminal.group_pid,
                client,
                control: terminal.control,
                cursor: None,
                backlogged: terminal.backlogged,
                viewport_top: None,
                suppress_enter_tail: false,
                supports_prepared_draft: terminal.supports_prepared_draft,
                spectating: false,
            }),
            preview_owner: None,
            controller: None,
            parser: vt100::Parser::new(1, 1, 2000),
            queries: vte::Parser::new(),
            graphics: Default::default(),
            modes: Default::default(),
            focused: None,
            selection: None,
            click: None,
            pending_mouse_release: None,
            alternate_scroll: true,
            pid: None,
            size: (0, 0),
            stopping: terminal.closing.then(Instant::now),
            revision: 0,
            reset: 0,
        }
    }

    fn catalog_entry(&self, client: u64) -> host::Terminal {
        host::Terminal {
            group_pid: self.pid,
            id: self.id,
            key: self.key.clone(),
            title: self.title.clone(),
            title_thread: self.title_thread.clone(),
            observed_threads: self.observed_threads.clone(),
            tracks_title: self.tracks_title,
            switched_conversation: self.switched_conversation,
            folder: self.folder.as_path().into(),
            preview: self.preview_owner.is_some(),
            closing: self.stopping.is_some(),
            control: self
                .controller
                .filter(|(owner, _)| *owner == client)
                .map(|(_, token)| token),
            backlogged: self.pty.as_ref().is_some_and(Pty::backlogged),
            supports_prepared_draft: true,
            codex_activity: self.codex_activity,
            codex_started_at: self.codex_started_at,
            codex_waiting: self
                .codex_waiting
                .filter(|_| matches!(self.codex_activity, Some(RuntimeStatus::Waiting { .. }))),
        }
    }

    fn update_catalog(&mut self, mut terminal: host::Terminal) -> bool {
        let remote = self.remote.as_mut().expect("remote terminal");
        if remote.spectating {
            terminal.control = None;
        }
        let changed = remote.control != terminal.control
            || self.stopping.is_some() != terminal.closing
            || self.codex_activity != terminal.codex_activity
            || self.codex_started_at != terminal.codex_started_at
            || self.codex_waiting != terminal.codex_waiting
            || self.title_thread != terminal.title_thread
            || self.tracks_title != terminal.tracks_title
            || self.switched_conversation != terminal.switched_conversation;
        remote.group_pid = terminal.group_pid;
        self.observed_threads = terminal.observed_threads;
        self.title_thread = terminal.title_thread;
        self.tracks_title = terminal.tracks_title;
        self.switched_conversation = terminal.switched_conversation;
        if remote.control != terminal.control {
            remote.viewport_top = (terminal.control.is_none()
                && self.parser.screen().scrollback() > 0)
                .then(|| self.parser.screen().viewport_start());
            self.parser.set_scrollback(0);
            remote.control = terminal.control;
            self.focused = None;
            self.pending_mouse_release = None;
            // This window may have a different size from the outgoing controller.
            self.size = (0, 0);
        }
        remote.backlogged = terminal.backlogged;
        self.stopping = terminal.closing.then(Instant::now);
        self.codex_activity = terminal.codex_activity;
        self.codex_started_at = terminal.codex_started_at;
        self.codex_waiting = terminal.codex_waiting;
        changed
    }

    fn apply_display(&mut self, display: host::Display) {
        let remote = self.remote.as_mut().expect("remote terminal");
        let old_screen = self.parser.screen();
        let old_size = old_screen.size();
        let was_alternate = old_screen.alternate_screen();
        let reset = remote
            .cursor
            .is_some_and(|cursor| cursor.reset != display.cursor.reset);
        if self.modes.focus != display.modes.focus {
            self.focused = None;
        }
        self.parser.apply_view(display.screen);
        if let Some(images) = display.images {
            self.graphics.apply_snapshot(images);
        }
        self.modes = display.modes;
        self.alternate_scroll = display.alternate_scroll;
        let screen = self.parser.screen();
        remote.cursor = Some(host::ViewCursor {
            history: screen.history_cursor(),
            ..display.cursor
        });
        if reset || was_alternate != screen.alternate_screen() {
            remote.viewport_top = None;
        }
        if reset || old_size != screen.size() || was_alternate != screen.alternate_screen() {
            self.selection = None;
        } else if let Some(selection) = &self.selection {
            let mut current = selection.clone();
            current.update(screen, selection.head);
            if !selection.valid(screen) || current.text != selection.text {
                self.selection = None;
            }
        }
    }

    fn set_controller(&mut self, controller: Option<(u64, u64)>) {
        if self.focused == Some(true) {
            let _ = self.focus_child(false);
        }
        self.focused = None;
        self.controller = controller;
    }
}

impl Manager {
    fn command_connection(&self) -> io::Result<&host::Shared> {
        self.remote
            .as_ref()
            .filter(|_| !self.preview)
            .ok_or_else(|| io::Error::other("A shared Tracr session view is unavailable"))
    }

    pub(crate) fn register_view(
        &mut self,
        platform: Option<host::PlatformRegistration>,
    ) -> io::Result<u64> {
        let (view, generation) = self
            .command_connection()?
            .borrow_mut()
            .register_view(platform)?;
        if let Some((_, published_generation)) = self.published_view.as_mut() {
            *published_generation = generation;
        }
        Ok(view)
    }

    #[cfg(test)]
    pub(crate) fn publish_display(&mut self, terminal: Option<u64>) -> io::Result<()> {
        if self.publish_view(terminal, None, None)? {
            Ok(())
        } else {
            Err(io::Error::other("A swap has changed this view"))
        }
    }

    /// Publish only a frame rendered under the current host assignment.
    pub(crate) fn publish_view(
        &mut self,
        terminal: Option<u64>,
        stop: Option<host::StopConfirmation>,
        folder: Option<host::OsPath>,
    ) -> io::Result<bool> {
        let display = host::ViewDisplay {
            review: self.local_review.clone(),
            swap_epoch: self.swap_epoch,
            terminal,
            stop,
            folder,
        };
        if self
            .published_view
            .as_ref()
            .is_some_and(|(previous, _)| previous == &display)
        {
            return Ok(true);
        }
        let reply = self
            .command_connection()?
            .borrow_mut()
            .call(Request::PublishDisplay(Box::new(display.clone())))?;
        match reply {
            Reply::Published(generation) => {
                self.published_view = Some((display, generation));
                Ok(true)
            }
            Reply::Validated(false) => {
                self.wake_display_poll();
                Ok(false)
            }
            _ => Err(io::Error::other("Unexpected terminal display reply")),
        }
    }

    pub(crate) fn begin_stop(&mut self, key: &SessionKey) -> io::Result<bool> {
        if !self.published_view.as_ref().is_some_and(|(display, _)| {
            display
                .stop
                .as_ref()
                .is_some_and(|stop| &stop.session.key == key)
        }) {
            return Ok(true);
        }
        let reply = self
            .command_connection()?
            .borrow_mut()
            .call(Request::BeginStop(self.swap_epoch, key.clone()))?;
        match reply {
            Reply::Validated(valid) => {
                if valid {
                    self.published_view = None;
                } else {
                    self.wake_display_poll();
                }
                Ok(valid)
            }
            _ => Err(io::Error::other(
                "Unexpected terminal stop confirmation reply",
            )),
        }
    }

    pub(crate) fn swap_source(&self, id: Option<u64>) -> Option<host::SwapSource> {
        let (published, generation) = self.published_view.as_ref()?;
        if published.terminal != id || published.swap_epoch != self.swap_epoch {
            return None;
        }
        let session = if let Some(id) = id {
            let terminal = self
                .sessions
                .iter()
                .find(|session| session.id == id && !session.is_closing())?;
            Some((id, terminal.remote.as_ref()?.control?))
        } else {
            None
        };
        Some(host::SwapSource {
            generation: *generation,
            session,
        })
    }

    pub(crate) fn swap(
        &mut self,
        source: host::SwapSource,
        destination: host::Destination,
    ) -> io::Result<()> {
        let reply = self.command_connection()?.borrow_mut().ok(Request::Swap {
            source,
            epoch: self.swap_epoch,
            destination,
        });
        self.wake_display_poll();
        reply
    }

    pub(crate) fn take_swap(&mut self) -> Option<Box<host::SwappedView>> {
        self.incoming_swap.take()
    }

    pub(crate) fn destination(&self, id: u64) -> io::Result<host::DestinationLookup> {
        match self
            .command_connection()?
            .borrow_mut()
            .call(Request::LookupDestination(id))?
        {
            Reply::Destination(destination) => Ok(destination),
            _ => Err(io::Error::other("Unexpected terminal destination reply")),
        }
    }

    pub(crate) fn revalidate_destination(
        &self,
        destination: host::Destination,
    ) -> io::Result<bool> {
        match self
            .command_connection()?
            .borrow_mut()
            .call(Request::RevalidateDestination(destination))?
        {
            Reply::Validated(valid) => Ok(valid),
            _ => Err(io::Error::other(
                "Unexpected terminal destination validation reply",
            )),
        }
    }

    pub(crate) fn send_workspace_handoff(
        &self,
        destination: host::Destination,
        handoff: host::WorkspaceHandoff,
    ) -> io::Result<bool> {
        match self
            .command_connection()?
            .borrow_mut()
            .call(Request::HandoffWorkspace {
                destination,
                handoff: Box::new(handoff),
            })? {
            Reply::Validated(valid) => Ok(valid),
            _ => Err(io::Error::other("Unexpected Workspace menu handoff reply")),
        }
    }

    pub(crate) fn pending_workspace_handoff(&self) -> Option<&host::WorkspaceHandoff> {
        self.incoming_workspace.as_deref()
    }

    pub(crate) fn take_workspace_handoff(&mut self) -> Option<host::WorkspaceHandoff> {
        self.incoming_workspace.take().map(|handoff| *handoff)
    }

    pub(crate) fn is_hosted(&self) -> bool {
        self.remote.is_some()
    }

    /// Open under the current host policy, or return the current destination without attaching.
    /// The fallback views the terminal read-only while another view displays and controls it.
    pub(crate) fn open_existing(
        &mut self,
        target: host::NavigationTarget,
        fallback: bool,
    ) -> io::Result<Option<host::Destination>> {
        let client = self.command_connection()?.clone();
        let reply = client
            .borrow_mut()
            .call(Request::OpenExisting { target, fallback })?;
        match reply {
            Reply::Launched(terminal) => {
                let spectating = fallback && terminal.control.is_none();
                self.adopt_remote(client, *terminal, spectating);
                Ok(None)
            }
            Reply::Destination(host::DestinationLookup::Elsewhere(destination)) => {
                Ok(Some(destination))
            }
            _ => Err(io::Error::other("Unexpected terminal open reply")),
        }
    }

    pub(crate) fn spectate(&mut self, target: host::NavigationTarget) -> io::Result<()> {
        let client = self.command_connection()?.clone();
        let reply = client.borrow_mut().call(Request::Spectate(target))?;
        let Reply::Launched(terminal) = reply else {
            return Err(io::Error::other("Unexpected terminal spectate reply"));
        };
        self.adopt_remote(client, *terminal, true);
        Ok(())
    }

    /// Keep reuse and attachment distinct when the host finds a concurrent launch.
    /// Returns the already hosted terminal ID without opening it, or None after opening a new PTY.
    pub(crate) fn launch_for_navigation(
        &mut self,
        command: &LaunchCommand,
        key: Option<SessionKey>,
        title: String,
        only_if_empty: bool,
    ) -> io::Result<Option<u64>> {
        let client = self.command_connection()?.clone();
        self.request_launch(client, command, key, title, only_if_empty, true)
    }

    pub(crate) fn connected(client: host::Shared, preview: bool) -> Self {
        Self {
            remote: Some(client),
            preview,
            ..Self::default()
        }
    }

    pub(super) fn is_known(&self, id: u64) -> bool {
        self.remote.is_none() || self.known.contains(&id)
    }

    pub(crate) fn has_known_terminals(&self) -> bool {
        self.sessions
            .iter()
            .any(|session| self.is_known(session.id))
    }

    pub(crate) fn reserve(&mut self, target: host::Target) -> io::Result<()> {
        if let Some(client) = &self.remote {
            if let Err(error) = client.borrow_mut().ok(Request::Reserve(target)) {
                self.last_poll = None;
                return Err(error);
            }
        }
        Ok(())
    }

    pub(crate) fn release(&self) {
        if let Some(client) = &self.remote {
            let _ = client.borrow_mut().ok(Request::Release);
        }
    }

    pub(super) fn close_remote(
        &mut self,
        target: host::Target,
        reviewed: &[DiscardTerminal],
    ) -> Option<std::result::Result<Vec<DiscardTerminal>, Vec<DiscardTerminal>>> {
        let client = self.remote.as_ref()?;
        // Keep this window's exit cursor even if the terminal exits immediately after the reply.
        self.last_poll = None;
        let ids = reviewed.iter().map(|terminal| terminal.id).collect();
        Some(
            match client
                .borrow_mut()
                .call(Request::CloseReviewed(target, ids))
            {
                Ok(Reply::Reviewed {
                    changed: false,
                    terminals,
                }) => Ok(terminals),
                Ok(Reply::Reviewed {
                    changed: true,
                    terminals,
                }) => Err(terminals),
                result => {
                    self.input_error = Some(match result {
                        Err(error) => error.to_string(),
                        _ => "Unexpected terminal close reply".into(),
                    });
                    Err(reviewed.to_vec())
                }
            },
        )
    }

    pub(super) fn launch_remote(
        &mut self,
        command: &LaunchCommand,
        key: Option<SessionKey>,
        title: String,
        only_if_empty: bool,
    ) -> io::Result<()> {
        self.last_poll = None;
        let client = self.remote.as_ref().expect("remote manager").clone();
        self.request_launch(client, command, key, title, only_if_empty, false)
            .map(|_| ())
    }

    fn request_launch(
        &mut self,
        client: host::Shared,
        command: &LaunchCommand,
        key: Option<SessionKey>,
        title: String,
        only_if_empty: bool,
        observe_existing: bool,
    ) -> io::Result<Option<u64>> {
        let reply = client.borrow_mut().call(Request::Launch {
            command: Box::new(command.into()),
            key,
            title,
            size: host_size((self.area.height, self.area.width)),
            preview: self.preview,
            only_if_empty,
            observe_existing,
        })?;
        match reply {
            Reply::Launched(terminal) => {
                self.adopt_remote(client, *terminal, false);
                Ok(None)
            }
            Reply::Existing(id) if observe_existing => Ok(Some(id)),
            _ => Err(io::Error::other("Unexpected terminal launch reply")),
        }
    }

    fn adopt_remote(&mut self, client: host::Shared, terminal: host::Terminal, spectating: bool) {
        self.last_poll = None;
        let id = terminal.id;
        if !self.preview && !spectating && terminal.control.is_some() {
            self.record_control(Some(id));
        }
        let folder = terminal.folder.path();
        if let Some(existing) = self.sessions.iter_mut().find(|session| session.id == id) {
            existing
                .remote
                .as_mut()
                .expect("remote terminal")
                .spectating = spectating;
            existing.update_catalog(terminal);
        } else {
            let mut session = Session::from_host(client, terminal);
            session.remote.as_mut().expect("remote terminal").spectating = spectating;
            self.sessions.push(session);
        }
        self.known.insert(id);
        self.active = Some(id);
        if !self.preview {
            self.folder_views.insert(folder, id);
        }
    }

    pub(super) fn stop_remote_preview(&mut self) {
        if !self.preview {
            return;
        }
        for s in &mut self.sessions {
            if s.stopping.is_none() {
                let remote = s.remote.as_ref().expect("remote preview");
                if let Err(error) = remote.client.borrow_mut().ok(Request::Stop(s.id)) {
                    self.input_error = Some(error.to_string());
                }
                s.stopping = Some(Instant::now());
            }
        }
        self.last_poll = None;
    }

    pub(super) fn poll_remote(&mut self) -> (bool, Vec<ExitNotice>) {
        let client = self.remote.as_ref().expect("remote manager");
        if !client.borrow().online() {
            return (self.clear_remote(), Vec::new());
        }
        let mut changed = self.sessions.iter_mut().any(|s| {
            tick_selection(
                s,
                self.visible && self.active == Some(s.id),
                self.area.height,
            )
        });
        let displaying = self.active.is_some();
        let notifiable = client.borrow().notification_fd().is_some() && !self.input_backlogged();
        // Output and handoff notifications clear last_poll immediately. Reduce
        // only the periodic catalog transfer for unfocused notification clients.
        let period = Duration::from_millis(if displaying && !notifiable {
            30
        } else if self.background && notifiable {
            750
        } else {
            180
        });
        if (self.preview && self.sessions.is_empty())
            || (self.last_polled_active == self.active
                && self.last_poll.is_some_and(|last| last.elapsed() < period))
        {
            return (changed, Vec::new());
        }
        self.last_poll = Some(Instant::now());
        self.last_polled_active = self.active;
        let previous = self.sessions.iter().find(|s| Some(s.id) == self.active);
        let cursor = previous.and_then(|s| s.remote.as_ref()?.cursor);
        let request = Request::Poll {
            preview: self.preview,
            active: self.active,
            cursor,
            rows: previous
                .filter(|_| cursor.is_some())
                .map(|s| s.parser.screen().row_revisions().collect())
                .unwrap_or_default(),
            exits: self.exit_cursor,
            swap_epoch: self.swap_epoch,
            graphics: !self.preview && kitty::supported(),
        };
        let client = client.clone();
        let reply = client.borrow_mut().call(request);
        let (terminals, display, exits, exit_cursor, swap, workspace) = match reply {
            Ok(Reply::Poll {
                reviews,
                terminals,
                focus_elsewhere,
                display,
                exits,
                exit_cursor,
                swap,
                workspace,
            }) => {
                let keys = reviews.into_iter().map(|review| review.key).collect();
                if self.remote_reviews != keys {
                    self.remote_reviews = keys;
                    changed = true;
                }
                changed |= self.refresh_focus_elsewhere(focus_elsewhere, &terminals);
                (terminals, display, exits, exit_cursor, swap, workspace)
            }
            Err(error) => {
                self.input_error = Some(error.to_string());
                self.clear_remote();
                return (true, Vec::new());
            }
            _ => {
                self.input_error = Some("Unexpected terminal host poll reply".into());
                return (true, Vec::new());
            }
        };
        if let Some(swap) = swap {
            self.swap_epoch = swap.epoch;
            self.folder_views.retain(|_, id| Some(*id) != swap.outgoing);
            self.active = None;
            if let Some(terminal) = swap.incoming.clone() {
                self.adopt_remote(client.clone(), terminal, false);
            } else {
                self.record_control(None);
            }
            self.incoming_swap = Some(swap);
            changed = true;
        }
        if let Some(workspace) = workspace {
            self.incoming_workspace = Some(workspace);
            changed = true;
        }
        let active = self.active;
        let mut previous: std::collections::BTreeMap<_, _> =
            self.sessions.drain(..).map(|s| (s.id, s)).collect();
        for terminal in terminals {
            let session = if let Some(mut session) = previous.remove(&terminal.id) {
                changed |= session.update_catalog(terminal);
                session
            } else {
                changed = true;
                Session::from_host(client.clone(), terminal)
            };
            self.sessions.push(session);
        }
        // Control can also be taken by another window without a local action.
        if self.last_controlled == active
            && self
                .sessions
                .iter()
                .any(|s| Some(s.id) == active && !s.writable())
        {
            self.record_control(None);
        }
        changed |= !previous.is_empty();
        self.folder_views
            .retain(|_, id| self.sessions.iter().any(|session| session.id == *id));
        self.known
            .retain(|id| self.sessions.iter().any(|session| session.id == *id));
        if let Some(session) = self
            .sessions
            .iter_mut()
            .find(|session| Some(session.id) == active)
        {
            if let Some(display) = display {
                session.apply_display(*display);
                changed = true;
            }
        } else {
            self.active = None;
        }
        // Do not surface exits that happened before this window joined the host,
        // or output from unrelated terminals that this window never displayed.
        let exits: Vec<_> = exits
            .into_iter()
            .filter(|exit| previous.contains_key(&exit.id))
            .map(|mut exit| {
                exit.was_active = Some(exit.id) == active;
                exit
            })
            .collect();
        self.exit_cursor = exit_cursor;
        (changed || !exits.is_empty(), exits)
    }

    fn refresh_focus_elsewhere(
        &mut self,
        reported: Option<std::collections::BTreeSet<u64>>,
        terminals: &[host::Terminal],
    ) -> bool {
        let next = if let Some(reported) = reported {
            reported
        } else {
            // Earlier v7 hosts only expose destinations through individual lookups.
            if self.preview
                || self
                    .last_destination_lookup
                    .is_some_and(|last| last.elapsed() < Duration::from_millis(500))
            {
                return false;
            }
            let destinations = terminals.iter()
                .filter(|terminal| !terminal.preview && !terminal.closing && terminal.control.is_none())
                .filter(|terminal| matches!(self.destination(terminal.id),
                    Ok(host::DestinationLookup::Elsewhere(destination)) if destination.platform.is_some()))
                .map(|terminal| terminal.id)
                .collect();
            self.last_destination_lookup = Some(Instant::now());
            destinations
        };
        let changed = self.focus_elsewhere != next;
        self.focus_elsewhere = next;
        changed
    }

    fn clear_remote(&mut self) -> bool {
        self.last_destination_lookup = None;
        let changed = !self.sessions.is_empty();
        self.last_controlled = None;
        self.focus_elsewhere.clear();
        self.remote_reviews.clear();
        self.sessions.clear();
        self.active = None;
        self.folder_views.clear();
        self.known.clear();
        changed
    }

    pub(crate) fn host_can_launch(&self, client: u64, preview: bool) -> bool {
        self.sessions.len() < 128
            && (!preview
                || !self
                    .sessions
                    .iter()
                    .any(|s| s.preview_owner == Some(client) && s.stopping.is_none()))
    }

    pub(crate) fn host_existing_launch(
        &self,
        key: Option<&SessionKey>,
        folder: &std::path::Path,
        preview: bool,
        only_if_empty: bool,
    ) -> io::Result<Option<u64>> {
        let mut matches = self.sessions.iter().filter(|session| {
            (key.is_some_and(|key| {
                session
                    .title_thread
                    .as_ref()
                    .and_then(titles::Thread::exact_key)
                    .or_else(|| session.resume_key())
                    == Some(key)
            })) || (only_if_empty && session.folder == folder)
        });
        let Some(session) = matches.next() else {
            if key.is_some_and(|key| {
                self.sessions
                    .iter()
                    .any(|session| session.matches_conversation(key))
            }) {
                return Err(io::Error::other(
                    "Tracr is identifying this open session. Try opening it again shortly.",
                ));
            }
            return Ok(None);
        };
        if matches.next().is_some() {
            return Err(io::Error::other(
                "Multiple sessions are open. Choose one from Sessions.",
            ));
        }
        if session.is_closing() {
            return Err(io::Error::other(
                "The session is stopping. Wait for it to stop.",
            ));
        }
        if preview || session.preview_owner.is_some() {
            return Err(io::Error::other("The session is already open."));
        }
        Ok(Some(session.id))
    }

    fn host_session(&self, id: u64) -> Option<&Session> {
        self.sessions
            .iter()
            .find(|s| s.id == id && s.preview_owner.is_none() && !s.is_closing())
    }

    pub(crate) fn host_check_conversation(&self, id: u64, key: &SessionKey) -> io::Result<()> {
        let terminal = self.host_session(id).ok_or_else(missing)?;
        if self.conversation_key(terminal) != Some(key) {
            return Err(io::Error::other(
                "This terminal now displays a different session",
            ));
        }
        Ok(())
    }

    pub(crate) fn host_check_navigation_target(
        &self,
        target: &host::NavigationTarget,
    ) -> io::Result<()> {
        let terminal = self.host_session(target.id).ok_or_else(missing)?;
        let same_revision = target
            .conversation_revision
            .is_none_or(|revision| terminal.conversation_revision == revision);
        let same_key = target.key.as_ref().is_none_or(|key| {
            if let Some(exact) = self.conversation_key(terminal) {
                return exact == key;
            }
            // The view resolves shortened legacy titles to full keys. Corroborate
            // the selection against the live title and its configured source.
            crate::providers::codex::is_thread_id(&key.native_id)
                && terminal.matches_conversation(key)
        });
        if !same_revision || !same_key {
            return Err(io::Error::other(
                "This terminal now displays a different session",
            ));
        }
        Ok(())
    }

    pub(crate) fn host_conversation_revision(&self, id: u64) -> Option<u64> {
        Some(self.host_session(id)?.conversation_revision)
    }

    pub(crate) fn host_exact_key(&self, id: u64) -> Option<&SessionKey> {
        self.conversation_key(self.host_session(id)?)
    }

    pub(crate) fn host_has_session(&self, id: u64) -> bool {
        self.host_session(id).is_some()
    }

    pub(crate) fn host_session_controller(
        &self,
        id: u64,
    ) -> Option<(u64, u64, Option<&SessionKey>)> {
        let session = self.host_session(id)?;
        let (client, control) = session.controller?;
        Some((client, control, self.conversation_key(session)))
    }

    pub(crate) fn host_session_entry(&self, client: u64, id: u64) -> io::Result<host::Terminal> {
        self.host_session(id)
            .map(|session| session.catalog_entry(client))
            .ok_or_else(missing)
    }

    pub(crate) fn host_launch(
        &mut self,
        client: u64,
        command: &LaunchCommand,
        key: Option<SessionKey>,
        title: String,
        size: (u16, u16),
        preview: bool,
    ) -> io::Result<host::Terminal> {
        let (rows, cols) = host_size(size);
        self.area = Rect::new(0, 0, cols, rows);
        self.launch_local(command, key, title, true)
            .map_err(io::Error::other)?;
        self.active = None;
        self.folder_views.clear();
        let session = self.sessions.last_mut().expect("launched terminal");
        if preview {
            session.ownership = Ownership::Preview;
            session.preview_owner = Some(client);
        }
        session.controller = Some((client, 1));
        Ok(session.catalog_entry(client))
    }

    pub(crate) fn host_catalog(&self, client: u64, preview: bool) -> Vec<host::Terminal> {
        self.sessions
            .iter()
            .filter(|s| {
                if preview {
                    s.preview_owner == Some(client)
                } else {
                    s.preview_owner.is_none()
                }
            })
            .map(|s| s.catalog_entry(client))
            .collect()
    }

    pub(crate) fn host_revision(&self, client: u64, preview: bool, id: u64) -> Option<(u64, u64)> {
        self.sessions
            .iter()
            .find(|s| s.id == id && s.preview_owner == preview.then_some(client))
            .map(|s| (s.revision, s.reset))
    }

    pub(crate) fn host_display(
        &self,
        client: u64,
        preview: bool,
        id: u64,
        known: Option<host::ViewCursor>,
        rows: &[u64],
        graphics: bool,
    ) -> Option<host::Display> {
        let s = self
            .sessions
            .iter()
            .find(|s| s.id == id && s.preview_owner == preview.then_some(client))?;
        let screen = s.parser.screen();
        let known = known.filter(|cursor| cursor.id == id && cursor.reset == s.reset);
        if known.is_some_and(|cursor| cursor.revision == s.revision) {
            return None;
        }
        let graphics_revision = graphics.then_some(s.graphics.revision);
        Some(host::Display {
            cursor: host::ViewCursor {
                id,
                revision: s.revision,
                reset: s.reset,
                history: screen.history_cursor(),
                graphics_revision,
            },
            screen: screen.view_delta(
                known.map(|cursor| cursor.history),
                if known.is_some() { rows } else { &[] },
            ),
            modes: s.modes.clone(),
            alternate_scroll: s.alternate_scroll,
            images: graphics_revision
                .filter(|revision| {
                    known.and_then(|cursor| cursor.graphics_revision) != Some(*revision)
                })
                .map(|_| s.graphics.snapshot()),
        })
    }

    pub(crate) fn host_attach(&mut self, client: u64, id: u64) -> io::Result<u64> {
        let session = self
            .sessions
            .iter_mut()
            .find(|s| s.id == id && s.preview_owner.is_none() && s.stopping.is_none())
            .ok_or_else(missing)?;
        let token = session
            .controller
            .map_or(session.revision, |(_, token)| token)
            .max(session.revision)
            + 1;
        session.set_controller(Some((client, token)));
        // Keep tokens increasing even across disconnects.
        session.revision = token;
        Ok(token)
    }

    pub(crate) fn host_promote(&mut self, client: u64, id: u64) -> io::Result<()> {
        let session = self
            .sessions
            .iter_mut()
            .find(|s| s.id == id && s.preview_owner == Some(client) && s.stopping.is_none())
            .ok_or_else(missing)?;
        session.preview_owner = None;
        session.ownership = Ownership::Owned;
        Ok(())
    }

    pub(crate) fn host_disconnect(&mut self, client: u64) {
        for s in &mut self.sessions {
            if s.preview_owner == Some(client) {
                s.stop();
            }
            if s.controller.is_some_and(|(owner, _)| owner == client) {
                s.set_controller(None);
            }
        }
    }

    pub(crate) fn host_stop(&mut self, client: u64, id: u64) -> io::Result<()> {
        let session = self
            .sessions
            .iter_mut()
            .find(|s| s.id == id && s.preview_owner.is_none_or(|owner| owner == client))
            .ok_or_else(missing)?;
        session.stop();
        Ok(())
    }

    fn controlled(&mut self, client: u64, id: u64, token: u64) -> Option<&mut Session> {
        self.sessions
            .iter_mut()
            .find(|s| s.id == id && s.controller == Some((client, token)) && s.stopping.is_none())
    }

    pub(crate) fn host_input(
        &mut self,
        client: u64,
        id: u64,
        token: u64,
        bytes: Vec<u8>,
    ) -> io::Result<()> {
        if let Some(s) = self.controlled(client, id, token) {
            if s.pty.as_ref().is_some_and(|pty| {
                pty.queued_bytes.load(std::sync::atomic::Ordering::Relaxed) > 16 * 1024 * 1024
            }) {
                return Err(io::Error::other("Terminal input queue is full"));
            }
            s.write(bytes)?;
        }
        Ok(())
    }

    pub(crate) fn host_paste_draft(
        &mut self,
        client: u64,
        id: u64,
        token: u64,
        text: &str,
    ) -> io::Result<bool> {
        match self.controlled(client, id, token) {
            Some(session) => session.paste_prepared_draft(text),
            None => Ok(false),
        }
    }

    pub(crate) fn host_focus(
        &mut self,
        client: u64,
        id: u64,
        token: u64,
        focus: bool,
    ) -> io::Result<()> {
        if let Some(s) = self.controlled(client, id, token) {
            s.focus_child(focus)?;
        }
        Ok(())
    }

    pub(crate) fn host_resize(
        &mut self,
        client: u64,
        id: u64,
        token: u64,
        size: (u16, u16),
    ) -> io::Result<()> {
        if let Some(s) = self.controlled(client, id, token) {
            let size = host_size(size);
            if s.size != size {
                s.resize(size)?;
            }
        }
        Ok(())
    }

    pub(crate) fn host_matching(&self, target: &host::Target) -> Vec<DiscardTerminal> {
        self.discard_terminals(|s| {
            s.preview_owner.is_none()
                && match target {
                    host::Target::Session(key) => s.matches_conversation(key),
                    host::Target::Worktree(_) => target.matches(s.key.as_ref(), &s.folder),
                }
        })
    }

    pub(crate) fn host_stop_matching_previews(&mut self, target: &host::Target) -> bool {
        let mut found = false;
        for s in &mut self.sessions {
            if s.preview_owner.is_some() && target.matches(s.key.as_ref(), &s.folder) {
                s.stop();
                found = true;
            }
        }
        found
    }

    pub(crate) fn stop_host_pid(&self) -> Option<u32> {
        self.remote.as_ref()?.borrow().peer_pid()
    }

    pub(crate) fn close_legacy_writer(
        &self,
        key: &SessionKey,
        home: &std::path::Path,
        proof: &host::ReviewedProcess,
    ) -> std::result::Result<Vec<DiscardTerminal>, String> {
        let host = self.stop_host_pid().ok_or("Terminal host disconnected.")?;
        crate::providers::codex_standalone::stop_legacy_writer(
            home,
            &key.native_id,
            host,
            &proof.writers,
        )?;
        Ok(vec![proof.terminal.clone()])
    }

    pub(crate) fn close_verified(
        &mut self,
        key: &SessionKey,
        home: &std::path::Path,
        groups: &[host::ReviewedProcess],
    ) -> std::result::Result<Vec<DiscardTerminal>, String> {
        let (changed, terminals) = if let Some(client) = &self.remote {
            self.last_poll = None;
            match client.borrow_mut().call(Request::CloseVerified(
                key.clone(),
                home.into(),
                groups.to_vec(),
            )) {
                Ok(Reply::Reviewed { changed, terminals }) => (changed, terminals),
                _ => return Err("The host could not verify this managed terminal.".into()),
            }
        } else {
            self.host_close_verified(key, home, groups)
        };
        if changed {
            Err("The managed terminal process or its conversation writers changed.".into())
        } else {
            Ok(terminals)
        }
    }

    pub(crate) fn host_close_verified(
        &mut self,
        key: &SessionKey,
        home: &std::path::Path,
        groups: &[host::ReviewedProcess],
    ) -> (bool, Vec<DiscardTerminal>) {
        let target = host::Target::Session(key.clone());
        let current = self.host_matching(&target);
        let writer = match crate::providers::codex_standalone::exact_writer(home, &key.native_id) {
            Ok(writer) => writer,
            Err(_) => return (true, current),
        };
        if writer.is_some_and(|writer| {
            // Shared-daemon clients have no local conversation writers. The
            // checks below still pin their managed process groups and history;
            // closing those clients never signals the external daemon.
            !(groups
                .iter()
                .all(|proof| proof.writers.conversations.is_empty())
                && crate::providers::codex::daemon_pid(home) == Some(writer.pid))
                && !groups.iter().any(|proof| {
                    proof
                        .writers
                        .conversations
                        .get(&key.native_id)
                        .is_some_and(|(_, owner, _)| owner == &writer)
                })
        }) || current.len() != groups.len()
            || current.iter().any(|handle| {
                let Some(proof) = groups.iter().find(|proof| &proof.terminal == handle) else {
                    return true;
                };
                self.sessions
                    .iter()
                    .find(|s| s.id == handle.id)
                    .is_none_or(|s| s.observed_threads != proof.observed_threads || s.is_closing())
                    || handle.group_pid != Some(proof.writers.leader.pid)
                    || crate::providers::codex_standalone::group_writers(
                        home,
                        proof.writers.leader.pid,
                    )
                    .as_ref()
                        != Ok(&proof.writers)
            })
        {
            return (true, current);
        }
        self.host_close_reviewed(
            &target,
            &groups
                .iter()
                .map(|proof| proof.terminal.id)
                .collect::<Vec<_>>(),
        )
    }

    pub(crate) fn host_close_reviewed(
        &mut self,
        target: &host::Target,
        reviewed: &[u64],
    ) -> (bool, Vec<DiscardTerminal>) {
        let current = self.host_matching(target);
        if (matches!(target, host::Target::Session(_)) && current.len() != reviewed.len())
            || current
                .iter()
                .any(|terminal| !reviewed.contains(&terminal.id))
        {
            return (true, current);
        }
        for s in &mut self.sessions {
            if current.iter().any(|terminal| terminal.id == s.id) {
                s.stop();
            }
        }
        (false, current)
    }
}

#[cfg(test)]
mod tests {
    fn update(host: &vt100::Parser, viewer: &mut vt100::Parser, incremental: bool) -> usize {
        let known = incremental.then(|| viewer.screen().history_cursor());
        let rows = if incremental {
            viewer.screen().row_revisions().collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let bytes = serde_json::to_vec(&host.screen().view_delta(known, &rows)).unwrap();
        viewer.apply_view(serde_json::from_slice(&bytes).unwrap());
        bytes.len()
    }

    #[test]
    fn display_deltas_keep_independent_viewers_current_across_edits_and_resize() {
        let mut host = vt100::Parser::new(4, 20, 10);
        let mut writer = vt100::Parser::new(1, 1, 10);
        let mut reader = vt100::Parser::new(1, 1, 10);
        host.process("first row\r\nsecond row\r\n界e\u{301}\r\nlast row".as_bytes());
        let full_size = update(&host, &mut writer, false);
        update(&host, &mut reader, false);

        host.process(b"\x1b[2;4H");
        let cursor_size = update(&host, &mut writer, true);
        assert_eq!(writer.screen().cursor_position(), (1, 3));
        assert_eq!(writer.screen().contents(), host.screen().contents());
        assert!(cursor_size < full_size / 2);

        host.process(b"\x1b[1;3r\x1b[3;1H\n\x1b[2;1H\x1b[44m\x1b[K");
        update(&host, &mut writer, true);
        update(&host, &mut reader, true);
        for viewer in [&writer, &reader] {
            assert_eq!(viewer.screen().contents(), host.screen().contents());
            for row in 0..4 {
                for col in 0..20 {
                    assert_eq!(viewer.screen().cell(row, col), host.screen().cell(row, col));
                }
            }
        }

        host.set_size(5, 14);
        host.process(b"\x1b[5;1Hnew size");
        update(&host, &mut writer, true);
        assert_eq!(writer.screen().size(), (5, 14));
        assert_eq!(writer.screen().contents(), host.screen().contents());
    }

    #[test]
    fn remote_views_preserve_styled_history_and_independent_scrollback() {
        let mut host = vt100::Parser::new(3, 12, 10);
        let mut viewer = vt100::Parser::new(1, 1, 10);
        host.process("\x1b[31m界\x1b[0m\r\ntwo\r\nthree\r\nfour".as_bytes());
        update(&host, &mut viewer, false);
        viewer.set_scrollback(1);
        let cell = viewer.screen().cell(0, 0).unwrap();
        assert_eq!(cell.contents(), "界");
        assert_eq!(cell.fgcolor(), vt100::Color::Idx(1));
        assert!(viewer.screen().cell(0, 1).unwrap().is_wide_continuation());

        host.process(b"\r\nfive\x1b[?1049hAlternate");
        update(&host, &mut viewer, true);
        assert_eq!(viewer.screen().contents(), "Alternate");
        host.process(b"\x1b[?1049l");
        update(&host, &mut viewer, true);
        assert_eq!(viewer.screen().scrollback(), 2);
        assert_eq!(viewer.screen().viewport_start(), 0);
        assert_eq!(viewer.screen().cell(0, 0).unwrap().contents(), "界");
        assert_eq!(host.screen().scrollback(), 0);

        host.process(b"\x1bcFresh");
        update(&host, &mut viewer, false);
        assert_eq!(viewer.screen().scrollback(), 0);
        assert_eq!(viewer.screen().contents(), "Fresh");
    }
}
