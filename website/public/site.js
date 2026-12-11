const copyButton = document.querySelector("#copy-install");
const command = document.querySelector("#install-command");
const status = document.querySelector("#copy-status");

if (navigator.clipboard?.writeText) {
  copyButton.hidden = false;
  copyButton.addEventListener("click", async () => {
    try {
      await navigator.clipboard.writeText(command.textContent);
      status.textContent = "Install command copied.";
    } catch {
      status.textContent = "Select and copy the install command from the shell block.";
    }
  });
}
