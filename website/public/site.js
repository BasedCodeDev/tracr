const preview = document.querySelector("[data-preview]");
const tabList = preview.querySelector(".terminal-tabs");
const tabs = [...tabList.querySelectorAll("button")];
const panels = tabs.map((tab) => document.getElementById(tab.getAttribute("aria-controls")));

function selectView(index) {
  tabs.forEach((tab, position) => {
    const selected = position === index;
    tab.setAttribute("aria-selected", String(selected));
    tab.tabIndex = selected ? 0 : -1;
    panels[position].hidden = !selected;
  });
}

tabList.setAttribute("role", "tablist");
tabs.forEach((tab, index) => {
  tab.setAttribute("role", "tab");
  panels[index].setAttribute("role", "tabpanel");
  panels[index].setAttribute("aria-labelledby", tab.id);
  panels[index].tabIndex = 0;

  tab.addEventListener("click", () => selectView(index));
  tab.addEventListener("keydown", (event) => {
    const nextIndex = {
      ArrowLeft: (index + tabs.length - 1) % tabs.length,
      ArrowRight: (index + 1) % tabs.length,
      Home: 0,
      End: tabs.length - 1,
    }[event.key];

    if (nextIndex === undefined) return;

    event.preventDefault();
    selectView(nextIndex);
    tabs[nextIndex].focus();
  });
});
selectView(0);
tabList.hidden = false;

const copyButton = document.querySelector("[data-copy]");
const command = document.getElementById("install-command");
const status = document.querySelector(".copy-status");

if (navigator.clipboard?.writeText) {
  copyButton.hidden = false;
  copyButton.addEventListener("click", async () => {
    try {
      await navigator.clipboard.writeText(command.textContent);
      status.textContent = "Install command copied.";
    } catch {
      status.textContent = "Clipboard unavailable. Select the command to copy it manually.";
    }
  });
}
