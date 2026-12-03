// Which address kind a form field wants (plan P2, pure Rust, no page access). The input is what
// autofill.js read from the page: untrusted text, already cut to 60 characters per string.
// Order: fields that are never filled (password, search, hidden, login, card, code), then the
// autocomplete tokens (section-*, shipping and billing are allowed in front), then words in the
// name, id, label and placeholder (English and Arabic). A street-address textarea is one kind.
use super::Address;
use serde::Deserialize;

/// One field as autofill.js describes it.
#[derive(Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct Field {
    /// "input", "select" or "textarea".
    pub tag: String,
    /// The input's type ("" for select and textarea).
    #[serde(rename = "type")]
    pub typ: String,
    pub ac: String,
    pub name: String,
    pub id: String,
    pub label: String,
    pub ph: String,
    /// -1: no maxlength.
    pub max: i64,
    /// A select's options: (value, text).
    pub opts: Vec<(String, String)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Kind {
    Full,
    Given,
    Family,
    Org,
    /// The whole street (a street-address field): the lines joined.
    Street,
    Street1,
    Street2,
    Street3,
    City,
    State,
    Zip,
    Country,
    Phone,
    Email,
}

impl Kind {
    /// Iron's own name for the kind, as the preview shows it.
    pub fn shown(self) -> &'static str {
        match self {
            Kind::Full => "Name",
            Kind::Given => "First name",
            Kind::Family => "Last name",
            Kind::Org => "Company",
            Kind::Street => "Street",
            Kind::Street1 => "Street line 1",
            Kind::Street2 => "Street line 2",
            Kind::Street3 => "Street line 3",
            Kind::City => "City",
            Kind::State => "State",
            Kind::Zip => "ZIP or postal code",
            Kind::Country => "Country",
            Kind::Phone => "Phone",
            Kind::Email => "Email",
        }
    }

    /// The value this kind gets from `a`. `multiline`: a textarea takes the street lines on lines.
    pub fn value(self, a: &Address, multiline: bool) -> String {
        let join = |parts: &[&str], sep: &str| parts.iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(sep);
        match self {
            Kind::Full => join(&[&a.given, &a.family], " "),
            Kind::Given => a.given.clone(),
            Kind::Family => a.family.clone(),
            Kind::Org => a.org.clone(),
            Kind::Street => join(&[&a.street1, &a.street2, &a.street3], if multiline { "\n" } else { ", " }),
            Kind::Street1 => a.street1.clone(),
            Kind::Street2 => a.street2.clone(),
            Kind::Street3 => a.street3.clone(),
            Kind::City => a.city.clone(),
            Kind::State => a.state.clone(),
            Kind::Zip => a.zip.clone(),
            Kind::Country => a.country.clone(),
            Kind::Phone => a.phone.clone(),
            Kind::Email => a.email.clone(),
        }
    }
}

/// Input types that never get an address value.
const NEVER_TYPES: &[&str] = &["password", "search", "hidden", "checkbox", "radio", "file", "submit", "button", "image", "reset", "range", "color", "date", "datetime-local", "time", "month", "week", "number"];
/// Words that make a field never filled: logins, cards, codes, coupons.
const NEVER_WORDS: &[&str] = &["password", "passwd", "pass", "passcode", "pwd", "login", "username", "user", "userid", "search", "query", "card", "cardholder", "ccnum", "cc", "cvc", "cvv", "csc", "cvn", "expiry", "expiration", "exp", "otp", "pin", "verification", "captcha", "coupon", "promo", "voucher", "gift", "discount", "referral", "iban", "ssn", "tax", "vat"];
const NEVER_AR: &[&str] = &["كلمة المرور", "كلمة السر", "البطاقة", "رمز التحقق", "كوبون", "بحث"];

/// The field's words: camelCase and letter-digit runs split, lowercased, anything else a space.
fn words(s: &str) -> Vec<String> {
    let mut out = String::with_capacity(s.len() + 8);
    let mut prev: Option<char> = None;
    for c in s.chars() {
        if let Some(p) = prev {
            let split = (p.is_lowercase() && c.is_uppercase()) || (p.is_alphabetic() && c.is_ascii_digit()) || (p.is_ascii_digit() && c.is_alphabetic());
            if split {
                out.push(' ');
            }
        }
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else {
            out.push(' ');
        }
        prev = Some(c);
    }
    out.split_whitespace().map(str::to_string).collect()
}

/// The kind from the autocomplete attribute: Some(Some(kind)), Some(None) for a token that says
/// "never" (a card, a login, a code), None when it says nothing useful (off, on, empty, unknown).
fn from_autocomplete(ac: &str) -> Option<Option<Kind>> {
    let toks: Vec<String> = ac.split_whitespace().map(str::to_ascii_lowercase).collect();
    let mut rest = toks.iter().map(String::as_str).filter(|t| !t.starts_with("section-") && !matches!(*t, "shipping" | "billing" | "home" | "work" | "mobile" | "fax" | "pager" | "webauthn"));
    let t = rest.next()?;
    Some(match t {
        "name" => Some(Kind::Full),
        "given-name" => Some(Kind::Given),
        "family-name" => Some(Kind::Family),
        "organization" => Some(Kind::Org),
        "street-address" => Some(Kind::Street),
        "address-line1" => Some(Kind::Street1),
        "address-line2" => Some(Kind::Street2),
        "address-line3" => Some(Kind::Street3),
        "address-level2" => Some(Kind::City),
        "address-level1" => Some(Kind::State),
        "postal-code" => Some(Kind::Zip),
        "country" | "country-name" => Some(Kind::Country),
        "tel" | "tel-national" => Some(Kind::Phone),
        "email" => Some(Kind::Email),
        "off" | "on" => return None,
        t if t.starts_with("cc-") || t.ends_with("-password") || matches!(t, "username" | "one-time-code" | "nickname" | "honorific-prefix" | "honorific-suffix" | "additional-name" | "organization-title" | "address-level3" | "address-level4" | "tel-country-code" | "tel-area-code" | "tel-local" | "tel-extension" | "bday" | "bday-day" | "bday-month" | "bday-year" | "sex" | "url" | "photo" | "impp" | "language" | "transaction-currency" | "transaction-amount") => None,
        _ => return None,
    })
}

/// The kind a field wants, or None (never filled, or no match).
pub fn kind(f: &Field) -> Option<Kind> {
    let tag = f.tag.as_str();
    let typ = f.typ.to_ascii_lowercase();
    if !matches!(tag, "input" | "select" | "textarea") || (tag == "input" && NEVER_TYPES.contains(&typ.as_str())) {
        return None;
    }
    let ac = f.ac.to_ascii_lowercase();
    // A card, login or code token anywhere in autocomplete: never, whatever else it says.
    if ac.split_whitespace().any(|t| t.starts_with("cc-") || t.ends_with("-password") || t == "username" || t == "one-time-code") {
        return None;
    }
    let text = [f.name.as_str(), f.id.as_str(), f.label.as_str(), f.ph.as_str()].join(" ");
    let w = words(&text);
    let has = |x: &str| w.iter().any(|y| y == x);
    let raw = text.to_lowercase();
    // Words that make a field never filled. "code" alone is a code field unless it is a postal, zip or country code.
    let postal = has("postal") || has("zip") || has("postcode") || has("post") || raw.contains("الرمز البريدي");
    if NEVER_WORDS.iter().any(|x| has(x)) || NEVER_AR.iter().any(|x| raw.contains(x)) || (has("code") && !postal && !has("country")) {
        return None;
    }
    match from_autocomplete(&ac) {
        Some(Some(k)) => return Some(if k == Kind::Street1 && tag == "textarea" { Kind::Street } else { k }),
        Some(None) => return None,
        None => {}
    }
    if tag == "input" && typ == "email" || has("email") || has("mail") || raw.contains("e-mail") || raw.contains("البريد الإلكتروني") || raw.contains("البريد الالكتروني") {
        return Some(Kind::Email);
    }
    if tag == "input" && typ == "tel" || ["phone", "telephone", "tel", "mobile", "cell"].iter().any(|x| has(x)) || ["هاتف", "جوال", "الجوال", "الهاتف"].iter().any(|x| raw.contains(x)) {
        return Some(Kind::Phone);
    }
    if postal {
        return Some(Kind::Zip);
    }
    if ["city", "town", "locality", "suburb"].iter().any(|x| has(x)) || raw.contains("المدينة") || raw.contains("مدينة") {
        return Some(Kind::City);
    }
    if ["state", "province", "region", "county", "prefecture"].iter().any(|x| has(x)) || raw.contains("المنطقة") || raw.contains("الولاية") {
        return Some(Kind::State);
    }
    if has("country") || raw.contains("الدولة") || raw.contains("البلد") {
        return Some(Kind::Country);
    }
    if has("company") || has("organization") || has("organisation") || (has("business") && has("name")) || raw.contains("الشركة") {
        return Some(Kind::Org);
    }
    let line = |n: &str| has(n) || has(&format!("line{n}")) || has(&format!("address{n}")) || has(&format!("addr{n}")) || has(&format!("street{n}"));
    let streetish = has("address") || has("addr") || has("street") || has("line") || raw.contains("العنوان");
    if (streetish && line("3")) || has("address3") {
        return Some(Kind::Street3);
    }
    if (streetish && line("2")) || ["apt", "apartment", "suite", "unit", "building", "flat"].iter().any(|x| has(x)) {
        return Some(Kind::Street2);
    }
    if streetish {
        return Some(if tag == "textarea" { Kind::Street } else { Kind::Street1 });
    }
    if ["first", "fname", "given", "forename", "firstname", "givenname"].iter().any(|x| has(x)) || raw.contains("الاسم الأول") {
        return Some(Kind::Given);
    }
    if ["last", "lname", "surname", "family", "lastname", "familyname"].iter().any(|x| has(x)) || raw.contains("اسم العائلة") {
        return Some(Kind::Family);
    }
    if has("name") || has("fullname") || raw.contains("الاسم") {
        return Some(Kind::Full);
    }
    None
}

/// US states, and a few countries Iron matches by code or name.
const STATES: &[(&str, &str)] = &[
    ("AL", "Alabama"), ("AK", "Alaska"), ("AZ", "Arizona"), ("AR", "Arkansas"), ("CA", "California"), ("CO", "Colorado"), ("CT", "Connecticut"), ("DE", "Delaware"), ("DC", "District of Columbia"), ("FL", "Florida"), ("GA", "Georgia"), ("HI", "Hawaii"), ("ID", "Idaho"), ("IL", "Illinois"), ("IN", "Indiana"), ("IA", "Iowa"), ("KS", "Kansas"), ("KY", "Kentucky"), ("LA", "Louisiana"), ("ME", "Maine"), ("MD", "Maryland"), ("MA", "Massachusetts"), ("MI", "Michigan"), ("MN", "Minnesota"), ("MS", "Mississippi"), ("MO", "Missouri"), ("MT", "Montana"), ("NE", "Nebraska"), ("NV", "Nevada"), ("NH", "New Hampshire"), ("NJ", "New Jersey"), ("NM", "New Mexico"), ("NY", "New York"), ("NC", "North Carolina"), ("ND", "North Dakota"), ("OH", "Ohio"), ("OK", "Oklahoma"), ("OR", "Oregon"), ("PA", "Pennsylvania"), ("RI", "Rhode Island"), ("SC", "South Carolina"), ("SD", "South Dakota"), ("TN", "Tennessee"), ("TX", "Texas"), ("UT", "Utah"), ("VT", "Vermont"), ("VA", "Virginia"), ("WA", "Washington"), ("WV", "West Virginia"), ("WI", "Wisconsin"), ("WY", "Wyoming"), ("PR", "Puerto Rico"),
];
const COUNTRIES: &[(&str, &[&str])] = &[
    ("US", &["United States", "United States of America", "USA"]),
    ("GB", &["United Kingdom", "UK", "Great Britain"]),
    ("CA", &["Canada"]),
    ("SA", &["Saudi Arabia", "المملكة العربية السعودية", "السعودية"]),
    ("AE", &["United Arab Emirates", "UAE", "الإمارات العربية المتحدة", "الإمارات"]),
    ("KW", &["Kuwait", "الكويت"]),
    ("QA", &["Qatar", "قطر"]),
    ("BH", &["Bahrain", "البحرين"]),
    ("OM", &["Oman", "عمان"]),
    ("JO", &["Jordan", "الأردن"]),
    ("LB", &["Lebanon", "لبنان"]),
    ("IQ", &["Iraq", "العراق"]),
    ("EG", &["Egypt", "مصر"]),
    ("SY", &["Syria", "سوريا"]),
    ("MX", &["Mexico"]),
    ("DE", &["Germany"]),
    ("FR", &["France"]),
    ("AU", &["Australia"]),
    ("IN", &["India"]),
];

fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Every way `value` may be written in a select (itself, then the code or the name it pairs with).
fn spellings(kind: Kind, value: &str) -> Vec<String> {
    let v = norm(value);
    let mut out = vec![v.clone()];
    match kind {
        Kind::State => {
            for (a, n) in STATES {
                if norm(a) == v || norm(n) == v {
                    out.extend([norm(a), norm(n)]);
                }
            }
        }
        Kind::Country => {
            for (c, names) in COUNTRIES {
                if norm(c) == v || names.iter().any(|n| norm(n) == v) {
                    out.push(norm(c));
                    out.extend(names.iter().map(|n| norm(n)));
                }
            }
        }
        _ => {}
    }
    out
}

/// The option of a select that means `value`: by value first, then by text. None if none matches.
pub fn pick_option(opts: &[(String, String)], kind: Kind, value: &str) -> Option<usize> {
    if value.is_empty() {
        return None;
    }
    let ways = spellings(kind, value);
    for way in &ways {
        if let Some(i) = opts.iter().position(|(v, _)| !v.is_empty() && norm(v) == *way) {
            return Some(i);
        }
    }
    for way in &ways {
        if let Some(i) = opts.iter().position(|(_, t)| !t.is_empty() && norm(t) == *way) {
            return Some(i);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(tag: &str, typ: &str, ac: &str, name: &str, id: &str, label: &str, ph: &str) -> Field {
        Field { tag: tag.into(), typ: typ.into(), ac: ac.into(), name: name.into(), id: id.into(), label: label.into(), ph: ph.into(), max: -1, opts: vec![] }
    }
    fn i(name: &str, id: &str, label: &str) -> Field {
        f("input", "text", "", name, id, label, "")
    }

    /// Form descriptors written in the style of real checkouts (from memory of their markup, not
    /// captured from live pages): Amazon, Shopify, USPS, Stripe Checkout, WooCommerce, Magento,
    /// eBay, Target, an Arabic store, and autocomplete-only forms.
    #[test]
    fn checkout_descriptors() {
        use Kind::*;
        let cases: Vec<(Field, Option<Kind>)> = vec![
            // Amazon-style address form
            (f("input", "text", "name", "address-ui-widgets-enterAddressFullName", "address-ui-widgets-enterAddressFullName", "Full name (First and Last name)", ""), Some(Full)),
            (f("input", "tel", "tel", "address-ui-widgets-enterAddressPhoneNumber", "address-ui-widgets-enterAddressPhoneNumber", "Phone number", ""), Some(Phone)),
            (f("input", "text", "address-line1", "address-ui-widgets-enterAddressLine1", "address-ui-widgets-enterAddressLine1", "Address", "Street address or P.O. Box"), Some(Street1)),
            (f("input", "text", "address-line2", "address-ui-widgets-enterAddressLine2", "address-ui-widgets-enterAddressLine2", "", "Apt, suite, unit, building, floor, etc."), Some(Street2)),
            (f("input", "text", "address-level2", "address-ui-widgets-enterAddressCity", "address-ui-widgets-enterAddressCity", "City", ""), Some(City)),
            (f("select", "", "address-level1", "address-ui-widgets-enterAddressStateOrRegion", "address-ui-widgets-enterAddressStateOrRegion-dropdown-nativeId", "State", ""), Some(State)),
            (f("input", "text", "postal-code", "address-ui-widgets-enterAddressPostalCode", "address-ui-widgets-enterAddressPostalCode", "ZIP Code", ""), Some(Zip)),
            (f("select", "", "country", "address-ui-widgets-countryCode", "address-ui-widgets-countryCode-dropdown-nativeId", "Country/Region", ""), Some(Country)),
            // Shopify checkout
            (f("input", "text", "shipping given-name", "firstName", "TextField0", "First name (optional)", "First name (optional)"), Some(Given)),
            (f("input", "text", "shipping family-name", "lastName", "TextField1", "Last name", "Last name"), Some(Family)),
            (f("input", "text", "shipping organization", "company", "TextField2", "Company (optional)", ""), Some(Org)),
            (f("input", "text", "shipping address-line1", "address1", "shipping-address1", "Address", "Address"), Some(Street1)),
            (f("input", "text", "shipping address-line2", "address2", "TextField3", "Apartment, suite, etc. (optional)", ""), Some(Street2)),
            (f("input", "text", "shipping address-level2", "city", "TextField4", "City", ""), Some(City)),
            (f("select", "", "shipping address-level1", "zone", "Select1", "State", ""), Some(State)),
            (f("input", "text", "shipping postal-code", "postalCode", "TextField5", "ZIP code", ""), Some(Zip)),
            (f("input", "tel", "shipping tel", "phone", "TextField6", "Phone", ""), Some(Phone)),
            (f("input", "email", "shipping email", "email", "email", "Email", ""), Some(Email)),
            // USPS (no autocomplete)
            (i("tFirstName", "tFirstName", "First Name"), Some(Given)),
            (i("tLastName", "tLastName", "Last Name"), Some(Family)),
            (i("tCompany", "tCompany", "Company Name"), Some(Org)),
            (i("tAddress", "tAddress", "Street Address"), Some(Street1)),
            (i("tApt", "tApt", "Apt/Suite/Other"), Some(Street2)),
            (i("tCity", "tCity", "City"), Some(City)),
            (f("select", "", "", "tState", "tState", "State", ""), Some(State)),
            (i("tZip", "tZip", "ZIP Code™"), Some(Zip)),
            // Stripe Checkout address step
            (f("input", "text", "name", "billingName", "billingName", "Full name", ""), Some(Full)),
            (f("select", "", "billing country", "billingCountry", "billingCountry", "Country or region", ""), Some(Country)),
            (f("input", "text", "billing address-line1", "billingAddressLine1", "billingAddressLine1", "Address line 1", ""), Some(Street1)),
            (f("input", "text", "billing address-line2", "billingAddressLine2", "billingAddressLine2", "Address line 2", ""), Some(Street2)),
            (f("input", "text", "billing locality", "billingLocality", "billingLocality", "City", ""), Some(City)),
            (f("input", "text", "billing postal-code", "billingPostalCode", "billingPostalCode", "ZIP", ""), Some(Zip)),
            (f("select", "", "billing address-level1", "billingAdministrativeArea", "billingAdministrativeArea", "State", ""), Some(State)),
            // WooCommerce
            (i("billing_first_name", "billing_first_name", "First name"), Some(Given)),
            (i("billing_last_name", "billing_last_name", "Last name"), Some(Family)),
            (i("billing_address_1", "billing_address_1", "Street address"), Some(Street1)),
            (i("billing_address_2", "billing_address_2", ""), Some(Street2)),
            (i("billing_postcode", "billing_postcode", "Postcode / ZIP"), Some(Zip)),
            (f("input", "tel", "", "billing_phone", "billing_phone", "Phone", ""), Some(Phone)),
            // Magento: street lines as street[0], street[1]
            (i("street[0]", "street_1", "Street Address: Line 1"), Some(Street1)),
            (i("street[1]", "street_2", "Street Address: Line 2"), Some(Street2)),
            (i("region", "region", "State/Province"), Some(State)),
            (i("telephone", "telephone", "Phone Number"), Some(Phone)),
            // A street-address textarea
            (f("textarea", "", "street-address", "address", "address", "Address", ""), Some(Street)),
            (f("textarea", "", "", "shipping_address", "shipping_address", "Shipping address", ""), Some(Street)),
            // Arabic store (no autocomplete)
            (i("name", "ar-name", "الاسم الكامل"), Some(Full)),
            (i("city", "ar-city", "المدينة"), Some(City)),
            (i("district", "ar-addr", "العنوان"), Some(Street1)),
            (i("zip", "ar-zip", "الرمز البريدي"), Some(Zip)),
            (f("input", "tel", "", "mobile", "ar-mobile", "رقم الجوال", ""), Some(Phone)),
            (i("f1", "f1", "البريد الإلكتروني"), Some(Email)),
            (i("f2", "f2", "الاسم الأول"), Some(Given)),
            (i("f3", "f3", "اسم العائلة"), Some(Family)),
            // Never filled
            (f("input", "password", "current-password", "pass", "pass", "Password", ""), None),
            (f("input", "text", "cc-number", "cardnumber", "cardnumber", "Card number", ""), None),
            (f("input", "text", "cc-csc", "cvc", "cvc", "CVC", ""), None),
            (f("input", "text", "", "securityCode", "securityCode", "Security code", ""), None),
            (f("input", "text", "one-time-code", "otp", "otp", "Code", ""), None),
            (f("input", "search", "", "q", "q", "Search", ""), None),
            (f("input", "hidden", "", "address1", "a1", "", ""), None),
            (f("input", "text", "username", "login", "login", "Email or username", ""), None),
            (i("coupon_code", "coupon_code", "Coupon code"), None),
            (i("giftcard", "giftcard", "Gift card"), None),
            (f("input", "checkbox", "", "same_as_shipping", "s", "Same as shipping address", ""), None),
            // A card field relabelled as a postal code: the autocomplete token wins.
            (f("input", "text", "cc-csc", "postal", "postal", "ZIP code", ""), None),
            (i("notes", "notes", "Order notes"), None),
        ];
        assert!(cases.len() >= 40, "{} cases", cases.len());
        for (field, want) in &cases {
            assert_eq!(kind(field), *want, "{field:?}");
        }
    }

    #[test]
    fn values_and_options() {
        let a = Address { given: "Test".into(), family: "Fixture".into(), street1: "1 Example Way".into(), street2: "Unit 2".into(), state: "TX".into(), country: "US".into(), ..Default::default() };
        assert_eq!(Kind::Full.value(&a, false), "Test Fixture");
        assert_eq!(Kind::Street.value(&a, false), "1 Example Way, Unit 2");
        assert_eq!(Kind::Street.value(&a, true), "1 Example Way\nUnit 2");
        let o = |v: &[(&str, &str)]| v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>();
        let states = o(&[("", "Select"), ("AL", "Alabama"), ("TX", "Texas")]);
        assert_eq!(pick_option(&states, Kind::State, "TX"), Some(2));
        assert_eq!(pick_option(&o(&[("", "Select"), ("1", "Alabama"), ("44", "Texas")]), Kind::State, "TX"), Some(2));
        assert_eq!(pick_option(&o(&[("", "Select"), ("texas", "Texas")]), Kind::State, "Texas"), Some(1));
        assert_eq!(pick_option(&o(&[("CA", "Canada"), ("US", "United States")]), Kind::Country, "USA"), Some(1));
        assert_eq!(pick_option(&o(&[("x", "Canada"), ("y", "United States of America")]), Kind::Country, "US"), Some(1));
        assert_eq!(pick_option(&o(&[("SA", "المملكة العربية السعودية")]), Kind::Country, "Saudi Arabia"), Some(0));
        assert_eq!(pick_option(&states, Kind::State, "Nowhere"), None);
        assert_eq!(pick_option(&states, Kind::State, ""), None);
    }
}
