# Tracr v0.9.0

- Scroll large Git histories and browse long session lists with less rendering work.
- Run multiple Linux windows with fewer repeated Codex polls and filesystem watches. Matching windows share background monitoring and another window takes over when the owner exits.
- Review finished replies across windows. Press Esc or Return to mark a reply read, or F5 to open a checkout preview. Switch between the reply and command output with Tab.
- See pending questions and activity from attached chats in window status.
- Preview and move worktree sessions before closeout with `tracr move-worktree-sessions`. Start with `--dry-run --json` to review the affected conversations.

[Install or update Tracr](https://basedcodedev.github.io/tracr/#install) on Linux x86_64, Linux ARM64 or Windows x64. Install Codex separately. The installers verify checksums and install the bundled Tracr skill by default. Set `TRACR_INSTALL_SKILL=0` to skip the skill.

Existing windows continue running their current version. Reopen them when convenient to pick up the changes.
