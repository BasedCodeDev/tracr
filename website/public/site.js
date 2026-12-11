const platformPicker = document.querySelector(".platform-picker");
const platformSelect = document.querySelector("#install-platform");
const installAction = document.querySelector("#install-action");
const installers = document.querySelectorAll("[data-install-platform]");

const browserPlatform = navigator.userAgentData?.platform || navigator.platform;
if (/^Win/i.test(browserPlatform)) {
  platformSelect.value = "windows";
} else if (/^Linux/i.test(browserPlatform) && !/Android|CrOS/i.test(navigator.userAgent)) {
  platformSelect.value = "linux";
}

function updateInstallPlatform() {
  const selected = platformSelect.value;
  for (const installer of installers) {
    installer.hidden = selected !== "" && installer.dataset.installPlatform !== selected;
  }
  installAction.textContent = selected
    ? `Install on ${platformSelect.selectedOptions[0].textContent}`
    : "Install Tracr";
}

updateInstallPlatform();
platformPicker.hidden = false;
platformSelect.addEventListener("change", updateInstallPlatform);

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
