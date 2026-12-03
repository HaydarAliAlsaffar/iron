// Bookmarks as a Netscape bookmarks HTML file (G4), the format every browser exports and imports.
// Export writes folders nested as <DL> lists; every title, folder name and address is escaped, so a
// title like `<script>` is only text in the file. Import reads the same format with a small scanner
// (no HTML engine): only <H3> (folder), <DL> and </DL> (nesting) and <A HREF> (bookmark) are looked at,
// everything else is skipped. The file is untrusted: size, depth, folder and bookmark counts are capped,
// and `bookmarks::add_batch` checks every address and title again before anything is stored.
use crate::bookmarks::{clean_title, import_name, Bookmark, Folder, Import, ImportFolder, MAX_FOLDERS, MAX_FOLDER_DEPTH};

/// The biggest file read, and the most bookmarks taken from one file.
pub const MAX_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ITEMS: usize = 50_000;

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            c => o.push(c),
        }
    }
    o
}

fn unesc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut at = 0; // everything before `at` is already in `o`
    let mut semi: Option<usize> = None; // the next ';' at or after `at`, cached so a run of '&' costs one search
    while let Some(n) = s[at..].find('&') {
        let i = at + n;
        o.push_str(&s[at..i]);
        if semi.is_none_or(|p| p < i) {
            semi = s[i..].find(';').map(|k| i + k);
        }
        // No ';' left, or the next one is too far for this '&' (an entity is at most 10 bytes between): copy up to
        // the first '&' that could still reach it, in one step.
        let reach = match semi {
            Some(p) if p - i <= 10 => p,
            Some(p) => {
                let mut k = (p - 10).max(i + 1);
                while !s.is_char_boundary(k) {
                    k += 1;
                }
                o.push_str(&s[i..k]);
                at = k;
                continue;
            }
            None => {
                o.push_str(&s[i..]);
                return o;
            }
        };
        let name = &s[i + 1..reach];
        let c = match name {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => name.strip_prefix('#').and_then(|num| {
                let v = match num.strip_prefix(['x', 'X']) {
                    Some(h) => u32::from_str_radix(h, 16).ok()?,
                    None => num.parse().ok()?,
                };
                char::from_u32(v)
            }),
        };
        match c {
            Some(c) => {
                o.push(c);
                at = reach + 1;
            }
            None => {
                o.push('&');
                at = i + 1;
            }
        }
    }
    o.push_str(&s[at..]);
    o
}

/// The file for `folders` and `marks` (as the bookmarks list gives them). Top level items first, folders
/// before bookmarks, each oldest first.
pub fn export(folders: &[Folder], marks: &[Bookmark]) -> String {
    fn level(out: &mut String, folders: &[Folder], marks: &[Bookmark], parent: Option<i64>, depth: usize) {
        if depth > MAX_FOLDER_DEPTH {
            return;
        }
        let pad = "    ".repeat(depth + 1);
        let mut fs: Vec<&Folder> = folders.iter().filter(|f| f.parent_id == parent).collect();
        fs.sort_by_key(|f| (f.created_ms, f.id));
        for f in fs {
            out.push_str(&format!("{pad}<DT><H3 ADD_DATE=\"{}\">{}</H3>\n{pad}<DL><p>\n", f.created_ms / 1000, esc(&f.name)));
            level(out, folders, marks, Some(f.id), depth + 1);
            out.push_str(&format!("{pad}</DL><p>\n"));
        }
        let mut ms: Vec<&Bookmark> = marks.iter().filter(|m| m.folder_id == parent).collect();
        ms.sort_by_key(|m| (m.created_ms, m.id));
        for m in ms {
            out.push_str(&format!("{pad}<DT><A HREF=\"{}\" ADD_DATE=\"{}\">{}</A>\n", esc(&m.url), m.created_ms / 1000, esc(&m.title)));
        }
    }
    let mut out = String::from("<!DOCTYPE NETSCAPE-Bookmark-file-1>\n<META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\n<TITLE>Bookmarks</TITLE>\n<H1>Bookmarks</H1>\n<DL><p>\n");
    level(&mut out, folders, marks, None, 0);
    out.push_str("</DL><p>\n");
    out
}

/// One attribute of a tag: any whitespace before the name and around `=`. `lower` is the ASCII-lowercased copy of
/// `tag` (same byte positions).
fn attr(tag: &str, lower: &str, name: &str) -> Option<String> {
    let b = lower.as_bytes();
    let skip = |mut j: usize| {
        while b.get(j).is_some_and(u8::is_ascii_whitespace) {
            j += 1;
        }
        j
    };
    let mut from = 0;
    while let Some(i) = lower[from..].find(name) {
        let at = from + i;
        from = at + name.len();
        if at == 0 || !b[at - 1].is_ascii_whitespace() {
            continue;
        }
        let j = skip(from);
        if b.get(j) != Some(&b'=') {
            continue;
        }
        let j = skip(j + 1);
        let v = &tag[j..];
        let (lo, hi) = match v.chars().next()? {
            q @ ('"' | '\'') => (1, v[1..].find(q).map(|n| n + 1)?),
            _ => (0, v.find(|c: char| c.is_whitespace() || c == '>').unwrap_or(v.len())),
        };
        return Some(unesc(&v[lo..hi]));
    }
    None
}

/// Work limit for one file: a hostile file that is slow to scan stops here, cut short.
const WORK_BUDGET: std::time::Duration = std::time::Duration::from_secs(8);

/// What `parse` found.
pub struct Parsed {
    pub items: Vec<Import>,
    /// Folders, parents first; a bookmark's folder is an index into this list (None: not in any folder).
    pub folders: Vec<ImportFolder>,
    /// Folders and bookmarks left out because they were nested too deep.
    pub dropped: usize,
    /// A cap (count, size of work) stopped the scan early.
    pub cut: bool,
}

/// The bookmarks and folders in `html`. A folder is marked `keep` only when it had nothing in it in the file
/// (as the Brave import does), so folders whose bookmarks are all refused do not count against the folder cap.
pub fn parse(html: &str, now_ms: i64) -> Parsed {
    let lower = html.to_ascii_lowercase();
    let mut out = Parsed { items: vec![], folders: vec![], dropped: 0, cut: false };
    // How many levels each folder is below the import's own folder (1 for a top one), and what each holds.
    let (mut depth, mut kids): (Vec<usize>, Vec<usize>) = (vec![], vec![]);
    let (mut stack, mut cur, mut pending): (Vec<Option<usize>>, Option<usize>, Option<usize>) = (vec![], None, None);
    // Inside a folder that was too deep: tags are counted and ignored until its list ends.
    let (mut skip_next_dl, mut skipping) = (false, 0usize);
    let (mut at, mut tags) = (0, 0u32);
    let start = std::time::Instant::now();
    while let Some(lt) = lower[at..].find('<').map(|n| at + n) {
        tags = tags.wrapping_add(1);
        if tags % 1024 == 0 && start.elapsed() > WORK_BUDGET {
            out.cut = true;
            break;
        }
        let Some(gt) = lower[lt..].find('>').map(|n| lt + n) else { break };
        let (tag, low) = (&html[lt + 1..gt], &lower[lt + 1..gt]);
        at = gt + 1;
        let name = low.split(|c: char| c.is_whitespace() || c == '/').find(|s| !s.is_empty()).unwrap_or("");
        let closing = low.starts_with('/');
        // The text up to the closing tag `</x`.
        let text = |close: &str| lower[at..].find(close).map(|n| (unesc(&html[at..at + n]), at + n));
        if skipping > 0 {
            match (name, closing) {
                ("dl", false) => skipping += 1,
                ("dl", true) => skipping -= 1,
                ("a", false) | ("h3", false) => out.dropped += 1,
                _ => {}
            }
            continue;
        }
        match (name, closing) {
            ("h3", false) => {
                let Some((t, end)) = text("</h3") else { break };
                at = end;
                if out.folders.len() as i64 >= MAX_FOLDERS {
                    out.cut = true;
                    break;
                }
                if let Some(c) = cur {
                    kids[c] += 1;
                }
                let d = cur.map_or(1, |c| depth[c] + 1);
                // The import's own folder is one more level: the whole path must stay within MAX_FOLDER_DEPTH.
                if d + 1 > MAX_FOLDER_DEPTH {
                    out.dropped += 1;
                    skip_next_dl = true;
                    pending = None;
                    continue;
                }
                out.folders.push(ImportFolder { parent: cur, name: import_name(&t), keep: false });
                depth.push(d);
                kids.push(0);
                pending = Some(out.folders.len() - 1);
            }
            ("dl", false) => {
                if std::mem::take(&mut skip_next_dl) {
                    skipping = 1;
                    continue;
                }
                stack.push(cur);
                if let Some(p) = pending.take() {
                    cur = Some(p);
                }
            }
            ("dl", true) => cur = stack.pop().unwrap_or(None),
            ("a", false) => {
                let Some((t, end)) = text("</a") else { break };
                at = end;
                if let Some(url) = attr(tag, low, "href") {
                    if out.items.len() >= MAX_ITEMS {
                        out.cut = true;
                        break;
                    }
                    if let Some(c) = cur {
                        kids[c] += 1;
                    }
                    let added = attr(tag, low, "add_date").and_then(|s| s.parse::<i64>().ok()).filter(|s| (0..=253_402_300_799).contains(s)).map_or(now_ms, |s| s * 1000);
                    out.items.push((url, clean_title(&t), added, cur));
                }
            }
            _ => {}
        }
    }
    for (f, n) in out.folders.iter_mut().zip(&kids) {
        f.keep = *n == 0;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mark(id: i64, url: &str, title: &str, folder: Option<i64>) -> Bookmark {
        Bookmark { id, url: url.into(), title: title.into(), created_ms: id * 1000, folder_id: folder }
    }
    fn folder(id: i64, parent: Option<i64>, name: &str) -> Folder {
        Folder { id, parent_id: parent, name: name.into(), created_ms: id * 1000, bookmarks: 0, folders: 0, digest: String::new() }
    }

    #[test]
    fn export_escapes_and_nests_and_parses_back() {
        let folders = [folder(1, None, "Work <b>&co"), folder(2, Some(1), "Deep \"x\"")];
        let marks = [
            mark(1, "https://a.test/?x=1&y=<2>", "<script>alert(1)</script>", None),
            mark(2, "https://b.test/", "In work", Some(1)),
            mark(3, "https://c.test/", "It's deep", Some(2)),
        ];
        let html = export(&folders, &marks);
        assert!(!html.contains("<script>") && html.contains("&lt;script&gt;"));
        assert!(html.contains("&amp;y=&lt;2&gt;"));
        let Parsed { items, folders: fs, cut, .. } = parse(&html, 5);
        assert!(!cut);
        assert_eq!(items.len(), 3);
        assert_eq!(fs.len(), 2);
        assert_eq!((fs[0].name.as_str(), fs[0].parent), ("Work <b>&co", None));
        assert_eq!((fs[1].name.as_str(), fs[1].parent), ("Deep \"x\"", Some(0)));
        let by = |u: &str| items.iter().find(|i| i.0 == u).unwrap();
        assert_eq!((by("https://a.test/?x=1&y=<2>").1.as_str(), by("https://a.test/?x=1&y=<2>").3), ("<script>alert(1)</script>", None));
        assert_eq!(by("https://b.test/").3, Some(0));
        assert_eq!((by("https://c.test/").1.as_str(), by("https://c.test/").3, by("https://c.test/").2), ("It's deep", Some(1), 3000));
    }

    #[test]
    fn hostile_files() {
        assert_eq!(parse("", 1).items.len(), 0);
        assert_eq!(parse("<a href=", 1).items.len(), 0);
        assert_eq!(parse("<A HREF=\"https://x.test/\">no end", 1).items.len(), 0);
        // A lone address with no quotes, mixed case, an odd entity.
        let i = parse("<dt><A HREF=https://x.test/p?a=1&amp;b=2 ADD_DATE=\"9\">T &#x41;&bogus; &#99999999999;</a>", 7).items;
        assert_eq!((i[0].0.as_str(), i[0].1.as_str(), i[0].2), ("https://x.test/p?a=1&b=2", "T A&bogus; &#99999999999;", 9000));
        // An unbalanced </DL> does not panic.
        assert_eq!(parse("</DL></DL><A HREF=\"https://x.test/\">x</A>", 1).items[0].3, None);
        // Non-ASCII text keeps its place (lowercasing is ASCII only).
        let p = parse("<DL><DT><H3>\u{130}stanbul \u{1F600}</H3><DL><A HREF=\"https://x.test/\">\u{15E}ehir</A></DL></DL>", 1);
        assert_eq!((p.folders[0].name.as_str(), p.items[0].1.as_str(), p.items[0].3), ("\u{130}stanbul \u{1F600}", "\u{15E}ehir", Some(0)));
    }

    #[test]
    fn attributes_take_any_whitespace() {
        let p = parse("<DT><A\n  HREF  =\t\"https://x.test/a\"\r\nADD_DATE = '5'>One</A><DT><A\nhref\n=\nhttps://x.test/b>Two</A>", 1);
        assert_eq!(p.items.len(), 2);
        assert_eq!((p.items[0].0.as_str(), p.items[0].2), ("https://x.test/a", 5000));
        assert_eq!(p.items[1].0, "https://x.test/b");
    }

    #[test]
    fn many_ampersands_are_linear() {
        let html = format!("<A HREF=\"https://x.test/\">{}</A>", "&".repeat(1 << 20));
        let t = std::time::Instant::now();
        let p = parse(&html, 1);
        assert!(t.elapsed() < std::time::Duration::from_millis(200), "took {:?}", t.elapsed());
        assert_eq!(p.items.len(), 1);
        let t = std::time::Instant::now();
        let html = "<DT><A HREF=\"https://x.test/\">x</A>".repeat(40_000);
        let _ = parse(&html, 1);
        assert!(t.elapsed() < std::time::Duration::from_secs(2), "took {:?}", t.elapsed());
    }

    #[test]
    fn depth_without_an_outer_list_and_empty_folders() {
        // 40 nested folders with no outer <DL>: the import's own folder is level 1, so 31 fit (32 levels in all).
        let html = "<DT><H3>f</H3><DL>".repeat(40) + "<DT><A HREF=\"https://x.test/\">deep</A>";
        let p = parse(&html, 1);
        assert_eq!(p.folders.len(), MAX_FOLDER_DEPTH - 1);
        assert_eq!(p.dropped, 40 - (MAX_FOLDER_DEPTH - 1) + 1, "9 folders and the bookmark inside them");
        assert!(p.items.is_empty() && !p.cut);
        // With the usual outer <DL> the count is the same: only folders count as levels.
        let with_outer = format!("<DL>{html}");
        assert_eq!(parse(&with_outer, 1).folders.len(), MAX_FOLDER_DEPTH - 1);
        // A folder is kept (made even if nothing lands in it) only when it was empty in the file.
        let p = parse("<DL><DT><H3>full</H3><DL><DT><A HREF=\"javascript:x\">bad</A></DL><DT><H3>empty</H3><DL></DL><DT><H3>nodl</H3></DL>", 1);
        let keep: Vec<(&str, bool)> = p.folders.iter().map(|f| (f.name.as_str(), f.keep)).collect();
        assert_eq!(keep, [("full", false), ("empty", true), ("nodl", true)]);
    }

    #[test]
    fn export_keeps_the_deepest_folder() {
        let folders: Vec<Folder> = (1..=MAX_FOLDER_DEPTH as i64).map(|i| folder(i, (i > 1).then_some(i - 1), &format!("d{i}"))).collect();
        let html = export(&folders, &[]);
        assert_eq!(html.matches("<H3").count(), MAX_FOLDER_DEPTH);
        // Brought back into Iron, the import's own folder takes one level, so the deepest one is reported, not lost silently.
        let p = parse(&html, 1);
        assert_eq!((p.folders.len(), p.dropped), (MAX_FOLDER_DEPTH - 1, 1));
    }
}
