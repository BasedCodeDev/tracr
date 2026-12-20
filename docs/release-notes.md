# Tracr v0.8.1

- Run Tracr on Windows x64 with native hosted terminals. Linux builds are available for x86_64 and ARM64.
- Press **F5** to launch a checkout preview. A pulsing green ▶ marks the session as **Reviewing** across updated Tracr windows. Waiting and Error take priority so you can respond to the agent. Escape hides the review and F5 brings it back.
- Return to recent sessions using the history in each Tracr view.
- Inspect interrupted session moves with `tracr recover list` and preview a recovery before resuming it.

[Install or update Tracr](https://basedcodedev.github.io/tracr/#install). Install Codex separately. The installers verify checksums and install the bundled Tracr skill by default. Set `TRACR_INSTALL_SKILL=0` to skip the skill.

This preview uses terminal host protocol 8. If Tracr reports a protocol mismatch, finish sessions on the older host and close its windows before reopening Tracr. Existing processes do not upgrade in place.
