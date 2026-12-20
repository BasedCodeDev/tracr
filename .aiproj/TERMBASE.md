# TERMBASE

## Agentic development environment (ADE)

Tracr’s terminal workspace for working with coding agents. It provides project, Git checkout, session, preview, and review context around the coding-agent harness.

## Coding-agent harness

The tool that runs a coding agent’s conversation and actions. Codex is the first harness Tracr supports.

## Session

A session is a coding-agent conversation that Tracr identifies by its provider, source, and provider-native ID. It remains the same session when closed and resumed, opened in another window, or moved to another worktree.

## Session history

The current session in this Tracr view, followed by the other still-open sessions it controlled during this run, listed once each with the most recent first. Switching focus to another view or spectating a session leaves this history unchanged.

## Stopped

A session is stopped when its runtime has ended, its turns and commands have ended, and its terminal attachments and conversation writer have been released. Its saved history remains available to resume.

## Agent project

An initialized project identified by a valid `.aiproj/project` marker. Git identifies the workspace independently of setup, and outside Git the nearest marked directory supplies the project root.

## Workspace

The scope for Sessions and, when available, Git. A Git workspace is one local repository, with linked worktrees presented as branch checkouts. A non-Git workspace is rooted at the nearest marked ancestor or at the selected directory when no project is found.

## Project in the Projects filter

A known local Git repository counts as one project regardless of sessions or a remote. Outside Git, session working directories provide candidates for opening a workspace.

## Activity mode

The Tracr mode for finding and switching among open sessions across projects. Earlier versions call it the Activity panel or the “Open sessions” picker.

## Projects mode

The Tracr mode for choosing a workspace to open. Earlier names for this chooser include Open Workspace and Folders.

## Sessions mode

The Tracr mode for viewing sessions in the selected workspace. Search filters the session list within that workspace. Earlier versions call this view Search.

## Git mode

The Tracr mode for viewing Git information for the selected workspace.

## Controlling view

The Tracr view that holds input control for a session and displays it, including when a workspace mode or Activity covers the terminal. Activating that session from another view attempts to focus its controlling view.

## Finished

The attention status of a session whose observed run ended while its terminal was hidden or unfocused. Viewing the terminal acknowledges completion across Tracr windows. The underlying session is idle.

## Reviewing

The display status of the session that launched a running checkout preview while its review is open. Waiting and Error temporarily take priority. Escape dismisses Reviewing while the preview continues running.
