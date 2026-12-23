const PLATFORM_STATUS = {
  windows: {
    title: "Windows builds are in progress",
    message: "Windows compatibility work is in progress. No Windows release artifact is available yet; only Ubuntu/Linux releases are currently operational.",
  },
  macos: {
    title: "macOS builds are in progress",
    message: "macOS compatibility work is in progress. No macOS release artifact is available yet; only Ubuntu/Linux releases are currently operational.",
  },
};

function detectOs() {
  const ua = (navigator.userAgentData?.platform || navigator.platform || navigator.userAgent).toLowerCase();
  if (ua.includes("win")) return "windows";
  if (ua.includes("mac")) return "macos";
  return "linux";
}

const osTabs = document.querySelectorAll("[data-os]");
const linuxPanel = document.getElementById("install-linux-panel");
const otherPanel = document.getElementById("install-other-panel");
const otherTitle = document.getElementById("install-other-title");
const otherMsg = document.getElementById("install-other-msg");

function selectOs(os) {
  const selected = os === "windows" || os === "macos" ? os : "linux";
  osTabs.forEach((t) => {
    const active = t.dataset.os === selected;
    t.classList.toggle("active", active);
    t.setAttribute("aria-selected", String(active));
  });
  const isLinux = selected === "linux";
  linuxPanel.classList.toggle("hidden", !isLinux);
  otherPanel.classList.toggle("hidden", isLinux);
  if (!isLinux) {
    const status = PLATFORM_STATUS[selected];
    otherTitle.textContent = status.title;
    otherMsg.textContent = status.message;
  }
}

osTabs.forEach((t) => t.addEventListener("click", () => selectOs(t.dataset.os)));
selectOs(detectOs());

const mediaTabs = document.querySelectorAll("[data-media]");
const mediaEls = {
  scrubbing: document.getElementById("media-scrubbing"),
  playback: document.getElementById("media-playback"),
  stats: document.getElementById("media-stats"),
  shaders: document.getElementById("media-shaders"),
};

mediaTabs.forEach((tab) => {
  tab.addEventListener("click", () => {
    const key = tab.dataset.media;
    mediaTabs.forEach((t) => {
      t.classList.toggle("active", t === tab);
      t.setAttribute("aria-selected", String(t === tab));
    });
    Object.entries(mediaEls).forEach(([k, el]) => {
      el?.classList.toggle("hidden", k !== key);
    });
  });
});

const compare = document.getElementById("compare");
const compareAfter = document.getElementById("compare-after");
const compareHandle = document.getElementById("compare-handle");
let dragging = false;

function setSplit(clientX) {
  const r = compare.getBoundingClientRect();
  const pct = Math.max(0, Math.min(100, ((clientX - r.left) / r.width) * 100));
  compareAfter.style.clipPath = `inset(0 0 0 ${pct}%)`;
  compareHandle.style.left = `${pct}%`;
  compareHandle.setAttribute("aria-valuenow", String(Math.round(pct)));
}

compare.addEventListener("pointerdown", (e) => {
  dragging = true;
  setSplit(e.clientX);
});
window.addEventListener("pointermove", (e) => {
  if (dragging) setSplit(e.clientX);
});
window.addEventListener("pointerup", () => {
  dragging = false;
});

document.querySelectorAll(".copy-btn").forEach((btn) => {
  btn.addEventListener("click", async () => {
    const target = document.getElementById(btn.dataset.copy);
    if (!target) return;
    try {
      await navigator.clipboard.writeText(target.textContent);
      const prev = btn.textContent;
      btn.textContent = "Copied";
      setTimeout(() => (btn.textContent = prev), 1200);
    } catch (_) {}
  });
});
