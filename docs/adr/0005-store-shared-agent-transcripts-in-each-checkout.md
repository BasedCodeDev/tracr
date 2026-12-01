# Store shared agent transcripts in each checkout

## Context

Linked Git worktrees share a repository but have independent working trees
and indexes. Tracr needs to group their sessions, let developers review
which conversations they share, and let teammates discover shared history
in their own checkouts. Codex owns the native sessions and keeps them in
local provider storage.

## Decision

Resolve project identity through Git's common directory and enable capture
with a versioned `.aiproj/project` marker in each checkout. Keep the optional
preview launcher and individual Markdown transcripts alongside that marker.
Tracr catalogs the files from their containing checkout. Users stage,
commit, and push transcript files through their ordinary Git workflow.

Keep a local enrollment for each captured Codex session. Record a turn's
eligibility when its native start falls within an observation window that
Tracr can verify for an initialized checkout. Save eligibility before
publishing output. Use the recorded turn IDs for catch-up after a restart
and keep existing transcript IDs and contents. Starts that overlap a
marker or observation change at the provider's timestamp precision stay
in Codex.

Use the relocation journal to reconcile transcript effects after verifying
the native session directory. A checkout rename carries transcript files
with it. For linked checkouts, the journal also records the Git pointers
that connect the moved checkout to its repository so it can repair that
registration after interruption. A session moving to another initialized
checkout keeps its transcript ID. A session leaving project storage loses
its working-tree transcript after confirmation and verification.

Continue opens a fresh local Codex session with an editable draft
referencing the source transcript. The terminal host verifies that a
requested paste still targets the fresh session. The user reviews the
draft and submits the first turn in Codex. A captured continuation uses
its own transcript and records the source transcript's ID.

## Consequences

A clone or pull carries shared history with the branch. Individual files
give sessions independent paths and allow developers to review changes
before staging them. Native provider data and capture eligibility stay on
the local machine. The checkout marker and trusted start evidence bound
capture, so a gap or a concurrent change under `.aiproj/` can leave a turn
available only in Codex. Interrupted relocations use the existing recovery
flow.
