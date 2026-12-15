(function () {
  if (window.__sb_pip_installed) return;
  var isTop = false;
  try { isTop = window === window.top; } catch (e) { isTop = false; }
  if (!isTop) return;
  window.__sb_pip_installed = true;
  var BAR_H = 32;
  var ICON_MINIMIZE = '<svg width="10" height="1" viewBox="0 0 10 1" fill="none"><rect width="10" height="1" fill="currentColor"/></svg>';
  var ICON_MAXIMIZE = '<svg width="10" height="10" viewBox="0 0 10 10" fill="none"><rect x="0.5" y="0.5" width="9" height="9" rx="0.5" stroke="currentColor" stroke-width="1" fill="none"/></svg>';
  var ICON_RESTORE = '<svg width="10" height="10" viewBox="0 0 10 10" fill="none"><rect x="2" y="0" width="8" height="8" rx="0.5" stroke="currentColor" stroke-width="1" fill="none"/><rect x="0" y="2" width="8" height="8" rx="0.5" stroke="currentColor" stroke-width="1" fill="none" style="fill:#0a0a0a"/></svg>';
  var ICON_CLOSE = '<svg width="10" height="10" viewBox="0 0 10 10" fill="none"><line x1="0" y1="0" x2="10" y2="10" stroke="currentColor" stroke-width="1.2"/><line x1="10" y1="0" x2="0" y2="10" stroke="currentColor" stroke-width="1.2"/></svg>';
  var maximizeBtn = null;
  function postAction(action) {
    try { window.top.postMessage({ marker: "sb-pip", action: action }, "*"); } catch (e) {}
  }
  function applyMaximizeIcon(isMax) {
    if (!maximizeBtn) return;
    maximizeBtn.title = isMax ? "Restore" : "Maximize";
    maximizeBtn.setAttribute("aria-label", isMax ? "Restore" : "Maximize");
    maximizeBtn.innerHTML = isMax ? ICON_RESTORE : ICON_MAXIMIZE;
  }
  // Top-frame relay: sb-pip button messages become drain queue items the
  // Rust pip drain consumes ({event:"pip-control",action}); sb-pip-state
  // messages from Rust swap the maximize/restore icon.
  try {
    window.addEventListener("message", function (e) {
      try {
        var d = e.data;
        if (!d || typeof d !== "object") return;
        // Same-frame only: ad subframes must not drive window controls.
        if (e.source !== window) return;
        if (d.marker === "sb-pip-state") {
          window.__sb_pip_maximized = !!d.maximized;
          applyMaximizeIcon(!!d.maximized);
          return;
        }
        if (d.marker !== "sb-pip") return;
        var action = String(d.action || "");
        if (action !== "close" && action !== "minimize" && action !== "toggle-maximize") return;
        if (!window.__sb_q) window.__sb_q = [];
        window.__sb_q.push({ event: "pip-control", action: action });
        while (window.__sb_q.length > 1000) window.__sb_q.splice(0, window.__sb_q.length - 1000);
      } catch (err) {}
    });
  } catch (e) {}
  function css(el, styles) { for (var k in styles) { try { el.style[k] = styles[k]; } catch (e) {} } }
  function makeBtn(icon, title, action, hoverBg) {
    var btn = document.createElement("button");
    btn.type = "button";
    btn.title = title;
    btn.setAttribute("aria-label", title);
    btn.innerHTML = icon;
    css(btn, {
      width: "46px", height: "100%", background: "transparent", border: "none",
      cursor: "default", color: "rgba(255,255,255,0.55)", display: "flex",
      alignItems: "center", justifyContent: "center", flexShrink: "0",
      padding: "0", outline: "none", WebkitAppRegion: "no-drag"
    });
    btn.addEventListener("mouseenter", function () { btn.style.background = hoverBg; btn.style.color = "#fff"; });
    btn.addEventListener("mouseleave", function () { btn.style.background = "transparent"; btn.style.color = "rgba(255,255,255,0.55)"; });
    btn.addEventListener("click", function () { postAction(action); });
    return btn;
  }
  function ensureBar() {
    if (!document.body) return;
    if (document.getElementById("__sb_pip_bar__")) return;
    var bar = document.createElement("div");
    bar.id = "__sb_pip_bar__";
    bar.setAttribute("data-tauri-drag-region", "");
    css(bar, {
      position: "fixed", top: "0", left: "0", right: "0", height: BAR_H + "px",
      zIndex: "2147483647", background: "#0a0a0a",
      borderBottom: "1px solid rgba(255,255,255,0.06)", display: "flex",
      alignItems: "center", userSelect: "none", WebkitAppRegion: "drag",
      fontFamily: "system-ui, -apple-system, 'Segoe UI', sans-serif", boxSizing: "border-box"
    });
    var label = document.createElement("div");
    label.id = "__sb_pip_label__";
    css(label, {
      paddingLeft: "12px", fontSize: "11px", fontWeight: "700", letterSpacing: "2px",
      color: "rgba(255,255,255,0.35)", flexGrow: "1", overflow: "hidden",
      whiteSpace: "nowrap", textOverflow: "ellipsis", pointerEvents: "none"
    });
    label.textContent = document.title || "Pop-out Player";
    bar.appendChild(label);
    var btns = document.createElement("div");
    css(btns, { display: "flex", height: "100%", WebkitAppRegion: "no-drag" });
    btns.appendChild(makeBtn(ICON_MINIMIZE, "Minimize", "minimize", "rgba(255,255,255,0.08)"));
    maximizeBtn = makeBtn(ICON_MAXIMIZE, "Maximize", "toggle-maximize", "rgba(255,255,255,0.08)");
    btns.appendChild(maximizeBtn);
    btns.appendChild(makeBtn(ICON_CLOSE, "Close", "close", "rgba(229,9,20,0.85)"));
    bar.appendChild(btns);
    bar.addEventListener("dblclick", function () { postAction("toggle-maximize"); });
    if (document.body.firstChild) document.body.insertBefore(bar, document.body.firstChild);
    else document.body.appendChild(bar);
    try { document.body.style.paddingTop = BAR_H + "px"; } catch (e) {}
  }
  function boot() { ensureBar(); }
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", boot);
  else boot();
  // SPA sites replace DOM and retitle without a new document: re-assert the
  // bar and refresh its label once a second (upstream re-injects on pushState;
  // there is no history patch here because this script must stay inert in
  // frames that are not the top document).
  try {
    setInterval(function () {
      try {
        ensureBar();
        // Re-assert on every tick: SPA sites can clobber body padding or
        // replace the bar (and its maximize icon) between navigations.
        if (document.getElementById("__sb_pip_bar__") && document.body) {
          try { document.body.style.paddingTop = BAR_H + "px"; } catch (e) {}
          applyMaximizeIcon(!!window.__sb_pip_maximized);
        }
        var label = document.getElementById("__sb_pip_label__");
        var title = document.title || "Pop-out Player";
        if (label && label.textContent !== title) label.textContent = title;
      } catch (e) {}
    }, 1000);
  } catch (e) {}
})();
