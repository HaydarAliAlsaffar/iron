// Reader mode (QoL E5). Two page scripts and one page builder; nothing here runs unless a page just
// finished loading (the cheap check) or Ali asks for the reader (the extract).
//
// The page is never trusted and its markup is never reused. `EXTRACT_JS` runs in Iron's private
// content world and hands back plain data (a JSON list of blocks: text, links, image addresses). The
// Rust side below checks every piece and builds NEW html from it: every text is escaped, only a short
// list of tags exists, and the only attributes are href (http or https), src and alt (http or https),
// and fixed ones Iron writes itself. A script, an event handler, a javascript: or data: address cannot
// come through, because nothing is copied: it is rebuilt.
use crate::mac::devtools::escape;
use serde::Deserialize;
use tauri::{AppHandle, Url};

static APP: std::sync::OnceLock<AppHandle> = std::sync::OnceLock::new();

pub fn init(app: &AppHandle) {
    let _ = APP.set(app.clone());
}

/// Esc was pressed with the keyboard in a page (mac.rs's event monitor). True if the shown tab is a reader view: it
/// goes back to its page and the monitor swallows the key. One lock and a scan of the tab list otherwise.
pub fn esc() -> bool {
    APP.get().is_some_and(crate::tabs::reader_esc)
}

/// The cheap "looks like an article" check, run once when a page finishes loading: some one parent
/// holds at least 600 characters in paragraphs of 80 or more. At most 400 paragraphs are looked at. Runs in the page's own
/// world (cheap in memory); a page can fake its answer, which only shows or hides a button.
pub const CHECK_JS: &str = r"(function(){try{var ps=document.getElementsByTagName('p'),m=new Map(),best=0;
for(var i=0;i<ps.length&&i<400;i++){var n=(ps[i].textContent||'').trim().length;if(n<80)continue;
var k=ps[i].parentNode,s=(m.get(k)||0)+n;m.set(k,s);if(s>best)best=s;}
return best>=600?'y':'n';}catch(_){return 'n';}})()";

/// The extractor: picks the main container (the parent, or grandparent at half weight, with the most
/// paragraph text; the enclosing <article> if there is one), walks it and returns JSON text:
/// {title, byline, blocks:[{t:'h',l,r} {t:'p',r} {t:'q',r} {t:'ul'|'ol',items:[r]} {t:'pre',x} {t:'img',src,alt}]}
/// where a run `r` is a list of strings and [text, address] pairs. Page data only: Rust checks it all.
/// shortcut: tables, video and comments are left out; a page that builds its text with script after
/// load is read as it stands when asked.
pub const EXTRACT_JS: &str = r##"(function(){try{
var SKIP={SCRIPT:1,STYLE:1,NOSCRIPT:1,FORM:1,IFRAME:1,NAV:1,ASIDE:1,FOOTER:1,BUTTON:1,SVG:1,CANVAS:1,VIDEO:1,AUDIO:1,OBJECT:1,EMBED:1,TEMPLATE:1,SELECT:1,INPUT:1,TEXTAREA:1,DIALOG:1,TABLE:1};
var NOISE=/(^|[\s_-])(comments?|sidebar|share|sharing|social|related|promo|advert|ads?|newsletter|subscribe|cookie|byline|breadcrumbs?|toc|editsection|mw-editsection|navbox|hatnote)([\s_-]|$)/i;
var left=300000,seen=0,MAXSEEN=50000,MAXDEPTH=40;
function cls(e){var c=e.className;return (typeof c==='string'?c:'')+' '+(e.id||'');}
function hid(e){if(e.hidden||e.getAttribute('aria-hidden')==='true')return true;var s=getComputedStyle(e);return s.display==='none'||s.visibility==='hidden';}
function bad(e){return SKIP[e.tagName]||NOISE.test(cls(e))||(e.tagName==='SUP'&&/reference/.test(cls(e)))||hid(e);}
var ps=document.getElementsByTagName('p'),sc=new Map(),best=null,top=0;
for(var i=0;i<ps.length&&i<2000;i++){var p=ps[i],n=(p.textContent||'').trim().length;if(n<25)continue;
var a=p.parentElement;if(!a)continue;sc.set(a,(sc.get(a)||0)+n);var g=a.parentElement;if(g)sc.set(g,(sc.get(g)||0)+n/2);}
sc.forEach(function(v,k){if(v>top){top=v;best=k;}});
if(!best)return '';
var art=best.closest('article');if(art)best=art;
var h1=best.querySelector('h1')||document.querySelector('h1');
var title=((h1?h1.textContent.slice(0,2000):document.title.slice(0,2000))||'').replace(/\s+/g,' ').trim().slice(0,300);
var by=document.querySelector('[rel~=author],[itemprop=author],.byline,[class*=byline]');
var byline=by?(by.textContent||'').slice(0,500).replace(/\s+/g,' ').trim():'';
if(!byline){var mm=document.querySelector('meta[name=author]');byline=mm?(mm.content||'').trim():'';}
if(byline.length>100)byline='';
var out=[],chars=0;
function runs(el){var r=[];
function put(s){if(left<=0)return;s=s.slice(0,Math.min(left,20000)).replace(/\s+/g,' ');if(!s)return;left-=s.length;if(typeof r[r.length-1]==='string')r[r.length-1]+=s;else r.push(s);}
function w(n,d){if(d>60)return;for(var c=n.firstChild;c&&left>0&&++seen<MAXSEEN;c=c.nextSibling){if(c.nodeType===3)put(c.data);
else if(c.nodeType===1){var T=c.tagName;if(SKIP[T]||T==='IMG'||T==='FIGURE'||(T==='SUP'&&/reference/.test(cls(c)))||hid(c)||NOISE.test(cls(c)))continue;
if(T==='BR')put(' ');
else if(T==='A'&&typeof c.href==='string'&&/^https?:/i.test(c.href)&&(c.textContent||'').trim()){var t=(c.textContent||'').slice(0,2000).replace(/\s+/g,' ');if(c.href.length<=2000&&left>0){left-=t.length;r.push([t,c.href]);}else put(t);}
else w(c,d+1);}}}
w(el,0);return r;}
function size(r){var n=0;r.forEach(function(x){n+=(typeof x==='string'?x:x[0]).trim().length;});return n;}
function add(b,n){if(out.length>=1500||chars>300000)return;chars+=n;out.push(b);}
var BLOCKS='p,h1,h2,h3,h4,h5,h6,ul,ol,blockquote,pre,img,figure,div,section,article';
function walk(el,d){if(d>MAXDEPTH)return;for(var c=el.firstElementChild;c&&out.length<1500&&chars<300000&&left>0&&++seen<MAXSEEN;c=c.nextElementSibling){
var T=c.tagName;if(bad(c))continue;var r,n;
if(/^H[1-6]$/.test(T)){r=runs(c);n=size(r);if(n&&!(T==='H1'&&(c.textContent||'').slice(0,2000).replace(/\s+/g,' ').trim()===title))add({t:'h',l:+T[1],r:r},n);}
else if(T==='P'||T==='FIGCAPTION'){r=runs(c);n=size(r);if(n)add({t:'p',r:r},n);}
else if(T==='BLOCKQUOTE'){r=runs(c);n=size(r);if(n)add({t:'q',r:r},n);}
else if(T==='UL'||T==='OL'){var items=[],tot=0;for(var li=c.firstElementChild;li&&items.length<200&&left>0;li=li.nextElementSibling){if(li.tagName!=='LI'||bad(li))continue;var lr=runs(li),ln=size(lr);if(ln){items.push(lr);tot+=ln;}}if(items.length)add({t:T.toLowerCase(),items:items},tot);}
else if(T==='PRE'){var x=(c.textContent||'').slice(0,Math.min(left,20000));left-=x.length;if(x.trim())add({t:'pre',x:x},x.length);}
else if(T==='IMG'||T==='PICTURE'){var im=T==='IMG'?c:c.querySelector('img');var s=im&&(im.currentSrc||im.src);
if(s&&s.length<=2000&&/^https?:/i.test(s)){var rc=im.getBoundingClientRect();if(rc.width>=50&&rc.height>0&&getComputedStyle(im).opacity!=='0')add({t:'img',src:s,alt:(im.alt||'').slice(0,300)},50);}}
else if(c.querySelector(BLOCKS))walk(c,d+1);
else{r=runs(c);n=size(r);if(n>=20)add({t:'p',r:r},n);}}}
walk(best,0);
var s=JSON.stringify({title:title,byline:byline,blocks:out});return s.length>3e6?'':s;
}catch(_){return '';}})()"##;

/// Longest answer from the page that is read at all, and the limits on what is built from it.
const MAX_JSON: usize = 3_000_000;
const MAX_BLOCKS: usize = 1500;
const MAX_CHARS: usize = 300_000;
const MAX_IMGS: usize = 60;
const MAX_ITEMS: usize = 200;
const MAX_RUNS: usize = 400;

#[derive(Deserialize)]
#[serde(untagged)]
enum Run {
    Text(String),
    Link(String, String),
}

#[derive(Deserialize)]
struct Block {
    t: String,
    l: Option<u8>,
    r: Option<Vec<Run>>,
    items: Option<Vec<Vec<Run>>>,
    x: Option<String>,
    src: Option<String>,
    alt: Option<String>,
}

#[derive(Deserialize)]
struct Article {
    title: Option<String>,
    byline: Option<String>,
    blocks: Vec<Block>,
}

/// An address that may go into the reader: http or https, no user name or password.
fn web(s: &str) -> Option<Url> {
    let u = Url::parse(s.trim()).ok()?;
    (matches!(u.scheme(), "http" | "https") && u.username().is_empty() && u.password().is_none() && u.host_str().is_some()).then_some(u)
}

/// What is left of the text budget; every piece of page text goes through `take`.
struct Budget(usize);

impl Budget {
    fn take(&mut self, s: &str) -> String {
        let out: String = s.chars().take(self.0).collect();
        self.0 -= out.chars().count();
        out
    }
}

fn runs(rs: &[Run], b: &mut Budget) -> String {
    let mut out = String::new();
    for r in rs.iter().take(MAX_RUNS) {
        match r {
            Run::Text(t) => out.push_str(&escape(&b.take(t))),
            Run::Link(t, h) => match web(h) {
                Some(u) => out.push_str(&format!("<a href=\"{}\" rel=\"noreferrer noopener\">{}</a>", escape(u.as_str()), escape(&b.take(t)))),
                None => out.push_str(&escape(&b.take(t))),
            },
        }
    }
    out
}

/// The reader page for `json` (what `EXTRACT_JS` answered), read at `url`. None if the answer is
/// not what the script makes or has no paragraph worth reading. The policy allows no script and no
/// frame; images come from http and https only, with no referrer sent.
pub fn reader_page(json: &str, url: &str) -> Option<String> {
    if json.len() > MAX_JSON {
        return None;
    }
    let art: Article = serde_json::from_str(json).ok()?;
    let mut b = Budget(MAX_CHARS);
    let (mut body, mut paras, mut imgs) = (String::new(), 0, 0);
    for blk in art.blocks.iter().take(MAX_BLOCKS) {
        match blk.t.as_str() {
            "h" => {
                let h = runs(blk.r.as_deref().unwrap_or(&[]), &mut b);
                let l = blk.l.unwrap_or(2).clamp(2, 6);
                if !h.trim().is_empty() {
                    body.push_str(&format!("<h{l}>{h}</h{l}>"));
                }
            }
            t @ ("p" | "q") => {
                let p = runs(blk.r.as_deref().unwrap_or(&[]), &mut b);
                if p.trim().is_empty() {
                    continue;
                }
                paras += usize::from(p.chars().count() >= 80);
                body.push_str(&if t == "q" { format!("<blockquote><p>{p}</p></blockquote>") } else { format!("<p>{p}</p>") });
            }
            t @ ("ul" | "ol") => {
                let items: String = blk.items.iter().flatten().take(MAX_ITEMS).map(|i| runs(i, &mut b)).filter(|s| !s.trim().is_empty()).map(|s| format!("<li>{s}</li>")).collect();
                if !items.is_empty() {
                    body.push_str(&format!("<{t}>{items}</{t}>"));
                }
            }
            "pre" => {
                let x = escape(&b.take(blk.x.as_deref().unwrap_or("")));
                if !x.trim().is_empty() {
                    body.push_str(&format!("<pre>{x}</pre>"));
                }
            }
            "img" if imgs < MAX_IMGS => {
                if let Some(u) = blk.src.as_deref().and_then(web) {
                    imgs += 1;
                    let alt: String = escape(&b.take(blk.alt.as_deref().unwrap_or("")));
                    body.push_str(&format!("<img src=\"{}\" alt=\"{alt}\" referrerpolicy=\"no-referrer\">", escape(u.as_str())));
                }
            }
            _ => {}
        }
    }
    if paras == 0 {
        return None;
    }
    let title = escape(&art.title.unwrap_or_default().chars().take(300).collect::<String>());
    let by = escape(&art.byline.unwrap_or_default().chars().take(100).collect::<String>());
    let host = web(url).and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default();
    let by = if by.trim().is_empty() { String::new() } else { format!("<p class=\"by\">{by}</p>") };
    Some(format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"referrer\" content=\"no-referrer\"><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'; img-src http: https:\"><title>{title}</title><style>{CSS}</style></head><body><article><p class=\"site\">{}</p><h1>{title}</h1>{by}{body}</article></body></html>",
        escape(&host)
    ))
}

const CSS: &str = "html{background:#fbfaf7;color:#222}body{margin:0;padding:48px 20px 96px;font:20px/1.65 ui-serif,Charter,Georgia,serif}article{max-width:680px;margin:0 auto}h1{font-size:2em;line-height:1.2;margin:.2em 0 .4em}h2,h3,h4,h5,h6{line-height:1.3;margin:1.6em 0 .4em}p{margin:0 0 1em}.site,.by{font:14px/1.4 -apple-system,system-ui,sans-serif;color:#777;margin:0 0 .6em}a{color:#1a5fb4}img{max-width:100%;height:auto;display:block;margin:1.2em 0}blockquote{margin:1em 0;padding-left:1em;border-left:3px solid #ccc;color:#555}pre{overflow-x:auto;padding:12px;background:#0000000d;font:14px/1.5 ui-monospace,Menlo,monospace}li{margin:.3em 0}@media(prefers-color-scheme:dark){html{background:#1c1c1e;color:#e2e2e2}a{color:#78aeed}blockquote{border-color:#555;color:#aaa}pre{background:#ffffff14}.site,.by{color:#999}}";

#[cfg(test)]
mod tests {
    use super::reader_page;

    const LONG: &str = "A paragraph long enough to count as something worth reading in a reader view, more than eighty chars.";

    fn page(blocks: &str) -> String {
        reader_page(&format!("{{\"title\":\"T\",\"byline\":\"\",\"blocks\":[{{\"t\":\"p\",\"r\":[\"{LONG}\"]}},{blocks}]}}"), "https://a.test/x").expect("a page")
    }

    #[test]
    fn script_and_handlers_are_text() {
        let p = page(r#"{"t":"p","r":["<script>alert(1)</script><img src=x onerror=alert(2)>"]}"#);
        assert!(!p.contains("<script") && !p.contains("<img"));
        assert!(p.contains("&lt;script&gt;alert(1)&lt;/script&gt;&lt;img src=x onerror=alert(2)&gt;"));
        assert_eq!(p.matches("onerror=").count(), 1); // only inside the escaped text
    }

    #[test]
    fn bad_addresses_are_dropped() {
        let p = page(
            r#"{"t":"p","r":[["js","javascript:alert(1)"],["data","data:text/html,<b>"],["user","https://u:p@a.test/"],["ok","https://b.test/a?x=\"y"]]},
               {"t":"img","src":"data:image/png;base64,AAAA","alt":"a"},{"t":"img","src":"javascript:1","alt":"b"},{"t":"img","src":"https://i.test/p.png\" onerror=\"x","alt":"c\" onload=\"y"}"#,
        );
        assert!(!p.contains("javascript:") && !p.contains("data:image") && !p.contains("u:p@"));
        assert_eq!(p.matches("<a ").count(), 1);
        assert!(p.contains("<a href=\"https://b.test/a?x=%22y\" rel=\"noreferrer noopener\">ok</a>"));
        assert_eq!(p.matches("<img ").count(), 1);
        assert!(!p.contains("\" onerror=") && !p.contains("\" onload="));
        assert!(p.contains("alt=\"c&quot; onload=&quot;y\""));
    }

    #[test]
    fn nested_tags_and_unknown_blocks_stay_flat() {
        let p = page(r#"{"t":"p","r":["<div><b><i>x</i></b></div>"]},{"t":"iframe","src":"https://e.test/"},{"t":"script","x":"1"},{"t":"ul","items":[["<li>a</li>"],[]]}"#);
        assert!(p.contains("<p>&lt;div&gt;&lt;b&gt;&lt;i&gt;x&lt;/i&gt;&lt;/b&gt;&lt;/div&gt;</p>"));
        assert!(!p.contains("iframe") && !p.contains("<script"));
        assert!(p.contains("<ul><li>&lt;li&gt;a&lt;/li&gt;</li></ul>"));
        assert!(p.contains("default-src 'none'") && !p.contains("script-src"));
    }

    #[test]
    fn huge_input_is_cut_or_refused() {
        assert!(reader_page(&"x".repeat(3_000_001), "https://a.test/").is_none());
        let big = "y".repeat(2_000_000);
        let p = page(&format!("{{\"t\":\"p\",\"r\":[\"{big}\"]}}"));
        assert!(p.len() < 400_000);
        assert!(reader_page("not json", "https://a.test/").is_none());
        assert!(reader_page(r#"{"title":"T","blocks":[{"t":"p","r":["short"]}]}"#, "https://a.test/").is_none());
    }
}
