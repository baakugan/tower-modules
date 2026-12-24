//! Server-side rendering (ADR 0024 §5): Obsidian-flavoured Markdown, CSV tables and highlighted code, as HTML that
//! needs no script. Raw HTML in a note is rendered as text and `javascript:` links are neutered (the
//! kernel's `md::render` rule); links and embeds point only at this module's own addresses.

use crate::access::Root;
use crate::index::Index;
use pulldown_cmark::{CodeBlockKind, CowStr, Event, HeadingLevel, LinkType, Options, Parser, Tag, TagEnd, html};
use std::sync::OnceLock;
use syntect::html::{ClassStyle, ClassedHTMLGenerator, css_for_theme_with_class_style};
use syntect::parsing::{SyntaxReference, SyntaxSet};
use syntect::util::LinesWithEndings;

const CLASS: ClassStyle = ClassStyle::SpacedPrefixed { prefix: "sy-" };
/// Highlighting above this size is skipped (plain, still numbered): fancy-regex on megabytes takes seconds.
const HIGHLIGHT_MAX: usize = 512 * 1024;

pub fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            _ => o.push(c),
        }
    }
    o
}

/// Percent-encode a query/hash value (keeps `/` readable; space → %20, never `+`).
pub fn enc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~/".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

/// Obsidian-ish heading slug, shared by heading ids and `[[note#Heading]]` links.
pub fn slug(s: &str) -> String {
    let mut o = String::new();
    for c in s.trim().chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            o.push(c);
        } else if !o.ends_with('-') {
            o.push('-');
        }
    }
    o.trim_matches('-').to_string()
}

pub fn file_href(root: &str, rel: &str, heading: Option<&str>) -> String {
    let mut h = format!("#files&r={}&p={}", enc(root), enc(rel));
    if let Some(x) = heading.map(slug).filter(|x| !x.is_empty()) {
        h.push_str("&h=");
        h.push_str(&enc(&x));
    }
    h
}

pub fn raw_href(root: &str, rel: &str) -> String {
    format!("/api/m/files/raw?r={}&p={}", enc(root), enc(rel))
}

pub fn is_image_ext(ext: &str) -> bool {
    matches!(ext, "png" | "jpg" | "jpeg" | "gif" | "webp" | "avif" | "bmp" | "ico")
}

fn ext_of(p: &str) -> String {
    let name = p.rsplit('/').next().unwrap_or(p);
    name.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default()
}

// ── Markdown ────────────────────────────────────────────────────────────────────────────────────

pub struct Note {
    /// (key, value as HTML — wiki-links inside values are linked)
    pub frontmatter: Option<Vec<(String, String)>>,
    pub html: String,
}

/// Split a leading `---` YAML block off. Returns (yaml, body).
pub fn split_frontmatter(src: &str) -> (Option<&str>, &str) {
    let s = src.strip_prefix('\u{feff}').unwrap_or(src);
    let Some(rest) = s.strip_prefix("---\n").or_else(|| s.strip_prefix("---\r\n")) else { return (None, s) };
    let mut off = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            return (Some(&rest[..off]), &rest[off + line.len()..]);
        }
        off += line.len();
    }
    (None, s)
}

fn yaml_str(v: &serde_yaml::Value) -> String {
    use serde_yaml::Value as Y;
    match v {
        Y::Null => String::new(),
        Y::Bool(b) => b.to_string(),
        Y::Number(n) => n.to_string(),
        Y::String(s) => s.clone(),
        Y::Sequence(xs) => xs.iter().map(yaml_str).collect::<Vec<_>>().join(", "),
        Y::Tagged(t) => yaml_str(&t.value),
        Y::Mapping(_) => serde_yaml::to_string(v).unwrap_or_default().trim().to_string(),
    }
}

/// Escape `text` and turn `[[target|alias]]` inside it into links (frontmatter values).
fn linkify(text: &str, ctx: &Ctx) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(a) = rest.find("[[") {
        let Some(b) = rest[a + 2..].find("]]") else { break };
        out.push_str(&esc(&rest[..a]));
        let inner = &rest[a + 2..a + 2 + b];
        let (target, alias) = inner.split_once('|').unwrap_or((inner, inner));
        out.push_str(&ctx.wiki_open(target));
        out.push_str(&esc(alias));
        out.push_str("</a>");
        rest = &rest[a + 2 + b + 2..];
    }
    out.push_str(&esc(rest));
    out
}

struct Ctx<'a> {
    root: &'a Root,
    index: &'a Index,
    cur: &'a str,
}

impl Ctx<'_> {
    /// `<a …>` for an Obsidian link target (`note`, `note#Heading`, `#Heading`).
    fn wiki_open(&self, target: &str) -> String {
        let (file, heading) = match target.split_once('#') {
            Some((f, h)) => (f.trim(), Some(h.trim())),
            None => (target.trim(), None),
        };
        if file.is_empty() {
            return format!("<a class=\"wl\" href=\"{}\">", esc(&file_href(&self.root.key, self.cur, heading)));
        }
        match self.index.resolve(self.root, self.cur, file) {
            Some(rel) => format!("<a class=\"wl\" href=\"{}\">", esc(&file_href(&self.root.key, &rel, heading))),
            None => format!("<a class=\"wl unresolved\" title=\"Not found: {}\">", esc(file)),
        }
    }
}

fn is_external(u: &str) -> bool {
    let l = u.trim_start().to_lowercase();
    l.starts_with("http://")
        || l.starts_with("https://")
        || l.starts_with("mailto:")
        || l.starts_with("tel:")
        || l.starts_with("obsidian://")
}

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Render one note. `cur` = its root-relative path (for relative links).
pub fn markdown(src: &str, root: &Root, index: &Index, cur: &str) -> Note {
    let ctx = Ctx { root, index, cur };
    let (fm, body) = split_frontmatter(src);
    let frontmatter = fm.map(|y| match serde_yaml::from_str::<serde_yaml::Value>(y) {
        Ok(serde_yaml::Value::Mapping(m)) => m
            .iter()
            .map(|(k, v)| (yaml_str(k), linkify(&yaml_str(v), &ctx)))
            .collect::<Vec<_>>(),
        _ => vec![(String::new(), format!("<pre>{}</pre>", esc(y)))],
    });

    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_TASKLISTS);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_FOOTNOTES);
    opts.insert(Options::ENABLE_WIKILINKS);
    // 1) the kernel rule: raw HTML → text; `javascript:` and other unknown schemes never reach an href
    let evs: Vec<Event> = Parser::new_ext(body, opts)
        .map(|e| match e {
            Event::Html(s) | Event::InlineHtml(s) => Event::Text(s),
            e => e,
        })
        .collect();
    let evs = callouts(evs);
    let evs = headings(evs);

    let mut out_evs: Vec<Event> = Vec::with_capacity(evs.len());
    let mut link_stack: Vec<bool> = Vec::new(); // true = we emitted our own <a>
    let mut img_stack: Vec<Option<&'static str>> = Vec::new(); // Some(close tag) = image replaced by a link/span
    let mut code: Option<(String, String)> = None; // (lang, text) of an open fenced block
    for e in evs {
        if let Some((_, buf)) = code.as_mut() {
            match e {
                Event::Text(t) => buf.push_str(&t),
                Event::End(TagEnd::CodeBlock) => {
                    let (lang, buf) = code.take().unwrap();
                    out_evs.push(Event::Html(CowStr::from(code_block(&buf, &lang))));
                }
                _ => {}
            }
            continue;
        }
        match e {
            Event::Start(Tag::CodeBlock(kind)) => {
                let lang = match kind {
                    CodeBlockKind::Fenced(l) => l.split_whitespace().next().unwrap_or("").to_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                code = Some((lang, String::new()));
            }
            Event::Start(Tag::Link { link_type, dest_url, title, id }) => {
                let html = match link_type {
                    LinkType::WikiLink { .. } => Some(ctx.wiki_open(&dest_url)),
                    _ if dest_url.starts_with('#') => {
                        Some(format!("<a href=\"{}\">", esc(&file_href(&root.key, cur, Some(&dest_url[1..])))))
                    }
                    _ if is_external(&dest_url) => {
                        let web = dest_url.starts_with("http://") || dest_url.starts_with("https://");
                        let blank = if web { " target=\"_blank\" rel=\"noopener noreferrer\"" } else { "" };
                        let t = if title.is_empty() { String::new() } else { format!(" title=\"{}\"", esc(&title)) };
                        Some(format!("<a href=\"{}\"{}{}>", esc(&dest_url), t, blank))
                    }
                    _ if dest_url.contains(':') => Some("<a class=\"wl unresolved\">".to_string()),
                    _ => {
                        let raw = pct_decode(&dest_url);
                        let (path, heading) = match raw.split_once('#') {
                            Some((p, h)) => (p.to_string(), Some(h.to_string())),
                            None => (raw.clone(), None),
                        };
                        let rel = join_rel(cur, &path);
                        Some(match rel.and_then(|r| index.resolve(root, cur, &r).or_else(|| index.resolve(root, cur, &path))) {
                            Some(r) => format!("<a class=\"wl\" href=\"{}\">", esc(&file_href(&root.key, &r, heading.as_deref()))),
                            None => format!("<a class=\"wl unresolved\" title=\"Not found: {}\">", esc(&path)),
                        })
                    }
                };
                match html {
                    Some(h) => {
                        link_stack.push(true);
                        out_evs.push(Event::Html(CowStr::from(h)));
                    }
                    None => {
                        link_stack.push(false);
                        out_evs.push(Event::Start(Tag::Link { link_type, dest_url, title, id }));
                    }
                }
            }
            Event::End(TagEnd::Link) => {
                if link_stack.pop().unwrap_or(false) {
                    out_evs.push(Event::Html("</a>".into()));
                } else {
                    out_evs.push(Event::End(TagEnd::Link));
                }
            }
            Event::Start(Tag::Image { link_type, dest_url, title, id }) => {
                let target = pct_decode(dest_url.split('|').next().unwrap_or(&dest_url));
                let resolved = if is_external(&dest_url) {
                    None // external images are blocked by the CSP anyway; show the alt text as a link
                } else if matches!(link_type, LinkType::WikiLink { .. }) {
                    index.resolve(root, cur, &target)
                } else {
                    join_rel(cur, &target).and_then(|r| index.resolve(root, cur, &r)).or_else(|| index.resolve(root, cur, &target))
                };
                match resolved {
                    Some(rel) if is_image_ext(&ext_of(&rel)) => {
                        img_stack.push(None);
                        out_evs.push(Event::Start(Tag::Image { link_type: LinkType::Inline, dest_url: raw_href(&root.key, &rel).into(), title, id }));
                    }
                    // `![[note]]` / `![[doc.pdf]]`: a link, no transclusion in v1
                    Some(rel) => {
                        img_stack.push(Some("</a>"));
                        out_evs.push(Event::Html(CowStr::from(format!("<a class=\"wl embed\" href=\"{}\">↪ ", esc(&file_href(&root.key, &rel, None))))));
                    }
                    None => {
                        img_stack.push(Some("</span>"));
                        out_evs.push(Event::Html(CowStr::from(format!("<span class=\"wl unresolved\" title=\"Not found: {}\">", esc(&target)))));
                    }
                }
            }
            Event::End(TagEnd::Image) => match img_stack.pop().flatten() {
                Some(close) => out_evs.push(Event::Html(close.into())),
                None => out_evs.push(Event::End(TagEnd::Image)),
            },
            e => out_evs.push(e),
        }
    }
    let mut out = String::new();
    html::push_html(&mut out, out_evs.into_iter());
    Note { frontmatter, html: out }
}

/// `dir/of/cur.md` + `../x.md` → `dir/x.md` (lexically; None if it climbs out of the root).
fn join_rel(cur: &str, link: &str) -> Option<String> {
    let mut parts: Vec<&str> = if link.starts_with('/') { vec![] } else { cur.split('/').collect() };
    if !link.starts_with('/') {
        parts.pop();
    }
    for seg in link.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    Some(parts.join("/"))
}

/// `> [!type] title` → a styled box. Works on the event list: the first line of a blockquote's first
/// paragraph is the callout header.
fn callouts(evs: Vec<Event<'_>>) -> Vec<Event<'_>> {
    let mut out = Vec::with_capacity(evs.len());
    let mut stack: Vec<bool> = Vec::new();
    let mut i = 0;
    while i < evs.len() {
        match &evs[i] {
            Event::Start(Tag::BlockQuote(_)) => {
                // first line text of the first paragraph
                let mut j = i + 1;
                let mut header: Option<(String, String, usize)> = None;
                if matches!(evs.get(j), Some(Event::Start(Tag::Paragraph))) {
                    j += 1;
                    let mut line = String::new();
                    let mut k = j;
                    while let Some(e) = evs.get(k) {
                        match e {
                            Event::Text(t) | Event::Code(t) => line.push_str(t),
                            Event::SoftBreak | Event::HardBreak | Event::End(TagEnd::Paragraph) => break,
                            _ => {}
                        }
                        k += 1;
                    }
                    if let Some(rest) = line.trim_start().strip_prefix("[!")
                        && let Some((kind, title)) = rest.split_once(']')
                        && !kind.is_empty()
                        && kind.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_')
                    {
                        let title = title.trim_start_matches(['+', '-']).trim().to_string();
                        header = Some((kind.to_lowercase(), title, k));
                    }
                }
                match header {
                    Some((kind, title, end)) => {
                        let title = if title.is_empty() {
                            let mut c = kind.chars();
                            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
                        } else {
                            title
                        };
                        out.push(Event::Html(CowStr::from(format!(
                            "<div class=\"fv-callout\" data-callout=\"{}\"><div class=\"fv-callout-title\">{}</div><div class=\"fv-callout-body\">",
                            esc(&kind),
                            esc(&title)
                        ))));
                        stack.push(true);
                        // skip the header line; keep the paragraph if the body continues in it
                        match evs.get(end) {
                            Some(Event::End(TagEnd::Paragraph)) => i = end + 1,
                            _ => {
                                out.push(Event::Start(Tag::Paragraph));
                                i = end + 1;
                            }
                        }
                        continue;
                    }
                    None => {
                        stack.push(false);
                        out.push(evs[i].clone());
                    }
                }
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                if stack.pop().unwrap_or(false) {
                    out.push(Event::Html("</div></div>\n".into()));
                } else {
                    out.push(evs[i].clone());
                }
            }
            e => out.push(e.clone()),
        }
        i += 1;
    }
    out
}

/// Give every heading an id (`h-<slug>`) so `[[note#Heading]]` can scroll to it.
fn headings(mut evs: Vec<Event<'_>>) -> Vec<Event<'_>> {
    let mut seen: std::collections::HashMap<String, usize> = Default::default();
    for i in 0..evs.len() {
        let Event::Start(Tag::Heading { level, id: None, .. }) = &evs[i] else { continue };
        let level: HeadingLevel = *level;
        let mut text = String::new();
        for e in &evs[i + 1..] {
            match e {
                Event::End(TagEnd::Heading(_)) => break,
                Event::Text(t) | Event::Code(t) => text.push_str(t),
                _ => {}
            }
        }
        let mut s = slug(&text);
        let n = seen.entry(s.clone()).or_insert(0);
        if *n > 0 {
            s = format!("{s}-{n}");
        }
        *n += 1;
        evs[i] = Event::Start(Tag::Heading { level, id: Some(format!("h-{s}").into()), classes: vec![], attrs: vec![] });
    }
    evs
}

// ── code ────────────────────────────────────────────────────────────────────────────────────────

fn syntaxes() -> &'static SyntaxSet {
    static S: OnceLock<SyntaxSet> = OnceLock::new();
    S.get_or_init(SyntaxSet::load_defaults_newlines)
}

/// Extension aliases syntect's defaults do not know.
fn alias(ext: &str) -> &str {
    match ext {
        "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "json5" => "js",
        // no TOML/INI grammar in the defaults: key = value highlighting from Java Properties
        "toml" | "ini" | "cfg" | "conf" | "service" | "timer" | "desktop" | "lock" => "properties",
        "jsonl" | "jsonc" => "json",
        "zsh" | "fish" | "bashrc" | "profile" => "sh",
        "svg" | "xhtml" | "plist" | "tmtheme" => "xml",
        "kt" | "kts" => "java",
        "vue" | "svelte" => "html",
        e => e,
    }
}

fn syntax_for<'a>(ss: &'a SyntaxSet, name: &str, first_line: &str) -> Option<&'a SyntaxReference> {
    let lname = name.to_lowercase();
    let ext = ext_of(&lname);
    let special = match lname.as_str() {
        "makefile" | "gnumakefile" => Some("make"),
        "dockerfile" => Some("sh"),
        "cargo.lock" => Some("properties"),
        _ => None,
    };
    special
        .and_then(|t| ss.find_syntax_by_token(t))
        .or_else(|| (!ext.is_empty()).then(|| ss.find_syntax_by_extension(alias(&ext))).flatten())
        .or_else(|| ss.find_syntax_by_first_line(first_line))
}

/// Does this file name map to a syntax (used to pick `code` over `text`)?
pub fn knows(name: &str, first_line: &str) -> bool {
    syntax_for(syntaxes(), name, first_line).is_some_and(|s| s.name != "Plain Text")
}

fn highlight(src: &str, syn: Option<&SyntaxReference>) -> String {
    let ss = syntaxes();
    match syn {
        Some(syn) if src.len() <= HIGHLIGHT_MAX => {
            let mut g = ClassedHTMLGenerator::new_with_class_style(syn, ss, CLASS);
            for line in LinesWithEndings::from(src) {
                if g.parse_html_for_line_which_includes_newline(line).is_err() {
                    return esc(src);
                }
            }
            g.finalize()
        }
        _ => esc(src),
    }
}

/// A whole file: line-number gutter + highlighted `<pre>`.
pub fn code_file(src: &str, name: &str) -> String {
    let first = src.lines().next().unwrap_or("");
    let syn = syntax_for(syntaxes(), name, first);
    let n = src.lines().count().max(1);
    let mut gutter = String::with_capacity(n * 5);
    for i in 1..=n {
        gutter.push_str(&i.to_string());
        gutter.push('\n');
    }
    format!(
        "<div class=\"fv-code\"><pre class=\"ln\" aria-hidden=\"true\">{gutter}</pre><pre class=\"sy-code\">{}</pre></div>",
        highlight(src, syn)
    )
}

/// Delimiter of a CSV file: comma, semicolon or tab, whichever appears most on the first line outside quotes.
fn csv_delim(src: &str) -> char {
    let mut counts = [0usize; 3];
    let mut in_q = false;
    for c in src.strip_prefix('\u{feff}').unwrap_or(src).chars() {
        if in_q {
            if c == '"' { in_q = false; }
        } else if c == '"' {
            in_q = true;
        } else if c == '\n' || c == '\r' {
            break;
        } else {
            match c {
                ',' => counts[0] += 1,
                ';' => counts[1] += 1,
                '\t' => counts[2] += 1,
                _ => {}
            }
        }
    }
    if counts[1] > counts[0] && counts[1] >= counts[2] { ';' }
    else if counts[2] > counts[0] && counts[2] > counts[1] { '\t' }
    else { ',' }
}

/// Parse RFC 4180-style CSV: quoted fields with `""` escapes and embedded delimiters/newlines, LF or CRLF
/// record endings, optional UTF-8 BOM. Blank lines are dropped.
fn parse_csv(src: &str) -> Vec<Vec<String>> {
    let src = src.strip_prefix('\u{feff}').unwrap_or(src);
    let delim = csv_delim(src);
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_q = false;
    let mut chars = src.chars().peekable();
    let mut push_row = |row: &mut Vec<String>, field: &mut String| {
        row.push(std::mem::take(field));
        let done = std::mem::take(row);
        if !(done.len() == 1 && done[0].is_empty()) { rows.push(done); }
    };
    while let Some(c) = chars.next() {
        if in_q {
            if c == '"' {
                if chars.peek() == Some(&'"') { chars.next(); field.push('"'); }
                else { in_q = false; }
            } else { field.push(c); }
        } else if c == '"' && field.is_empty() {
            in_q = true;
        } else if c == delim {
            row.push(std::mem::take(&mut field));
        } else if c == '\r' {
            if chars.peek() == Some(&'\n') { chars.next(); }
            push_row(&mut row, &mut field);
        } else if c == '\n' {
            push_row(&mut row, &mut field);
        } else {
            field.push(c);
        }
    }
    if !field.is_empty() || !row.is_empty() {
        push_row(&mut row, &mut field);
    }
    rows
}

fn numeric_cell(s: &str) -> bool {
    let s = s.trim();
    if s.is_empty() {
        return false;
    }
    let s = s.trim_start_matches(['$', '€', '£', '+', '-']).trim_end_matches('%').trim();
    !s.is_empty()
        && s.chars().any(|c| c.is_ascii_digit())
        && s.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | '\'' | ' '))
}

/// CSV as an HTML table (first row as `<thead>`, ragged rows padded to the widest one). Returns
/// `(html, row_count, col_count)`.
pub fn csv_table(src: &str) -> (String, usize, usize) {
    let rows = parse_csv(src);
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    let mut h = String::from("<div class=\"fv-csv\"><table>");
    if rows.is_empty() {
        h.push_str("</table></div>");
        return (h, 0, 0);
    }
    let numeric: Vec<bool> = (0..cols)
        .map(|i| {
            let mut seen = false;
            for row in &rows[1..] {
                if let Some(cell) = row.get(i) {
                    if cell.trim().is_empty() {
                        continue;
                    }
                    if !numeric_cell(cell) {
                        return false;
                    }
                    seen = true;
                }
            }
            seen
        })
        .collect();
    h.push_str("<thead><tr><th class=\"rn\">#</th>");
    for i in 0..cols {
        if numeric[i] {
            h.push_str("<th class=\"num\">");
        } else {
            h.push_str("<th>");
        }
        if let Some(cell) = rows[0].get(i) { h.push_str(&esc(cell)); }
        h.push_str("</th>");
    }
    h.push_str("</tr></thead><tbody>");
    for (ri, row) in rows[1..].iter().enumerate() {
        h.push_str("<tr><td class=\"rn\">");
        h.push_str(&(ri + 1).to_string());
        h.push_str("</td>");
        for i in 0..cols {
            if numeric[i] {
                h.push_str("<td class=\"num\">");
            } else {
                h.push_str("<td>");
            }
            if let Some(cell) = row.get(i) { h.push_str(&esc(cell)); }
            h.push_str("</td>");
        }
        h.push_str("</tr>");
    }
    h.push_str("</tbody></table></div>");
    (h, rows.len(), cols)
}

/// A fenced block inside a note (no gutter).
fn code_block(src: &str, lang: &str) -> String {
    let ss = syntaxes();
    let l = lang.trim().to_lowercase();
    let syn = (!l.is_empty())
        .then(|| ss.find_syntax_by_token(alias(&l)).or_else(|| ss.find_syntax_by_extension(alias(&l))))
        .flatten();
    let attr = if l.is_empty() { String::new() } else { format!(" data-lang=\"{}\"", esc(lang.trim())) };
    format!("<pre class=\"sy-code\"{attr}><code>{}</code></pre>\n", highlight(src, syn))
}

/// Language label for the viewer header.
pub fn lang_name(name: &str, src: &str) -> Option<String> {
    syntax_for(syntaxes(), name, src.lines().next().unwrap_or("")).map(|s| s.name.clone())
}

/// The theme CSS for the `sy-` classes: InspiredGitHub (light) and base16-ocean.dark (dark), each scoped to
/// the app's theme attribute. Built once.
pub fn syntax_css() -> &'static str {
    static C: OnceLock<String> = OnceLock::new();
    C.get_or_init(|| {
        let ts = syntect::highlighting::ThemeSet::load_defaults();
        let mut out = String::new();
        for (theme, scope) in [("InspiredGitHub", ":root:not([data-theme=\"dark\"])"), ("base16-ocean.dark", ":root[data-theme=\"dark\"]")] {
            let Some(t) = ts.themes.get(theme) else { continue };
            let Ok(css) = css_for_theme_with_class_style(t, CLASS) else { continue };
            out.push_str(&scope_css(&css, scope));
        }
        out
    })
}

/// Prefix every selector of a flat stylesheet with `scope`; drops comments and the `.sy-code`
/// background (the module CSS owns the box).
fn scope_css(css: &str, scope: &str) -> String {
    let mut s = String::new();
    let mut rest = css;
    while let Some(a) = rest.find("/*") {
        s.push_str(&rest[..a]);
        rest = rest[a..].find("*/").map(|b| &rest[a + b + 2..]).unwrap_or("");
    }
    s.push_str(rest);
    let mut out = String::new();
    for block in s.split('}') {
        let Some((sel, body)) = block.split_once('{') else { continue };
        let sel = sel.trim();
        if sel.is_empty() {
            continue;
        }
        let body = if sel == ".sy-code" {
            body.lines().filter(|l| !l.contains("background")).collect::<Vec<_>>().join("\n")
        } else {
            body.to_string()
        };
        let sels: Vec<String> = sel.split(',').map(|x| format!("{scope} {}", x.trim())).collect();
        out.push_str(&sels.join(", "));
        out.push_str(" {");
        out.push_str(&body);
        out.push_str("}\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::parse_roots;
    use std::fs;

    fn fixture() -> (tempfile::TempDir, Root, Index) {
        let d = tempfile::tempdir().unwrap();
        let w = |p: &str, s: &str| {
            let f = d.path().join(p);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, s).unwrap();
        };
        w("index.md", "# Index");
        w("notes/Target Note.md", "# T\n## Some Heading");
        w("a/dup.md", "a");
        w("a/b/dup.md", "b");
        w("img/pic.png", "\u{89}PNG");
        w("docs/sub/rel.md", "r");
        let roots = parse_roots(&format!("vault={}", d.path().display()));
        let r = roots[0].clone();
        let i = Index::build(&r);
        (d, r, i)
    }

    fn md(src: &str) -> Note {
        let (_d, r, i) = fixture();
        markdown(src, &r, &i, "docs/cur.md")
    }

    #[test]
    fn wiki_links_alias_heading_ambiguous_missing() {
        let h = md("[[Target Note|the alias]] [[Target Note#Some Heading]] [[dup]] [[nowhere]]").html;
        assert!(h.contains("href=\"#files&amp;r=vault&amp;p=notes/Target%20Note.md\">the alias</a>"), "{h}");
        assert!(h.contains("p=notes/Target%20Note.md&amp;h=some-heading\""), "{h}");
        assert!(h.contains("p=a/dup.md\""), "shortest path wins: {h}");
        assert!(h.contains("class=\"wl unresolved\""), "{h}");
        assert!(h.contains(">nowhere</a>"), "{h}");
    }

    #[test]
    fn embeds_and_relative_links() {
        let h = md("![[pic.png]]\n\n![[Target Note]]\n\n[rel](sub/rel.md) [up](../index.md) [ext](https://x.org)").html;
        assert!(h.contains("<img src=\"/api/m/files/raw?r=vault&amp;p=img/pic.png\""), "{h}");
        assert!(h.contains("↪ "), "note embed becomes a link: {h}");
        assert!(h.contains("p=docs/sub/rel.md\""), "{h}");
        assert!(h.contains("p=index.md\""), "{h}");
        assert!(h.contains("href=\"https://x.org\" target=\"_blank\" rel=\"noopener noreferrer\""), "{h}");
    }

    #[test]
    fn callout_frontmatter_tasks_tables() {
        let n = md("---\ntags:\n  - a\n  - b\nsupersedes: \"[[Target Note]]\"\n---\n# Title\n\n> [!warning] Careful\n> body text\n\n- [ ] open\n- [x] done\n\n| a | b |\n|---|---|\n| 1 | 2 |\n");
        let fm = n.frontmatter.unwrap();
        assert_eq!(fm[0], ("tags".into(), "a, b".into()));
        assert!(fm[1].1.contains("<a class=\"wl\" href=\"#files&amp;r=vault&amp;p=notes/Target%20Note.md\">"), "{:?}", fm[1]);
        let h = n.html;
        assert!(h.contains("<div class=\"fv-callout\" data-callout=\"warning\"><div class=\"fv-callout-title\">Careful</div>"), "{h}");
        assert!(h.contains("body text"), "{h}");
        assert!(!h.contains("[!warning]"), "{h}");
        assert!(h.contains("type=\"checkbox\""), "{h}");
        assert!(h.contains("<table>"), "{h}");
        assert!(h.contains("<h1 id=\"h-title\">"), "{h}");
    }

    #[test]
    fn raw_html_is_text_and_js_links_die() {
        let h = md("<script>alert(1)</script>\n\nhi <img src=x onerror=alert(1)> [x](javascript:alert(1)) [[javascript:alert(1)]]").html;
        assert!(!h.contains("<script"), "{h}");
        assert!(h.contains("&lt;script&gt;"), "{h}");
        assert!(!h.contains("<img src=x"), "{h}");
        assert!(!h.to_lowercase().contains("href=\"javascript"), "{h}");
    }

    #[test]
    fn code_is_highlighted() {
        let rs = code_file("fn main() {\n    let x = 1;\n}\n", "main.rs");
        assert!(rs.contains("class=\"sy-"), "{rs}");
        assert!(rs.contains("<pre class=\"ln\" aria-hidden=\"true\">1\n2\n3\n</pre>"), "{rs}");
        let py = code_file("def f():\n    return 1\n", "x.py");
        assert!(py.contains("sy-keyword") || py.contains("sy-storage"), "{py}");
        let fenced = md("```rust\nfn a() {}\n```").html;
        assert!(fenced.contains("<pre class=\"sy-code\" data-lang=\"rust\"><code><span class=\"sy-"), "{fenced}");
        assert!(code_file("<script>x</script>", "a.unknownext").contains("&lt;script&gt;"));
        assert!(syntax_css().contains(":root[data-theme=\"dark\"] .sy-"));
        assert!(knows("main.rs", "") && knows("a.py", "") && knows("x.toml", "") && !knows("notes.txt", "hello"));
    }

    #[test]
    fn csv_table_parses_quoted_and_ragged() {
        let src = "\u{feff}name,note\r\n\"a, b\",\"say \"\"hi\"\"\"\r\n\"multi\nline\",<x&y>\r\nshort\n";
        let (h, rows, cols) = csv_table(src);
        assert_eq!((rows, cols), (4, 2));
        assert!(h.contains("<thead><tr><th class=\"rn\">#</th><th>name</th><th>note</th></tr></thead>"), "{h}");
        assert!(h.contains("<tr><td class=\"rn\">1</td><td>a, b</td><td>say &quot;hi&quot;</td></tr>"), "{h}");
        assert!(h.contains("<tr><td class=\"rn\">2</td><td>multi\nline</td><td>&lt;x&amp;y&gt;</td></tr>"), "{h}");
        assert!(h.contains("<tr><td class=\"rn\">3</td><td>short</td><td></td></tr>"), "{h}");
        let (h2, r2, c2) = csv_table("a;b\n1,5;2\n");
        assert_eq!((r2, c2), (2, 2));
        assert!(h2.contains("<th class=\"rn\">#</th><th class=\"num\">a</th><th class=\"num\">b</th>"), "{h2}");
        assert!(h2.contains("<tr><td class=\"rn\">1</td><td class=\"num\">1,5</td><td class=\"num\">2</td></tr>"), "{h2}");
        let (_, r3, c3) = csv_table("a\tb\n1\t2\n");
        assert_eq!((r3, c3), (2, 2));
        let (h4, r4, _) = csv_table("");
        assert_eq!(r4, 0);
        assert!(h4.contains("<table>"), "{h4}");
    }

    #[test]
    fn slugs_and_encoding() {
        assert_eq!(slug("Some Heading!"), "some-heading");
        assert_eq!(slug("Übersicht 2026"), "übersicht-2026");
        assert_eq!(enc("a b+c&d/é"), "a%20b%2Bc%26d/%C3%A9");
        assert_eq!(join_rel("a/b/c.md", "../x.md").as_deref(), Some("a/x.md"));
        assert_eq!(join_rel("c.md", "../x.md"), None);
        assert_eq!(pct_decode("Target%20Note.md"), "Target Note.md");
    }
}
