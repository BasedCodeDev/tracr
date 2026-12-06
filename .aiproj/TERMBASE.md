# TERMBASE

## Agentic development environment (ADE)

The environment Tracr is being developed to provide for working with AI agents on development tasks. Use ADE rather than IDE when describing this environment.

## Project in the Folders filter

A local Git repository known to Tracr counts as one project, including its linked worktrees. It qualifies regardless of whether it has sessions or a GitHub remote.

## Non-Git workspace in the Folders filter

Outside Git, a workspace is the exact working directory recorded by an AI session. Its parent and child directories need their own session evidence to qualify.

## Activity panel

The Activity panel is the Tracr panel for finding and switching among open sessions across projects. Earlier versions call it the “Open sessions” picker.

## Controlling view

The Tracr view that holds input control for a session and displays it, including when its Workspace or Activity panel covers the terminal. Activating that session from another view attempts to focus its controlling view.

## Finished

The attention status of a session whose observed run ended while its terminal was hidden or unfocused. Viewing the terminal acknowledges completion across Tracr windows. The underlying session is idle.
