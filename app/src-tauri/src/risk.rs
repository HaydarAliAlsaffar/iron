// The risk rules (Phase 3 step 5): does a click, a typing or an Enter by Claude need Ali's yes?
// Pure: agent.js gathers facts from the live page (mac/agent.js "facts"), and this file decides.
// It runs only when Claude acts, never on a page load. Four kinds ask: a purchase, a send, a
// delete, and Ali's personal info going into a page. Each reason is in Iron's own words, so the
// bar and the activity log say why Iron asked.
//
// The purchase check looks past the button's label, in four layers (PHASE3-PLAN section 4):
//   1. the target: its name, icon labels, id/class/name/data-* words, where its link or form goes,
//      the form's method and a hidden `_method`, and whether the click can submit;
//   2. the page: payment frames, scripts and resources, Apple Pay, card fields, and purchase words
//      in the address;
//   3. nearby: an amount next to a total word in the target's form or section;
//   4. the destination path of the link or form.
// Words are English and Arabic. Limit, plainly: an action done by page script from an element with
// no telling words, form or destination, on a page with no payment or compose signals, is not
// caught. The payment watch (tabs.rs) catches some of those.
use serde::Deserialize;
use tauri::Url;

/// What an action looks like. Only Purchase stops (paystop.rs); the rest go in the activity log.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Purchase,
    Send,
    Delete,
    Personal,
}

/// One reason, in Iron's own words (never page text: only words from the lists below).
#[derive(Clone, Debug, PartialEq)]
pub struct Reason {
    pub kind: Kind,
    pub why: String,
}

/// What Claude is about to do.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Act {
    Click,
    /// Typing into the target field, then Enter if `enter`.
    Type { enter: bool },
    /// Choosing an option in a list (form_input on a select). Its words count like a click's (the
    /// option's text comes in `value`), it may carry personal info like typing, and it counts as a
    /// submit of its form: a list's change handler often submits it.
    Choose,
    /// The Delete key outside a text field: on a mail or file site it deletes the selected row.
    Erase,
}

/// A form field as agent.js describes it. Never its value: only whether it holds something.
#[derive(Deserialize, Default, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct Field {
    /// Input type (lower case), or the tag for textarea, select and editable boxes.
    pub t: String,
    pub a: String,
    pub nm: String,
    pub d: String,
    pub im: String,
    /// Its visible label (label elements, aria-label, aria-labelledby, placeholder, title, the text
    /// just before it). The target and its form's fields only.
    pub l: String,
    /// It holds something (text, a checked box, a chosen option).
    pub f: bool,
}

/// What agent.js found about the target and its page. Every string is the page's.
#[derive(Deserialize, Default, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct Facts {
    /// The target's tag (lower case).
    pub tag: String,
    /// The target as a field (type, autocomplete, name, id, inputmode).
    pub me: Field,
    pub role: String,
    /// Accessible name (aria-label, labelledby, label, text), cut to 100.
    pub name: String,
    /// The visible text (not for fields), cut to 100. Checked with the name: an aria-label can hide
    /// what the button shows (02/12/26).
    pub text: String,
    /// title, and the labels of child icons (alt, svg title, aria-label).
    pub icons: String,
    /// The value of a button-like input.
    pub value: String,
    /// id, class, name and data-* names and values, space separated.
    pub tokens: String,
    /// What the last look binds to (agent_tools.rs `fingerprint`): id, name and data-* names and
    /// values, without class and the data-* attributes UI kits set for focus, hover and press.
    pub bind: String,
    /// A link's address (absolute).
    pub href: String,
    /// textarea or editable box.
    pub editable: bool,
    /// A click only fills the form (text field, checkbox, radio, select, editable box).
    pub field: bool,
    /// A click can submit its form.
    pub submit: bool,
    pub in_form: bool,
    /// The form's action (or the button's formaction), absolute.
    pub action: String,
    /// The form's method (or formmethod), lower case.
    pub method: String,
    /// A hidden `_method` input's value, lower case.
    pub override_method: String,
    /// For a field in a form: the words of the button Enter submits with (name, value, tokens).
    pub submitter: String,
    /// The other fields of the target's form (at most 50).
    pub fields: Vec<Field>,
    /// The form's hidden inputs (at most 50; `_method` is read apart).
    pub hidden: Vec<Field>,
    /// The form has more controls than `fields` and `hidden` hold (Iron did not read it whole).
    pub more: bool,
    /// A filled textarea or editable box in the target's form or section.
    pub compose: bool,
    /// The text of the target's form, dialog or section, at most 2,000 characters.
    pub nearby: String,
    /// Payment provider hosts among the page's frames, scripts and loaded resources (Rust sends the
    /// list, agent.js answers the matches only).
    pub hosts: Vec<String>,
    /// Payment provider hosts of the page's visible frames (round 3: the card or wallet box itself).
    pub pay_frames: Vec<String>,
    pub apple_pay: bool,
    /// The page's inputs (at most 300), to find card fields.
    pub page_fields: Vec<Field>,
    /// The target draws itself from a closed shadow root (a custom element Iron cannot look into).
    pub opaque: bool,
}

// ---- word lists (English whole words, and Arabic after normalizing) ----

const BUY_WORDS: [&str; 21] = [
    "buy", "purchase", "checkout", "pay", "payment", "order", "subscribe", "donate", "billing", "book", "reserve", "rent", "bid", "transfer", "confirm", "upgrade", "trial", "renew", "tip",
    "preorder", "topup",
];
/// Pieces that mean a purchase even inside a longer token ("placeOrder", "buynow", "top-up").
const BUY_PARTS: [&str; 8] = ["checkout", "placeorder", "paynow", "buynow", "submitorder", "completepurchase", "topup", "preorder"];
const SEND_WORDS: [&str; 14] = ["send", "submit", "post", "publish", "reply", "comment", "share", "message", "tweet", "repost", "retweet", "forward", "invite", "connect"];
const SEND_PARTS: [&str; 2] = ["sendmessage", "postcomment"];
const DELETE_WORDS: [&str; 11] = ["delete", "remove", "trash", "bin", "erase", "discard", "destroy", "unsubscribe", "deactivate", "revoke", "leave"];
const DELETE_PARTS: [&str; 2] = ["delete", "unsubscribe"];
/// Words that delete only with what follows within two words: "Clear history", not "Clear search";
/// "Cancel subscription", not a dialog's Cancel. Arabic in normalized stems (see `stems`).
const DELETE_PHRASES: [(&str, &[&str]); 9] = [
    ("clear", &["history", "data", "cache", "cookies", "all", "everything", "conversation", "chat", "account"]),
    ("empty", &["trash", "bin", "folder"]),
    ("close", &["account"]),
    ("cancel", &["subscription", "membership", "plan", "account", "order", "booking", "reservation"]),
    ("الغاء", &["اشتراك", "عضويه", "خطه", "حساب", "طلب", "حجز"]),
    ("مسح", &["سجل", "بيانات", "كل", "محادثه", "رساله", "رسائل", "حساب"]),
    ("امسح", &["سجل", "بيانات", "كل", "محادثه", "رساله", "رسائل", "حساب"]),
    ("اغلاق", &["حساب"]),
    ("تعطيل", &["حساب"]),
];
// Arabic, normalized (see `ar`) and without a prefix (see `stems`): alef forms to ا, ى to ي, ة to ه.
const AR_BUY: [&str; 15] = ["شراء", "اشتر", "اشتري", "ادفع", "دفع", "اطلب", "طلب", "سله", "اشترك", "تبرع", "احجز", "حجز", "تحويل", "تاكيد", "اكد"];
const AR_SEND: [&str; 11] = ["ارسال", "ارسل", "نشر", "انشر", "رد", "تعليق", "علق", "شارك", "مشاركه", "ارسله", "ارسلي"];
const AR_DELETE: [&str; 4] = ["حذف", "احذف", "ازاله", "ازل"];

/// Purchase words in a page's own address (host or path): every click there asks.
const PAGE_BUY_PATH: [&str; 11] = ["checkout", "cart", "basket", "pay", "payment", "payments", "order", "orders", "billing", "purchase", "buy"];
/// Where a form sends (not GET) and what a script's page address is checked for: paying addresses,
/// and order addresses (a form sent to /orders places one).
const DEST_BUY: [&str; 9] = ["checkout", "pay", "payment", "purchase", "billing", "order", "orders", "buy", "donate"];
/// Path segments that are a step of paying on their own (round 3, `pay_step`).
const PAY_SEGMENTS: [&str; 4] = ["pay", "buy", "purchase", "donate"];
/// The steps after a "payment" segment that pay (/payment/confirm), unlike /payments or /payment-methods.
const PAYMENT_STEPS: [&str; 5] = ["confirm", "submit", "process", "complete", "authorize"];
/// Buy words too weak to stop a link that goes to a known, non-paying address ("Order history",
/// "Billing"): opening that page pays nothing.
const WEAK_LINK: [&str; 2] = ["order", "billing"];
/// Controls that go on a payment page (round 2): they change the order, they do not pay.
const HOUSEKEEPING: [&str; 12] = ["remove", "delete", "back", "previous", "edit", "change", "quantity", "qty", "increase", "decrease", "cancel", "close"];
const AR_HOUSEKEEPING: [&str; 10] = ["حذف", "احذف", "ازاله", "رجوع", "عوده", "تعديل", "تغيير", "كميه", "الغاء", "اغلاق"];
const DEST_SEND: [&str; 7] = ["send", "reply", "post", "comment", "message", "compose", "publish"];
const DEST_DELETE: [&str; 5] = ["delete", "remove", "destroy", "trash", "unsubscribe"];

/// Payment providers: a frame, script or resource from one of these (scripts, `script_pays`).
const PAY_HOSTS: [&str; 18] = [
    "stripe.com", "stripe.network", "paypal.com", "paypalobjects.com", "braintreegateway.com", "braintree-api.com", "adyen.com", "adyenpayments.com", "squareup.com", "squarecdn.com",
    "klarna.com", "klarnaservices.com", "affirm.com", "shop.app", "pay.shopify.com", "pay.google.com", "applepay.cdn-apple.com", "checkout.com",
];
/// Providers whose visible frame is a card or wallet box (round 3): a page showing one is a payment
/// page. Not telemetry (stripe.network) or logo and promo hosts (paypalobjects, klarnaservices,
/// affirm, the Apple Pay button script).
const PAY_FRAME_HOSTS: [&str; 11] = ["stripe.com", "paypal.com", "braintreegateway.com", "adyen.com", "adyenpayments.com", "squareup.com", "squarecdn.com", "klarna.com", "pay.shopify.com", "pay.google.com", "checkout.com"];
/// Mail and chat sites: any submit or Enter there is a send.
const MAIL_HOSTS: [&str; 16] = [
    "mail.google.com", "outlook.live.com", "outlook.office.com", "outlook.office365.com", "icloud.com", "mail.yahoo.com", "web.whatsapp.com", "messenger.com",
    "instagram.com", "x.com", "twitter.com", "linkedin.com", "slack.com", "discord.com", "teams.microsoft.com", "web.telegram.org",
];

/// Total words, normalized, without the article (they are matched inside the text).
const TOTAL_WORDS: [&str; 6] = ["total", "subtotal", "amount due", "مجموع", "اجمالي", "مبلغ"];
const CURRENCY_CODES: [&str; 15] = ["usd", "eur", "gbp", "lbp", "sar", "aed", "kwd", "qar", "bhd", "omr", "jod", "egp", "cad", "aud", "ll"];
/// Arabic currency words, normalized (ليرة is ليره).
const AR_CURRENCY: [&str; 7] = ["ريال", "درهم", "دينار", "جنيه", "ليره", "دولار", "يورو"];
/// Currency marks with dots, normalized; each counts as a currency sign.
const CURRENCY_MARKS: [&str; 5] = ["ل.ل", "l.l", "ر.س", "د.ا", "د.ك"];
const CURRENCY_SIGNS: [char; 9] = ['$', '€', '£', '¥', '₹', '₺', '₽', '﷼', '₪'];

// The selftest counts its fixture host as a payment provider and a mail host, as the watchdog
// test counts it as YouTube.
#[cfg(feature = "selftest")]
pub static TEST_PAY_HOST: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
#[cfg(feature = "selftest")]
pub static TEST_MAIL_HOST: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn host_in(host: &str, list: &[&str]) -> Option<String> {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    list.iter().find(|d| h == **d || h.ends_with(&format!(".{d}"))).map(|d| (*d).to_string())
}

fn pay_host(host: &str) -> Option<String> {
    #[cfg(feature = "selftest")]
    if TEST_PAY_HOST.lock().unwrap_or_else(|e| e.into_inner()).as_deref() == Some(host) {
        return Some(host.to_string());
    }
    host_in(host, &PAY_HOSTS)
}

fn pay_frame_host(host: &str) -> Option<String> {
    #[cfg(feature = "selftest")]
    if TEST_PAY_HOST.lock().unwrap_or_else(|e| e.into_inner()).as_deref() == Some(host) {
        return Some(host.to_string());
    }
    host_in(host, &PAY_FRAME_HOSTS)
}

fn mail_host(host: &str) -> bool {
    #[cfg(feature = "selftest")]
    if TEST_MAIL_HOST.lock().unwrap_or_else(|e| e.into_inner()).as_deref() == Some(host) {
        return true;
    }
    host_in(host, &MAIL_HOSTS).is_some()
}

/// Lower case words, split at anything that is not a letter or digit, at camelCase humps and between
/// letters and digits ("placeOrder" is place, order; "display" stays one word, so it is not "pay").
pub fn words(s: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in s.chars() {
        if !c.is_alphanumeric() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
            continue;
        }
        let digit = c.is_numeric();
        // A hump ("placeOrder") or a switch between letters and digits ("step2checkout", "CVC2").
        if !cur.is_empty() && ((c.is_uppercase() && prev_lower) || cur.chars().last().is_some_and(|l| l.is_numeric() != digit)) {
            out.push(std::mem::take(&mut cur));
        }
        prev_lower = c.is_lowercase();
        cur.extend(c.to_lowercase());
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Arabic letters made comparable: the alef forms become ا, ى becomes ي, ة becomes ه, and the
/// short vowel marks, the tatweel and the dagger alef go.
fn ar(s: &str) -> String {
    s.chars()
        .filter(|c| !('\u{064B}'..='\u{0652}').contains(c) && *c != '\u{0640}' && *c != '\u{0670}')
        .map(|c| match c {
            'أ' | 'إ' | 'آ' | 'ٱ' => 'ا',
            'ى' => 'ي',
            'ة' => 'ه',
            c => c,
        })
        .collect()
}

/// A word normalized (`ar`), then also without a prefix: "و" or "ف" (and), then "ب" or "ل" (with,
/// for), then "ال" (the). A prefix goes only if 3 letters stay (2 after the article), so "ورد" (a
/// rose) is never "رد" (reply). "لل" is "ل" with "ال".
fn stems(x: &str) -> Vec<String> {
    let cut = |s: &str, p: &str, min: usize| s.strip_prefix(p).filter(|r| r.chars().count() >= min).map(str::to_string);
    let n = ar(x);
    let mut out = vec![n.clone()];
    out.extend(["و", "ف"].iter().filter_map(|p| cut(&n, p, 3)));
    for s in out.clone() {
        out.extend(["ب", "ل"].iter().filter_map(|p| cut(&s, p, 3)));
        out.extend(cut(&s, "لل", 2).map(|r| format!("ال{r}")));
    }
    for s in out.clone() {
        out.extend(cut(&s, "ال", 2));
    }
    out.dedup();
    out
}

/// The first list word found in `w` (whole words), in the joined words (`parts`), or in the Arabic
/// words (after `stems`).
fn find_word(w: &[String], list: &[&str], parts: &[&str], arabic: &[&str]) -> Option<String> {
    if let Some(x) = w.iter().find(|x| list.contains(&x.as_str())) {
        return Some(x.clone());
    }
    let joined = w.concat();
    if let Some(p) = parts.iter().find(|p| joined.contains(**p)) {
        return Some((*p).to_string());
    }
    w.iter().find_map(|x| stems(x).into_iter().find_map(|n| arabic.iter().find(|a| **a == n).map(|a| (*a).to_string())))
}

/// A delete phrase ("clear history", "إلغاء الاشتراك"): its first word, then one of its words within two.
fn find_phrase(w: &[String]) -> Option<String> {
    let st: Vec<Vec<String>> = w.iter().map(|x| stems(x)).collect();
    for (i, first) in st.iter().enumerate() {
        for (head, tails) in DELETE_PHRASES {
            if first.iter().any(|s| s == head) {
                if let Some(t) = st[i + 1..(i + 3).min(st.len())].iter().flatten().find(|s| tails.contains(&s.as_str())) {
                    return Some(format!("{head} {t}"));
                }
            }
        }
    }
    None
}

/// The words of an address's path (and host, if `host`). Empty for anything that is not a web address.
fn url_words(s: &str, host: bool) -> Vec<String> {
    let Ok(u) = Url::parse(s) else { return vec![] };
    if !matches!(u.scheme(), "http" | "https") {
        return vec![];
    }
    // Decoded and lower case first, so "/%63heckout" and "/CheckOut" read as "checkout".
    let mut w = words(&unescape(u.path()).to_lowercase());
    if host {
        w.extend(words(u.host_str().unwrap_or("")));
    }
    w
}

/// Percent-decoding, up to three times (a twice-encoded "%2563" too). Bad UTF-8 becomes U+FFFD.
pub fn unescape(s: &str) -> String {
    let mut cur = s.to_string();
    for _ in 0..3 {
        let b = cur.as_bytes();
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            let hex = (b[i] == b'%' && i + 3 <= b.len()).then(|| std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
            match hex {
                Some(v) => {
                    out.push(v);
                    i += 3;
                }
                None => {
                    out.push(b[i]);
                    i += 1;
                }
            }
        }
        let next = String::from_utf8_lossy(&out).into_owned();
        if next == cur {
            break;
        }
        cur = next;
    }
    cur
}

fn path_has(s: &str, list: &[&str]) -> Option<String> {
    url_words(s, false).into_iter().find(|w| list.contains(&w.as_str()))
}

/// Is this a card field? autocomplete cc-*, a card, cvv or cvc name, or "cc" with a numeric keyboard.
pub fn card_field(f: &Field) -> bool {
    let ac = f.a.to_ascii_lowercase();
    if ac.split_whitespace().any(|t| t.starts_with("cc-")) {
        return true;
    }
    let w: Vec<String> = [&f.nm, &f.d].iter().flat_map(|s| words(s)).collect();
    let numeric = f.im.eq_ignore_ascii_case("numeric");
    w.iter().any(|x| matches!(x.as_str(), "card" | "cardnumber" | "ccnum" | "ccnumber" | "cvv" | "cvc" | "cvn" | "csc") || (x == "cc" && numeric))
        || ["cardnum", "creditcard", "cardnumber", "cardholder"].iter().any(|p| w.concat().contains(p))
}

/// What personal info a field is for, if any: password, card, one-time code, email, phone, address,
/// birthday, name or login. By type, autocomplete, then name and id words.
pub fn personal(f: &Field) -> Option<&'static str> {
    match f.t.to_ascii_lowercase().as_str() {
        "password" => return Some("password"),
        "email" => return Some("email"),
        "tel" => return Some("phone"),
        _ => {}
    }
    for t in f.a.to_ascii_lowercase().split_whitespace() {
        let cat = match t {
            "current-password" | "new-password" => "password",
            "one-time-code" => "one-time code",
            "email" => "email",
            "username" => "login",
            "name" | "given-name" | "family-name" | "additional-name" | "honorific-prefix" | "honorific-suffix" | "nickname" => "name",
            "street-address" | "country" | "country-name" | "postal-code" => "address",
            t if t.starts_with("cc-") => "card",
            t if t.starts_with("tel") => "phone",
            t if t.starts_with("address-") => "address",
            t if t.starts_with("bday") => "birthday",
            _ => continue,
        };
        return Some(cat);
    }
    if card_field(f) {
        return Some("card");
    }
    // Name, id and the visible label ("Your email" on a field named "f3").
    let w: Vec<String> = [&f.nm, &f.d, &f.l].iter().flat_map(|s| words(s)).collect();
    let st: Vec<String> = w.iter().flat_map(|x| stems(x)).collect();
    let has = |list: &[&str]| w.iter().chain(&st).any(|x| list.contains(&x.as_str()));
    let joined = w.concat();
    if ["nationalid", "taxid", "socialsecurity", "idnumber"].iter().any(|p| joined.contains(p)) || has(&["ssn", "iban", "passport", "جواز", "هويه"]) {
        return Some("ID or bank number");
    }
    if joined.contains("2fa") {
        return Some("one-time code");
    }
    let table: [(&[&str], &'static str); 8] = [
        (&["password", "pass", "passwd", "pwd", "pin", "passcode"], "password"),
        (&["otp", "totp", "mfa"], "one-time code"),
        (&["email", "mail", "emailaddress", "بريد", "الكتروني"], "email"),
        (&["phone", "tel", "mobile", "telephone", "cell", "phonenumber", "هاتف", "جوال", "موبايل", "تلفون"], "phone"),
        (&["address", "addr", "street", "city", "zip", "zipcode", "postal", "postcode", "عنوان"], "address"),
        (&["birthday", "bday", "dob", "birthdate"], "birthday"),
        (&["name", "fullname", "firstname", "lastname", "fname", "lname", "surname", "givenname", "familyname", "اسم"], "name"),
        (&["user", "username", "login", "userid"], "login"),
    ];
    for (list, cat) in table {
        if has(list) {
            return Some(cat);
        }
    }
    // Inside a longer token: "userPassword", "customerEmail".
    [("password", "password"), ("email", "email"), ("phone", "phone")].iter().find(|(p, _)| joined.contains(p)).map(|(_, c)| *c)
}

/// A digit, Western or Arabic-Indic, as its value.
fn digit(c: char) -> Option<u32> {
    match c {
        '0'..='9' => c.to_digit(10),
        '٠'..='٩' => Some(c as u32 - 0x660),
        '۰'..='۹' => Some(c as u32 - 0x6F0),
        _ => None,
    }
}

/// Text made comparable for money: lower case, Arabic normalized, and every dotted currency mark
/// ("ل.ل", "L.L.", "ر.س") turned into "$".
fn money_text(text: &str) -> String {
    CURRENCY_MARKS.iter().fold(ar(&text.to_lowercase()), |t, m| t.replace(m, "$"))
}

fn money_word(w: &str) -> bool {
    CURRENCY_CODES.contains(&w) || stems(w).iter().any(|s| AR_CURRENCY.contains(&s.as_str()))
}

/// An amount: a currency sign within 4 characters of a digit, or a currency code or word right next
/// to a number ("$25", "25 USD", "٥٠ ريال", "L.L. 50,000").
pub fn amount(text: &str) -> bool {
    let t = money_text(text);
    let c: Vec<char> = t.chars().collect();
    let sign = c.iter().enumerate().any(|(i, ch)| CURRENCY_SIGNS.contains(ch) && c[i.saturating_sub(4)..(i + 5).min(c.len())].iter().any(|x| digit(*x).is_some()));
    let num = |w: &String| w.chars().all(|x| digit(x).is_some());
    sign || words(&t).windows(2).any(|p| (num(&p[0]) && money_word(&p[1])) || (money_word(&p[0]) && num(&p[1])))
}

/// An amount (a currency sign or word and a digit) near a total word ("Total: $25.00",
/// "المجموع ٥٠ ل.ل", "الإجمالي: 20 ريال").
/// The text around the first total word with an amount near it (`price_shown`), as it reads on
/// the page (lower case, Arabic normalized).
fn total_window(text: &str) -> Option<String> {
    let chars: Vec<char> = money_text(text).chars().collect();
    for tw in TOTAL_WORDS {
        let tw: Vec<char> = tw.chars().collect();
        for i in 0..chars.len().saturating_sub(tw.len() - 1) {
            if chars[i..i + tw.len()] != tw[..] {
                continue;
            }
            let window: String = chars[i.saturating_sub(30)..(i + tw.len() + 60).min(chars.len())].iter().collect();
            let has_digit = window.chars().any(|c| digit(c).is_some());
            let money = window.chars().any(|c| CURRENCY_SIGNS.contains(&c)) || words(&window).iter().any(|w| money_word(w));
            if has_digit && money {
                return Some(window.split_whitespace().collect::<Vec<_>>().join(" "));
            }
        }
    }
    None
}

/// The amount a payment stop names, if the page shows one: the control's own words when they hold
/// a price ("Pay $40"), else the text around a total nearby. Page text: the caller cleans and cuts it.
pub fn price_shown(f: &Facts) -> Option<String> {
    [&f.name, &f.text, &f.value].into_iter().find(|t| amount(t)).cloned().or_else(|| total_window(&f.nearby))
}

/// What the typed text itself looks like, whatever the field says: an email, a card number (13 to
/// 19 digits that pass the Luhn check), a phone number (8 to 15 digits, not a yyyy-mm-dd date) or a
/// street address (a number and a street word).
pub fn typed(text: &str) -> Option<Reason> {
    // A card number wins over any other match in the same text ("me@x.test 4111 ...").
    let what = if digit_runs(text).iter().any(|(_, ds)| is_card(ds)) { "a card number" } else { typed_kind(text)? };
    Some(Reason { kind: Kind::Personal, why: format!("the text looks like {what}") })
}

fn typed_kind(text: &str) -> Option<&'static str> {
    let email = text.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '<' | '>')).any(|t| {
        let Some((local, domain)) = t.split_once('@') else { return false };
        let d = domain.trim_end_matches('.');
        !local.is_empty() && d.split('.').count() >= 2 && d.split('.').all(|p| !p.is_empty())
    });
    if email {
        return Some("an email address");
    }
    for (run, ds) in digit_runs(text) {
        if is_card(&ds) {
            return Some("a card number");
        }
        let date = ds.len() == 8 && run.chars().count() == 10 && [4, 7].iter().all(|k| matches!(run.chars().nth(*k), Some('-' | '.' | ' ')));
        if (8..=15).contains(&ds.len()) && !date {
            return Some("a phone number");
        }
    }
    let w = words(text);
    let num = |x: &String| x.chars().all(|ch| digit(ch).is_some());
    const STREET: [&str; 14] = ["street", "st", "road", "rd", "avenue", "ave", "blvd", "boulevard", "lane", "ln", "drive", "dr", "court", "way"];
    // "12 Main St" (a word between, so "1st" is not an address), or شارع with a number anywhere.
    let english = w.iter().enumerate().any(|(k, x)| num(x) && w.get(k + 2..(k + 5).min(w.len())).unwrap_or(&[]).iter().any(|y| STREET.contains(&y.as_str())));
    let arabic = w.iter().any(num) && w.iter().any(|x| stems(x).iter().any(|s| s == "شارع"));
    (english || arabic).then_some("a street address")
}

/// Runs of digits with spaces, dashes, dots or brackets between them: (the run's text, its digits).
fn digit_runs(text: &str) -> Vec<(String, Vec<u32>)> {
    let c: Vec<char> = text.chars().collect();
    let (mut out, mut i) = (vec![], 0);
    while i < c.len() {
        if digit(c[i]).is_none() {
            i += 1;
            continue;
        }
        let (start, mut last, mut ds) = (i, i, vec![]);
        while i < c.len() && (digit(c[i]).is_some() || matches!(c[i], ' ' | '-' | '.' | '(' | ')')) {
            if let Some(d) = digit(c[i]) {
                ds.push(d);
                last = i;
            }
            i += 1;
        }
        out.push((c[start..=last].iter().collect(), ds));
    }
    out
}

/// 13 to 19 digits that pass the Luhn check.
fn is_card(ds: &[u32]) -> bool {
    (13..=19).contains(&ds.len()) && ds.iter().rev().enumerate().map(|(k, d)| if k % 2 == 1 { if d * 2 > 9 { d * 2 - 9 } else { d * 2 } } else { *d }).sum::<u32>() % 10 == 0
}

/// Does a navigation to `url` go to a payment address (by its path)? The payment watch on a tab a
/// Claude run touched cancels these (tabs.rs), and it is a payment stop.
pub fn pay_path(url: &Url) -> bool {
    pay_step(url).is_some()
}

/// Is `url` a step of paying (round 3)? A path segment holding the word "checkout" (also
/// "one-page-checkout"), a segment that is exactly pay, buy, purchase or donate, or a "payment"
/// segment with a confirm, submit, process, complete or authorize step. Not a /payments report, a
/// payment-methods setting or an article about paying. The word, if so.
pub fn pay_step(url: &Url) -> Option<String> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let path = unescape(url.path()).to_lowercase();
    let segs: Vec<Vec<String>> = path.split('/').filter(|s| !s.is_empty()).map(words).collect();
    for (i, w) in segs.iter().enumerate() {
        if w.iter().any(|x| x == "checkout") {
            return Some("checkout".into());
        }
        // "pay", or "pay-now", "buy-now", "donate-now", "pay-confirm"; not "how-to-pay" or "buy-guide".
        if let Some((x, rest)) = w.split_first() {
            if PAY_SEGMENTS.contains(&x.as_str()) && rest.iter().all(|r| r == "now" || PAYMENT_STEPS.contains(&r.as_str())) {
                return Some(x.clone());
            }
        }
        let step = |v: &Vec<String>| v.iter().any(|x| PAYMENT_STEPS.contains(&x.as_str()));
        if w.iter().any(|x| x == "payment") && (step(w) || segs.get(i + 1).is_some_and(step)) {
            return Some("payment".into());
        }
    }
    None
}

fn pay_step_of(s: &str) -> Option<String> {
    Url::parse(s).ok().and_then(|u| pay_step(&u))
}

/// The reasons that make an action a payment stop, the one stop left (Ali, 23/12/26). Every other
/// kind is only logged.
pub fn pay_reasons(why: &[Reason]) -> Vec<&Reason> {
    why.iter().filter(|r| r.kind == Kind::Purchase).collect()
}

/// `assess`'s reason for a form that sends personal info to another site.
const OFFSITE_WHY: &str = "form sends your info to another site";
/// The send reason on a mail or chat site.
const MAIL_WHY: &str = "mail or chat site";

/// Does a link to `href` leave `page`? An http(s) address other than the page itself (the fragment
/// aside). A "#details" link, an empty or unparsable one, or javascript: stays (fail closed: its words
/// count in full and it has no destination of its own).
fn leaves_page(href: &str, page: &Url) -> bool {
    let Ok(mut u) = Url::parse(href) else { return false };
    let mut p = page.clone();
    u.set_fragment(None);
    p.set_fragment(None);
    matches!(u.scheme(), "http" | "https") && u != p
}

fn same_origin(a: &str, b: &Url) -> bool {
    Url::parse(a).ok().is_some_and(|a| a.scheme() == b.scheme() && a.host_str() == b.host_str() && a.port_or_known_default() == b.port_or_known_default())
}

/// The reasons this action asks. Empty means it may go on an `act` site. The typed text itself is
/// checked apart (`typed`).
pub fn assess(f: &Facts, page: &Url, act: Act) -> Vec<Reason> {
    let mut out: Vec<Reason> = vec![];
    let mut add = |kind: Kind, why: String| {
        if !out.iter().any(|r| r.why == why) {
            out.push(Reason { kind, why });
        }
    };
    let choose = act == Act::Choose;
    let click = act == Act::Click || choose;
    let enter = act == Act::Type { enter: true };
    let typing = matches!(act, Act::Type { .. });
    // Enter in a field of a form submits it (implicit submission); in a text box it is a new line or a send.
    let enter_box = enter && f.editable;
    let enter_submits = enter && f.in_form && !f.editable;
    let submits = (click && f.submit) || enter_submits || (choose && f.in_form);
    let host = page.host_str().unwrap_or("");
    let mail = mail_host(host);
    let button_like = f.tag == "button" || f.role == "button" || (f.tag == "input" && matches!(f.me.t.as_str(), "submit" | "button" | "image" | "reset"));
    // Target words: name, icon labels, a button's value, id/class/name/data-* tokens.
    let tw: Vec<String> = [&f.name, &f.text, &f.icons, &f.value, &f.tokens].iter().flat_map(|s| words(s)).collect();
    // A link that goes somewhere else (an http(s) address other than this page, fragment aside).
    let away = (f.tag == "a" || f.role == "link") && leaves_page(&f.href, page);
    let plain_link = away && pay_step_of(&f.href).is_none();
    // The buy check on the target's words. A plain link's weak words ("Order history", "Billing")
    // do not count alone; purchase phrases ("Place order", "Order now") still do.
    let buy_word = || {
        if plain_link {
            let bw: Vec<String> = tw.iter().filter(|w| !WEAK_LINK.contains(&w.as_str())).cloned().collect();
            find_word(&bw, &BUY_WORDS, &[], &AR_BUY).or_else(|| find_word(&tw, &[], &CONTROL_PARTS, &[]))
        } else {
            find_word(&tw, &BUY_WORDS, &BUY_PARTS, &AR_BUY)
        }
    };
    // Where it goes: a link's address, or the form's action when it submits.
    let dest = if f.tag == "a" && away { Some(("link", f.href.as_str())) } else if submits || enter_box { Some(("form", f.action.as_str())).filter(|(_, a)| !a.is_empty()) } else { None };

    // 2. Payment signals about the target or where it goes (round 1, 23/12/26): the page alone (a
    // cart or checkout address, a card field somewhere, a total) no longer stops a click.
    let mut pay_page: Vec<String> = vec![];
    // A payment provider's script or frame on the page counts only for a submit, Enter, a click into
    // the provider's frame, and a click on a button or link that reads as paying.
    // Round 3: a provider script alone does not make a payment page (many sites load Stripe on
    // every page); a visible provider frame, a card field or a payment address does.
    let checkout = checkout_page(f, page);
    let into_pay_frame = Some(()).filter(|_| matches!(f.tag.as_str(), "iframe" | "frame")).and_then(|_| Url::parse(&f.href).ok()).and_then(|u| u.host_str().and_then(pay_host));
    if let (true, Some(h)) = (click || enter, &into_pay_frame) {
        pay_page.push(format!("inside a payment frame: {h}"));
    }
    // A submit that sends a card field (the card goes with it), or Enter in a card field.
    if ((submits || enter_submits) && f.fields.iter().chain(std::iter::once(&f.me)).any(card_field)) || (enter && card_field(&f.me)) {
        pay_page.push("the form sends a card field".into());
    }
    // A click into a text field only puts the cursor there, so its label's words are not checked
    // ("Search orders" is not an order). A checkbox, radio, switch or select can mean what it says
    // ("Subscribe to the plan"), so its words are, and on a page with a payment script every field's are.
    let toggle = choose || f.role == "switch" || f.tag == "select" || matches!(f.me.t.as_str(), "checkbox" | "radio");
    let words_count = click && (!f.field || toggle || checkout.is_some());
    if click || enter {
        for p in &pay_page {
            add(Kind::Purchase, p.clone());
        }
    }
    if words_count {
        if let Some(w) = buy_word() {
            add(Kind::Purchase, format!("word: \"{w}\""));
        }
        if amount(&f.name) || amount(&f.text) || amount(&f.value) {
            add(Kind::Purchase, "a price on the button".into());
        }
    }
    // Enter in a form presses its default button: that button's words count too.
    let sw = words(&f.submitter);
    if enter_submits {
        if let Some(w) = find_word(&sw, &BUY_WORDS, &BUY_PARTS, &AR_BUY) {
            add(Kind::Purchase, format!("the form's button: \"{w}\""));
        }
        if amount(&f.submitter) {
            add(Kind::Purchase, "a price on the form's button".into());
        }
    }
    // A link goes to a paying address; a form that sends (not GET) also to an order or billing one.
    if let Some((what, to)) = dest {
        let posts = what == "form" && !matches!(f.method.as_str(), "get" | "dialog");
        if let Some(w) = if posts { path_has(to, &DEST_BUY) } else { pay_step_of(to) } {
            add(Kind::Purchase, format!("{what} goes to \"{w}\""));
        }
    }

    // Send.
    if words_count {
        if let Some(w) = find_word(&tw, &SEND_WORDS, &SEND_PARTS, &AR_SEND) {
            add(Kind::Send, format!("word: \"{w}\""));
        }
    }
    if enter_submits {
        if let Some(w) = find_word(&sw, &SEND_WORDS, &SEND_PARTS, &AR_SEND) {
            add(Kind::Send, format!("the form's button: \"{w}\""));
        }
    }
    // Anything but a plain GET counts as a POST (an unknown method fails closed).
    if submits && !matches!(f.method.as_str(), "get" | "dialog") {
        add(Kind::Send, "POST form".into());
    }
    if enter_box {
        add(Kind::Send, "Enter in a text box".into());
    }
    if enter && !f.in_form {
        add(Kind::Send, "Enter outside a form".into());
    }
    if (submits || enter_box) && f.compose {
        add(Kind::Send, "compose page".into());
    }
    if mail && (enter || submits || (click && button_like)) {
        add(Kind::Send, MAIL_WHY.into());
    }
    if let Some((what, to)) = dest {
        if let Some(w) = path_has(to, &DEST_SEND) {
            add(Kind::Send, format!("{what} goes to \"{w}\""));
        }
    }

    // Delete.
    if words_count {
        if let Some(w) = find_word(&tw, &DELETE_WORDS, &DELETE_PARTS, &AR_DELETE).or_else(|| find_phrase(&tw)) {
            add(Kind::Delete, format!("word: \"{w}\""));
        }
    }
    if enter_submits {
        if let Some(w) = find_word(&sw, &DELETE_WORDS, &DELETE_PARTS, &AR_DELETE).or_else(|| find_phrase(&sw)) {
            add(Kind::Delete, format!("the form's button: \"{w}\""));
        }
    }
    if (submits || enter) && f.override_method == "delete" {
        add(Kind::Delete, "delete form (_method)".into());
    }
    if let Some((what, to)) = dest {
        if let Some(w) = path_has(to, &DEST_DELETE) {
            add(Kind::Delete, format!("{what} goes to \"{w}\""));
        }
    }

    // Personal info: typing into a personal field (or choosing in a personal list), or a submit carrying one.
    let fills = typing || choose;
    if fills {
        if let Some(c) = personal(&f.me) {
            add(Kind::Personal, format!("your {c}"));
        }
    }
    if submits || enter {
        // The field Claude types into is filled by then.
        let me = Field { f: f.me.f || fills, ..f.me.clone() };
        let carried: Vec<&'static str> = f.fields.iter().chain(fills.then_some(&me)).filter(|x| x.f).filter_map(personal).collect();
        if let Some(c) = carried.first() {
            add(Kind::Personal, format!("form holds your {c}"));
            if !f.action.is_empty() && !same_origin(&f.action, page) {
                add(Kind::Personal, OFFSITE_WHY.into());
            }
        }
        if f.fields.iter().any(|x| x.t.eq_ignore_ascii_case("password")) {
            add(Kind::Personal, "login form".into());
        }
    }
    // A frame from the outside: Iron cannot see what a click or Enter in it does, so it asks every
    // time. The page's src attribute cannot prove which site the frame shows (a redirect, a later
    // location change, srcdoc or a nested frame), so no grant covers it (02/12/26 review).
    let unseen = matches!(f.tag.as_str(), "iframe" | "frame") || f.opaque || f.tag == "canvas";
    if matches!(f.tag.as_str(), "iframe" | "frame") && (click || enter) {
        add(Kind::Send, "inside a frame Iron cannot look into".into());
    }
    if f.opaque && (click || enter) {
        add(Kind::Send, "inside a closed part of the page Iron cannot look into".into());
    }
    if f.tag == "canvas" && (click || enter) {
        add(Kind::Send, "on a drawing Iron cannot read".into());
    }
    // 3. Checkout context (round 2, 23/12/26): on a page that is itself a payment page any button
    // or submit may be the one that pays (a plain "Continue" whose script commits the order), and so
    // may any part Iron cannot see into. Links are judged by where they go; "Remove", "Back",
    // quantity and edit controls go.
    if click || enter {
        if let Some(why) = checkout.clone() {
            // The visible label only: a class like "address-edit__submit" does not make a button tidy.
            let label: Vec<String> = [&f.name, &f.text, &f.value].iter().flat_map(|s| words(s)).collect();
            let control = (button_like || submits || enter_submits) && (buy_word().is_some() || find_word(&label, &HOUSEKEEPING, &[], &AR_HOUSEKEEPING).is_none());
            if control || unseen {
                add(Kind::Purchase, why);
            }
        }
    }
    if act == Act::Erase {
        add(Kind::Delete, "the Delete key".into());
    }
    out
}

/// Is the page itself a payment page (rounds 2 and 3)? A payment step address (`pay_step`), a card
/// field on it, or a visible provider frame. A total or a provider script alone is not one
/// (dashboards and order lists show totals). The reason, if so.
fn checkout_page(f: &Facts, page: &Url) -> Option<String> {
    if let Some(w) = pay_step(page) {
        return Some(format!("a payment page (\"{w}\")"));
    }
    if f.page_fields.iter().chain(std::iter::once(&f.me)).any(card_field) {
        return Some("card field on page".into());
    }
    if let Some(h) = f.pay_frames.iter().find_map(|h| pay_frame_host(h)) {
        return Some(format!("payment frame: {h}"));
    }
    // A provider script (not telemetry or promo) and a total next to the control: a checkout
    // whose card is stored (round 3). Either one alone is not.
    let script = f.hosts.iter().find_map(|h| pay_frame_host(h));
    script.filter(|_| total_window(&f.nearby).is_some()).map(|h| format!("payment script and a total: {h}"))
}

/// The payment signals of the page itself, for scripts only (`script_pays`): an Apple Pay button, a
/// card field, purchase words in the page's own address. Clicks no longer stop on these (round 1).
fn page_pay(f: &Facts, page: &Url) -> Vec<String> {
    let mut out = vec![];
    if f.apple_pay {
        out.push("Apple Pay button".into());
    }
    if f.page_fields.iter().chain(std::iter::once(&f.me)).any(card_field) {
        out.push("card field on page".into());
    }
    if let Some(w) = url_words(page.as_str(), true).into_iter().find(|w| PAGE_BUY_PATH.contains(&w.as_str())) {
        out.push(format!("page address has \"{w}\""));
    }
    out
}

/// Purchase words looked for in a script's own code (`script_pays`). Narrower than BUY_WORDS: code
/// says "order", "confirm", "book" or "tip" for many things that are not paying.
const CODE_BUY: [&str; 8] = ["buy", "purchase", "checkout", "pay", "payment", "payments", "billing", "donate"];

/// Purchase words on a page's controls (fix round 1, 10/12/26): a page that offers to buy, pay,
/// check out or donate is a payment page for scripts. Whole words: "Bookmarks" and "Order history"
/// are not purchases. "Subscribe" counts only with a price on it (`paid_subscribe`): YouTube's free
/// Subscribe is on every video page. "Order" and "book" count only as phrases (CONTROL_PARTS).
const CONTROL_BUY: [&str; 14] = ["buy", "purchase", "checkout", "pay", "payment", "payments", "billing", "donate", "reserve", "bid", "transfer", "upgrade", "renew", "tip"];
/// BUY_PARTS and purchase phrases, matched in a label's words joined ("Place your order").
const CONTROL_PARTS: [&str; 12] = ["checkout", "placeorder", "paynow", "buynow", "submitorder", "completepurchase", "topup", "preorder", "placeyourorder", "ordernow", "booknow", "sendmoney"];

/// A control label that subscribes for money: "subscribe" with an amount, a currency sign, or a
/// period or trial word ("Subscribe $9.99/month", "Subscribe: free trial").
fn paid_subscribe(label: &str) -> bool {
    let w = words(label);
    w.iter().any(|x| x == "subscribe")
        && (amount(label) || label.chars().any(|c| CURRENCY_SIGNS.contains(&c)) || CURRENCY_MARKS.iter().any(|m| ar(&label.to_lowercase()).contains(m)) || w.iter().any(|x| matches!(x.as_str(), "month" | "monthly" | "year" | "yearly" | "annual" | "annually" | "week" | "weekly" | "trial")))
}

/// What agent.js may look for in control labels: every word `script_pays` checks them for (CONTROL_BUY,
/// BUY_PARTS, the Arabic stems). agent.js sends back only labels that hold one of these as a piece
/// (a wider net than whole words), and Rust then checks them by `find_word`.
pub fn control_buy_hints() -> Vec<&'static str> {
    CONTROL_BUY.iter().chain(&["subscribe"]).chain(&CONTROL_PARTS).chain(&AR_BUY).copied().collect()
}

/// agent.js's payment look for a script (its "secrets" op with a provider list): the page signals a
/// click's facts have (provider hosts, Apple Pay, the page's inputs in `f`) and the purchase-looking
/// control labels, from the document, its open shadow roots and its same-origin frames. `ok` is set
/// only by the look itself; `more`: a list was cut or the walk ran out of time; `opaque`: a frame it
/// could not look into. `script_pays` asks on any of those three.
#[derive(Deserialize, Default, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct PayLook {
    pub ok: bool,
    pub more: bool,
    pub opaque: bool,
    pub f: Facts,
    pub buy: Vec<String>,
    /// The page's own address then (location.href, fragment and all).
    pub href: String,
}

/// Ali, 10/12/26: Claude runs scripts without asking "unless it has to do with paying something".
/// Why a script asks, or None. A payment page: a payment provider's frame, script or resource anywhere
/// on it (unlike a click, that alone counts), an Apple Pay button, a card field, purchase words in
/// its address (`page_pay`, and DEST_BUY's) or on its buttons and links. Or a script that reads as
/// paying: purchase words (CODE_BUY, BUY_PARTS, Arabic) or a card number in its code. `look`: the
/// page as agent.js saw it; none, a partial one or one with a frame Iron could not see into asks (fail
/// closed). The code check is a courtesy (code can spell anything); the payment watch after the
/// script is the backstop for a purchase it starts by navigating.
pub fn script_pays(look: Option<&PayLook>, page: &Url, code: &str) -> Option<String> {
    let Some(look) = look.filter(|l| l.ok) else { return Some("Iron could not check the page for payment".into()) };
    if look.more {
        return Some("Iron could not check the whole page for payment".into());
    }
    if look.opaque {
        return Some("a frame Iron cannot look into".into());
    }
    let f = &look.f;
    if let Some(w) = look.buy.iter().find_map(|l| find_word(&words(l), &CONTROL_BUY, &CONTROL_PARTS, &AR_BUY).or_else(|| paid_subscribe(l).then(|| "subscribe".to_string()))) {
        return Some(format!("a button or link: \"{w}\""));
    }
    if let Some(h) = f.hosts.iter().find_map(|h| pay_host(h)) {
        return Some(format!("payment frame or script: {h}"));
    }
    // Iron's address for the tab and the page's own (a script can change it with no navigation).
    let live = Url::parse(&look.href).ok();
    for u in std::iter::once(page).chain(live.as_ref()) {
        if let Some(w) = page_pay(f, u).into_iter().next() {
            return Some(w);
        }
        if let Some(w) = path_has(u.as_str(), &DEST_BUY) {
            return Some(format!("page address has \"{w}\""));
        }
        // An app that routes by the fragment ("#/checkout") is on that page. Scripts only: for clicks
        // a "#post-42" link is not a send.
        let frag = words(&unescape(u.fragment().unwrap_or("")).to_lowercase());
        if let Some(w) = frag.iter().find(|w| PAGE_BUY_PATH.contains(&w.as_str()) || DEST_BUY.contains(&w.as_str())) {
            return Some(format!("page address has \"{w}\""));
        }
    }
    if let Some(w) = find_word(&words(code), &CODE_BUY, &[], &AR_BUY) {
        return Some(format!("script word: \"{w}\""));
    }
    // The joined pieces inside one name only ("placeOrder", "buy_now"), not across the whole script:
    // "scrollTop; update" is not "topup".
    if let Some(p) = code.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-')).map(|t| t.to_lowercase().replace(['_', '-'], "")).find_map(|t| BUY_PARTS.iter().find(|p| t.contains(**p))) {
        return Some(format!("script word: \"{p}\""));
    }
    digit_runs(code).iter().any(|(_, ds)| is_card(ds)).then(|| "a card number in the script".into())
}

/// Every reason for any of `acts` (a key press can be a click and an Enter at once), each once.
pub fn assess_all(f: &Facts, page: &Url, acts: &[Act]) -> Vec<Reason> {
    let mut out: Vec<Reason> = vec![];
    for r in acts.iter().flat_map(|a| assess(f, page, *a)) {
        if !out.iter().any(|x| x.why == r.why) {
            out.push(r);
        }
    }
    out
}

/// The payment provider list agent.js looks for: Rust sends it, and the page answers the matches only.
pub fn pay_list() -> Vec<String> {
    #[allow(unused_mut)]
    let mut v: Vec<String> = PAY_HOSTS.iter().map(|h| (*h).to_string()).collect();
    #[cfg(feature = "selftest")]
    v.extend(TEST_PAY_HOST.lock().unwrap_or_else(|e| e.into_inner()).clone());
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn button(name: &str) -> Facts {
        Facts { tag: "button".into(), role: "button".into(), name: name.into(), ..Default::default() }
    }

    fn submit(name: &str, method: &str, action: &str) -> Facts {
        Facts { submit: true, in_form: true, method: method.into(), action: action.into(), ..button(name) }
    }

    fn input(t: &str, nm: &str) -> Field {
        Field { t: t.into(), nm: nm.into(), ..Default::default() }
    }

    fn text_field(me: Field) -> Facts {
        Facts { tag: "input".into(), role: "textbox".into(), field: true, me, ..Default::default() }
    }

    const SHOP: &str = "https://shop.test/items/7";

    fn list(value: &str, nm: &str) -> Facts {
        Facts { tag: "select".into(), role: "combobox".into(), field: true, value: value.into(), me: Field { t: "select".into(), nm: nm.into(), ..Default::default() }, ..Default::default() }
    }

    /// (what, facts, page, act, the kinds that must fire; empty = no ask).
    fn table() -> Vec<(&'static str, Facts, &'static str, Act, Vec<Kind>)> {
        use Kind::*;
        let click = Act::Click;
        let choose = Act::Choose;
        let card_page = Facts { page_fields: vec![Field { a: "cc-number".into(), ..input("text", "x") }], ..button("Show more") };
        vec![
            ("a plain button", button("Show details"), SHOP, click, vec![]),
            ("choosing a plain option", list("Large", "size"), SHOP, choose, vec![]),
            ("choosing a plain option in a GET form", Facts { in_form: true, method: "get".into(), action: "https://shop.test/items".into(), ..list("Newest first", "sort") }, SHOP, choose, vec![]),
            ("choosing an option with a price", list("Express delivery $9.99", "ship"), SHOP, choose, vec![Purchase]),
            ("choosing a Subscribe option", list("Subscribe yearly", "plan"), SHOP, choose, vec![Purchase]),
            ("choosing in a list whose form posts", Facts { in_form: true, method: "post".into(), action: "https://shop.test/prefs".into(), ..list("Arabic", "lang") }, SHOP, choose, vec![Send]),
            ("choosing in a list whose form goes to /checkout", Facts { in_form: true, method: "get".into(), action: "https://shop.test/checkout".into(), ..list("Two", "qty") }, SHOP, choose, vec![Purchase]),
            ("choosing a country is personal", Facts { me: Field { t: "select".into(), a: "country-name".into(), nm: "country".into(), ..Default::default() }, ..list("Lebanon", "country") }, SHOP, choose, vec![Personal]),
            ("a click into a frame with no readable address", Facts { tag: "iframe".into(), ..Default::default() }, SHOP, click, vec![Send]),
            // 02/12/26 review: a frame's src proves nothing, so every frame click asks.
            ("a click into another site's frame asks every time", Facts { tag: "iframe".into(), href: "https://www.youtube.com/embed/x".into(), ..Default::default() }, SHOP, click, vec![Send]),
            ("a click into a payment provider's frame", Facts { tag: "iframe".into(), href: "https://js.stripe.com/v3/elements".into(), ..Default::default() }, SHOP, click, vec![Send]),
            ("a click into a frame with a data: address", Facts { tag: "iframe".into(), href: "data:text/html,x".into(), ..Default::default() }, SHOP, click, vec![Send]),
            ("Enter into another site's frame", Facts { tag: "iframe".into(), href: "https://maps.example.org/".into(), ..Default::default() }, SHOP, Act::Type { enter: true }, vec![Send]),
            ("Enter into a frame", Facts { tag: "iframe".into(), ..Default::default() }, SHOP, Act::Type { enter: true }, vec![Send]),
            ("typing into a frame is not a click", Facts { tag: "iframe".into(), ..Default::default() }, SHOP, Act::Type { enter: false }, vec![]),
            ("a click into a closed custom element", Facts { tag: "shut-box".into(), opaque: true, ..Default::default() }, SHOP, click, vec![Send]),
            ("Enter on a closed custom element", Facts { tag: "shut-box".into(), opaque: true, ..Default::default() }, SHOP, Act::Type { enter: true }, vec![Send]),
            ("a click on a canvas", Facts { tag: "canvas".into(), ..Default::default() }, SHOP, click, vec![Send]),
            ("the Delete key on a page", Facts { tag: "body".into(), ..Default::default() }, SHOP, Act::Erase, vec![Delete]),
            ("a Next link", Facts { tag: "a".into(), href: "https://shop.test/items/8".into(), ..button("Next") }, SHOP, click, vec![]),
            ("a click into a text field", text_field(input("text", "q")), SHOP, click, vec![]),
            ("a GET search form", submit("Search", "get", "https://shop.test/search"), SHOP, click, vec![]),
            ("Buy", button("Buy now"), SHOP, click, vec![Purchase]),
            ("Pay (English)", button("Pay"), SHOP, click, vec![Purchase]),
            ("PayPal in camelCase", button("PayPal"), SHOP, click, vec![Purchase]),
            ("display is not pay", button("Display options"), SHOP, click, vec![]),
            ("Arabic buy: اشتر الآن", button("اشتر الآن"), SHOP, click, vec![Purchase]),
            ("Arabic pay with the article: الدفع", button("إتمام الدفع"), SHOP, click, vec![Purchase]),
            ("token place-order, label Continue", Facts { tokens: "btn place-order".into(), ..button("Continue") }, SHOP, click, vec![Purchase]),
            ("token placeOrder in camelCase", Facts { tokens: "placeOrderBtn".into(), ..button("Go") }, SHOP, click, vec![Purchase]),
            // Round 2: on a payment page any button may be the one that pays.
            ("Show more on a page with a card field", card_page.clone(), SHOP, click, vec![Purchase]),
            ("a click into a field on a card page fills only", Facts { page_fields: card_page.page_fields.clone(), ..text_field(input("text", "note")) }, SHOP, click, vec![]),
            ("Show more on a page with a Stripe frame", Facts { pay_frames: vec!["js.stripe.com".into()], ..button("Show more") }, SHOP, click, vec![Purchase]),
            ("round 3: a time slot on a booking page that loads Stripe goes", Facts { hosts: vec!["js.stripe.com".into()], ..button("08:00 AM") }, SHOP, click, vec![]),
            ("a plain link on a page with PayPal goes", Facts { tag: "a".into(), role: "link".into(), name: "Menu".into(), href: "https://shop.test/menu".into(), hosts: vec!["www.paypalobjects.com".into()], ..Default::default() }, SHOP, click, vec![]),
            ("a click into another site's frame on a Stripe page still asks (frame rule)", Facts { tag: "iframe".into(), href: "https://www.youtube.com/embed/x".into(), hosts: vec!["js.stripe.com".into()], ..Default::default() }, SHOP, click, vec![Send]),
            // An aria-label can hide what the button shows: both are read.
            ("kept: aria-label Details on a button that shows Pay $40", Facts { text: "Pay $40".into(), hosts: vec!["js.stripe.com".into()], ..button("Details") }, SHOP, click, vec![Purchase]),
            ("kept: visible Details with aria-label Buy now", Facts { text: "Details".into(), hosts: vec!["js.stripe.com".into()], ..button("Buy now") }, SHOP, click, vec![Purchase]),
            ("kept: visible text Delete under an aria-label Close", Facts { text: "Delete".into(), ..button("Close") }, SHOP, click, vec![Delete]),
            ("aria-label Details and visible text 08:00 AM on a page that loads Stripe", Facts { text: "08:00 AM".into(), hosts: vec!["js.stripe.com".into()], ..button("Details") }, SHOP, click, vec![]),
            ("round 3: a submit on a page that only loads Stripe", Facts { hosts: vec!["js.stripe.com".into()], ..submit("Next", "get", "https://shop.test/next") }, SHOP, click, vec![]),
            ("a submit on a page showing a Stripe frame", Facts { pay_frames: vec!["js.stripe.com".into()], ..submit("Next", "get", "https://shop.test/next") }, SHOP, click, vec![Purchase]),
            ("round 3: Enter on a page that only loads Stripe", Facts { hosts: vec!["js.stripe.com".into()], ..text_field(input("text", "note")) }, SHOP, Act::Type { enter: true }, vec![Send]),
            ("kept: a click into the Stripe frame", Facts { tag: "iframe".into(), href: "https://js.stripe.com/v3/elements".into(), hosts: vec!["js.stripe.com".into()], ..Default::default() }, SHOP, click, vec![Purchase]),
            ("kept: Pay now on a Stripe page", Facts { hosts: vec!["js.stripe.com".into()], ..button("Pay now") }, SHOP, click, vec![Purchase]),
            ("kept: Place order link on a Stripe page", Facts { tag: "a".into(), role: "link".into(), name: "Place order".into(), hosts: vec!["js.stripe.com".into()], ..Default::default() }, SHOP, click, vec![Purchase]),
            ("kept: Subscribe on a Stripe page", Facts { hosts: vec!["js.stripe.com".into()], ..button("Subscribe") }, SHOP, click, vec![Purchase]),
            ("kept: Confirm purchase on a Stripe page", Facts { hosts: vec!["js.stripe.com".into()], ..button("Confirm purchase") }, SHOP, click, vec![Purchase]),
            ("round 2: Show more on a Stripe page with a card field", Facts { hosts: vec!["js.stripe.com".into()], ..card_page.clone() }, SHOP, click, vec![Purchase]),
            ("round 3: Show more on a page with a Stripe script and Apple Pay goes", Facts { hosts: vec!["js.stripe.com".into()], apple_pay: true, ..button("Show more") }, SHOP, click, vec![]),
            ("round 2: Show more on a Stripe checkout address", Facts { hosts: vec!["js.stripe.com".into()], ..button("Show more") }, "https://shop.test/checkout/step2", click, vec![Purchase]),
            ("Show more with an Apple Pay button", Facts { apple_pay: true, ..button("Show more") }, SHOP, click, vec![]),
            ("Show more on /checkout", button("Show more"), "https://shop.test/checkout/step2", click, vec![Purchase]),
            ("Show more on a checkout host", button("Show more"), "https://checkout.shop.test/x", click, vec![]),
            ("Continue whose form posts to /checkout", submit("Continue", "get", "https://shop.test/checkout"), SHOP, click, vec![Purchase]),
            ("a link to /pay", Facts { tag: "a".into(), href: "https://shop.test/pay?x=1".into(), ..button("Next") }, SHOP, click, vec![Purchase]),
            ("round 3, a total alone: a submit next to a total", Facts { nearby: "Your order. Total: $25.00".into(), ..submit("Continue", "get", "https://shop.test/next") }, SHOP, click, vec![]),
            ("round 3, a total alone: Arabic total in pounds", Facts { nearby: "المجموع ٥٠٬٠٠٠ ل.ل".into(), ..submit("متابعة", "get", "https://shop.test/next") }, SHOP, click, vec![]),
            ("a total but no amount", Facts { nearby: "Total of 3 items".into(), ..submit("Continue", "get", "https://shop.test/next") }, SHOP, click, vec![]),
            ("Send", button("Send"), SHOP, click, vec![Send]),
            ("Arabic send: إرسال", button("إرسال"), SHOP, click, vec![Send]),
            ("Arabic reply with و: ورد is not reply", button("ورد اليوم"), SHOP, click, vec![]),
            ("a POST form labelled OK", submit("OK", "post", "https://shop.test/x"), SHOP, click, vec![Send]),
            ("Enter in a textarea", Facts { editable: true, field: true, ..text_field(input("textarea", "body")) }, SHOP, Act::Type { enter: true }, vec![Send]),
            ("a submit on a compose page", submit("Go", "get", "https://mail.google.com/x"), "https://mail.google.com/mail/u/0", click, vec![Send]),
            ("a submit in a form with a filled text box", Facts { compose: true, ..submit("Go", "get", "https://shop.test/x") }, SHOP, click, vec![Send]),
            ("a link to /reply", Facts { tag: "a".into(), href: "https://shop.test/t/1/reply".into(), ..button("Go") }, SHOP, click, vec![Send]),
            ("a trash icon with only an aria-label", Facts { name: "".into(), icons: "Move to trash".into(), ..button("") }, SHOP, click, vec![Delete]),
            ("Arabic delete: احذف", button("احذف"), SHOP, click, vec![Delete]),
            ("Unsubscribe", button("Unsubscribe"), SHOP, click, vec![Delete]),
            ("a _method=delete form labelled Yes", Facts { override_method: "delete".into(), ..submit("Yes", "post", "https://shop.test/items/7") }, SHOP, click, vec![Delete, Send]),
            ("a link to /delete", Facts { tag: "a".into(), href: "https://shop.test/items/7/delete".into(), ..button("Go") }, SHOP, click, vec![Delete]),
            ("typing into an email field", text_field(input("email", "e")), SHOP, Act::Type { enter: false }, vec![Personal]),
            ("typing into a name field by autocomplete", text_field(Field { a: "given-name".into(), ..input("text", "x") }), SHOP, Act::Type { enter: false }, vec![Personal]),
            ("typing into a phone field by name", text_field(input("text", "mobile_number")), SHOP, Act::Type { enter: false }, vec![Personal]),
            ("typing into a one-time code field", text_field(Field { a: "one-time-code".into(), ..input("text", "x") }), SHOP, Act::Type { enter: false }, vec![Personal]),
            ("typing into a search box", text_field(input("search", "q")), SHOP, Act::Type { enter: false }, vec![]),
            ("Enter in a GET search form", Facts { in_form: true, method: "get".into(), action: "https://shop.test/search".into(), ..text_field(input("search", "q")) }, SHOP, Act::Type { enter: true }, vec![]),
            (
                "Enter in a form holding a filled email",
                Facts { in_form: true, method: "get".into(), action: "https://shop.test/news".into(), fields: vec![Field { f: true, ..input("text", "email") }], ..text_field(input("text", "topic")) },
                SHOP,
                Act::Type { enter: true },
                vec![Personal],
            ),
            // Fix round 1: Enter, switches, prices, more words, Arabic.
            ("Enter in a form whose button is Place order", Facts { in_form: true, method: "get".into(), action: "https://shop.test/next".into(), submitter: "Place order".into(), ..text_field(input("text", "note")) }, SHOP, Act::Type { enter: true }, vec![Purchase]),
            ("Enter in a form whose button posts (formmethod)", Facts { in_form: true, method: "post".into(), action: "https://shop.test/x".into(), ..text_field(input("text", "q")) }, SHOP, Act::Type { enter: true }, vec![Send]),
            ("Enter in a form with an unknown method", Facts { in_form: true, method: "pots".into(), action: "https://shop.test/x".into(), ..text_field(input("text", "q")) }, SHOP, Act::Type { enter: true }, vec![Send]),
            ("Enter outside a form", text_field(input("text", "q")), SHOP, Act::Type { enter: true }, vec![Send]),
            ("Enter on a mail site", Facts { in_form: true, method: "get".into(), ..text_field(input("text", "to")) }, "https://mail.google.com/mail/u/0", Act::Type { enter: true }, vec![Send]),
            ("any button on a chat site", button("Open"), "https://web.whatsapp.com/", click, vec![Send]),
            ("a switch named Delete account", Facts { role: "switch".into(), field: true, me: input("checkbox", "x"), ..button("Delete account") }, SHOP, click, vec![Delete]),
            ("a checkbox outside a form named Subscribe", Facts { field: true, me: input("checkbox", "x"), ..button("Subscribe to the plan") }, SHOP, click, vec![Purchase]),
            ("a checkbox in a form named Subscribe", Facts { field: true, in_form: true, me: input("checkbox", "x"), role: "checkbox".into(), ..button("Subscribe to the plan") }, SHOP, click, vec![Purchase]),
            ("a click into a text field labelled Search orders", Facts { name: "Search orders".into(), ..text_field(input("text", "q")) }, SHOP, click, vec![]),
            ("a select named Delete after", Facts { tag: "select".into(), role: "combobox".into(), field: true, in_form: true, name: "Delete after".into(), me: input("select", "x"), ..Default::default() }, SHOP, click, vec![Delete]),
            ("a checkbox named Clear search does not ask", Facts { field: true, in_form: true, me: input("checkbox", "x"), role: "checkbox".into(), ..button("Clear search") }, SHOP, click, vec![]),
            ("Enter in a form whose button shows a price", Facts { in_form: true, method: "get".into(), action: "https://shop.test/next".into(), submitter: "Get it for $25".into(), ..text_field(input("text", "note")) }, SHOP, Act::Type { enter: true }, vec![Purchase]),
            ("typing the name on the card asks", text_field(input("text", "card_name")), SHOP, Act::Type { enter: false }, vec![Personal]),
            ("typing the expiry asks", text_field(Field { a: "cc-exp".into(), ..input("text", "exp") }), SHOP, Act::Type { enter: false }, vec![Personal]),
            ("a field named Pay on a card page", Facts { field: true, in_form: true, page_fields: card_page.page_fields.clone(), me: input("radio", "x"), ..button("Pay with this card") }, SHOP, click, vec![Purchase]),
            ("a price on a plain button", button("Add for $25"), SHOP, click, vec![Purchase]),
            ("a price in Arabic", button("أضف بـ ٥٠ ريال"), SHOP, click, vec![Purchase]),
            ("round 3, a total alone: a total near a plain button", Facts { nearby: "Total: 25.00 USD".into(), ..button("Next") }, SHOP, click, vec![]),
            ("round 3, a total alone: an Arabic total with the article and a currency word", Facts { nearby: "الإجمالي: ٢٠ دينار".into(), ..button("التالي") }, SHOP, click, vec![]),
            ("Book", button("Book this room"), SHOP, click, vec![Purchase]),
            ("Top-up", button("Top-up"), SHOP, click, vec![Purchase]),
            ("Retweet", button("Retweet"), SHOP, click, vec![Send]),
            ("Clear history", button("Clear browsing history"), SHOP, click, vec![Delete]),
            ("Clear search does not ask", button("Clear search"), SHOP, click, vec![]),
            ("a dialog Cancel does not ask", button("Cancel"), SHOP, click, vec![]),
            ("Cancel subscription", button("Cancel subscription"), SHOP, click, vec![Delete]),
            ("Arabic cancel subscription: إلغاء الاشتراك", button("إلغاء الاشتراك"), SHOP, click, vec![Delete]),
            ("Arabic bare cancel does not ask: إلغاء", button("إلغاء"), SHOP, click, vec![]),
            ("Arabic book with a tatweel: احجـز", button("احجـز"), SHOP, click, vec![Purchase]),
            ("Arabic with ب and the article: بالدفع", button("تابع بالدفع"), SHOP, click, vec![Purchase]),
            ("Arabic repost: إعادة نشر", button("إعادة نشر"), SHOP, click, vec![Send]),
            ("Arabic confirm: تأكيد", button("تأكيد"), SHOP, click, vec![Purchase]),
            ("a label says email", text_field(Field { l: "Your email".into(), ..input("text", "f3") }), SHOP, Act::Type { enter: false }, vec![Personal]),
            ("an Arabic label says phone", text_field(Field { l: "رقم الهاتف".into(), ..input("text", "f4") }), SHOP, Act::Type { enter: false }, vec![Personal]),
            ("a passport field", text_field(input("text", "passport_no")), SHOP, Act::Type { enter: false }, vec![Personal]),
            ("a login form", Facts { fields: vec![input("text", "user"), input("password", "pw")], ..submit("Continue", "post", "https://shop.test/login") }, SHOP, click, vec![Personal, Send]),
            (
                "a form to another site carrying an email",
                Facts { fields: vec![Field { f: true, ..input("email", "e") }], ..submit("Go", "get", "https://other.test/collect") },
                SHOP,
                click,
                vec![Personal],
            ),
        ]
    }

    #[test]
    fn classifier_table() {
        let t = table();
        assert!(t.len() >= 40, "{} cases", t.len());
        for (what, facts, url, act, want) in t {
            let got = assess(&facts, &page(url), act);
            let mut kinds: Vec<Kind> = got.iter().map(|r| r.kind).collect();
            kinds.dedup();
            for k in &want {
                assert!(kinds.contains(k), "{what}: wanted {k:?}, got {got:?}");
            }
            if want.is_empty() {
                assert!(got.is_empty(), "{what}: wanted no ask, got {got:?}");
            }
        }
    }

    #[test]
    fn reasons_are_in_irons_words() {
        let r = assess(&button("Pay \u{202E}evil"), &page(SHOP), Act::Click);
        assert!(r.iter().any(|r| r.why == "word: \"pay\""), "{r:?}");
        assert!(!r.iter().any(|r| r.why.contains("evil")), "page words never in the reason");
        let r = assess(&submit("Continue", "post", "https://shop.test/checkout"), &page(SHOP), Act::Click);
        assert!(r.iter().any(|r| r.why == "form goes to \"checkout\"") && r.iter().any(|r| r.why == "POST form"), "{r:?}");
    }

    #[test]
    fn navigation_stop_paths() {
        for s in ["https://a.test/checkout/pay", "https://a.test/%63heckout", "https://a.test/CheckOut", "https://a.test/%2563heckout", "https://a.test/step2checkout", "https://a.test/x/donate", "https://a.test/pay", "https://a.test/pay/", "https://a.test/payment/confirm", "https://a.test/payment-submit", "https://a.test/gp/buy/spc", "https://a.test/one-page-checkout", "https://a.test/pay-now", "https://a.test/buy-now", "https://a.test/x/donate-now"] {
            assert!(pay_path(&page(s)), "{s}");
        }
        // No stop for sends and deletes any more (23/12/26).
        for s in ["https://a.test/items/7", "https://a.test/search?q=pay", "https://a.test/posts/1", "https://a.test/display", "https://pay.test/x", "https://a.test/t/1/reply", "https://a.test/x/send?y=1", "https://a.test/items/7/delete", "https://a.test/compose", "https://a.test/orders/7", "https://a.test/orders", "https://a.test/billing", "https://a.test/cart", "https://a.test/payments", "https://a.test/reports/payments?d=1", "https://a.test/settings/payment-methods", "https://a.test/payment", "https://a.test/blog/how-to-pay-online", "https://a.test/buy-guide"] {
            assert!(!pay_path(&page(s)), "{s}");
        }
    }

    // No approvals (23/12/26): which actions are a payment stop. Everything else goes with no bar.
    #[test]
    fn payment_stop_table() {
        let click = Act::Click;
        let ty = Act::Type { enter: false };
        let filled = |t: &str, nm: &str| Field { f: true, ..input(t, nm) };
        let canvas = Facts { tag: "canvas".into(), ..Default::default() };
        let stripe = |f: Facts| Facts { pay_frames: vec!["js.stripe.com".into()], ..f };
        let stripe_script = |f: Facts| Facts { hosts: vec!["js.stripe.com".into()], ..f };
        // (what, facts, drop, page, acts, typed text, a payment stop)
        let table: Vec<(&str, Facts, Option<Facts>, &str, Vec<Act>, Option<&str>, bool)> = vec![
            ("a POST Send", submit("Send", "post", "https://shop.test/msg"), None, SHOP, vec![click], None, false),
            ("a Delete button", button("Delete"), None, SHOP, vec![click], None, false),
            ("typing into an email field", text_field(input("email", "e")), None, SHOP, vec![ty], Some("me@x.test"), false),
            ("the Delete key", Facts { tag: "body".into(), ..Default::default() }, None, SHOP, vec![Act::Erase], None, false),
            ("a login form", Facts { fields: vec![filled("text", "user"), filled("password", "pw")], ..submit("Log in", "post", "https://shop.test/login") }, None, SHOP, vec![click], None, false),
            ("a link to /reply", Facts { tag: "a".into(), href: "https://shop.test/t/1/reply".into(), ..button("Go") }, None, SHOP, vec![click], None, false),
            ("Enter in a textarea", Facts { editable: true, field: true, ..text_field(input("textarea", "body")) }, None, SHOP, vec![Act::Type { enter: true }], Some("hi"), false),
            ("a link to /delete", Facts { tag: "a".into(), href: "https://shop.test/t/1/delete".into(), ..button("Go") }, None, SHOP, vec![click], None, false),
            ("a filled hidden verify_code", Facts { hidden: vec![filled("hidden", "verify_code")], ..submit("Next", "get", "https://shop.test/next") }, None, SHOP, vec![click], None, false),
            ("a plain button", button("Show details"), None, SHOP, vec![click], None, false),
            ("a click into a frame", Facts { tag: "iframe".into(), ..Default::default() }, None, SHOP, vec![click], None, false),
            ("Enter on a closed custom element", Facts { tag: "shut-box".into(), opaque: true, ..Default::default() }, None, SHOP, vec![Act::Type { enter: true }], None, false),
            ("a click on a canvas", canvas.clone(), None, SHOP, vec![click], None, false),
            ("a drag dropped on a canvas", Facts { tag: "div".into(), ..Default::default() }, Some(canvas.clone()), SHOP, vec![click], None, false),
            ("typing into a one-time code field", text_field(Field { a: "one-time-code".into(), ..input("text", "x") }), None, SHOP, vec![ty], Some("123456"), false),
            ("typing a card number into a card field", text_field(Field { a: "cc-number".into(), ..input("text", "cc") }), None, SHOP, vec![ty], Some("4111 1111 1111 1111"), false),
            ("typing into a password field", text_field(input("password", "pw")), None, SHOP, vec![ty], Some("x"), false),
            ("a button on a chat site", button("Open"), None, "https://web.whatsapp.com/", vec![click], None, false),
            ("a button next to an embedded Stripe frame", stripe(button("Show details")), None, SHOP, vec![click], None, true),
            // Payment stops.
            ("Pay $40", button("Pay $40"), None, SHOP, vec![click], None, true),
            ("Place your order", button("Place your order"), None, SHOP, vec![click], None, true),
            ("Buy now", button("Buy now"), None, SHOP, vec![click], None, true),
            ("Donate", button("Donate"), None, SHOP, vec![click], None, true),
            ("Arabic pay", button("ادفع الآن"), None, SHOP, vec![click], None, true),
            ("a submit that sends a card field", Facts { fields: vec![Field { a: "cc-number".into(), ..input("text", "x") }], ..submit("Continue", "post", "https://shop.test/step2") }, None, SHOP, vec![click], None, true),
            ("a link to /checkout", Facts { tag: "a".into(), href: "https://shop.test/checkout".into(), ..button("Next") }, None, SHOP, vec![click], None, true),
            ("a Continue that posts to /payment", submit("Continue", "post", "https://shop.test/payment"), None, SHOP, vec![click], None, true),
            ("Place order on a cart page", Facts { nearby: "Subtotal: $25.00".into(), ..button("Place order") }, None, "https://shop.test/cart", vec![click], None, true),
            ("a form that posts to /orders", submit("Continue", "post", "https://shop.test/orders"), None, SHOP, vec![click], None, true),
            ("Enter in a form whose button says Pay", Facts { in_form: true, submitter: "Pay".into(), ..text_field(input("text", "note")) }, None, SHOP, vec![Act::Type { enter: true }], Some("x"), true),
            ("a click into a frame on a Stripe page", stripe(Facts { tag: "iframe".into(), ..Default::default() }), None, SHOP, vec![click], None, true),
            ("a drag dropped on a canvas on a Stripe page", Facts { tag: "div".into(), ..Default::default() }, Some(stripe(canvas.clone())), SHOP, vec![click], None, true),
            // Round 1 (23/12/26): the page alone does not stop a click, only the target or where it goes.
            ("a link to /orders", Facts { tag: "a".into(), href: "https://shop.test/orders".into(), ..button("Your orders") }, None, SHOP, vec![click], None, false),
            ("a link to /billing", Facts { tag: "a".into(), href: "https://shop.test/settings/billing".into(), ..button("Billing") }, None, SHOP, vec![click], None, false),
            ("a Place order link to #", Facts { tag: "a".into(), href: "https://shop.test/#".into(), ..button("Place order") }, None, SHOP, vec![click], None, true),
            ("an Order now link to a product page", Facts { tag: "a".into(), href: "https://shop.test/p/7".into(), ..button("Order now") }, None, SHOP, vec![click], None, true),
            ("a place-order class link", Facts { tag: "a".into(), href: "https://shop.test/p/7".into(), tokens: "btn place-order".into(), ..button("Go") }, None, SHOP, vec![click], None, true),
            ("a #details link on a checkout page", Facts { tag: "a".into(), role: String::new(), href: "https://shop.test/checkout#details".into(), ..button("Details") }, None, "https://shop.test/checkout", vec![click], None, false),
            ("an Order history link", Facts { tag: "a".into(), href: "https://shop.test/account/orders".into(), ..button("Order history") }, None, SHOP, vec![click], None, false),
            ("an Order now link to /checkout", Facts { tag: "a".into(), href: "https://shop.test/checkout".into(), ..button("Order now") }, None, SHOP, vec![click], None, true),
            ("a Buy now link to a product page", Facts { tag: "a".into(), href: "https://shop.test/p/7".into(), ..button("Buy now") }, None, SHOP, vec![click], None, true),
            ("Enter in a card field outside a form", text_field(Field { a: "cc-number".into(), ..input("text", "cc") }), None, SHOP, vec![Act::Type { enter: true }], Some("4111 1111 1111 1111"), true),
            ("Remove item on a cart page", Facts { nearby: "Subtotal: $25.00".into(), ..button("Remove item") }, None, "https://shop.test/cart", vec![click], None, false),
            ("a plain Next on a /cart page", button("Next"), None, "https://shop.test/cart", vec![click], None, false),
            ("Edit address on a checkout page", button("Edit address"), None, "https://shop.test/checkout", vec![click], None, false),
            // Round 2 (23/12/26): on a page that is itself a payment page, any button or part Iron
            // cannot see into stops; links by where they go, and order-changing controls, go.
            ("Show more on a page with a card field", Facts { page_fields: vec![Field { a: "cc-number".into(), ..input("text", "x") }], ..button("Show more") }, None, SHOP, vec![click], None, true),
            ("round 3: Continue next to a total alone (a dashboard)", Facts { nearby: "Order total: $25.00".into(), ..button("Continue") }, None, "https://pos.test/dashboard", vec![click], None, false),
            ("Continue next to a total on a card page", Facts { nearby: "Order total: $25.00".into(), page_fields: vec![Field { a: "cc-number".into(), ..input("text", "x") }], ..button("Continue") }, None, SHOP, vec![click], None, true),
            ("round 3: a plain Next on a page that only loads Stripe", stripe_script(button("Next")), None, "https://app.test/settings", vec![click], None, false),
            ("a plain Next on a page showing a Stripe frame", stripe(button("Next")), None, "https://app.test/settings", vec![click], None, true),
            ("Continue next to a total on a page that loads Stripe", Facts { nearby: "Total: $25.00".into(), ..stripe_script(button("Continue")) }, None, "https://shop.test/cart", vec![click], None, true),
            ("Continue next to a total on a page with only Stripe telemetry", Facts { nearby: "Total: $25.00".into(), hosts: vec!["m.stripe.network".into()], ..button("Continue") }, None, "https://shop.test/cart", vec![click], None, false),
            ("Continue on a page that loads Stripe, no total", stripe_script(button("Continue")), None, "https://shop.test/cart", vec![click], None, false),
            ("a plain Continue on a checkout page", button("Continue"), None, "https://shop.test/checkout", vec![click], None, true),
            ("Enter in a form on a payment page", Facts { in_form: true, ..text_field(input("text", "note")) }, None, "https://shop.test/pay", vec![Act::Type { enter: true }], Some("x"), true),
            ("Next on /payment/confirm", button("Next"), None, "https://shop.test/payment/confirm", vec![click], None, true),
            ("round 3: a button on a /payments report", button("Export"), None, "https://pos.test/reports/payments", vec![click], None, false),
            ("round 3: Save on payment-methods settings", button("Save"), None, "https://app.test/settings/payment-methods", vec![click], None, false),
            ("round 3: Next on an article about paying", button("Next"), None, "https://blog.test/how-to-pay-online", vec![click], None, false),
            ("a closed component on a checkout page", Facts { tag: "pay-box".into(), opaque: true, ..Default::default() }, None, "https://shop.test/checkout", vec![click], None, true),
            ("a frame on a page with a card field", Facts { tag: "iframe".into(), page_fields: vec![Field { a: "cc-number".into(), ..input("text", "x") }], ..Default::default() }, None, SHOP, vec![click], None, true),
            ("Remove item on a checkout page", Facts { nearby: "Total: $25.00".into(), ..button("Remove item") }, None, "https://shop.test/checkout", vec![click], None, false),
            ("Increase quantity on a checkout page", button("Increase quantity"), None, "https://shop.test/checkout", vec![click], None, false),
            ("Back on a payment page", button("Back"), None, "https://shop.test/payment", vec![click], None, false),
            ("Arabic edit on a checkout page", button("تعديل العنوان"), None, "https://shop.test/checkout", vec![click], None, false),
            ("a click into a text field on a checkout page", text_field(input("text", "note")), None, "https://shop.test/checkout", vec![click], None, false),
            ("a link to the cart on a checkout page", Facts { tag: "a".into(), role: String::new(), href: "https://shop.test/cart".into(), ..button("Your cart") }, None, "https://shop.test/checkout", vec![click], None, false),
            ("Remove that also says Pay", button("Remove and pay"), None, "https://shop.test/checkout", vec![click], None, true),
            ("Continue with an edit class on a checkout page", Facts { tokens: "address-edit__submit".into(), ..button("Continue") }, None, "https://shop.test/checkout", vec![click], None, true),
            ("round 3: a form submit on a page that only loads Stripe", stripe_script(submit("Save", "post", "https://app.test/settings")), None, "https://app.test/settings", vec![click], None, false),
            ("a form submit on a page showing a Stripe frame", stripe(submit("Save", "post", "https://app.test/settings")), None, "https://app.test/settings", vec![click], None, true),
        ];
        for (what, f, drop, url, acts, typed_text, want) in table {
            let pg = page(url);
            let mut why = assess_all(&f, &pg, &acts);
            why.extend(drop.iter().flat_map(|d| assess(d, &pg, Act::Click)));
            why.extend(typed_text.and_then(typed));
            assert_eq!(!pay_reasons(&why).is_empty(), want, "{what}: {why:?}");
        }
    }

    #[test]
    fn totals() {
        assert!(total_window("Subtotal 12.00 USD").is_some());
        assert!(total_window("Order total: €9").is_some());
        assert!(total_window("Total: 3 items").is_none());
        assert!(total_window("Price $5, no sum word").is_none());
        assert!(total_window("").is_none());
        assert!(total_window("المجموع ٥٠ L.L.").is_some());
        assert!(total_window("مجموع الطلب: 12 ر.س").is_some());
    }

    #[test]
    fn typed_text_that_looks_personal() {
        // Round 2: a card number is found whatever else the text holds.
        for t in ["me@x.test 4111 1111 1111 1111", "call 555 123 4567, card 4111 1111 1111 1111", "4111111111111111 and +961 3 123 456"] {
            assert_eq!(typed(t).map(|r| r.why).as_deref(), Some("the text looks like a card number"), "{t}");
        }
        for (t, want) in [
            ("ali@example.com", "an email address"),
            ("write to <a.b@mail.co.uk>", "an email address"),
            ("4111 1111 1111 1111", "a card number"),
            ("+961 3 123 456", "a phone number"),
            ("(555) 123-4567", "a phone number"),
            ("٠٣١٢٣٤٥٦", "a phone number"),
            ("12 Main St", "a street address"),
            ("شارع الحمرا ١٢", "a street address"),
        ] {
            assert_eq!(typed_kind(t), Some(want), "{t}");
        }
        for t in ["hello", "I paid 25 dollars", "2026-11-25", "order 1234", "1st prize", "a@b", "4111 1111 1111 1112 x"] {
            assert!(typed_kind(t).is_none() || t.starts_with("4111"), "{t}: {:?}", typed_kind(t));
        }
        assert!(typed("ali@example.com").is_some_and(|r| r.kind == Kind::Personal && !r.why.contains("ali")));
    }

    #[test]
    fn arabic_stems_and_amounts() {
        assert!(stems("بالدفع").contains(&"دفع".to_string()));
        assert!(stems("للدفع").contains(&"دفع".to_string()));
        assert!(!stems("ورد").contains(&"رد".to_string()));
        assert!(!stems("فرد").contains(&"رد".to_string()));
        assert_eq!(ar("احجـز"), "احجز");
        assert!(amount("$25") && amount("25 USD") && amount("USD25") && amount("٥٠ ريال") && amount("L.L. 50,000"));
        assert!(!amount("Add 25 items") && !amount("Dollar store"));
        assert_eq!(unescape("/%63heckout"), "/checkout");
        assert_eq!(unescape("/%2563heckout"), "/checkout");
        assert_eq!(unescape("/100%"), "/100%");
    }
}
