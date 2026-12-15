use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, Webview, WebviewBuilder, WebviewUrl,
};

const HOOK_JS: &str = include_str!("../injected/player_hook.js");
pub(crate) const PIP_TITLEBAR_JS: &str = include_str!("../injected/pip_titlebar.js");
pub(crate) const GAMEPAD_PLAYER_JS: &str = include_str!("../injected/gamepad_player.js");
pub(crate) const DRAIN_JS: &str = "(function(){try{var q=(window.__sb_q||[]).splice(0,(window.__sb_q||[]).length);var vids=document.querySelectorAll('video');var best=null,bestArea=-1,bestDur=false;for(var i=0;i<vids.length;i++){var v=vids[i];var hd=isFinite(v.duration)&&v.duration>0;var area=(v.clientWidth||v.videoWidth||0)*(v.clientHeight||v.videoHeight||0);if(hd&&!bestDur){best=v;bestArea=area;bestDur=true;}else if(hd===bestDur&&area>bestArea){best=v;bestArea=area;}}var snap=best?{vids:vids.length,ct:(typeof best.currentTime==='number'?best.currentTime:null),dur:(isFinite(best.duration)?best.duration:null),paused:!!best.paused,rs:(typeof best.readyState==='number'?best.readyState:null),vis:document.visibilityState}:{vids:vids.length,ct:null,dur:null,paused:null,rs:null,vis:document.visibilityState};return JSON.stringify({q:q,snap:snap})}catch(e){return JSON.stringify({q:[],snap:{vids:null,ct:null,dur:null,paused:null,rs:null,vis:null}})}})()";
// Sent by Rust only after a load boot item reached Rust through a
// callback-capable drain; stops the hook's re-report loop. The drain JS
// itself never self-acks (a flushed pre-commit splice must not ack).
pub(crate) const ACK_JS: &str =
    "window.__sb_load_acked = true; window.postMessage({marker:'sb-ack'},'*');";
static STUB_COUNTER: AtomicU64 = AtomicU64::new(0);
static FIRST_DRAIN_LOGGED: AtomicBool = AtomicBool::new(false);
static FIRST_EVAL_CALLBACK_LOGGED: AtomicBool = AtomicBool::new(false);
static DRAIN_CB_COUNTER: AtomicU64 = AtomicU64::new(0);

// Player ad/tracker host patterns, ported verbatim from upstream
// streambert index.js BLOCKED_HOSTS (GPL-3.0; this repo is GPL-3.0 per D9).
// Patterns keep the upstream "*://host/*" shape; matcher strips the scheme.
pub const BLOCKED_HOSTS: &[&str] = &[
    "*://www.google-analytics.com/*",
    "*://analytics.google.com/*",
    "*://googletagmanager.com/*",
    "*://www.googletagmanager.com/*",
    "*://googletagservices.com/*",
    "*://doubleclick.net/*",
    "*://*.doubleclick.net/*",
    "*://adservice.google.com/*",
    "*://adservice.google.de/*",
    "*://pagead2.googlesyndication.com/*",
    "*://stats.g.doubleclick.net/*",
    "*://yt3.ggpht.com/ytc/*",
    "*://fonts.googleapis.com/*",
    "*://fonts.gstatic.com/*",
    "*://googleapis.com/*",
    "*://gstatic.com/*",
    "*://cdn.adx1.com/*",
    "*://intelligenceadx.com/*",
    "*://adsco.re/*",
    "*://mc.yandex.com/*",
    "*://mc.yandex.ru/*",
    "*://bvtpk.com/*",
    "*://my.rtmark.net/*",
    "*://b7510.com/*",
    "*://gt.unbrownunflat.com/*",
    "*://im.malocacomals.com/*",
    "*://users.videasy.net/*",
    "*://nf.sixmossin.com/*",
    "*://realizationnewestfangs.com/*",
    "*://acscdn.com/*",
    "*://lt.taloseempest.com/*",
    "*://pl26708123.profitableratecpm.com/*",
    "*://preferencenail.com/*",
    "*://protrafficinspector.com/*",
    "*://s10.histats.com/*",
    "*://weirdopt.com/*",
    "*://cloudflareinsights.com/*",
    "*://*.cloudflareinsights.com/*",
    "*://kettledroopingcontinuation.com/*",
    "*://wayfarerorthodox.com/*",
    "*://woxaglasuy.net/*",
    "*://adeptspiritual.com/*",
    "*://www.calculating-laugh.com/*",
    "*://amavhxdlofklxjg.xyz/*",
    "*://7jtjubf8p5kq7x3z2.u3qleufcm6vure326ktfpbj.cfd/*",
    "*://5mq.get64t9vqg8pnbex1y463o.rest/*",
    "*://usrpubtrk.com/*",
    "*://adexchangeclear.com/*",
    "*://rzjzjnavztycv.online/*",
    "*://tmstr4.cloudnestra.com/*",
    "*://tmstr4.neonhorizonworkshops.com/*",
    "*://hameltnoummos.com/*",
    "*://ancillammmm.com/*",
    "*://*.ancillammmm.com/*",
    "*://hubeamily.com/*",
    "*://*.hubeamily.com/*",
    "*://llvpn.com/*",
    "*://americanacademyofthermology.org/*",
    "*://d2pf0ys5xus6n.cloudfront.net/*",
    "*://gillyspencie.com/*",
    "*://soakysecrets.com/*",
    "*://*.soakysecrets.com/*",
    "*://mdstats.info/*",
    "*://ads-twitter.com/*",
    "*://*.ads-twitter.com/*",
    "*://connatix.com/*",
    "*://*.connatix.com/*",
    "*://imasdk.googleapis.com/*",
    "*://jwpltx.com/*",
    "*://*.jwpltx.com/*",
    "*://improving.duckduckgo.com/*",
    "*://openfpcdn.io/*",
    "*://phruk.org/*",
    "*://welcomingexpulsion.com/*",
    "*://pgo99.com/*",
    "*://todditehexarch.com/*",
    "*://*.todditehexarch.com/*",
    "*://uniolaicecaps.com/*",
    "*://*.uniolaicecaps.com/*",
    "*://alloha.tv/*",
    "*://*.alloha.tv/*",
    "*://pc.alloviewroll.com/*",
    "*://yadro.ru/*",
    "*://*.yadro.ru/*",
    "*://getaim.org/*",
    "*://*.getaim.org/*",
    "*://myangular.life/*",
    "*://*.myangular.life/*",
    "*://rstprgapipt.com/*",
    "*://*.rstprgapipt.com/*",
    "*://veselchaga.link/*",
    "*://webvisor.org/*",
    "*://*.webvisor.org/*",
    "*://datariaarpent.com/*",
    "*://*.datariaarpent.com/*",
    "*://gamesrevenue.com/*",
    "*://*.gamesrevenue.com/*",
    "*://73ed366d3137ec936bd60b1184467776.com/*",
    "*://shankedunwindy.cyou/*",
    "*://*.shankedunwindy.cyou/*",
    "*://908df012d9bb72e6d26b41054588d758.com/*",
    "*://asemquips.cfd/*",
    "*://*.asemquips.cfd/*",
    "*://epicgameshubham.com/*",
    "*://tantrajoni.cfd/*",
    "*://thatdisform.cyou/*",
    "*://vdrk.site/*",
    "*://*.vdrk.site/*",
    "*://*.adsco.re/*",
    "*://aarems.org/*",
    "*://*.aarems.org/*",
    "*://aerionvel.com/*",
    "*://*.aerionvel.com/*",
    "*://cdn4ads.com/*",
    "*://*.cdn4ads.com/*",
    "*://directyp.org/*",
    "*://*.directyp.org/*",
    "*://fakerstoterframing.qpon/*",
    "*://*.fakerstoterframing.qpon/*",
    "*://karthliunstagy.com/*",
    "*://*.karthliunstagy.com/*",
    "*://nresystems.com/*",
    "*://*.nresystems.com/*",
    "*://sainwertapr.com/*",
    "*://*.sainwertapr.com/*",
    "*://*.tantrajoni.cfd/*",
    "*://*.thatdisform.cyou/*",
    "*://pxltag.com/*",
    "*://*.pxltag.com/*",
    "*://runative-syndicate.com/*",
    "*://*.runative-syndicate.com/*",
    "*://saidairakas.com/*",
    "*://*.saidairakas.com/*",
    "*://coiffesreal.qpon/*",
    "*://*.coiffesreal.qpon/*",
    "*://solarcyclonesky.com/*",
    "*://*.solarcyclonesky.com/*",
    "*://bawrelcuttail.com/*",
    "*://*.bawrelcuttail.com/*",
    "*://tabaxirethnize.cyou/*",
    "*://*.tabaxirethnize.cyou/*",
    "*://thyriswh.cyou/*",
    "*://*.thyriswh.cyou/*",
    "*://ukankingwithea.com/*",
    "*://*.ukankingwithea.com/*",
    "*://uuidksinc.net/*",
    "*://*.uuidksinc.net/*",
    "*://blockadsnot.com/*",
    "*://*.blockadsnot.com/*",
    "*://canseealltheugline.org/*",
    "*://*.canseealltheugline.org/*",
    "*://eifitcannotke.org/*",
    "*://*.eifitcannotke.org/*",
    "*://embercascademaple.com/*",
    "*://*.embercascademaple.com/*",
    "*://bancadeltempoidea.org/*",
    "*://*.bancadeltempoidea.org/*",
    "*://1158060716.rsc.cdn77.org/*",
    "*://facebook.com/*",
    "*://tryedesign.com/*",
    "*://*.tryedesign.com/*",
    "*://ahacdn.me/*",
    "*://*.ahacdn.me/*",
    "*://autorepairworcester.com/*",
    "*://aelwynvel.com/*",
    "*://*.aelwynvel.com/*",
    "*://cometslourdy.cfd/*",
    "*://*.cometslourdy.cfd/*",
    "*://pusleybrand.cyou/*",
    "*://*.pusleybrand.cyou/*",
    "*://luugy.com/*",
    "*://*.luugy.com/*",
    "*://nimbusgrovelodge.com/*",
    "*://*.nimbusgrovelodge.com/*",
    "*://brushetenglandagacant.qpon/*",
    "*://*.brushetenglandagacant.qpon/*",
    "*://hyaloidsatury.com/*",
    "*://*.hyaloidsatury.com/*",
    "*://*.google-analytics.com/*",
    "*://stummelbeelbow.com/*",
    "*://*.stummelbeelbow.com/*",
    "*://mgid.com/*",
    "*://*.mgid.com/*",
    "*://deedwaifpleas.org/*",
    "*://*.deedwaifpleas.org/*",
    "*://pushaffiliate.net/*",
    "*://*.pushaffiliate.net/*",
    "*://imp-mintads.site/*",
    "*://*.imp-mintads.site/*",
    "*://oceanicdreamcove.com/*",
    "*://*.oceanicdreamcove.com/*",
    "*://xadsmart.com/*",
    "*://*.xadsmart.com/*",
    "*://srvqk3.com/*",
    "*://*.srvqk3.com/*",
    "*://1376341044.rsc.cdn77.org/*",
    "*://adright.xml-v4.ak-is2.net/*",
    "*://csp-reporting.cloudflare.com/*",
    "*://*.facebook.com/*",
    "*://cysyjucymudity.com/*",
    "*://*.cysyjucymudity.com/*",
    "*://pncloudfl.com/*",
    "*://*.pncloudfl.com/*",
    "*://cruzswim.org/*",
    "*://*.cruzswim.org/*",
    "*://darnobedienceupscale.com/*",
    "*://*.darnobedienceupscale.com/*",
    "*://derricknationtop.com/*",
    "*://*.derricknationtop.com/*",
    "*://e89d45b16370ee7e43daeaf6ce8d9547.com/*",
    "*://*.e89d45b16370ee7e43daeaf6ce8d9547.com/*",
    "*://tsyndicate.com/*",
    "*://*.tsyndicate.com/*",
    "*://rapidadexchange.com/*",
    "*://*.rapidadexchange.com/*",
    "*://cepesbritons.qpon/*",
    "*://*.cepesbritons.qpon/*",
    "*://sarplerlacunes.qpon/*",
    "*://*.sarplerlacunes.qpon/*",
    "*://usrpubtrck.com/*",
    "*://*.usrpubtrck.com/*",
    "*://ixiondartman.com/*",
    "*://*.ixiondartman.com/*",
    "*://varnishtala.cyou/*",
    "*://*.varnishtala.cyou/*",
    "*://1037973644.rsc.cdn77.org/*",
    "*://cdn.pncloudfl.com.cdn.cloudflare.net/*",
];

pub fn host_is_blocked(url_host: &str) -> bool {
    let host = url_host.trim().trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return false;
    }
    BLOCKED_HOSTS.iter().any(|pat| {
        let host_pat = pat
            .split("://")
            .last()
            .unwrap_or(pat)
            .split('/')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if let Some(suffix) = host_pat.strip_prefix('*') {
            host.ends_with(suffix)
        } else {
            host == host_pat
        }
    })
}

// Navigation policy (pure, unit-tested). wry's GTK decide-policy handler
// surfaces NavigationAction decisions for frame navigations generally
// (subframes included) and passes only the request URI to the closure, so
// there is no main-frame distinction available. Policy therefore vetoes
// only http(s) navigations to blocked hosts (plus non-web schemes) and
// allows about:/blob:/data: loads that embeds use internally (srcdoc
// frames, blob media), which the previous about:blank-only rule denied.
// Accepted residual: data:/blob: navigations are allowed for ALL frames
// including top-level, because the Tauri/wry navigation callback receives
// only a URI (NavigationAction decisions, subframes included) with no
// main-frame distinction. Containment: the player webview has zero
// capabilities (capabilities/player.json) and reporting is drain-only (no
// page-to-host IPC), so a top-level data:/blob: document gains no app
// privileges. Revisit if the API exposes a frame distinction.
pub fn navigation_decision(url: &tauri::Url) -> (bool, &'static str) {
    match url.scheme() {
        "http" | "https" => match url.host_str() {
            Some(host) if host_is_blocked(host) => (false, "blocked host"),
            Some(_) => (true, "http(s) allowed"),
            None => (false, "http(s) without host"),
        },
        "about" => (true, "about allowed (blank/srcdoc)"),
        "blob" => (true, "blob allowed"),
        "data" => (true, "data allowed"),
        _ => (false, "scheme not allowed"),
    }
}

#[allow(dead_code)] // exercised by unit tests; closure uses navigation_decision for the reason string
pub fn navigation_allowed(url: &tauri::Url) -> bool {
    navigation_decision(url).0
}

fn clean_header(value: &str, max: usize) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(max)
        .collect()
}

fn web_header(value: &str, max: usize) -> String {
    let cleaned = clean_header(value, max);
    match tauri::Url::parse(&cleaned) {
        Ok(u) if u.scheme() == "http" || u.scheme() == "https" => cleaned,
        _ => String::new(),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct StreamMeta {
    pub referer: String,
    pub origin: String,
    pub user_agent: String,
}

pub(crate) fn sanitize_stream_meta(referer: &str, origin: &str, user_agent: &str) -> StreamMeta {
    StreamMeta {
        referer: web_header(referer, 2048),
        origin: web_header(origin, 512),
        user_agent: clean_header(user_agent, 512),
    }
}

pub(crate) fn origin_of(page_url: &str) -> String {
    match tauri::Url::parse(page_url) {
        Ok(u) if u.scheme() == "http" || u.scheme() == "https" => u.origin().ascii_serialization(),
        _ => String::new(),
    }
}

pub fn extract_subtitle_lang(url: &str) -> String {
    if let Ok(u) = tauri::Url::parse(url) {
        for param in ["lang", "language", "locale", "sub", "l"] {
            if let Some(v) = u
                .query_pairs()
                .find(|(k, _)| k == param)
                .map(|(_, v)| v.to_string())
            {
                if (2..=20).contains(&v.chars().count()) {
                    return v.to_ascii_lowercase();
                }
            }
        }
        let segments: Vec<&str> = u.path_segments().map(|s| s.collect()).unwrap_or_default();
        if let Some(filename) = segments.last() {
            let lower = filename.to_ascii_lowercase();
            let mut stem = filename.to_string();
            for ext in [".vtt", ".srt", ".ass"] {
                if lower.ends_with(ext) {
                    stem = filename[..filename.len() - ext.len()].to_string();
                    break;
                }
            }
            let tokens: Vec<&str> = stem
                .split(|c| c == '.' || c == '_' || c == '-')
                .filter(|t| !t.is_empty())
                .collect();
            if let Some(last) = tokens.last() {
                if (2..=3).contains(&last.chars().count())
                    && last.chars().all(|c| c.is_ascii_alphabetic())
                {
                    return last.to_ascii_lowercase();
                }
            }
        }
        for seg in segments.iter().take(segments.len().saturating_sub(1)) {
            let ok = {
                let base = seg.split('-').next().unwrap_or(seg);
                (2..=3).contains(&base.chars().count())
                    && base.chars().all(|c| c.is_ascii_alphabetic())
                    && seg
                        .chars()
                        .nth(0)
                        .map(|c| c.is_ascii_alphabetic())
                        .unwrap_or(false)
                    && (seg.len() == base.len() || seg[base.len()..].chars().nth(0) == Some('-'))
            };
            if ok {
                return seg.to_ascii_lowercase();
            }
        }
    }
    "unknown".to_string()
}

#[derive(Debug, PartialEq)]
pub enum DrainItem {
    Load,
    Media {
        url: String,
        kind: String,
        page_url: String,
        referer_guess: String,
        user_agent: String,
        lang: String,
    },
    Progress {
        current_time: f64,
        duration: f64,
        paused: bool,
    },
    Blocked {
        host: String,
    },
    ControlResult {
        action: String,
        ok: bool,
    },
    Fullscreen {
        active: bool,
    },
    PipControl {
        action: String,
    },
    GamepadExit,
    Unknown,
}

fn media_kind(url: &str) -> String {
    let lower = url.to_ascii_lowercase();
    let path = lower.split('?').next().unwrap_or(&lower);
    if path.contains(".vtt") {
        "vtt".to_string()
    } else {
        "m3u8".to_string()
    }
}

pub(crate) fn actions_are_pip_controls(action: &str) -> bool {
    matches!(action, "close" | "minimize" | "toggle-maximize")
}

pub fn parse_drain_item(v: &Value) -> DrainItem {
    let obj = match v.as_object() {
        Some(o) => o,
        None => return DrainItem::Unknown,
    };
    let get_str = |k: &str| {
        obj.get(k)
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string()
    };
    match get_str("event").as_str() {
        "load" => DrainItem::Load,
        "media" => {
            let url = get_str("url");
            let mut kind = get_str("kind");
            if kind.is_empty() {
                kind = media_kind(&url);
            }
            let mut lang = get_str("lang");
            if lang.is_empty() && kind == "vtt" {
                lang = extract_subtitle_lang(&url);
            }
            DrainItem::Media {
                url,
                kind,
                page_url: get_str("pageUrl"),
                referer_guess: get_str("refererGuess"),
                user_agent: get_str("userAgent"),
                lang,
            }
        }
        "progress" => DrainItem::Progress {
            current_time: obj
                .get("currentTime")
                .and_then(|x| x.as_f64())
                .unwrap_or(0.0),
            duration: obj.get("duration").and_then(|x| x.as_f64()).unwrap_or(0.0),
            paused: obj.get("paused").and_then(|x| x.as_bool()).unwrap_or(false),
        },
        "blocked" => DrainItem::Blocked {
            host: get_str("host"),
        },
        "control-result" => DrainItem::ControlResult {
            action: get_str("action"),
            ok: obj.get("ok").and_then(|x| x.as_bool()).unwrap_or(false),
        },
        "fullscreen" => DrainItem::Fullscreen {
            active: obj.get("active").and_then(|x| x.as_bool()).unwrap_or(false),
        },
        "pip-control" => {
            let action = get_str("action");
            if actions_are_pip_controls(&action) {
                DrainItem::PipControl { action }
            } else {
                DrainItem::Unknown
            }
        }
        "gamepad-exit" => DrainItem::GamepadExit,
        _ => DrainItem::Unknown,
    }
}

#[cfg_attr(not(debug_assertions), allow(dead_code))]
fn count_progress_items(items: &[Value]) -> usize {
    items
        .iter()
        .filter(|v| matches!(parse_drain_item(v), DrainItem::Progress { .. }))
        .count()
}

// Top-frame snapshot returned alongside the drain queue (diagnostics for
// the progress-stall investigations). All fields tolerant: missing = None.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DrainSnap {
    pub vids: Option<i64>,
    pub ct: Option<f64>,
    pub dur: Option<f64>,
    pub paused: Option<bool>,
    pub rs: Option<i64>,
    pub vis: Option<String>,
}

pub fn parse_drain_envelope(res: &str) -> (Vec<Value>, DrainSnap) {
    let value: Value = match serde_json::from_str(res) {
        Ok(v) => v,
        Err(_) => return (Vec::new(), DrainSnap::default()),
    };
    let inner: Value = match &value {
        Value::String(s) => serde_json::from_str(s).unwrap_or(Value::Null),
        other => other.clone(),
    };
    let items = inner
        .get("q")
        .and_then(|q| q.as_array())
        .cloned()
        .unwrap_or_default();
    let snap = match inner.get("snap") {
        Some(s) => DrainSnap {
            vids: s.get("vids").and_then(|v| v.as_i64()),
            ct: s.get("ct").and_then(|v| v.as_f64()),
            dur: s.get("dur").and_then(|v| v.as_f64()),
            paused: s.get("paused").and_then(|v| v.as_bool()),
            rs: s.get("rs").and_then(|v| v.as_i64()),
            vis: s.get("vis").and_then(|v| v.as_str()).map(|x| x.to_string()),
        },
        None => DrainSnap::default(),
    };
    (items, snap)
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerBounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerOpenArgs {
    pub source_id: String,
    pub url: String,
    pub user_agent: Option<String>,
    pub bounds: PlayerBounds,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub current_time: f64,
    pub duration: f64,
    pub paused: bool,
}

struct Inner {
    webview: Option<Webview>,
    drain_stop: Option<Arc<AtomicBool>>,
    drain_handle: Option<std::thread::JoinHandle<()>>,
    // Stream metadata per captured m3u8 URL (referer/origin/UA, capped 50);
    // consumed by the external-player replay (M2-4). Cleared on close/open.
    meta: HashMap<String, StreamMeta>,
    meta_order: VecDeque<String>,
    progress: Option<Progress>,
    // Per-open generation token: bumped at every player_open start and on
    // player_close; stale creations/drains from superseded opens are dropped.
    generation: u64,
    current_source_id: Option<String>,
    blocked_count: u64,
    ready_sent: bool,
    // Site tweaks (M6-2): last main-frame Finished URL (http/https) for
    // this open, and the last diagnostic the tweaks callback logged, so
    // the drain's per-cycle re-assert logs only on change. Cleared with
    // the session at open/close (close_existing_locked); the opened
    // host is set at open start, before creation, as the
    // should_track_tweaks_url anchor.
    tweaks_url: Option<String>,
    tweaks_last_log: Option<String>,
    tweaks_opened_host: Option<String>,
}

pub struct PlayerState {
    inner: Mutex<Inner>,
    // Serializes whole player_open executions (see open_blocking).
    open_lock: Mutex<()>,
}

impl PlayerState {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                webview: None,
                drain_stop: None,
                drain_handle: None,
                meta: HashMap::new(),
                meta_order: VecDeque::new(),
                progress: None,
                generation: 0,
                current_source_id: None,
                blocked_count: 0,
                ready_sent: false,
                tweaks_url: None,
                tweaks_last_log: None,
                tweaks_opened_host: None,
            }),
            open_lock: Mutex::new(()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Stream meta (referer/origin/user_agent) remembered for a captured
    /// m3u8 URL, if any. Consumed by the external-player header replay
    /// (commands::external_player). Cookies are never stored.
    pub fn get_stream_meta(&self, url: &str) -> Option<StreamMeta> {
        self.lock().meta.get(url).cloned()
    }

    /// Last finished main-frame URL tracked for site tweaks (M6-2);
    /// None until the first Finished load of this open.
    pub(crate) fn tweaks_url(&self) -> Option<String> {
        self.lock().tweaks_url.clone()
    }

    fn current_generation(&self) -> u64 {
        self.lock().generation
    }
}

impl Default for PlayerState {
    fn default() -> Self {
        Self::new()
    }
}

fn validate_bounds(bounds: &PlayerBounds) -> Result<(), String> {
    if !bounds.x.is_finite()
        || !bounds.y.is_finite()
        || !bounds.width.is_finite()
        || !bounds.height.is_finite()
    {
        return Err("bounds must be finite".to_string());
    }
    if bounds.width <= 0.0
        || bounds.height <= 0.0
        || bounds.width > 16384.0
        || bounds.height > 16384.0
    {
        return Err("bounds width/height must be positive".to_string());
    }
    Ok(())
}

const GAMEPAD_SETTINGS_FILE: &str = "gamepad-settings.json";

/// Controller-support setting mirrored Rust-side (fix round item 4): the
/// guest frame cannot read host localStorage, so hook injection is gated
/// on this appdata JSON file ({enabled:bool}, default true when the file
/// is missing/corrupt). Frontend keeps localStorage + this file in sync
/// via set_gamepad_enabled alongside its CustomEvent dispatch.
pub struct GamepadSettingsState {
    enabled: RwLock<bool>,
    path: PathBuf,
}

impl GamepadSettingsState {
    pub fn new(path: PathBuf) -> Self {
        Self {
            enabled: RwLock::new(load_gamepad_enabled(&path)),
            path,
        }
    }

    pub fn enabled(&self) -> bool {
        *self.enabled.read().unwrap_or_else(|p| p.into_inner())
    }

    pub fn set(&self, enabled: bool) -> Result<(), String> {
        // Hold the write guard across save+assign so concurrent callers
        // cannot desync the file from memory (micro-fix 2).
        let mut guard = self.enabled.write().unwrap_or_else(|p| p.into_inner());
        save_gamepad_enabled(&self.path, enabled)?;
        *guard = enabled;
        Ok(())
    }
}

pub fn load_gamepad_enabled(path: &Path) -> bool {
    match fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str::<Value>(&raw)
            .ok()
            .and_then(|v| v.get("enabled").and_then(|x| x.as_bool()))
            .unwrap_or(true),
        Err(_) => true,
    }
}

pub fn save_gamepad_enabled(path: &Path, enabled: bool) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(path, json!({ "enabled": enabled }).to_string()).map_err(|e| e.to_string())
}

pub fn gamepad_settings_file(app: &AppHandle) -> Option<PathBuf> {
    app.path()
        .app_data_dir()
        .ok()
        .map(|d| d.join(GAMEPAD_SETTINGS_FILE))
}

#[tauri::command]
pub fn set_gamepad_enabled(
    state: tauri::State<'_, GamepadSettingsState>,
    enabled: bool,
) -> Result<(), String> {
    state.set(enabled)
}

pub(crate) fn hook_js_with_hosts(pip: bool, gamepad_enabled: bool) -> String {
    let hosts = serde_json::to_string(&BLOCKED_HOSTS).unwrap_or_else(|_| "[]".to_string());
    let hook = HOOK_JS.replace("__BLOCKED_HOSTS_JSON__", &hosts);
    let base = if gamepad_enabled {
        format!("{hook}\n{GAMEPAD_PLAYER_JS}")
    } else {
        hook
    };
    // Linux pip keeps native decorations/titlebar (fix round: no double
    // chrome), so the custom titlebar module is only appended off-Linux.
    if pip && !cfg!(target_os = "linux") {
        format!("{base}\n{PIP_TITLEBAR_JS}")
    } else {
        base
    }
}

pub(crate) fn emit_main(app: &AppHandle, event: &str, payload: Value) {
    if let Some(window) = app.get_window("main") {
        let _ = window.emit(event, payload);
    } else {
        let _ = app.emit(event, payload);
    }
}

// Conditional-close decision: a provided generation closes only when it is
// still the current generation; absent generation always force-closes.
fn should_close(current_generation: u64, provided: Option<u64>) -> bool {
    match provided {
        None => true,
        Some(g) => g == current_generation,
    }
}

fn bump_generation(state: &PlayerState) -> u64 {
    let mut inner = state.lock();
    inner.generation += 1;
    inner.generation
}

// Take-and-clear under an already-held Inner guard (callers hold the lock;
// no re-locking here). Returns the taken stop flag, webview, and drain handle.
fn close_existing_locked(
    inner: &mut Inner,
) -> (
    Option<Arc<AtomicBool>>,
    Option<Webview>,
    Option<std::thread::JoinHandle<()>>,
) {
    inner.progress = None;
    inner.current_source_id = None;
    inner.ready_sent = false;
    inner.meta.clear();
    inner.meta_order.clear();
    inner.blocked_count = 0;
    inner.tweaks_url = None;
    inner.tweaks_last_log = None;
    inner.tweaks_opened_host = None;
    (
        inner.drain_stop.take(),
        inner.webview.take(),
        inner.drain_handle.take(),
    )
}

// Signal/close/join items taken by close_existing_locked. Must run WITHOUT
// the Inner guard held (drain callbacks lock Inner).
fn shutdown_taken(
    stop: &Option<Arc<AtomicBool>>,
    webview: &Option<Webview>,
    handle: Option<std::thread::JoinHandle<()>>,
) {
    if let Some(flag) = stop {
        flag.store(true, Ordering::SeqCst);
    }
    if let Some(wv) = webview {
        let _ = wv.close();
    }
    if let Some(handle) = handle {
        let _ = handle.join();
    }
}

fn close_existing(state: &PlayerState, expected_generation: Option<u64>) -> Result<(), String> {
    let (stop, webview, handle) = {
        let mut inner = state.lock();
        close_existing_locked(&mut inner)
    };
    shutdown_taken(&stop, &webview, handle);
    // Interleaving guard: a newer open may have bumped the generation while
    // the drain join above was in flight; report superseded to its caller.
    if let Some(expected) = expected_generation {
        if state.lock().generation != expected {
            return Err("superseded".to_string());
        }
    }
    Ok(())
}

pub(crate) fn host_is_vidrift(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    h == "vidrift.net"
        || h.ends_with(".vidrift.net")
        || h == "vidrift.in"
        || h.ends_with(".vidrift.in")
}

fn process_drain_result(app: &AppHandle, res: String, generation: u64, player: &Webview) {
    let (items, snap) = parse_drain_envelope(&res);
    let cb_number = DRAIN_CB_COUNTER.fetch_add(1, Ordering::SeqCst) + 1;
    #[cfg(debug_assertions)]
    eprintln!(
        "[player] drain cb #{cb_number} items={} progress={} snap(vids={:?} ct={:?} dur={:?} paused={:?} rs={:?} vis={:?})",
        items.len(),
        count_progress_items(&items),
        snap.vids,
        snap.ct,
        snap.dur,
        snap.paused,
        snap.rs,
        snap.vis
    );
    #[cfg(not(debug_assertions))]
    let _ = cb_number;
    if !FIRST_EVAL_CALLBACK_LOGGED.swap(true, Ordering::SeqCst) {
        #[cfg(debug_assertions)]
        eprintln!(
            "[player] first drain eval callback invoked ({} item(s))",
            items.len()
        );
    }
    if items.is_empty() {
        return;
    }
    if !FIRST_DRAIN_LOGGED.swap(true, Ordering::SeqCst) {
        #[cfg(debug_assertions)]
        eprintln!("[player] first drain with items: {} item(s)", items.len());
    }
    let mut emits: Vec<(String, Value)> = Vec::new();
    let state = app.state::<PlayerState>();
    {
        // Stale-drain guard: per-open generation token (sourceId strings can
        // repeat across a reopen of the same source; generations cannot).
        if state.lock().generation != generation {
            return;
        }
    }
    let mut blocked_hosts: Vec<String> = Vec::new();
    let mut saw_load = false;
    let mut saw_gamepad_exit = false;
    for item_value in &items {
        match parse_drain_item(item_value) {
            DrainItem::Load => {
                saw_load = true;
                let mut inner = state.lock();
                if !inner.ready_sent {
                    inner.ready_sent = true;
                    let source_id = inner.current_source_id.clone().unwrap_or_default();
                    emits.push(("player-ready".to_string(), json!({ "sourceId": source_id })));
                }
            }
            DrainItem::Media {
                url,
                kind,
                page_url,
                referer_guess,
                user_agent,
                lang,
            } => {
                if url.is_empty() {
                    continue;
                }
                if kind == "vtt" {
                    emits.push((
                        "subtitle-found".to_string(),
                        json!({ "url": url, "lang": lang }),
                    ));
                } else {
                    let origin = origin_of(&page_url);
                    let referer = if referer_guess.is_empty() {
                        page_url.clone()
                    } else {
                        referer_guess
                    };
                    let meta = sanitize_stream_meta(&referer, &origin, &user_agent);
                    let mut inner = state.lock();
                    if !inner.meta.contains_key(&url) {
                        if inner.meta.len() >= 50 {
                            if let Some(oldest) = inner.meta_order.pop_front() {
                                inner.meta.remove(&oldest);
                            }
                        }
                        inner.meta_order.push_back(url.clone());
                    }
                    inner.meta.insert(url.clone(), meta);
                    emits.push(("m3u8-found".to_string(), Value::String(url)));
                }
            }
            DrainItem::Progress {
                current_time,
                duration,
                paused,
            } => {
                let mut inner = state.lock();
                inner.progress = Some(Progress {
                    current_time,
                    duration,
                    paused,
                });
                let source_id = inner.current_source_id.clone().unwrap_or_default();
                emits.push((
                    "player-progress".to_string(),
                    json!({
                        "currentTime": current_time,
                        "duration": duration,
                        "paused": paused,
                        "sourceId": source_id
                    }),
                ));
            }
            DrainItem::Blocked { host } => {
                {
                    let mut inner = state.lock();
                    inner.blocked_count += 1;
                }
                // Coalesced below: one delta emit per drain cycle (after
                // the generation recheck), recorded into the all-time
                // block-stats store. The hook already reports the host.
                blocked_hosts.push(host);
            }
            DrainItem::ControlResult { action, ok } => {
                emits.push((
                    "player-control-result".to_string(),
                    json!({ "action": action, "ok": ok }),
                ));
            }
            DrainItem::Fullscreen { active } => {
                emits.push(("player-fullscreen".to_string(), Value::Bool(active)));
            }
            DrainItem::PipControl { .. } => {}
            DrainItem::GamepadExit => {
                saw_gamepad_exit = true;
            }
            DrainItem::Unknown => {}
        }
    }
    // Recheck immediately before flushing: a superseding open/close during
    // item processing drops this batch (and its ack) entirely.
    if state.lock().generation != generation {
        return;
    }
    // Fix round: collapse any number of gamepad-exit items in this batch
    // (every frame polls the pad) into ONE emit.
    if saw_gamepad_exit {
        let source_id = state.lock().current_source_id.clone().unwrap_or_default();
        emits.push((
            "player-gamepad-exit".to_string(),
            json!({ "sourceId": source_id }),
        ));
    }
    if !blocked_hosts.is_empty() {
        // Raw counts in; ONE normalization point (record_batch); the emit
        // carries record_batch's sanitized delta so emitted == stored.
        let raw = super::blockstats::blocked_delta_from_hosts(&blocked_hosts);
        if let Some(store) = app.try_state::<super::blockstats::BlockStatsStore>() {
            let recorded = store.record_batch(&raw.domains);
            if recorded.total > 0 {
                emits.push((
                    "blocked-stats-update".to_string(),
                    json!({ "total": recorded.total, "domains": recorded.domains }),
                ));
            }
        }
    }
    for (event, payload) in emits {
        emit_main(app, &event, payload);
    }
    if saw_load {
        // Rust-confirmed boot ack (ready path parsed a load item): stop the
        // hook's re-report loop in the top frame; the hook forwards sb-ack
        // down to child frames itself. Eval targets the drain thread's own
        // captured webview handle — never a re-fetched state handle that a
        // superseding open could have swapped in (generation recheck above
        // already ran for this batch).
        let _ = player.eval(ACK_JS.to_string());
    }
}

// Record a Finished URL as the tweaks-tracked URL (M6-2 fix): the
// captured-generation guard drops late events from superseded opens,
/// and should_track_tweaks_url rejects Finished hosts unrelated to
// the opened/tracked host (defense in depth — see the wry citation
// at the on_page_load site).
fn record_tweaks_url(state: &PlayerState, captured_generation: u64, url: &str) {
    let mut inner = state.lock();
    if inner.generation == captured_generation
        && super::tweaks::should_track_tweaks_url(
            url,
            inner.tweaks_opened_host.as_deref(),
            inner.tweaks_url.as_deref(),
        )
    {
        inner.tweaks_url = Some(url.to_string());
    }
}

// Site tweaks (M6-2) callback: generation-guarded like the drain
// processor (stale epoch results drop silently), and logged ONLY when
// the diagnostic changes vs the last logged one for this open, so the
// per-cycle re-assert does not spam stderr.
fn process_tweaks_result(app: &AppHandle, res: String, generation: u64) {
    let diagnostic = super::tweaks::parse_tweaks_result(&res);
    let state = app.state::<PlayerState>();
    let mut inner = state.lock();
    if inner.generation != generation {
        return;
    }
    if inner.tweaks_last_log.as_deref() == Some(diagnostic.as_str()) {
        return;
    }
    inner.tweaks_last_log = Some(diagnostic.clone());
    eprintln!("[tweaks] player {diagnostic}");
}

#[tauri::command]
pub async fn player_open(
    app: AppHandle,
    _state: tauri::State<'_, PlayerState>,
    args: PlayerOpenArgs,
) -> Result<u64, String> {
    validate_bounds(&args.bounds)?;
    let parsed_url =
        tauri::Url::parse(&args.url).map_err(|e| format!("invalid player url: {e}"))?;
    if parsed_url.scheme() != "http" && parsed_url.scheme() != "https" {
        return Err("player url must be http(s)".to_string());
    }
    if parsed_url.host_str().is_none() {
        return Err("player url must have a host".to_string());
    }
    // Serialize creation: the whole open (close_existing + main-thread
    // create + state assignment) runs in one blocking thread holding the
    // std open lock, so concurrent opens cannot collide on the "player"
    // label. Holding across the recv_timeout wait is safe here precisely
    // because this thread is a blocking-pool thread, not a runtime thread.
    // Generation supersede checks inside remain the second line of defense.
    // Returns this open's Rust generation (for conditional player_close).
    let app_clone = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = app_clone.state::<PlayerState>();
        open_blocking(&app_clone, &state, args)
    })
    .await
    .map_err(|e| format!("player_open thread failed: {e}"))?
}

fn open_blocking(
    app: &AppHandle,
    state: &PlayerState,
    args: PlayerOpenArgs,
) -> Result<u64, String> {
    let _open_guard = state.open_lock.lock().unwrap_or_else(|p| p.into_inner());
    let parsed_url =
        tauri::Url::parse(&args.url).map_err(|e| format!("invalid player url: {e}"))?;

    // Per-open generation: supersedes any in-flight open and invalidates
    // the previous drain via the token guard in process_drain_result.
    let my_generation = bump_generation(state);
    close_existing(state, Some(my_generation))?;
    // Site tweaks (M6-2 fix): set the opened-host anchor before
    // creation so an early Finished cannot race it (close_existing
    // cleared it with the old session above).
    state.lock().tweaks_opened_host = parsed_url.host_str().map(|h| h.to_string());

    let window = app
        .get_window("main")
        .ok_or_else(|| "main window not found".to_string())?;
    let gamepad_enabled = app
        .try_state::<GamepadSettingsState>()
        .map(|s| s.enabled())
        .unwrap_or(true);
    let hook_js = hook_js_with_hosts(false, gamepad_enabled);
    let bounds = args.bounds.clone();
    let user_agent = args.user_agent.clone().filter(|ua| !ua.trim().is_empty());
    let source_id = args.source_id.clone();
    let app_for_new_window = app.clone();
    let app_for_page = app.clone();
    let captured_generation = my_generation;
    let tracked_nav: Arc<Mutex<String>> = Arc::new(Mutex::new(parsed_url.to_string()));
    let tracked_new_window = Arc::clone(&tracked_nav);
    // Set ONLY on on_page_load Finished (main-frame load complete, i.e.
    // past Committed: wry's pending_scripts has flushed to None and eval
    // callbacks fire again). Navigation decisions and page-load Started
    // only update tracked-nav/diagnostics. The drain thread waits for this
    // flag (10s fallback) before its first eval so no eval_with_callback is
    // issued against a not-yet-committed document; the hook re-reports its
    // boot event until the drain acks it, so a flushed pre-commit splice
    // cannot eat the only boot signal (wry webkitgtk/mod.rs pending_scripts).
    let load_committed = Arc::new(AtomicBool::new(false));
    let load_committed_page = Arc::clone(&load_committed);

    // Fix round (live MCP verification): spawn_blocking creation resolved Ok
    // but player-ready never arrived. GTK widgets must be created on the main
    // thread; the spike harness created its child in the setup hook (main
    // thread) and navigation/hook/drain all worked. Queue add_child on the
    // main thread and await its result over mpsc without blocking a runtime
    // thread (direct recv_timeout: open_blocking already runs on a blocking
    // thread under the open lock; tauri 2.13 async_runtime has no sleep).
    let (creation_tx, creation_rx) = std::sync::mpsc::channel::<Result<Webview, String>>();
    let creation_result = app.run_on_main_thread(move || {
        let tracked_nav_main = Arc::clone(&tracked_nav);
        let mut builder = WebviewBuilder::new("player", WebviewUrl::External(parsed_url))
            .initialization_script_for_all_frames(hook_js)
            .on_navigation(move |url: &tauri::Url| {
                let (allow, reason) = navigation_decision(url);
                #[cfg(debug_assertions)]
                eprintln!(
                    "[player] navigation {} {} ({reason})",
                    if allow { "allow" } else { "deny" },
                    url
                );
                if allow && (url.scheme() == "http" || url.scheme() == "https") {
                    // Tracked-nav updates ONLY on allowed http(s) navigations;
                    // denied/blob/data/srcdoc navigations must not overwrite.
                    // Residual: wry decide-policy NavigationAction also covers
                    // subframe navigations and the closure gets only the URI,
                    // so this is "last allowed http(s) navigation" (possibly a
                    // subframe) — the same approximation the vidrift stub uses.
                    if let Ok(mut cur) = tracked_nav_main.lock() {
                        *cur = url.to_string();
                    }
                }
                allow
            })
            .on_new_window(move |url: tauri::Url, _features| {
                let opener_host = tracked_new_window
                    .lock()
                    .ok()
                    .and_then(|guard| tauri::Url::parse(&guard).ok())
                    .and_then(|u| u.host_str().map(|h| h.to_string()))
                    .unwrap_or_default();
                if !host_is_vidrift(&opener_host) {
                    return tauri::webview::NewWindowResponse::Deny;
                }
                let n = STUB_COUNTER.fetch_add(1, Ordering::SeqCst);
                let label = format!("player-stub-{}-{}", std::process::id(), n);
                match tauri::WebviewWindowBuilder::new(
                    &app_for_new_window,
                    label,
                    WebviewUrl::External(
                        tauri::Url::parse("about:blank").expect("about:blank url"),
                    ),
                )
                .inner_size(1.0, 1.0)
                .visible(false)
                .build()
                {
                    Ok(stub) => {
                        let stub_clone = stub.clone();
                        std::thread::spawn(move || {
                            std::thread::sleep(std::time::Duration::from_secs(5));
                            let _ = stub_clone.close();
                        });
                        let _ = url;
                        tauri::webview::NewWindowResponse::Create { window: stub }
                    }
                    Err(_) => tauri::webview::NewWindowResponse::Deny,
                }
            })
            .on_download(|_webview, event| match event {
                tauri::webview::DownloadEvent::Requested { .. } => false,
                _ => true,
            })
            .on_page_load(move |_webview, payload| {
                #[cfg(debug_assertions)]
                eprintln!("[player] page-load {:?} {}", payload.event(), payload.url());
                if matches!(payload.event(), tauri::webview::PageLoadEvent::Finished)
                    && (payload.url().scheme() == "http" || payload.url().scheme() == "https")
                {
                    load_committed_page.store(true, Ordering::SeqCst);
                    // Site tweaks (M6-2 fix): track the Finished URL
                    // for the drain re-assert. wry 0.58 derives
                    // on_page_load from the webview widget's main-frame
                    // load signals (WebKitGTK connect_load_changed:
                    // Committed=>Started, Finished=>Finished with
                    // url=webview.uri(); WebView2 NavigationCompleted
                    // with url=Source; WKWebView didFinishNavigation
                    // with url=webview.URL()) — there are no
                    // per-subframe callbacks — but record_tweaks_url
                    // still guards generation + host relation. The
                    // load_committed gate above is unchanged.
                    record_tweaks_url(
                        &app_for_page.state::<PlayerState>(),
                        captured_generation,
                        payload.url().as_str(),
                    );
                }
            });
        if let Some(ua) = &user_agent {
            builder = builder.user_agent(ua);
        }
        let result = window
            .add_child(
                builder,
                LogicalPosition::new(bounds.x, bounds.y),
                LogicalSize::new(bounds.width, bounds.height),
            )
            .map_err(|e| format!("create player webview: {e}"));
        #[cfg(debug_assertions)]
        match &result {
            Ok(_) => eprintln!("[player] add_child on main thread ok"),
            Err(e) => eprintln!("[player] add_child on main thread failed: {e}"),
        }
        let _ = creation_tx.send(result);
    });
    if let Err(e) = creation_result {
        return Err(format!("run_on_main_thread failed: {e}"));
    }
    // tauri 2.13 async_runtime has no sleep helper; wait on the mpsc in a
    // blocking thread (recv_timeout, 15s) so no runtime thread is blocked.
    let creation: Result<Webview, String> =
        match creation_rx.recv_timeout(std::time::Duration::from_secs(15)) {
            Ok(result) => result,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                Err("player webview creation timed out".to_string())
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                Err("player webview creation channel closed".to_string())
            }
        };
    #[cfg(debug_assertions)]
    match &creation {
        Ok(_) => eprintln!("[player] child webview created on main thread"),
        Err(e) => eprintln!("[player] child webview creation failed: {e}"),
    }
    let webview = creation?;
    // Supersede check: a newer open bumped the generation while this creation
    // was in flight — close the just-created webview instead of assigning it.
    if state.lock().generation != my_generation {
        let _ = webview.close();
        return Err("superseded".to_string());
    }

    let drain_stop = Arc::new(AtomicBool::new(false));
    let drain_handle = {
        let stop = Arc::clone(&drain_stop);
        let player = webview.clone();
        let app_clone = app.clone();
        let generation_token = my_generation;
        let load_flag = Arc::clone(&load_committed);
        std::thread::spawn(move || {
            // Gate ONLY the first drain eval on the page-load Finished signal
            // (past commit; see load_committed), with a
            // 10s fallback so a missing signal cannot stall the drain forever.
            // Pre-commit eval_with_callback calls may never call back on the
            // not-yet-loaded page and can poison later evals on that webview
            // instance (fix-round-2 live evidence: first open yielded no drain
            // callbacks for 20s; a fresh second instance worked).
            let mut waited_ms = 0u32;
            while !load_flag.load(Ordering::SeqCst)
                && waited_ms < 10_000
                && !stop.load(Ordering::SeqCst)
            {
                std::thread::sleep(std::time::Duration::from_millis(200));
                waited_ms += 200;
            }
            #[cfg(debug_assertions)]
            if load_flag.load(Ordering::SeqCst) {
                eprintln!("[player] drain gate opened (load committed) after {waited_ms}ms");
            }
            loop {
                for _ in 0..10 {
                    if stop.load(Ordering::SeqCst) {
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                // Site tweaks (M6-2): re-assert the per-host CSS for the
                // last Finished URL (commands::tweaks) every cycle, after
                // the load gate above, on the same main-thread
                // eval_with_callback path as the drain eval below. The
                // callback drops stale generations and logs only changes.
                let tweaks_js = super::tweaks::tweaks_apply_js_for_url(
                    app_clone.state::<PlayerState>().tweaks_url().as_deref(),
                );
                let app_tw = app_clone.clone();
                let generation_tw = generation_token;
                let player_tw = player.clone();
                let stop_tw = stop.clone();
                let queued_tweaks = app_clone.run_on_main_thread(move || {
                    if stop_tw.load(Ordering::SeqCst) {
                        return;
                    }
                    // M6-2 fix: recheck the generation at dispatch so a
                    // queued eval can never land CSS in a superseded
                    // open's document (uniform with the pip drain).
                    if app_tw.state::<PlayerState>().current_generation() != generation_tw {
                        return;
                    }
                    if let Err(_e) =
                        player_tw.eval_with_callback(tweaks_js, move |res| {
                            process_tweaks_result(&app_tw, res, generation_tw);
                        })
                    {
                        // Tweaks eval errors are ignored; the next drain
                        // cycle re-asserts.
                    }
                });
                #[cfg(debug_assertions)]
                if let Err(e) = &queued_tweaks {
                    eprintln!("[player] tweaks run_on_main_thread queue failed: {e}");
                }
                let app_cb = app_clone.clone();
                let generation_cb = generation_token;
                let player_eval = player.clone();
                let player_ack = player_eval.clone();
                let stop_cb = stop.clone();
                // Dispatch on the main thread (canonical GTK): eval_with_callback
                // invoked directly from this drain thread delivered the first
                // batch then stalled entirely in live verification (no callbacks
                // for 35s while the child stayed alive). Spike divergence noted
                // in the fix-round-3 report; main-thread dispatch is canonical.
                let queued = app_clone.run_on_main_thread(move || {
                    if stop_cb.load(Ordering::SeqCst) {
                        return;
                    }
                    if let Err(e) =
                        player_eval.eval_with_callback(DRAIN_JS.to_string(), move |res| {
                            process_drain_result(&app_cb, res, generation_cb, &player_ack);
                        })
                    {
                        #[cfg(debug_assertions)]
                        eprintln!("[player] drain eval_with_callback failed: {e}");
                    }
                });
                #[cfg(debug_assertions)]
                if let Err(e) = &queued {
                    eprintln!("[player] drain run_on_main_thread queue failed: {e}");
                }
            }
        })
    };

    {
        let mut inner = state.lock();
        if inner.generation != my_generation {
            drop(inner);
            drain_stop.store(true, Ordering::SeqCst);
            let _ = drain_handle.join();
            let _ = webview.close();
            return Err("superseded".to_string());
        }
        inner.webview = Some(webview);
        inner.drain_stop = Some(drain_stop);
        inner.drain_handle = Some(drain_handle);
        inner.meta.clear();
        inner.meta_order.clear();
        inner.progress = None;
        inner.current_source_id = Some(source_id);
        inner.blocked_count = 0;
        inner.ready_sent = false;
        // Tweaks fields are NOT cleared here (M6-2 fix): already
        // cleared at open start (close_existing_locked, before the
        // drain spawn); clearing post-spawn would race an early
        // Finished recording its URL.
    }
    FIRST_DRAIN_LOGGED.store(false, Ordering::SeqCst);
    FIRST_EVAL_CALLBACK_LOGGED.store(false, Ordering::SeqCst);
    Ok(my_generation)
}

#[tauri::command]
pub fn player_set_bounds(
    state: tauri::State<'_, PlayerState>,
    bounds: PlayerBounds,
) -> Result<(), String> {
    validate_bounds(&bounds)?;
    let webview = { state.lock().webview.clone() };
    if let Some(wv) = webview {
        wv.set_position(LogicalPosition::new(bounds.x, bounds.y))
            .map_err(|e| format!("player_set_bounds position: {e}"))?;
        wv.set_size(LogicalSize::new(bounds.width, bounds.height))
            .map_err(|e| format!("player_set_bounds size: {e}"))?;
    }
    Ok(())
}

#[tauri::command]
pub fn player_close(
    state: tauri::State<'_, PlayerState>,
    generation: Option<u64>,
) -> Result<(), String> {
    // Atomic conditional close: compare-and-increment inside ONE Inner lock
    // guard. A newer player_open bumping the generation between a separate
    // check and bump could previously be closed by this stale conditional
    // close; now the decision, the invalidation bump, and the take all
    // happen under the same guard. Absent generation (force, page-unmount)
    // also bumps within the same guard.
    let (stop, webview, handle) = {
        let mut inner = state.lock();
        if !should_close(inner.generation, generation) {
            return Ok(());
        }
        inner.generation += 1;
        close_existing_locked(&mut inner)
    };
    shutdown_taken(&stop, &webview, handle);
    Ok(())
}

#[tauri::command]
pub fn player_control(
    state: tauri::State<'_, PlayerState>,
    action: String,
    value: Option<f64>,
) -> Result<(), String> {
    const ACTIONS: [&str; 6] = ["play", "pause", "toggle", "seek", "fullscreen", "mute"];
    if !ACTIONS.contains(&action.as_str()) {
        return Err(format!("unknown player control action: {action}"));
    }
    if action == "seek" {
        match value {
            Some(v) if v.is_finite() => {}
            _ => return Err("seek requires a finite value".to_string()),
        }
    }
    let value_js = match value {
        Some(v) if v.is_finite() => {
            serde_json::to_string(&v).unwrap_or_else(|_| "null".to_string())
        }
        _ => "null".to_string(),
    };
    let action_js = serde_json::to_string(&action).unwrap_or_else(|_| "\"\"".to_string());
    let js = format!(
        "window.postMessage({{type:\"sb-control\",action:{action_js},value:{value_js}}},\"*\");"
    );
    let webview = { state.lock().webview.clone() };
    let wv = webview.ok_or_else(|| "no player webview".to_string())?;
    wv.eval(js).map_err(|e| format!("player_control eval: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_hosts_list_is_ported() {
        assert!(
            BLOCKED_HOSTS.len() > 150,
            "expected >150 blocked hosts, got {}",
            BLOCKED_HOSTS.len()
        );
        assert!(BLOCKED_HOSTS.contains(&"*://*.doubleclick.net/*"));
    }

    #[test]
    fn host_is_blocked_matches_exact_and_wildcard() {
        assert!(host_is_blocked("doubleclick.net"));
        assert!(host_is_blocked("www.doubleclick.net"));
        assert!(host_is_blocked("www.google-analytics.com"));
        assert!(host_is_blocked("stats.google-analytics.com"));
        assert!(!host_is_blocked("example.com"));
        assert!(!host_is_blocked("notdoubleclick.net"));
        assert!(!host_is_blocked("doubleclick.net.evil.com"));
    }

    #[test]
    fn parse_drain_item_maps_media_and_progress() {
        let media = parse_drain_item(&json!({
            "event": "media",
            "url": "https://cdn.example.com/master.m3u8",
            "pageUrl": "https://embed.example.com/movie/1",
            "refererGuess": "https://embed.example.com/",
            "userAgent": "TestUA"
        }));
        assert_eq!(
            media,
            DrainItem::Media {
                url: "https://cdn.example.com/master.m3u8".to_string(),
                kind: "m3u8".to_string(),
                page_url: "https://embed.example.com/movie/1".to_string(),
                referer_guess: "https://embed.example.com/".to_string(),
                user_agent: "TestUA".to_string(),
                lang: String::new(),
            }
        );
        let progress = parse_drain_item(&json!({
            "event": "progress",
            "currentTime": 12.5,
            "duration": 3661.0,
            "paused": false
        }));
        assert_eq!(
            progress,
            DrainItem::Progress {
                current_time: 12.5,
                duration: 3661.0,
                paused: false
            }
        );
        assert_eq!(parse_drain_item(&json!({"event": "load"})), DrainItem::Load);
        assert_eq!(
            parse_drain_item(&json!({"event": "blocked", "host": "ads.example.com"})),
            DrainItem::Blocked {
                host: "ads.example.com".to_string()
            }
        );
    }

    #[test]
    fn parse_drain_item_maps_gamepad_exit() {
        assert_eq!(
            parse_drain_item(&json!({"event": "gamepad-exit"})),
            DrainItem::GamepadExit
        );
    }

    #[test]
    fn hook_js_includes_gamepad_player_for_player_and_pip() {
        for pip in [false, true] {
            let hook = hook_js_with_hosts(pip, true);
            assert!(
                hook.contains("__gamepadControlsInjected"),
                "gamepad script must be injected (pip={pip})"
            );
            assert!(hook.contains("0.45"), "deadzone constant pinned (pip={pip})");
            assert!(hook.contains("420"), "repeat delay constant pinned (pip={pip})");
            assert!(hook.contains("140"), "repeat rate constant pinned (pip={pip})");
            assert!(hook.contains("gamepad-exit"), "exit queue item pinned (pip={pip})");
            assert!(hook.contains("__sb_q"), "drain queue pinned (pip={pip})");
        }
        assert!(GAMEPAD_PLAYER_JS.contains("__gamepadControlsCleanup"));
    }

    #[test]
    fn hook_js_omits_gamepad_when_disabled_both_variants() {
        for pip in [false, true] {
            let hook = hook_js_with_hosts(pip, false);
            assert!(
                !hook.contains("__gamepadControlsInjected"),
                "disabled setting must omit in-player gamepad (pip={pip})"
            );
            assert!(
                hook.contains("__sb_q"),
                "base hook queue must remain when disabled (pip={pip})"
            );
        }
    }

    #[test]
    fn gamepad_settings_load_defaults_and_roundtrip() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "streambert_gamepad_settings_test_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gamepad-settings.json");
        // Missing file -> default true.
        assert!(load_gamepad_enabled(&path));
        // Corrupt file -> default true.
        fs::write(&path, "not json").unwrap();
        assert!(load_gamepad_enabled(&path));
        // Wrong shape -> default true.
        fs::write(&path, "{\"enabled\":\"yes\"}").unwrap();
        assert!(load_gamepad_enabled(&path));
        // Roundtrip through save.
        save_gamepad_enabled(&path, false).unwrap();
        assert!(!load_gamepad_enabled(&path));
        let state = GamepadSettingsState::new(path.clone());
        assert!(!state.enabled());
        state.set(true).unwrap();
        assert!(state.enabled());
        assert!(load_gamepad_enabled(&path));
        state.set(false).unwrap();
        assert!(!load_gamepad_enabled(&path));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gamepad_settings_concurrent_set_keeps_file_and_memory_in_sync() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "streambert_gamepad_settings_concurrent_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gamepad-settings.json");
        let state = Arc::new(GamepadSettingsState::new(path.clone()));
        let mut handles = Vec::new();
        for i in 0..8u32 {
            let shared = Arc::clone(&state);
            handles.push(std::thread::spawn(move || {
                for n in 0..25u32 {
                    shared.set((i + n) % 2 == 0).unwrap();
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        assert_eq!(state.enabled(), load_gamepad_enabled(&path));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_drain_envelope_handles_quoted_callback_string() {
        let inner = json!({"q": [{"event": "load"}]}).to_string();
        let quoted = serde_json::to_string(&inner).unwrap();
        let (items, _) = parse_drain_envelope(&quoted);
        assert_eq!(items.len(), 1);
        assert_eq!(parse_drain_item(&items[0]), DrainItem::Load);
    }

    #[test]
    fn sanitize_strips_controls_and_rejects_non_http() {
        let meta = sanitize_stream_meta(
            "https://ref.example.com/a\u{000d}\u{000a}b",
            "ftp://origin.example.com",
            "UA\u{0001}agent",
        );
        assert_eq!(meta.referer, "https://ref.example.com/ab");
        assert_eq!(meta.origin, "");
        assert_eq!(meta.user_agent, "UAagent");
        let long = "x".repeat(3000);
        assert_eq!(clean_header(&long, 2048).chars().count(), 2048);
        assert_eq!(
            origin_of("https://embed.example.com:8443/movie/1"),
            "https://embed.example.com:8443"
        );
    }

    #[test]
    fn subtitle_lang_extraction_matches_upstream_cases() {
        assert_eq!(
            extract_subtitle_lang("https://x.example.com/subs/movie_en.vtt"),
            "en"
        );
        assert_eq!(
            extract_subtitle_lang("https://x.example.com/en/movie.vtt"),
            "en"
        );
        assert_eq!(
            extract_subtitle_lang("https://x.example.com/movie.vtt?lang=fr"),
            "fr"
        );
        assert_eq!(
            extract_subtitle_lang("https://x.example.com/movie.vtt"),
            "unknown"
        );
    }

    #[test]
    fn navigation_policy_cases() {
        let allowed = [
            "https://vidfast.vc/movie/550",
            "http://example.com/embed",
            "about:blank",
            "about:srcdoc",
            "blob:https://vidfast.vc/9f1c0e00-0000-0000-0000-000000000000",
            "data:text/html,<p>hi</p>",
        ];
        for url in allowed {
            let parsed = tauri::Url::parse(url).unwrap();
            assert!(navigation_allowed(&parsed), "expected allow: {url}");
        }
        let denied = [
            "https://ads.doubleclick.net/pagead.js",
            "https://www.google-analytics.com/collect",
            "file:///etc/passwd",
            "ftp://example.com/file",
        ];
        for url in denied {
            let parsed = tauri::Url::parse(url).unwrap();
            assert!(!navigation_allowed(&parsed), "expected deny: {url}");
        }
        // Decision reasons stay attached for the debug navigation log.
        let blocked = tauri::Url::parse("https://stats.g.doubleclick.net/x").unwrap();
        assert_eq!(navigation_decision(&blocked), (false, "blocked host"));
    }

    #[test]
    fn tweaks_record_guards_generation_and_host() {
        let state = PlayerState::new();
        state.lock().tweaks_opened_host = Some("aether.ist".to_string());
        record_tweaks_url(&state, 0, "https://ads.example.com/x");
        assert_eq!(state.tweaks_url(), None, "cross-host Finished rejected");
        record_tweaks_url(&state, 0, "https://sub.aether.ist/m/1");
        assert_eq!(
            state.tweaks_url().as_deref(),
            Some("https://sub.aether.ist/m/1")
        );
        record_tweaks_url(&state, 99, "https://aether.ist/other");
        assert_eq!(
            state.tweaks_url().as_deref(),
            Some("https://sub.aether.ist/m/1"),
            "stale generation ignored"
        );
        record_tweaks_url(&state, 0, "https://www.aether.ist/m/2");
        assert_eq!(
            state.tweaks_url().as_deref(),
            Some("https://www.aether.ist/m/2")
        );
    }

    #[test]
    fn generation_bump_supersedes_older_open() {
        let state = PlayerState::new();
        let first = bump_generation(&state);
        let second = bump_generation(&state);
        assert!(second > first);
        assert_eq!(
            close_existing(&state, Some(first)),
            Err("superseded".to_string())
        );
        assert!(close_existing(&state, Some(second)).is_ok());
    }

    #[test]
    fn close_existing_clears_meta_and_blocked_count() {
        let state = PlayerState::new();
        {
            let mut inner = state.lock();
            inner.meta.insert(
                "https://cdn.example.com/a.m3u8".to_string(),
                sanitize_stream_meta("https://ref.example.com/", "https://ref.example.com", "UA"),
            );
            inner
                .meta_order
                .push_back("https://cdn.example.com/a.m3u8".to_string());
            inner.blocked_count = 7;
        }
        close_existing(&state, None).unwrap();
        let inner = state.lock();
        assert!(inner.meta.is_empty());
        assert!(inner.meta_order.is_empty());
        assert_eq!(inner.blocked_count, 0);
    }

    #[test]
    fn conditional_close_decision() {
        assert!(should_close(7, None));
        assert!(should_close(7, Some(7)));
        assert!(!should_close(7, Some(6)));
        assert!(!should_close(7, Some(8)));
    }

    #[test]
    fn count_progress_items_counts_only_progress() {
        let items = vec![
            json!({"event": "progress", "currentTime": 1.0, "duration": 100.0, "paused": false}),
            json!({"event": "load"}),
            json!({"event": "progress", "currentTime": 2.0, "duration": 100.0, "paused": false}),
            json!({"event": "media", "url": "https://cdn.example.com/a.m3u8"}),
        ];
        assert_eq!(count_progress_items(&items), 2);
        assert_eq!(count_progress_items(&[]), 0);
    }

    #[test]
    fn parse_drain_envelope_snapshot_tolerant() {
        let inner = json!({"q": [{"event": "load"}], "snap": {"vids": 2, "ct": 12.5, "dur": 3661.0, "paused": false, "rs": 3, "vis": "visible"}}).to_string();
        let quoted = serde_json::to_string(&inner).unwrap();
        let (items, snap) = parse_drain_envelope(&quoted);
        assert_eq!(items.len(), 1);
        assert_eq!(
            snap,
            DrainSnap {
                vids: Some(2),
                ct: Some(12.5),
                dur: Some(3661.0),
                paused: Some(false),
                rs: Some(3),
                vis: Some("visible".to_string()),
            }
        );
        let (items2, snap2) = parse_drain_envelope(&json!({"q": []}).to_string());
        assert!(items2.is_empty());
        assert_eq!(snap2, DrainSnap::default());
        let (_, partial) = parse_drain_envelope(&json!({"q": [], "snap": {"vids": 1}}).to_string());
        assert_eq!(partial.vids, Some(1));
        assert_eq!(partial.ct, None);
    }
}
