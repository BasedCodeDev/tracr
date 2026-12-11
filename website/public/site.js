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

const reducedMotion = matchMedia("(prefers-reduced-motion: reduce)");

for (const video of document.querySelectorAll("[data-capture-video]")) {
  const figure = video.closest("figure");
  const button = figure.querySelector("[data-capture-playback]");
  const clip = video.dataset.captureVideo;
  const name = clip[0].toUpperCase() + clip.slice(1);
  let visible = false;
  let preference = "auto";
  let loading = false;
  let unavailable = false;

  function updateButton() {
    const action = video.paused ? "Play" : "Pause";
    button.textContent = action;
    button.setAttribute("aria-label", `${action} ${name} video`);
  }

  function showFallback() {
    unavailable = true;
    video.hidden = true;
    button.hidden = true;
  }

  function updatePlayback() {
    const wantsPlayback = preference === "play" || (preference === "auto" && !reducedMotion.matches);
    if (unavailable || !visible || document.hidden || !wantsPlayback) {
      video.pause();
      return;
    }
    if (!loading) {
      loading = true;
      video.poster = figure.querySelector(".capture-media img").src;
      for (const [extension, type] of [["webm", "video/webm"], ["mp4", "video/mp4"]]) {
        const source = document.createElement("source");
        source.src = `assets/${clip}.${extension}`;
        source.type = type;
        if (extension === "mp4") {
          source.addEventListener("error", showFallback);
        }
        video.append(source);
      }
    }
    if (video.paused) {
      video.hidden = false;
      video.play().catch(() => {
        if (video.paused) video.hidden = true;
        updateButton();
      });
    }
  }

  button.addEventListener("click", () => {
    preference = video.paused ? "play" : "pause";
    updatePlayback();
  });
  video.addEventListener("play", updateButton);
  video.addEventListener("pause", updateButton);
  video.addEventListener("error", showFallback);
  reducedMotion.addEventListener("change", () => {
    preference = reducedMotion.matches && preference === "play" ? "pause" : preference;
    if (reducedMotion.matches) video.hidden = true;
    updatePlayback();
  });
  document.addEventListener("visibilitychange", updatePlayback);
  const observer = new IntersectionObserver(([entry]) => {
    visible = entry.isIntersecting && entry.intersectionRatio >= 0.25;
    updatePlayback();
  }, { threshold: 0.25 });
  observer.observe(figure);
  button.hidden = false;
}
