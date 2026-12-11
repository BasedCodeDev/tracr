if (navigator.clipboard?.writeText) {
  for (const platform of document.querySelectorAll(".install-platform")) {
    const copyButton = platform.querySelector("[data-copy-install]");
    const command = platform.querySelector("[data-install-command]");
    const status = platform.querySelector(".copy-status");

    copyButton.hidden = false;
    copyButton.addEventListener("click", async () => {
      try {
        await navigator.clipboard.writeText(command.textContent);
        status.textContent = "Install command copied.";
      } catch {
        status.textContent = "Select and copy the install command above.";
      }
    });
  }
}
