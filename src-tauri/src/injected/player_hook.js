(function () {
  if (window.__sb_installed) return;
  window.__sb_installed = true;
  var BLOCKED_HOSTS = __BLOCKED_HOSTS_JSON__;
  var isTop = false;
  try { isTop = window === window.top; } catch (e) { isTop = false; }
  if (isTop && !window.__sb_q) window.__sb_q = [];
  function report(o) {
    try {
      if (isTop) {
        if (!window.__sb_q) window.__sb_q = [];
        window.__sb_q.push(o);
        while (window.__sb_q.length > 1000) window.__sb_q.splice(0, window.__sb_q.length - 1000);
      } else {
        try { window.top.postMessage({ marker: "sb", payload: o }, "*"); } catch (e) {}
      }
    } catch (e) {}
  }
  try {
    window.addEventListener("message", function (e) {
      try {
        if (e.data && e.data.marker === "sb-ack") {
          window.__sb_load_acked = true;
          try {
            var fwd = typeof e.data._sb_fwd === "number" ? e.data._sb_fwd : 0;
            if (fwd < 3 && window.frames && window.frames.length > 0) {
              for (var fi = 0; fi < window.frames.length; fi++) {
                try { window.frames[fi].postMessage({ marker: "sb-ack", _sb_fwd: fwd + 1 }, "*"); } catch (err) {}
              }
            }
          } catch (err) {}
          return;
        }
        if (isTop && e.data && e.data.marker === "sb" && e.data.payload) {
          if (!window.__sb_q) window.__sb_q = [];
          window.__sb_q.push(e.data.payload);
          while (window.__sb_q.length > 1000) window.__sb_q.splice(0, window.__sb_q.length - 1000);
        }
      } catch (err) {}
    });
  } catch (e) {}
  function hostBlocked(urlStr) {
    var host = "";
    try { host = new URL(urlStr).hostname.toLowerCase(); } catch (e) { return null; }
    if (!host) return null;
    for (var i = 0; i < BLOCKED_HOSTS.length; i++) {
      var hostPat = String(BLOCKED_HOSTS[i]).replace(/^[^:]+:\/\//, "").split("/")[0].toLowerCase();
      if (hostPat.indexOf("*.") === 0) {
        if (host.slice(-(hostPat.length - 1)) === hostPat.slice(1)) return host;
      } else if (host === hostPat) {
        return host;
      }
    }
    return null;
  }
  function extractSubtitleLang(u) {
    try {
      var parsed = new URL(u);
      var params = ["lang", "language", "locale", "sub", "l"];
      for (var i = 0; i < params.length; i++) {
        var v = parsed.searchParams.get(params[i]);
        if (v && v.length >= 2 && v.length <= 20) return v.toLowerCase();
      }
      var parts = parsed.pathname.split("/").filter(Boolean);
      var filename = parts.length ? parts[parts.length - 1] : "";
      var stem = filename.replace(/\.(vtt|srt|ass)$/i, "");
      var tokens = stem.split(/[._-]/).filter(Boolean);
      if (tokens.length) {
        var last = tokens[tokens.length - 1];
        if (/^[a-z]{2,3}$/i.test(last)) return last.toLowerCase();
      }
      for (var j = 0; j < parts.length - 1; j++) {
        if (/^[a-z]{2,3}(-[A-Z]{2})?$/.test(parts[j])) return parts[j].toLowerCase();
      }
    } catch (e) {}
    return "unknown";
  }
  var seenMedia = {};
  var seenMediaOrder = [];
  function noteMedia(u) {
    if (!u) return;
    u = String(u);
    var lower = u.toLowerCase();
    var isVtt = lower.indexOf(".vtt") >= 0;
    var isM3u8 = lower.indexOf(".m3u8") >= 0;
    if (!isVtt && !isM3u8) return;
    if (seenMedia[u]) return;
    seenMedia[u] = 1;
    seenMediaOrder.push(u);
    while (seenMediaOrder.length > 500) { delete seenMedia[seenMediaOrder.shift()]; }
    if (hostBlocked(u)) return;
    var refererGuess = "";
    try {
      refererGuess = document.referrer || (location.href.split("/").slice(0, 3).join("/") + "/");
    } catch (e) {}
    report({
      event: "media",
      kind: isVtt ? "vtt" : "m3u8",
      url: u.slice(0, 2048),
      pageUrl: location.href,
      refererGuess: refererGuess,
      userAgent: navigator.userAgent || "",
      lang: isVtt ? extractSubtitleLang(u) : ""
    });
  }
  try {
    var origFetch = window.fetch;
    if (origFetch) {
      window.fetch = function (input) {
        var u = "";
        try { u = typeof input === "string" ? input : (input && input.url) || ""; } catch (e) {}
        var blockedHost = u ? hostBlocked(u) : null;
        if (blockedHost) {
          report({ event: "blocked", host: blockedHost });
          return Promise.reject(new TypeError("Blocked by player hook"));
        }
        try { noteMedia(u); } catch (e) {}
        return origFetch.apply(this, arguments);
      };
    }
  } catch (e) {}
  try {
    var origOpen = XMLHttpRequest.prototype.open;
    var origSend = XMLHttpRequest.prototype.send;
    XMLHttpRequest.prototype.open = function (method, url) {
      var blockedHost = url ? hostBlocked(String(url)) : null;
      this.__sb_blocked = !!blockedHost;
      if (blockedHost) report({ event: "blocked", host: blockedHost });
      try { noteMedia(url); } catch (e) {}
      return origOpen.apply(this, arguments);
    };
    XMLHttpRequest.prototype.send = function () {
      if (this.__sb_blocked) {
        try { this.abort(); } catch (e) {}
        return;
      }
      return origSend.apply(this, arguments);
    };
  } catch (e) {}
  try {
    new PerformanceObserver(function (list) {
      list.getEntries().forEach(function (entry) { noteMedia(entry.name); });
    }).observe({ type: "resource", buffered: true });
  } catch (e) {}
  function largestVideo() {
    var vids = document.querySelectorAll("video");
    var best = null;
    var bestArea = -1;
    for (var i = 0; i < vids.length; i++) {
      var v = vids[i];
      var w = v.clientWidth || v.videoWidth || 0;
      var h = v.clientHeight || v.videoHeight || 0;
      var area = w * h;
      if (area > bestArea) { bestArea = area; best = v; }
    }
    return best;
  }
  function preferredVideo() {
    var vids = document.querySelectorAll("video");
    var best = null, bestIdx = -1, bestArea = -1, bestHasDur = false;
    for (var i = 0; i < vids.length; i++) {
      var v = vids[i];
      var hd = isFinite(v.duration) && v.duration > 0;
      var area = (v.clientWidth || v.videoWidth || 0) * (v.clientHeight || v.videoHeight || 0);
      if (hd && !bestHasDur) { best = v; bestIdx = i; bestArea = area; bestHasDur = true; }
      else if (hd === bestHasDur && area > bestArea) { best = v; bestIdx = i; bestArea = area; }
    }
    return best ? { video: best, index: bestIdx } : null;
  }
  var lastProgressKey = "";
  try { setInterval(function () {
    try {
      try { if (!window.__sb_load_acked) report({ event: "load" }); } catch (e) {}
      var pref = preferredVideo();
      if (!pref) return;
      var v = pref.video;
      var ct = typeof v.currentTime === "number" ? v.currentTime : 0;
      var rsBucket = v.readyState >= 2 ? 1 : 0;
      var key = pref.index + "|" + Math.floor(ct) + "|" + (v.duration || 0) + "|" + (v.paused ? 1 : 0) + "|" + rsBucket;
      if (key === lastProgressKey) return;
      lastProgressKey = key;
      report({ event: "progress", currentTime: ct, duration: v.duration || 0, paused: !!v.paused });
    } catch (e) {}
  }, 500); } catch (e) {}
  try { window.addEventListener("message", function (e) {
    try {
      var d = e.data;
      if (!d || d.type !== "sb-control") return;
      var action = String(d.action || "");
      var value = typeof d.value === "number" ? d.value : null;
      var fwd = typeof d._sb_fwd === "number" ? d._sb_fwd : 0;
      function done(ok) { report({ event: "control-result", action: action, ok: !!ok }); }
      if (action === "fullscreen") {
        try {
          if (document.fullscreenElement) { var p0 = document.exitFullscreen(); if (p0 && p0.catch) p0.then(function () { done(true); }, function () { done(false); }); else done(true); }
          else {
            var target = largestVideo() || document.documentElement;
            var pr = target.requestFullscreen();
            if (pr && pr.catch) pr.then(function () { done(true); }, function () { done(false); }); else done(true);
          }
        } catch (err) { done(false); }
        return;
      }
      var vid = largestVideo();
      if (!vid) {
        if (fwd < 3 && window.frames && window.frames.length > 0) {
          for (var i = 0; i < window.frames.length; i++) {
            try { window.frames[i].postMessage({ type: "sb-control", action: action, value: value, _sb_fwd: fwd + 1 }, "*"); } catch (err) {}
          }
          return;
        }
        done(false);
        return;
      }
      try {
        if (action === "play") {
          var pp = vid.play();
          if (pp && pp.catch) pp.then(function () { done(true); }, function () { done(false); }); else done(true);
        } else if (action === "pause") { vid.pause(); done(true); }
        else if (action === "toggle") {
          if (vid.paused) { var pt = vid.play(); if (pt && pt.catch) pt.then(function () { done(true); }, function () { done(false); }); else done(true); }
          else { vid.pause(); done(true); }
        } else if (action === "seek") {
          if (value === null || !isFinite(value)) { done(false); return; }
          vid.currentTime = value;
          done(true);
        } else if (action === "mute") { vid.muted = !vid.muted; done(true); }
        else done(false);
      } catch (err) { done(false); }
    } catch (e) {}
  }); } catch (e) {}
  try {
    document.addEventListener("fullscreenchange", function () {
      report({ event: "fullscreen", active: !!document.fullscreenElement });
    });
  } catch (e) {}
  // Last-resort guarded boot report: attempted even if an earlier
  // registration above threw in this frame. Re-report until acked (below).
  try { report({ event: "load" }); } catch (e) {}
})();
