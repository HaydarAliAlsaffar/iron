use adblock::content_blocking::{CbRule, CbRuleEquivalent, CbType};
use adblock::lists::{parse_filter, ParseOptions, ParsedLine};
use std::collections::BTreeMap;
use std::error::Error;
use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::Path;

const LISTS: [(&str, &str); 4] = [
    ("filters.txt", "https://ublockorigin.github.io/uAssets/filters/filters.txt"),
    ("quick-fixes.txt", "https://ublockorigin.github.io/uAssets/filters/quick-fixes.txt"),
    ("easylist.txt", "https://easylist.to/easylist/easylist.txt"),
    ("easyprivacy.txt", "https://easylist.to/easylist/easyprivacy.txt"),
];
const CHUNK: usize = 150_000;

fn main() -> Result<(), Box<dyn Error>> {
    fs::create_dir_all("lists")?;
    fs::create_dir_all("out")?;
    let mut normal: Vec<CbRule> = Vec::new();
    let mut exceptions: Vec<CbRule> = Vec::new();
    for (name, url) in LISTS {
        let path = Path::new("lists").join(name);
        if !path.exists() {
            let mut response = ureq::get(url).call()?.into_reader();
            let mut bytes = Vec::new();
            response.read_to_end(&mut bytes)?;
            // Write only after the full download succeeds.
            let tmp = path.with_extension("download");
            fs::write(&tmp, bytes)?;
            fs::rename(tmp, &path)?;
        }
        let content = fs::read_to_string(&path)?;
        let (mut lines, mut network, mut cosmetic, mut converted, mut emitted) = (0, 0, 0, 0, 0);
        let mut dropped: BTreeMap<String, usize> = BTreeMap::new();
        for line in content.lines() {
            lines += 1;
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('!') || trimmed.starts_with('[') || trimmed.starts_with("# ") { continue; }
            let parsed = match parse_filter(line, true, ParseOptions::default()) {
                Ok(p) => p,
                Err(e) => { *dropped.entry(format!("parse: {e:?}")).or_default() += 1; continue; }
            };
            match &parsed {
                ParsedLine::Network(f) => {
                    network += 1;
                    if f.is_badfilter() {
                        *dropped.entry("NetworkBadFilterUnsupported".into()).or_default() += 1;
                        continue;
                    }
                }
                ParsedLine::Cosmetic(_) => cosmetic += 1,
            }
            match CbRuleEquivalent::try_from(parsed) {
                Ok(rules) => {
                    converted += 1;
                    for rule in rules {
                        emitted += 1;
                        if rule.action.typ == CbType::IgnorePreviousRules { exceptions.push(rule); } else { normal.push(rule); }
                    }
                }
                Err(e) => { *dropped.entry(format!("{e:?}")).or_default() += 1; }
            }
        }
        let total_dropped: usize = dropped.values().sum();
        println!("{name}: lines={lines} network={network} cosmetic={cosmetic} converted={converted} emitted={emitted} dropped={total_dropped}");
        for (reason, count) in dropped { println!("  {reason}: {count}"); }
    }
    normal.extend(exceptions);
    for entry in fs::read_dir("out")? {
        let path = entry?.path();
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if name == "rules.json" || (name.starts_with("rules-") && name.ends_with(".json")) { fs::remove_file(path)?; }
        }
    }
    for (index, chunk) in normal.chunks(CHUNK).enumerate() {
        let file = File::create(format!("out/rules-{}.json", index + 1))?;
        let mut writer = BufWriter::new(file);
        serde_json::to_writer(&mut writer, chunk)?;
        writer.flush()?;
    }
    println!("Total JSON rules: {}", normal.len());
    Ok(())
}
