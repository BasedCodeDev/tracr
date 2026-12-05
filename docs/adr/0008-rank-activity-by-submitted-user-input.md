# Rank Activity panel conversations by submitted user input

## Context

A session can keep producing output long after the user sends a message. General thread update times would move those sessions ahead of conversations the user attended more recently.

## Decision

Read submission times in the background from each configured Codex home's CLI history and client-identified user messages in its thread-history database. Keep the newest confirmed time per session. Use Git repository identity or the exact non-Git working folder to group conversations under their top-level parent.

## Consequences

The newest input in a displayed subtree determines its position while each row shows its own direct input age. Sessions without recognizable submission evidence display an unknown age. Changes to Codex history formats can require updates to the reader.
