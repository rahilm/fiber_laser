//! Self-contained phone-friendly HTML monitor page (read-only, nonce CSP).
//!
//! Mirrors `rebuild/rslaser/web/page.py`.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::snapshot::esc;

pub const LABEL_IDS: &[&str] = &[
    "web.title",
    "web.state",
    "web.job",
    "web.sheet",
    "web.progress",
    "web.elapsed",
    "web.eta",
    "web.alarms",
    "web.no_alarms",
    "web.remedy",
    "web.queue",
    "web.updated",
    "web.readonly",
    "web.offline",
    "web.stale",
    "web.speed",
    "web.power",
    "web.position",
];

fn default_label(key: &str) -> &'static str {
    match key {
        "web.title" => "rslaser monitor",
        "web.state" => "State",
        "web.job" => "Job",
        "web.sheet" => "Sheet",
        "web.progress" => "Progress",
        "web.elapsed" => "elapsed",
        "web.eta" => "ETA",
        "web.alarms" => "Alarms",
        "web.no_alarms" => "No active alarms",
        "web.remedy" => "Remedy",
        "web.queue" => "Queue",
        "web.updated" => "Updated",
        "web.readonly" => "read-only",
        "web.offline" => "No connection to the machine PC",
        "web.stale" => "stale",
        "web.speed" => "Speed",
        "web.power" => "Power",
        "web.position" => "Position",
        _ => "",
    }
}

/// Build the label map from English defaults plus optional snapshot overrides.
pub fn labels(overrides: Option<&Value>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for &k in LABEL_IDS {
        out.insert(k.to_string(), default_label(k).to_string());
    }
    if let Some(Value::Object(map)) = overrides {
        for (k, v) in map {
            if out.contains_key(k) {
                let s = match v {
                    Value::String(s) => s.clone(),
                    Value::Null => String::new(),
                    other => other.to_string(),
                };
                if !s.is_empty() {
                    out.insert(k.clone(), s);
                }
            }
        }
    }
    out
}

const CSS: &str = "\
:root{--bg:#fafafa;--fg:#212121;--card:#fff;--mute:#616161;--line:#e0e0e0}\
@media (prefers-color-scheme:dark){:root{--bg:#121212;--fg:#eee;--card:#1e1e1e;--mute:#aaa;--line:#333}}\
*{box-sizing:border-box}body{margin:0;font:16px/1.4 system-ui,sans-serif;background:var(--bg);color:var(--fg)}\
header{padding:12px 16px;font-weight:600;display:flex;justify-content:space-between;align-items:center}\
main{padding:0 12px 24px;display:grid;gap:12px;max-width:900px;margin:auto}\
.card{background:var(--card);border:1px solid var(--line);border-radius:10px;padding:12px 14px}\
#state{font-size:28px;font-weight:700;border-radius:10px;padding:14px 16px;color:#fff;background:#616161}\
#state small{display:block;font-size:15px;font-weight:400;opacity:.9}\
.st-running{background:#2e7d32!important}.st-hold{background:#ff8f00!important;color:#000!important}\
.st-fault,.st-alarm{background:#b71c1c!important}.st-ready{background:#1565c0!important}\
.bar{height:22px;background:var(--line);border-radius:11px;overflow:hidden}\
.bar>div{height:100%;background:#2e7d32;width:0}\
.row{display:flex;justify-content:space-between;gap:8px;flex-wrap:wrap}\
.mute{color:var(--mute)}h2{font-size:15px;margin:0 0 6px;color:var(--mute);text-transform:uppercase}\
ul{margin:0;padding-left:18px}li{margin:4px 0}.alarm{color:#c62828;font-weight:600}\
img{width:100%;height:auto;background:#fff;border-radius:6px}\
footer{font-size:13px;color:var(--mute);text-align:center;padding:8px}";

/// Encode JSON safely for embedding inside an inline `<script>` tag.
fn script_json(value: &Value) -> String {
    serde_json::to_string(value)
        .unwrap_or_else(|_| "null".to_string())
        .replace('<', "\\u003c")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// Render the self-contained HTML monitor page with nonce'd style and script.
pub fn render_page(snapshot: &Value, token: &str, nonce: &str, refresh_s: f64) -> String {
    let l = labels(snapshot.get("labels"));
    let labels_val = serde_json::to_value(&l).unwrap_or(Value::Object(Default::default()));
    let tok_json = script_json(&Value::String(token.to_string()));
    let labels_json = script_json(&labels_val);
    let refresh = (refresh_s.round_ties_even() as i64).max(1);

    let js = format!(
        "const T={tok_json}, L={labels_json}, R={refresh};\
function fmt(s){{if(s==null||s<0)return'-';s=Math.round(s);const h=Math.floor(s/3600),m=Math.floor(s%3600/60),x=s%60;\
return (h?h+':'+String(m).padStart(2,'0'):m)+':'+String(x).padStart(2,'0');}}\
function txt(id,v){{const e=document.getElementById(id);if(e)e.textContent=v==null?'':v;}}\
function li(ul,items){{ul.replaceChildren();for(const it of items){{const l=document.createElement('li');\
if(it.cls)l.className=it.cls;l.textContent=it.text;ul.appendChild(l);}}}}\
async function tick(){{\
try{{const r=await fetch('status.json?t='+encodeURIComponent(T),{{cache:'no-store'}});\
if(!r.ok)throw new Error(r.status);const s=await r.json();\
const st=document.getElementById('state');st.className='st-'+(s.kind||'offline');\
st.firstChild.textContent=(s.icon?s.icon+' ':'')+(s.state||'');txt('reason',s.reason||'');\
txt('job',s.job||'-');txt('sheet',s.sheet||'-');\
const p=Math.max(0,Math.min(1,s.progress||0));document.getElementById('pbar').style.width=(p*100).toFixed(1)+'%';\
txt('pct',(p*100).toFixed(0)+' %');txt('elapsed',fmt(s.elapsed_s));txt('eta',fmt(s.eta_s));\
txt('speed',s.speed||'-');txt('power',s.power||'-');txt('pos',s.position||'-');\
const al=s.alarms||[];li(document.getElementById('alarms'),al.length?al.map(a=>({{cls:'alarm',\
text:a.text+(a.remedy?' — '+L['web.remedy']+': '+a.remedy:'')}})):[{{text:L['web.no_alarms']}}]);\
li(document.getElementById('queue'),(s.queue||[]).map(q=>({{text:q}})));\
const age=(Date.now()/1000)-(s.published||0);\
txt('upd',L['web.updated']+' '+new Date((s.published||0)*1000).toLocaleTimeString()+(age>10?' — '+L['web.stale']:''));\
if(s.sheet_rev!==window._rev){{window._rev=s.sheet_rev;document.getElementById('svg').src='sheet.svg?t='+encodeURIComponent(T)+'&r='+s.sheet_rev;}}\
}}catch(e){{const st=document.getElementById('state');st.className='st-offline';st.firstChild.textContent=L['web.offline'];}}\
setTimeout(tick,R*1000);}}\
tick();"
    );

    let g = |k: &str| esc(l.get(k).map(String::as_str).unwrap_or(""));
    let lang = esc(snapshot.get("lang").and_then(Value::as_str).unwrap_or("en"));
    let state_txt = esc(snapshot
        .get("state")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("..."));
    let nonce_e = esc(nonce);

    format!(
        "<!doctype html>\n\
<html lang=\"{lang}\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<meta name=\"referrer\" content=\"no-referrer\">\
<title>{title}</title><style nonce=\"{nonce_e}\">{CSS}</style></head>\
<body><header><span>{title}</span><span class=\"mute\">{readonly}</span></header>\
<main>\
<div id=\"state\" class=\"st-offline\">{state_txt}<small id=\"reason\"></small></div>\
<div class=\"card\"><div class=\"row\"><span>{job}: <b id=\"job\">-</b></span>\
<span>{sheet}: <b id=\"sheet\">-</b></span></div>\
<div class=\"bar\" aria-label=\"{progress}\"><div id=\"pbar\"></div></div>\
<div class=\"row\"><span id=\"pct\">0 %</span><span>{elapsed} <b id=\"elapsed\">-</b></span>\
<span>{eta} <b id=\"eta\">-</b></span></div>\
<div class=\"row mute\"><span>{speed} <span id=\"speed\">-</span></span>\
<span>{power} <span id=\"power\">-</span></span><span>{position} <span id=\"pos\">-</span></span></div></div>\
<div class=\"card\"><h2>{alarms}</h2><ul id=\"alarms\"></ul></div>\
<div class=\"card\"><img id=\"svg\" alt=\"{sheet}\"></div>\
<div class=\"card\"><h2>{queue}</h2><ul id=\"queue\"></ul></div>\
</main><footer id=\"upd\"></footer>\
<script nonce=\"{nonce_e}\">{js}</script></body></html>\n",
        title = g("web.title"),
        readonly = g("web.readonly"),
        job = g("web.job"),
        sheet = g("web.sheet"),
        progress = g("web.progress"),
        elapsed = g("web.elapsed"),
        eta = g("web.eta"),
        speed = g("web.speed"),
        power = g("web.power"),
        position = g("web.position"),
        alarms = g("web.alarms"),
        queue = g("web.queue"),
    )
}
