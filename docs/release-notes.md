# Tracr v0.9.3

- Move a session to another worktree without reopening its terminal. The window title, worktree label and Git monitoring follow the new checkout.
- Press F5 to review the destination launcher or Shift+F5 to edit it. If another checkout's preview is running, choose **Stop and continue** to switch or **Cancel** to keep it running.
- Keep the last known session location during temporary interruptions to live status updates.

[Install or update Tracr](https://basedcodedev.github.io/tracr/#install) on Linux x86_64, Linux ARM64 or Windows x64. Install Codex separately. The installers verify checksums and install the bundled Tracr skill by default. Set `TRACR_INSTALL_SKILL=0` to skip the skill.

Existing windows continue running their current version. Reopen them when convenient to pick up the changes.
