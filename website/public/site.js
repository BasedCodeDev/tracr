const platformPicker = document.querySelector(".platform-picker");
const platformButtons = platformPicker.querySelectorAll("[data-select-platform]");
const installActionLabel = document.querySelector("#install-action-label");
const installActionIcon = document.querySelector("#install-action-icon");
const installers = document.querySelectorAll("[data-install-platform]");

function selectPlatform(selected) {
  for (const button of platformButtons) {
    button.setAttribute("aria-pressed", button.dataset.selectPlatform === selected);
  }
  for (const installer of installers) {
    installer.hidden = installer.dataset.installPlatform !== selected;
  }
  const activeButton = platformPicker.querySelector('[aria-pressed="true"]');
  installActionLabel.textContent = `Install on ${activeButton.querySelector("span").textContent}`;
  installActionIcon.querySelector("use").setAttribute("href", `#platform-icon-${selected}`);
  installActionIcon.removeAttribute("hidden");
}

const browserPlatform = navigator.userAgentData?.platform || navigator.platform;
if (/^Win/i.test(browserPlatform)) {
  selectPlatform("windows");
} else if (/^Linux/i.test(browserPlatform) && !/Android|CrOS/i.test(navigator.userAgent)) {
  selectPlatform("linux");
}

for (const button of platformButtons) {
  button.addEventListener("click", () => selectPlatform(button.dataset.selectPlatform));
}
platformPicker.hidden = false;

if (navigator.clipboard?.writeText) {
  for (const platform of installers) {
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
