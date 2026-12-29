//! Newsletter (both instances): the recipient list (host list, else a Mailchimp export folder), the writer, the one
//! saved template, the featured items (host picker → 2-column picture grid in the mail), the frame around the copy
//! (header logo, footer with sender, links and the opt-out line) and the real send with digest and ledger.
//!
//! Writer contract (module-contract way): the status file `<data>/mail/newsletter-writer.json` is written
//! `running` (agent, pid) BEFORE the draft can arrive; the brief carries the featured items as facts; the agent is
//! one of [`AGENTS`] (Claude Sonnet / Opus via `claude -p`, Qwen via Hermes); API keys (`ANTHROPIC_API_KEY`,
//! `ANTHROPIC_AUTH_TOKEN`) are stripped so the run bills the subscription; Stop and the hard cap (900 s) end the
//! whole process group; a failed run reports the agent's own last line (stderr, else stdout).
use crate::drafts;
use crate::render::Rendered;
use crate::store;
use crate::transport::{OutMail, SendError, Transport};
use crate::MailInstance;
use anyhow::{Result, anyhow, bail};
use chrono::{DateTime, Local, Utc};
use tower_core::Db;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tower_core::now;

pub const STATUSES: &[&str] = &["subscribed", "unsubscribed", "cleaned", "nonsubscribed"];
pub const SAMPLE_N: usize = 8;
pub const MAX_TEXT: usize = 200_000;
pub const MAX_BRIEF: usize = 20_000;
pub const WRITER_TIMEOUT: Duration = Duration::from_secs(900);
pub const KIND: &str = "newsletter";
/// Env names stripped from the writer's child process (subscription billing, never the metered API).
pub const STRIPPED_ENV: &[&str] = &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"];

/// A refusal because of state (another campaign runs or waits, a stale confirmation, a draft that cannot change): the
/// newsletter routes answer 409 with its message.
#[derive(Debug)]
pub struct Conflict(pub String);
impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Conflict {}
fn conflict(msg: impl Into<String>) -> anyhow::Error {
    Conflict(msg.into()).into()
}

/// The newest Mailchimp export for one status (`<status>_email_audience_export_*.csv`), or none.
pub fn export_file(dir: &Path, status: &str) -> Option<PathBuf> {
    let prefix = format!("{status}_email_audience_export_");
    let mut hits: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".csv")))
        .collect();
    hits.sort();
    hits.pop()
}

/// Minimal RFC 4180 reader: records (quoted fields, doubled quotes, CR/LF and newlines inside quotes).
pub fn csv_records(text: &str) -> Vec<Vec<String>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut out = vec![];
    let mut rec: Vec<String> = vec![];
    let mut field = String::new();
    let mut q = false;
    let mut chars = text.chars().peekable();
    let mut any = false;
    while let Some(ch) = chars.next() {
        any = true;
        if q {
            match ch {
                '"' if chars.peek() == Some(&'"') => {
                    field.push('"');
                    chars.next();
                }
                '"' => q = false,
                c => field.push(c),
            }
            continue;
        }
        match ch {
            '"' => q = true,
            ',' => rec.push(std::mem::take(&mut field)),
            '\r' => {}
            '\n' => {
                rec.push(std::mem::take(&mut field));
                out.push(std::mem::take(&mut rec));
                any = false;
            }
            c => field.push(c),
        }
    }
    if any {
        rec.push(field);
        out.push(rec);
    }
    out
}

fn header_key(col: &str) -> Option<&'static str> {
    // Mailchimp exports are German-localised
    Some(match col.trim() {
        "Email Addresse*" | "Email Address" | "Email Adresse" => "email",
        "Vorname*" | "First Name" => "first_name",
        "Nachname*" | "Last Name" => "last_name",
        _ => return None,
    })
}

/// (address as given, display name) of every data row with an address (header row = the first record).
fn rows_of(recs: &[Vec<String>]) -> Vec<(String, String)> {
    let Some(head) = recs.first() else { return vec![] };
    let idx: Vec<Option<&str>> = head.iter().map(|c| header_key(c)).collect();
    let col = |k: &str| idx.iter().position(|x| *x == Some(k));
    let Some(ei) = col("email") else { return vec![] };
    let (fi, li) = (col("first_name"), col("last_name"));
    recs.iter()
        .skip(1)
        .filter_map(|r| {
            let cell = |i: Option<usize>| i.and_then(|i| r.get(i)).map(|s| s.trim().to_string()).unwrap_or_default();
            let email = cell(Some(ei));
            if email.is_empty() {
                return None;
            }
            let name = [cell(fi), cell(li)].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
            Some((email, name))
        })
        .collect()
}

/// The rows of the newest export of one status.
pub fn export_rows(dir: &Path, status: &str) -> Vec<(String, String)> {
    let Some(f) = export_file(dir, status) else { return vec![] };
    let recs = std::fs::read_to_string(&f).ok().map(|t| csv_records(&t)).unwrap_or_default();
    rows_of(&recs)
}

/// `{dir, counts, subscribed, total, missing, files, samples, sample_size, configured}` — read-only.
pub fn subscribers(src: Option<&Path>) -> Value {
    let Some(dir) = src else {
        return json!({"configured": false, "dir": null, "counts": STATUSES.iter().map(|s| (s.to_string(), json!(0))).collect::<serde_json::Map<_, _>>(),
                      "subscribed": 0, "total": 0, "missing": [], "files": {}, "samples": [], "sample_size": SAMPLE_N});
    };
    let mut counts = serde_json::Map::new();
    let mut files = serde_json::Map::new();
    let (mut total, mut missing, mut samples) = (0, vec![], vec![]);
    for st in STATUSES {
        let f = export_file(dir, st);
        let recs = f.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).map(|t| csv_records(&t)).unwrap_or_default();
        let n = recs.len().saturating_sub(1);
        if f.is_none() {
            missing.push(*st);
        }
        if *st == "subscribed" && !recs.is_empty() {
            samples = rows_of(&recs).into_iter().take(SAMPLE_N).map(|(email, name)| json!({"name": name, "email": email})).collect();
        }
        counts.insert(st.to_string(), json!(n));
        files.insert(st.to_string(), json!(f.and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))));
        total += n;
    }
    json!({"configured": true, "dir": dir.display().to_string(), "counts": counts, "subscribed": counts["subscribed"], "total": total,
           "missing": missing, "files": files, "samples": samples, "sample_size": SAMPLE_N})
}




fn clean_text(text: &str, max: usize, what: &str) -> Result<String> {
    let t = text.replace("\r\n", "\n");
    if t.trim().is_empty() {
        bail!("{what} is empty");
    }
    if t.chars().count() > max {
        bail!("{what} too large (> {max} characters)");
    }
    Ok(t)
}


/// Campaign history `{history_count, recent[…], last_send, open_rate_pct, legacy_log}`. Opens/clicks come from
/// the provider events Sent Out already verifies (`last_event` of the campaign's ledger rows).
pub fn history(c: &Connection) -> Result<Value> {
    let count: i64 = c.query_row("SELECT COUNT(*) FROM mail_nl_campaign", [], |r| r.get(0))?;
    let legacy: i64 = c.query_row("SELECT COUNT(*) FROM mail_newsletter_log", [], |r| r.get(0))?;
    let mut s = c.prepare(
        "SELECT k.id, k.created_at, k.subject, k.identity, k.recipients, k.sent, k.failed, k.skipped, k.unknown, k.state, k.finished_at, k.note,
                (SELECT COUNT(*) FROM mail_send m WHERE m.kind = 'newsletter' AND m.ref = 'nl-' || k.content_key AND m.last_event IN ('opened', 'clicked')), k.done, k.resume_at
         FROM mail_nl_campaign k ORDER BY k.id DESC LIMIT 20",
    )?;
    let recent: Vec<Value> = s
        .query_map([], |r| {
            Ok(json!({"id": r.get::<_, i64>(0)?, "sent_at": r.get::<_, String>(1)?, "subject": r.get::<_, String>(2)?, "identity": r.get::<_, String>(3)?,
                      "recipients": r.get::<_, i64>(4)?, "sent": r.get::<_, i64>(5)?, "failed": r.get::<_, i64>(6)?, "skipped": r.get::<_, i64>(7)?,
                      "unknown": r.get::<_, i64>(8)?, "state": r.get::<_, String>(9)?, "finished_at": r.get::<_, Option<String>>(10)?,
                      "note": r.get::<_, Option<String>>(11)?, "opens": r.get::<_, i64>(12)?, "done": r.get::<_, i64>(13)?, "resume_at": r.get::<_, Option<String>>(14)?}))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let (sent, opened): (i64, i64) = c.query_row(
        "SELECT COUNT(*), COALESCE(SUM(last_event IN ('opened', 'clicked')), 0) FROM mail_send WHERE kind = 'newsletter' AND status = 'sent'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let rate = if sent > 0 { (opened * 1000 / sent) as f64 / 10.0 } else { 0.0 };
    Ok(json!({"history_count": count, "recent": recent, "last_send": recent.first(), "open_rate_pct": rate, "sent_total": sent, "opened_total": opened, "legacy_log": legacy}))
}

/// The subscriber panel of a host list (ADR 0034): same shape as [`subscribers`], counts from the host.
pub fn host_subscribers(c: &Connection, src: &dyn crate::NewsletterSource) -> Result<Value> {
    let all = src.recipients(c)?;
    let counts: serde_json::Map<String, Value> = src.counts(c)?.into_iter().map(|(k, n)| (k, json!(n))).collect();
    let total: i64 = counts.values().filter_map(Value::as_i64).sum();
    let samples: Vec<Value> = all.iter().take(SAMPLE_N).map(|r| json!({"name": r.name, "email": r.email})).collect();
    Ok(json!({"configured": true, "host": true, "dir": null, "source": src.label(), "counts": counts, "subscribed": all.len(), "total": total,
              "missing": [], "files": {}, "samples": samples, "sample_size": SAMPLE_N}))
}

/// The page payload: subscribers + recipient list + saved template + campaigns + run + writer state.
pub fn overview(c: &Connection, inst: &MailInstance, data: &Path) -> Result<Value> {
    let mut v = history(c)?;
    v["subscribers"] = match &inst.newsletter_source {
        Some(src) => host_subscribers(c, src.as_ref())?,
        None => subscribers(inst.newsletter.subscriber_source.as_deref()),
    };
    let rl = recipients(c, inst)?;
    v["recipients"] = json!({"count": rl.list.len(), "excluded": rl.excluded});
    v["unsubs"] = json!(unsub_list(c)?);
    let working = drafts::working(c)?;
    let pick = working.as_ref().map(|w| w.featured.clone()).unwrap_or_default();
    let items: Vec<Value> = featured_items(c, inst, &pick)?.iter().map(|i| item_json(inst, i)).collect();
    v["drafts"] = drafts::list(c, 30, 0)?;
    v["working"] = match &working {
        Some(w) => {
            let mut x = json!(w);
            x["items"] = json!(items);
            x
        }
        None => Value::Null,
    };
    v["status"] = status(c, inst)?;
    v["writer_configured"] = json!(inst.newsletter.writer.is_some());
    v["writer"] = writer_status(data);
    v["agents"] = json!(AGENTS.iter().map(|a| a.key).collect::<Vec<_>>());
    v["featured"] = match &inst.featured_source {
        Some(src) => json!({"label": src.label(), "max": MAX_FEATURED, "items": items}),
        None => Value::Null,
    };
    v["run"] = store::run_status(c, KIND)?;
    v["sends_mail"] = json!(true);
    v["identities"] = json!(inst.identity_keys());
    Ok(v)
}

// ── real sending (migration 002) ────────────────────────────────────────────────────────────────

/// `mail_setting` key: `1` = stop the running newsletter run before its next mail.
pub const STOP_KEY: &str = "newsletter_run_stop";
/// Most recipients one campaign may have (a guard against a wrong export folder, not a quota).
pub const MAX_RECIPIENTS: usize = 5_000;
/// Mailchimp statuses whose addresses are never mailed, even when also listed as `subscribed`.
pub const BLOCK_STATUSES: &[&str] = &["unsubscribed", "cleaned"];

/// The recipient list of the moment, lower-cased + de-duplicated + valid only, minus local opt-outs. Source: the host's
/// [`crate::NewsletterSource`] when the instance has one (ADR 0034), else the `subscribed` export minus every address of
/// the `unsubscribed`/`cleaned` exports. Sorted (stable digest).
pub struct RecipientList {
    pub list: Vec<(String, String)>,
    pub excluded: Value,
}

pub fn recipients(c: &Connection, inst: &MailInstance) -> Result<RecipientList> {
    let (rows, blocked): (Vec<(String, String)>, std::collections::HashSet<String>) = match (&inst.newsletter_source, inst.newsletter.subscriber_source.as_deref()) {
        (Some(src), _) => (src.recipients(c)?.into_iter().map(|r| (r.email, r.name)).collect(), Default::default()),
        (None, Some(dir)) => (export_rows(dir, "subscribed"), BLOCK_STATUSES.iter().flat_map(|s| export_rows(dir, s)).map(|(e, _)| e.to_lowercase()).collect()),
        (None, None) => return Ok(RecipientList { list: vec![], excluded: json!({"invalid": 0, "duplicate": 0, "opted_out": 0, "blocked": 0}) }),
    };
    let unsub: std::collections::HashSet<String> = unsub_list(c)?.into_iter().map(|u| u["email"].as_str().unwrap_or("").to_string()).collect();
    let (mut invalid, mut dup, mut opted, mut blk) = (0, 0, 0, 0);
    let mut seen = std::collections::BTreeMap::new();
    for (email, name) in rows {
        let e = email.trim().to_lowercase();
        if !crate::render::valid_addr(&e) {
            invalid += 1;
        } else if unsub.contains(&e) {
            opted += 1;
        } else if blocked.contains(&e) {
            blk += 1;
        } else if seen.contains_key(&e) {
            dup += 1;
        } else {
            seen.insert(e, name);
        }
    }
    Ok(RecipientList { list: seen.into_iter().collect(), excluded: json!({"invalid": invalid, "duplicate": dup, "opted_out": opted, "blocked": blk}) })
}

/// Local opt-outs, newest first.
pub fn unsub_list(c: &Connection) -> Result<Vec<Value>> {
    let mut s = c.prepare("SELECT email, created_at, created_by, note FROM mail_nl_unsub ORDER BY created_at DESC, email")?;
    let v = s
        .query_map([], |r| Ok(json!({"email": r.get::<_, String>(0)?, "created_at": r.get::<_, String>(1)?, "created_by": r.get::<_, Option<String>>(2)?, "note": r.get::<_, Option<String>>(3)?})))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(v)
}

/// Local opt-outs (Abmelden without a host record, Entfernen): undo puts the row back or drops it.
pub static UNSUB_UNDO: tower_core::undo::TableUndo = tower_core::undo::TableUndo::new("_mail_nl_unsub", "mail_nl_unsub", &["email"]);

/// Add (`remove=false`) or drop one opt-out.
pub fn unsub_set(c: &Connection, email: &str, remove: bool, actor: &str, note: Option<&str>) -> Result<Value> {
    let e = email.trim().to_lowercase();
    anyhow::ensure!(crate::render::valid_addr(&e), "invalid address: {email:?}");
    let n = if remove {
        c.execute("DELETE FROM mail_nl_unsub WHERE email = ?", [&e])?
    } else {
        c.execute("INSERT OR IGNORE INTO mail_nl_unsub (email, created_at, created_by, note) VALUES (?1, ?2, ?3, ?4)", params![e, now(), actor, note])?
    };
    Ok(json!({"ok": true, "email": e, "changed": n > 0}))
}

/// The tab's "Abmelden" (ADR 0034): with a host list the opt-out goes to the host (zwerk: the Kunde becomes
/// `Abgemeldet`, audited); an address the host does not know — or an instance without a host list — gets a local
/// `mail_nl_unsub` row instead, so it is blocked either way. `remove` only drops a local opt-out. Either way the change
/// is an undo step of `actor`, answered as `batch` (the host's batch, or the local row's).
pub fn unsubscribe(db: &Db, inst: &MailInstance, email: &str, remove: bool, actor: &str, note: Option<&str>) -> Result<Value> {
    let e = email.trim().to_lowercase();
    anyhow::ensure!(crate::render::valid_addr(&e), "invalid address: {email:?}");
    if !remove && let Some(src) = &inst.newsletter_source {
        let (n, batch) = src.unsubscribe(db, &e, actor)?;
        if n > 0 {
            return Ok(json!({"ok": true, "email": e, "changed": true, "host": n, "batch": batch}));
        }
    }
    let label = format!("{} {e}", if remove { "drop opt-out" } else { "opt-out" });
    let (mut v, batch) = db.write(|c| store::undoable(c, &UNSUB_UNDO, actor, &label, &[&e], |tx| unsub_set(tx, &e, remove, actor, note)))?;
    v["host"] = json!(0);
    v["batch"] = json!(batch);
    Ok(v)
}

/// One newsletter as the operator wrote it, with its featured items already loaded ([`load_features`]).
#[derive(Debug, Clone, Default)]
pub struct Draft {
    pub subject: String,
    pub text: String,
    pub identity: Option<String>,
    pub featured: Vec<Feature>,
}

// ── featured items: the picker's picks, shown as a 2-column picture grid ────────────────────────────

/// Most items one newsletter features (the usual pick is 4: a 2 × 2 grid).
pub const MAX_FEATURED: usize = 8;
/// The line a writer (or the operator) puts where the grid goes; without one the grid follows the text.
pub const PRODUCTS_LINE: &str = "{products}";
/// The grid's place while the template renders (no braces: survives token substitution).
const PRODUCTS_MARK: &str = "@@MAIL-PRODUCTS@@";
/// Thumbnail width the pictures are sent at (the kernel's large thumbnail).
const FEATURE_PX: u32 = 640;

/// One featured item ready to render: the host's item and its picture (JPEG, sent inline as `cid:`[`Feature::cid`]).
#[derive(Debug, Clone, Default)]
pub struct Feature {
    pub item: crate::FeaturedItem,
    pub jpeg: Option<Vec<u8>>,
    /// The item's public page ([`crate::FeaturedSource::url`]), linked from the mail; `None` = no link.
    pub url: Option<String>,
}
impl Feature {
    pub fn cid(&self) -> String {
        format!("feat-{}.jpg", self.item.id)
    }
    /// `code` and the detail lines, empty ones left out.
    fn small(&self) -> Vec<&str> {
        std::iter::once(self.item.code.as_str()).chain(self.item.lines.iter().map(String::as_str)).map(str::trim).filter(|s| !s.is_empty()).collect()
    }
}



/// The host's items for `ids` (order kept, repeats dropped); none without a featured source.
pub fn featured_items(c: &Connection, inst: &MailInstance, ids: &[i64]) -> Result<Vec<crate::FeaturedItem>> {
    let Some(src) = &inst.featured_source else { return Ok(vec![]) };
    anyhow::ensure!(ids.len() <= MAX_FEATURED, "at most {MAX_FEATURED} items");
    let mut seen = std::collections::HashSet::new();
    let ids: Vec<i64> = ids.iter().copied().filter(|i| seen.insert(*i)).collect();
    if ids.is_empty() {
        return Ok(vec![]);
    }
    src.items(c, &ids)
}

/// The 640 px thumbnail of an item's cover from the kernel file store, if there is one.
fn thumb(files: &tower_files::Store, item: &crate::FeaturedItem) -> Option<Vec<u8>> {
    item.image
        .as_deref()
        .and_then(|n| n.split_once('.'))
        .filter(|(sha, _)| sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit()))
        .and_then(|(sha, _)| std::fs::read(files.thumb_path(sha, FEATURE_PX)).ok())
}

/// [`featured_items`] with each item's thumbnail and its link from the host.
pub fn load_features(c: &Connection, inst: &MailInstance, data: &Path, ids: &[i64]) -> Result<Vec<Feature>> {
    let files = tower_files::Store::new(data);
    let src = inst.featured_source.as_deref();
    Ok(featured_items(c, inst, ids)?.into_iter().map(|item| Feature { jpeg: thumb(&files, &item), url: src.and_then(|s| s.url(&item)), item }).collect())
}

/// The items of a campaign as stored with it (`[{item, url}]`): every later pass mails exactly these.
pub fn snapshot_json(f: &[Feature]) -> String {
    json!(f.iter().map(|x| json!({"item": x.item, "url": x.url})).collect::<Vec<_>>()).to_string()
}

/// A campaign's stored items back as features (pictures read again from the file store).
pub fn features_from_snapshot(data: &Path, snap: &str) -> Result<Vec<Feature>> {
    #[derive(serde::Deserialize)]
    struct Snap {
        item: crate::FeaturedItem,
        url: Option<String>,
    }
    let files = tower_files::Store::new(data);
    let v: Vec<Snap> = serde_json::from_str(snap)?;
    Ok(v.into_iter().map(|s| Feature { jpeg: thumb(&files, &s.item), url: s.url, item: s.item }).collect())
}

/// An item as the page gets it: the host's fields plus `url`.
pub fn item_json(inst: &MailInstance, item: &crate::FeaturedItem) -> Value {
    let mut v = json!(item);
    v["url"] = json!(inst.featured_source.as_deref().and_then(|s| s.url(item)));
    v
}

/// Recipient keys (`nl:<addr>`) with a ledger row under `reff` (any status).
fn ledger_keys(c: &Connection, reff: &str) -> Result<HashSet<String>> {
    Ok(c.prepare("SELECT recipient_key FROM mail_send WHERE kind = 'newsletter' AND ref = ?")?.query_map([reff], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<_>>()?)
}

/// The body with the grid's place marked: the first `{products}` line (any further one is dropped), else after the
/// text. Without featured items every `{products}` line is dropped.
fn place_products(body: &str, any: bool) -> String {
    let mut placed = false;
    let mut out: Vec<&str> = vec![];
    for l in body.lines() {
        if l.trim() == PRODUCTS_LINE {
            if any && !placed {
                out.extend(["", PRODUCTS_MARK, ""]);
                placed = true;
            }
            continue;
        }
        out.push(l);
    }
    let s = out.join("\n");
    if any && !placed { format!("{}\n\n{PRODUCTS_MARK}", s.trim_end()) } else { s }
}

/// The grid as text: per item the title, then `code`, each detail and the price on its own line.
fn features_text(f: &[Feature]) -> String {
    f.iter().map(|x| std::iter::once(x.item.title.as_str()).chain(x.small()).chain(x.item.price.as_deref()).collect::<Vec<_>>().join("\n")).collect::<Vec<_>>().join("\n\n")
}

/// The grid as the mail's text part: [`features_text`] plus, per item with a link, a line `{view}: {url}`.
fn features_text_mail(f: &[Feature], view: &str) -> String {
    f.iter()
        .map(|x| match &x.url {
            Some(u) => format!("{}\n{view}: {u}", features_text(std::slice::from_ref(x))),
            None => features_text(std::slice::from_ref(x)),
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The grid as HTML: two cells per row, picture over title over small print over the price in the accent (table
/// layout: mail clients).
fn features_html(f: &[Feature], accent: &str, view: &str) -> String {
    use crate::render::esc;
    let cell = |x: &Feature, pad: &str| {
        let link = |inner: String, style: &str| match &x.url {
            Some(u) => format!("<a href=\"{}\" style=\"{style}\">{inner}</a>", esc(u)),
            None => inner,
        };
        let img = if x.jpeg.is_some() {
            link(format!("<img src=\"cid:{}\" alt=\"{}\" width=\"256\" style=\"display:block;width:100%;max-width:256px;height:auto;border:0;margin:0 0 10px\">", x.cid(), esc(&x.item.title)), "display:block;border:0;text-decoration:none")
        } else {
            String::new()
        };
        let title = link(esc(&x.item.title), "color:#111111;text-decoration:none");
        let small = x.small().iter().map(|s| esc(s)).collect::<Vec<_>>().join("<br>");
        let price = x.item.price.as_deref().map(str::trim).filter(|p| !p.is_empty()).map(|p| format!("<div style=\"font-size:15px;line-height:1.5;font-weight:700;color:{accent};margin-top:4px\">{}</div>", esc(p))).unwrap_or_default();
        let shop = x.url.as_ref().map(|u| format!("<div style=\"margin-top:6px;font-size:13px;line-height:1.4\"><a href=\"{}\" style=\"color:{accent};text-decoration:underline\">{}</a></div>", esc(u), esc(view))).unwrap_or_default();
        format!(
            "<td width=\"50%\" valign=\"top\" style=\"width:50%;padding:{pad};vertical-align:top\">{img}<div style=\"font-weight:700;font-size:15px;line-height:1.4\">{title}</div>{}{price}{shop}</td>",
            if small.is_empty() { String::new() } else { format!("<div style=\"font-size:13px;line-height:1.5;color:#666\">{small}</div>") }
        )
    };
    let (l, r) = ("0 12px 24px 0", "0 0 24px 12px");
    let rows: String = f.chunks(2).map(|p| format!("<tr>{}{}</tr>", cell(&p[0], l), p.get(1).map(|x| cell(x, r)).unwrap_or_else(|| "<td width=\"50%\"></td>".into()))).collect();
    format!("<table class=\"nl-grid\" role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\" style=\"border-collapse:collapse;margin:8px 0\">{rows}</table>")
}

/// The inline parts of one newsletter: the frame's logo, then one picture per featured item.
fn inline_parts(inst: &MailInstance, ident: &crate::Identity, d: &Draft) -> Vec<crate::OutAttachment> {
    let feats = d.featured.iter().filter_map(|f| f.jpeg.as_ref().map(|b| crate::OutAttachment { filename: f.cid(), content: b.clone(), content_id: Some(f.cid()) }));
    frame_logo(inst, ident).into_iter().chain(feats).collect()
}

/// The header logo as an inline part (`cid:` = its file name): the instance's newsletter logo, else the identity's.
fn frame_logo(inst: &MailInstance, ident: &crate::Identity) -> Option<crate::OutAttachment> {
    match &inst.newsletter.logo {
        Some(p) => {
            let content = std::fs::read(p).ok()?;
            let name = p.file_name()?.to_string_lossy().to_string();
            Some(crate::OutAttachment { filename: name.clone(), content, content_id: Some(name) })
        }
        None => crate::send::logo_part(ident),
    }
}

fn sha(s: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(s.as_bytes()))
}

/// Validated (identity key, subject, body). Subject: one line, ≤ MAX_SUBJECT; body: the text, ≤ MAX_TEXT.
fn clean_draft_parts(c: &Connection, inst: &MailInstance, d: &Draft) -> Result<(crate::Identity, String, String)> {
    let ident = crate::effective_identity(c, inst, d.identity.as_deref())?;
    let subject = d.subject.trim().to_string();
    anyhow::ensure!(!subject.is_empty(), "{}", inst.lang.t("Betreff fehlt", "subject is empty"));
    anyhow::ensure!(!subject.contains('\n') && !subject.contains('\r'), "subject must be one line");
    anyhow::ensure!(subject.chars().count() <= crate::render::MAX_SUBJECT, "subject too long");
    let body = clean_text(&d.text, MAX_TEXT, "text")?.trim().to_string();
    Ok((ident, subject, body))
}

/// The content key: identity + subject + body (with the featured items' text). The ledger ref of a campaign is
/// `nl-<key[..16]>`, so another pick is another newsletter.
pub fn content_key(ident: &str, subject: &str, body: &str, featured: &[Feature]) -> String {
    sha(&json!({"identity": ident, "subject": subject, "body": body, "featured": features_text(featured)}).to_string())[..16].to_string()
}

/// The bare address of `Name <a@b>` (or `a@b`).
fn addr_of(s: &str) -> &str {
    s.rsplit_once('<').and_then(|(_, a)| a.split_once('>')).map(|(a, _)| a).unwrap_or(s).trim()
}

/// The opt-out sentence every newsletter ends with (UWG §7 (3) Nr. 4: the reader must be told he can object at
/// any time), as text.
pub fn unsub_text(inst: &MailInstance, reply: &str) -> String {
    let reply = addr_of(reply);
    match inst.lang {
        crate::Lang::De => format!("Sie erhalten diesen Newsletter, weil Sie sich bei uns angemeldet oder bei uns gekauft haben. Abmelden: antworten Sie einfach mit „Abmelden“ an {reply}."),
        crate::Lang::En => format!("You receive this newsletter because you signed up or bought from us. To unsubscribe, reply \"unsubscribe\" to {reply}."),
    }
}

/// [`unsub_text`] as HTML: the word „Abmelden“ is a `mailto:` link with that subject.
fn unsub_html(inst: &MailInstance, reply: &str, accent: &str) -> String {
    use crate::render::esc;
    let reply = esc(addr_of(reply));
    let word = inst.lang.t("Abmelden", "unsubscribe");
    let a = |label: &str| format!("<a href=\"mailto:{reply}?subject={word}\" style=\"color:{accent};text-decoration:underline\">{label}</a>");
    match inst.lang {
        crate::Lang::De => format!("Sie erhalten diesen Newsletter, weil Sie sich bei uns angemeldet oder bei uns gekauft haben. {}: antworten Sie einfach mit „Abmelden“ an {reply}.", a("Abmelden")),
        crate::Lang::En => format!("You receive this newsletter because you signed up or bought from us. {}: reply \"unsubscribe\" to {reply}.", a("Unsubscribe")),
    }
}

/// The footer of the text part: the sender lines, the links as `label: url`, the opt-out sentence.
fn footer_text(inst: &MailInstance, reply: &str) -> String {
    let cfg = &inst.newsletter;
    let mut blocks = vec!["—".to_string()];
    if !cfg.footer.is_empty() {
        blocks.push(cfg.footer.join("\n"));
    }
    if !cfg.links.is_empty() {
        blocks.push(cfg.links.iter().map(|l| format!("{}: {}", l.label, l.url)).collect::<Vec<_>>().join("\n"));
    }
    blocks.push(unsub_text(inst, reply));
    blocks.join("\n\n")
}

/// The copy as HTML paragraphs; the products mark becomes the grid.
fn body_html(body: &str, f: &[Feature], accent: &str, view: &str) -> String {
    use crate::render::esc;
    body.split("\n\n")
        .map(|b| b.trim_matches('\n'))
        .filter(|b| !b.trim().is_empty())
        .map(|b| if b.trim() == PRODUCTS_MARK { features_html(f, accent, view) } else { format!("<p style=\"margin:0 0 16px\">{}</p>", esc(b).replace('\n', "<br>")) })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The inbox preview line: the copy's first paragraph without a salutation line („Liebe Freunde,“ says nothing in
/// the inbox), cut at ~140 characters.
fn preheader(body: &str) -> String {
    let mut paras = body.split("\n\n").map(str::trim).filter(|b| !b.is_empty() && *b != PRODUCTS_MARK);
    let first = paras.next().unwrap_or("");
    let (line, rest) = first.split_once('\n').unwrap_or((first, ""));
    let p = if line.trim().ends_with(',') && line.trim().chars().count() <= 60 {
        if rest.trim().is_empty() { paras.next().unwrap_or("") } else { rest.trim() }
    } else {
        first
    };
    let p = p.replace('\n', " ");
    if p.chars().count() <= 140 { p } else { format!("{} …", p.chars().take(140).collect::<String>().trim_end()) }
}

/// The whole mail around the copy (table layout, inline styles: mail clients): header logo over an accent rule, the
/// subject as headline, the copy on white, the button; then the footer — sender lines (first bold), the links row, a
/// thin rule and the opt-out line in small print.
fn frame_html(inst: &MailInstance, ident: &crate::Identity, subject: &str, content: &str, pre: &str, reply: &str) -> String {
    use crate::render::esc;
    let cfg = &inst.newsletter;
    let accent = accent(inst);
    let font = "'PT Sans',Helvetica,Arial,sans-serif";
    let logo = frame_logo(inst, ident).map(|p| {
        format!(
            "<tr><td align=\"center\" style=\"padding:32px 32px 24px;border-bottom:3px solid {accent}\"><img src=\"cid:{}\" alt=\"{}\" width=\"200\" style=\"display:block;width:200px;max-width:60%;height:auto;border:0\"></td></tr>",
            esc(p.content_id.as_deref().unwrap_or_default()),
            esc(&ident.logo_alt)
        )
    });
    let lines: Vec<String> = cfg.footer.iter().enumerate().map(|(i, l)| if i == 0 { format!("<b style=\"color:#222222\">{}</b>", esc(l)) } else { esc(l) }).collect();
    let links = cfg.links.iter().map(|l| format!("<a href=\"{}\" style=\"color:{accent};text-decoration:none\">{}</a>", esc(&l.url), esc(&l.label))).collect::<Vec<_>>().join(" &nbsp;·&nbsp; ");
    let sender = [lines.join("<br>"), links].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("<br><br>");
    let sender = if sender.is_empty() {
        String::new()
    } else {
        format!("<tr><td align=\"center\" style=\"padding:28px 32px 0;font-family:{font};font-size:13px;line-height:1.6;color:#555555\">{sender}</td></tr><tr><td style=\"padding:20px 32px 0\"><div style=\"border-top:1px solid #dcd7d0;font-size:0;line-height:0\">&nbsp;</div></td></tr>")
    };
    let button = cfg.button.as_ref().map(|b| {
        format!(
            "<table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\" style=\"border-collapse:collapse\"><tr><td align=\"center\" style=\"padding:12px 0 20px\"><a href=\"{}\" style=\"display:inline-block;background:{accent};color:#ffffff;font-family:{font};font-size:15px;font-weight:700;letter-spacing:.04em;text-decoration:none;padding:14px 32px\">{}</a></td></tr></table>",
            esc(&b.url),
            esc(&b.label)
        )
    });
    format!(
        "<!doctype html><html lang=\"{lang}\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><meta name=\"color-scheme\" content=\"light\"><title>{title}</title></head>\
<body style=\"margin:0;padding:0;background:#f3f1ee\">\
<div style=\"display:none;max-height:0;overflow:hidden;opacity:0;color:transparent\">{pre}</div>\
<table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\" style=\"background:#f3f1ee;border-collapse:collapse\"><tr><td align=\"center\" style=\"padding:24px 12px\">\
<table role=\"presentation\" width=\"600\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\" style=\"width:100%;max-width:600px;background:#ffffff;border-collapse:collapse\">{logo}\
<tr><td style=\"padding:32px 32px 16px;font-family:{font};font-size:16px;line-height:1.6;color:#111111\">\
<h1 style=\"margin:0 0 20px;font-family:{font};font-size:26px;line-height:1.25;font-weight:700;color:#111111\">{title}</h1>{content}{button}</td></tr></table>\
<table role=\"presentation\" width=\"600\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\" style=\"width:100%;max-width:600px;border-collapse:collapse\">{sender}\
<tr><td align=\"center\" style=\"padding:16px 32px 28px;font-family:{font};font-size:11px;line-height:1.5;color:#888888\">{unsub}</td></tr></table>\
</td></tr></table></body></html>",
        lang = inst.lang.t("de", "en"),
        title = esc(subject),
        pre = esc(pre),
        logo = logo.unwrap_or_default(),
        button = button.unwrap_or_default(),
        unsub = unsub_html(inst, reply, accent),
    )
}

/// The frame's accent colour (near-black without one).
fn accent(inst: &MailInstance) -> &str {
    inst.newsletter.accent.as_deref().unwrap_or("#222222")
}

/// Render the newsletter: the copy (subject and text taken as they are — a `{` in them is never a token), the
/// featured grid where the `{products}` line stands, inside the frame; the text part gets the same footer as text.
/// One rendering serves every recipient (the copy names nobody).
pub fn render_for(c: &Connection, inst: &MailInstance, d: &Draft) -> Result<(crate::Identity, Rendered)> {
    let (ident, subject, body) = clean_draft_parts(c, inst, d)?;
    let reply = ident.reply_to.clone().unwrap_or_else(|| ident.from.clone());
    let body = place_products(&body, !d.featured.is_empty());
    let body = regex::Regex::new(r"\n[ \t]*\n(?:[ \t]*\n)*").unwrap().replace_all(&body, "\n\n").into_owned();
    let view = inst.lang.t("Im Shop ansehen", "View in shop");
    let mut text = body.replace(PRODUCTS_MARK, &features_text_mail(&d.featured, view)).trim().to_string();
    if let Some(b) = &inst.newsletter.button {
        text = format!("{text}\n\n{}: {}", b.label, b.url);
    }
    let text = format!("{text}\n\n{}", footer_text(inst, &reply));
    let html = frame_html(inst, &ident, &subject, &body_html(&body, &d.featured, accent(inst), view), &preheader(&body), &reply);
    let r = Rendered { subject, text, html };
    let errs = crate::render::check_rendered(&r);
    anyhow::ensure!(errs.is_empty(), "render: {}", errs.join("; "));
    Ok((ident, r))
}

/// `List-Unsubscribe` (mailto) for one mail.
pub fn unsub_headers(inst: &MailInstance, ident: &crate::Identity) -> Vec<(String, String)> {
    let reply = ident.reply_to.clone().unwrap_or_default();
    if reply.is_empty() {
        return vec![];
    }
    let word = inst.lang.t("Abmelden", "unsubscribe");
    vec![("List-Unsubscribe".into(), format!("<mailto:{reply}?subject={word}>"))]
}

fn out_mail(inst: &MailInstance, ident: &crate::Identity, d: &Draft, to: &str, r: &Rendered) -> OutMail {
    OutMail {
        from: ident.from.clone(),
        to: to.to_string(),
        reply_to: ident.reply_to.clone(),
        subject: r.subject.clone(),
        text: r.text.clone(),
        html: Some(r.html.clone()),
        attachments: inline_parts(inst, ident, d),
        headers: unsub_headers(inst, ident),
        ..Default::default()
    }
}

/// The send check the operator confirms: recipient count + digest over content, identity and the exact list;
/// `already_sent` = addresses that got this very newsletter before (they are skipped).
pub fn check(c: &Connection, inst: &MailInstance, d: &Draft) -> Result<Value> {
    let (ident, subject, body) = clean_draft_parts(c, inst, d)?;
    let rl = recipients(c, inst)?;
    anyhow::ensure!(rl.list.len() <= MAX_RECIPIENTS, "recipient list too large ({} > {MAX_RECIPIENTS})", rl.list.len());
    let key = content_key(&ident.key, &subject, &body, &d.featured);
    let (_, sample) = render_for(c, inst, d)?;
    let addrs: Vec<&str> = rl.list.iter().map(|(e, _)| e.as_str()).collect();
    let digest = sha(&json!({"key": key, "identity": ident.key, "from": ident.from, "text": sample.text, "subject": sample.subject, "to": addrs}).to_string());
    let reff = format!("nl-{key}");
    let done = ledger_keys(c, &reff)?;
    // only addresses still on the list count (an address that opted out after its mail is not "to skip")
    let already = addrs.iter().filter(|a| done.contains(&format!("nl:{a}"))).count() as i64;
    let today = sent_today(c)?;
    let daily = json!({"limit": inst.newsletter_daily_limit, "sent_today": today, "today_left": inst.newsletter_daily_limit.map(|l| (l as i64 - today).max(0)), "next_reset": next_reset(Utc::now())});
    Ok(json!({"ok": true, "digest": digest, "content_key": key, "recipients": addrs.len(), "already_sent": already, "to_send": (addrs.len() as i64 - already).max(0),
              "excluded": rl.excluded, "identity": ident.key, "from": ident.from, "subject": sample.subject, "html": sample.html, "daily": daily,
              "first": addrs.iter().take(5).collect::<Vec<_>>()}))
}

/// One `[TEST]` newsletter to one address. No ledger, no campaign.
pub fn send_test(db: &Db, inst: &MailInstance, transport: &dyn Transport, d: &Draft, to: &str) -> Result<Value> {
    let to = to.trim().to_string();
    anyhow::ensure!(crate::render::valid_addr(&to), "invalid test address: {to:?}");
    crate::send::require_send_enabled(inst)?;
    let (ident, r) = db.read(|c| render_for(c, inst, d))?;
    let mut mail = out_mail(inst, &ident, d, &to, &r);
    mail.subject = format!("[TEST] {}", r.subject);
    db.write(|c| store::setting_set(c, "newsletter_test_to", &to))?;
    match transport.send(&mail) {
        Ok(rid) => Ok(json!({"ok": true, "to": to, "resend_id": rid})),
        Err(SendError::Unknown(e)) => Ok(json!({"ok": false, "unknown": true, "to": to, "error": format!("outcome unknown: {e}")})),
        Err(SendError::Failed(e)) => Ok(json!({"ok": false, "to": to, "error": e})),
    }
}

/// Why a provider refused with HTTP 429 (Resend's error `name`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    Daily,
    Monthly,
    Rate,
}

/// The 429 kind of a send error text (`HTTP 429: <body>`); `None` = not a 429. A 429 never sent the mail.
pub fn provider_limit(e: &str) -> Option<Limit> {
    if !e.starts_with("HTTP 429") {
        return None;
    }
    let name = regex::Regex::new(r#""name"\s*:\s*"([a-z_]+)""#).unwrap().captures(e).map(|m| m[1].to_string());
    Some(match name.as_deref() {
        Some("daily_quota_exceeded") => Limit::Daily,
        Some("monthly_quota_exceeded") => Limit::Monthly,
        _ => Limit::Rate,
    })
}

/// A UTC instant as a local timestamp in `tower_core::now()`'s format (string-comparable with ledger times).
fn local_ts(t: DateTime<Utc>) -> String {
    t.with_timezone(&Local).format("%Y-%m-%dT%H:%M:%S").to_string()
}

/// Start of the provider's day (Resend: 00:00 UTC) as a local timestamp.
pub fn utc_day_start(now: DateTime<Utc>) -> String {
    local_ts(now.date_naive().and_hms_opt(0, 0, 0).unwrap().and_utc())
}

/// When a campaign paused by a daily limit continues: the next 00:05 UTC (5 min after the provider's reset).
pub fn next_reset(now: DateTime<Utc>) -> String {
    let today = now.date_naive().and_hms_opt(0, 5, 0).unwrap().and_utc();
    local_ts(if now < today { today } else { today + chrono::Duration::days(1) })
}

/// Mails this instance handed to the provider since its day began — every kind, they share the quota (a manual
/// follow-up mark has no resend_id and does not count; a pending claim may have gone out and counts).
pub fn sent_today(c: &Connection) -> Result<i64> {
    Ok(c.query_row(
        "SELECT COUNT(*) FROM mail_send WHERE COALESCE(sent_at, created_at) >= ?1 AND (status = 'pending' OR (status = 'sent' AND resend_id IS NOT NULL))",
        [utc_day_start(Utc::now())],
        |r| r.get(0),
    )?)
}

/// What the operator reads about a campaign (note column, refusals).
enum Note<'a> {
    Daily { n: i64, at: &'a str },
    Cap { limit: u32, at: &'a str },
    Rate,
    Monthly { n: i64 },
    Unknown { to: &'a str, e: &'a str },
    Stop { i: i64, n: i64 },
    Cancel { user: &'a str },
    Orphan,
    Legacy,
    Waiting { id: i64 },
    Running,
    NotResumable,
    NotWaiting,
}

/// `DD.MM.` / `YYYY-MM-DD` and `HH:MM` of a local timestamp.
fn day_time(inst: &MailInstance, ts: &str) -> (String, String) {
    let d = ts.get(0..10).unwrap_or("");
    let day = match inst.lang {
        crate::Lang::De => format!("{}.{}.", d.get(8..10).unwrap_or(""), d.get(5..7).unwrap_or("")),
        crate::Lang::En => d.to_string(),
    };
    (day, ts.get(11..16).unwrap_or("").to_string())
}

fn note(inst: &MailInstance, n: Note) -> String {
    let de = inst.lang == crate::Lang::De;
    match n {
        Note::Daily { n, at } => {
            let (d, t) = day_time(inst, at);
            if de { format!("Resend-Tageslimit erreicht nach {n} Mails heute. Geht am {d} um {t} automatisch weiter.") } else { format!("Resend daily limit reached after {n} mails today. Continues automatically on {d} at {t}.") }
        }
        Note::Cap { limit, at } => {
            let (d, t) = day_time(inst, at);
            if de { format!("Tageslimit von {limit} Mails erreicht. Geht am {d} um {t} automatisch weiter.") } else { format!("Daily limit of {limit} mails reached. Continues automatically on {d} at {t}.") }
        }
        Note::Rate => inst.lang.t("Resend bremst (zu viele Anfragen). Geht in einer Minute weiter.", "Resend is rate limiting. Continues in a minute.").into(),
        Note::Monthly { n } => {
            if de { format!("Resend-Monatslimit erreicht nach {n} Mails. Gestoppt: nach dem Monatswechsel oder mit größerem Tarif fortsetzen.") } else { format!("Resend monthly limit reached after {n} mails. Stopped: resume after the month changes or on a bigger plan.") }
        }
        Note::Unknown { to, e } => {
            if de { format!("Gestoppt: Ausgang unbekannt für {to} ({e}). Diese Adresse wird nicht noch einmal versucht.") } else { format!("Stopped: outcome unknown for {to} ({e}). This address is not tried again.") }
        }
        Note::Stop { i, n } => if de { format!("Gestoppt vor Mail {i} von {n}.") } else { format!("Stopped before mail {i} of {n}.") },
        Note::Cancel { user } => if de { format!("Abgebrochen von {user}.") } else { format!("Cancelled by {user}.") },
        Note::Orphan => inst.lang.t("Unterbrochen (Neustart des Servers). Geht gleich weiter.", "Interrupted (server restart). Continues shortly.").into(),
        Note::Legacy => inst.lang.t("Dieser Versand stammt von vor dem Update und lässt sich nicht fortsetzen: Text oder Produkte haben sich seitdem geändert. Denselben Newsletter neu prüfen und senden; wer ihn schon hat, wird übersprungen.", "This send predates the update and cannot be resumed: text or products changed since. Check and send the same newsletter again; whoever has it is skipped.").into(),
        Note::Waiting { id } => if de { format!("Ein Newsletter wartet noch auf den nächsten Tag (#{id}). Erst fortsetzen oder abbrechen.") } else { format!("A newsletter is still waiting for the next day (#{id}). Resume or cancel it first.") },
        Note::Running => inst.lang.t("Ein Newsletter wird gerade gesendet.", "A newsletter is being sent right now.").into(),
        Note::NotResumable => inst.lang.t("Dieser Versand lässt sich nicht fortsetzen (er läuft oder ist fertig).", "This send cannot be resumed (it is running or done).").into(),
        Note::NotWaiting => inst.lang.t("Dieser Versand wartet nicht (läuft er gerade? Dann Stopp benutzen).", "This send is not waiting (is it running? Then use Stop).").into(),
    }
}

/// Synchronous pre-check of a send (the route answers 4xx from it): flag on, no campaign running or waiting, list not
/// empty, digest current. Returns the fresh check.
pub fn precheck(db: &Db, inst: &MailInstance, d: &Draft, digest: &str) -> Result<Value> {
    crate::send::require_send_enabled(inst)?;
    db.read(|c| {
        let busy: Option<(i64, String)> = c.query_row("SELECT id, state FROM mail_nl_campaign WHERE state IN ('running', 'waiting') ORDER BY id DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        if let Some((id, state)) = busy {
            return Err(conflict(note(inst, if state == "running" { Note::Running } else { Note::Waiting { id } })));
        }
        if store::run_status(c, KIND)?["running"] == json!(true) {
            return Err(conflict(note(inst, Note::Running)));
        }
        let ck = check(c, inst, d)?;
        if ck["recipients"].as_i64().unwrap_or(0) == 0 {
            return Err(conflict(inst.lang.t("keine Empfänger", "no recipients")));
        }
        if digest.trim().is_empty() || ck["digest"].as_str() != Some(digest.trim()) {
            return Err(conflict("confirmation is stale: text, sender or recipient list changed - check again before sending"));
        }
        Ok(ck)
    })
}

/// A campaign pass ready to run: the row is `running` and this process holds the run lock.
pub struct Prepared {
    pub cid: i64,
    pub draft: Draft,
    pub reff: String,
    pub run_id: String,
    pub first: bool,
}

fn take_lock(db: &Db, inst: &MailInstance) -> Result<String> {
    let run_id = format!("newsletter-{}-{}", std::process::id(), now());
    if !db.write(|c| store::run_acquire(c, KIND, &run_id))? {
        return Err(conflict(note(inst, Note::Running)));
    }
    db.write(|c| store::setting_set(c, STOP_KEY, "0"))?;
    Ok(run_id)
}

/// The synchronous half of a send: pre-check, run lock, the campaign row (`running`, with the items as sent).
/// Returns the pass to run and the check.
pub fn start_campaign(db: &Db, inst: &MailInstance, d: &Draft, digest: &str, actor: &str) -> Result<(Prepared, Value)> {
    let ck = precheck(db, inst, d, digest)?;
    let run_id = take_lock(db, inst)?;
    let made = db.read(|c| clean_draft_parts(c, inst, d)).and_then(|(ident, subject, body)| {
        let key = ck["content_key"].as_str().unwrap_or_default().to_string();
        let cid = db.write(|c| {
            c.execute(
                "INSERT INTO mail_nl_campaign (created_at, created_by, identity, content_key, subject, body, digest, recipients, state, featured) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'running', ?9)",
                params![now(), actor, ident.key, key, subject, body, ck["digest"].as_str().unwrap_or(""), ck["recipients"].as_i64().unwrap_or(0), snapshot_json(&d.featured)],
            )?;
            Ok(c.last_insert_rowid())
        })?;
        Ok(Prepared { cid, draft: Draft { identity: Some(ident.key.clone()), ..d.clone() }, reff: format!("nl-{key}"), run_id: run_id.clone(), first: true })
    });
    if made.is_err() {
        db.write(|c| store::run_finish(c, KIND, &run_id, &json!({"error": "not started"})))?;
    }
    Ok((made?, ck))
}

/// The synchronous half of a resume. The campaign continues with the content it was sent with — the stored ledger
/// ref, subject, body and items — never today's data. A row from before migration 004 has no item snapshot: it
/// continues when it had no items or when the working copy's pick reproduces its content key.
pub fn prepare_resume(db: &Db, inst: &MailInstance, data: &Path, id: i64) -> Result<Prepared> {
    crate::send::require_send_enabled(inst)?;
    type Row = (String, String, String, String, String, String);
    let (state, identity, key, subject, body, snap): Row = db
        .read(|c| Ok(c.query_row("SELECT state, identity, content_key, subject, body, featured FROM mail_nl_campaign WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))).optional()?))?
        .ok_or_else(|| anyhow!("campaign {id} not found"))?;
    if !matches!(state.as_str(), "waiting" | "stopped" | "error") {
        return Err(conflict(note(inst, Note::NotResumable)));
    }
    let other: Option<i64> = db.read(|c| Ok(c.query_row("SELECT id FROM mail_nl_campaign WHERE id <> ?1 AND state IN ('running', 'waiting') LIMIT 1", [id], |r| r.get(0)).optional()?))?;
    if let Some(o) = other {
        return Err(conflict(note(inst, Note::Waiting { id: o })));
    }
    let key_of = |f: &[Feature]| content_key(&identity, &subject, &body, f);
    let mut feats = features_from_snapshot(data, &snap)?;
    if key_of(&feats) != key {
        if snap.trim() != "[]" {
            return Err(conflict(note(inst, Note::Legacy)));
        }
        let pick = db.read(drafts::working)?.map(|w| w.featured).unwrap_or_default();
        let mut cand = db.read(|c| load_features(c, inst, data, &pick))?;
        if key_of(&cand) != key {
            return Err(conflict(note(inst, Note::Legacy)));
        }
        verify_links(&mut cand);
        db.write(|c| Ok(c.execute("UPDATE mail_nl_campaign SET featured = ?2 WHERE id = ?1", params![id, snapshot_json(&cand)])?))?;
        feats = cand;
    }
    let run_id = take_lock(db, inst)?;
    let n = db.write(|c| Ok(c.execute("UPDATE mail_nl_campaign SET state = 'running', resume_at = NULL, note = NULL, finished_at = NULL WHERE id = ?1 AND state IN ('waiting', 'stopped', 'error')", [id])?))?;
    if n == 0 {
        db.write(|c| store::run_finish(c, KIND, &run_id, &json!({"error": "not resumable"})))?;
        return Err(conflict(note(inst, Note::NotResumable)));
    }
    Ok(Prepared { cid: id, draft: Draft { subject, text: body, identity: Some(identity), featured: feats }, reff: format!("nl-{key}"), run_id, first: false })
}

/// The detached half: one pass, then the run lock is released. A pass that fails leaves the campaign `error` with the
/// reason, never `running`.
pub fn run_prepared(db: &Db, inst: &MailInstance, transport: &dyn Transport, p: Prepared, pace: Duration) -> Result<Value> {
    let res = pass(db, inst, transport, &p, pace);
    if let Err(e) = &res {
        let msg: String = e.to_string().chars().take(300).collect();
        let _ = db.write(|c| Ok(c.execute("UPDATE mail_nl_campaign SET state = 'error', note = ?2, finished_at = ?3 WHERE id = ?1 AND state = 'running'", params![p.cid, msg, now()])?));
    }
    let stored = match &res {
        Ok(v) => v.clone(),
        Err(e) => json!({"error": e.to_string()}),
    };
    db.write(|c| store::run_finish(c, KIND, &p.run_id, &stored))?;
    res
}

/// Send one newsletter to the current list (start + one pass). Tests and callers that wait.
pub fn run_campaign(db: &Db, inst: &MailInstance, transport: &dyn Transport, d: &Draft, digest: &str, actor: &str, pace: Duration) -> Result<Value> {
    let (p, _) = start_campaign(db, inst, d, digest, actor)?;
    run_prepared(db, inst, transport, p, pace)
}

/// Continue campaign `id` (prepare + one pass): the ticker and tests.
pub fn resume_campaign(db: &Db, inst: &MailInstance, data: &Path, transport: &dyn Transport, id: i64, pace: Duration) -> Result<Value> {
    let p = prepare_resume(db, inst, data, id)?;
    run_prepared(db, inst, transport, p, pace)
}

/// One pass over the current list (re-read: an address that opted out meanwhile is skipped): mails every address
/// without a ledger row under the campaign's ref, until the list is through (`done`), Stop (`stopped`), a daily
/// limit (own cap or Resend's 429 → `waiting` until [`next_reset`]), Resend's rate limit (`waiting` 60 s), its
/// monthly limit (`stopped`) or an unknown outcome (`error`; the claim stays pending, never retried). Counters are
/// saved after every mail; `sent`/`failed`/`unknown` add up over passes; `skipped` = had it before the first pass.
fn pass(db: &Db, inst: &MailInstance, transport: &dyn Transport, p: &Prepared, pace: Duration) -> Result<Value> {
    let d = &p.draft;
    let (ident, rendered) = db.read(|c| render_for(c, inst, d))?;
    let list = db.read(|c| recipients(c, inst))?.list;
    let had = db.read(|c| ledger_keys(c, &p.reff))?;
    let todo: Vec<&(String, String)> = list.iter().filter(|(to, _)| !had.contains(&format!("nl:{to}"))).collect();
    let total = list.len() as i64;
    let mut done = total - todo.len() as i64;
    let (mut sent, mut failed, mut unknown, mut skipped): (i64, i64, i64, i64) =
        db.read(|c| Ok(c.query_row("SELECT sent, failed, unknown, skipped FROM mail_nl_campaign WHERE id = ?", [p.cid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?))?;
    if p.first {
        skipped = done;
    }
    let save = |done: i64, sent: i64, failed: i64, unknown: i64| {
        db.write(|c| Ok(c.execute("UPDATE mail_nl_campaign SET recipients = ?2, done = ?3, sent = ?4, failed = ?5, unknown = ?6, skipped = ?7 WHERE id = ?1", params![p.cid, total, done, sent, failed, unknown, skipped])?))
    };
    save(done, sent, failed, unknown)?;
    let (mut state, mut msg, mut resume_at): (&str, Option<String>, Option<String>) = ("done", None, None);
    let mut first_send = true;
    for (to, name) in todo.iter().map(|x| (x.0.as_str(), x.1.as_str())) {
        if db.read(|c| store::setting_get(c, STOP_KEY))?.as_deref() == Some("1") {
            state = "stopped";
            msg = Some(note(inst, Note::Stop { i: done + 1, n: total }));
            break;
        }
        if let Some(limit) = inst.newsletter_daily_limit
            && db.read(sent_today)? >= limit as i64
        {
            let at = next_reset(Utc::now());
            state = "waiting";
            msg = Some(note(inst, Note::Cap { limit, at: &at }));
            resume_at = Some(at);
            break;
        }
        let Some(claim) = db.write(|c| store::ledger_claim(c, &format!("nl:{to}"), (!name.is_empty()).then_some(name), KIND, &p.reff, &ident.key, to, &rendered.subject))? else {
            done += 1; // claimed meanwhile: it is not ours to send
            save(done, sent, failed, unknown)?;
            continue;
        };
        if !first_send && !pace.is_zero() {
            std::thread::sleep(pace);
        }
        first_send = false;
        let res = transport.send(&out_mail(inst, &ident, d, to, &rendered));
        let limit = match &res {
            Err(SendError::Failed(e) | SendError::Unknown(e)) => provider_limit(e),
            Ok(_) => None,
        };
        if let Some(l) = limit {
            // Resend documents a 429 as "not sent, not queued": release the claim so a later pass mails this address
            db.write(|c| Ok(c.execute("DELETE FROM mail_send WHERE id = ? AND status = 'pending'", [claim])?))?;
            let today = db.read(sent_today)?;
            match l {
                Limit::Daily => {
                    let at = next_reset(Utc::now());
                    msg = Some(note(inst, Note::Daily { n: today, at: &at }));
                    resume_at = Some(at);
                    state = "waiting";
                }
                Limit::Rate => {
                    msg = Some(note(inst, Note::Rate));
                    resume_at = Some(local_ts(Utc::now() + chrono::Duration::seconds(60)));
                    state = "waiting";
                }
                Limit::Monthly => {
                    msg = Some(note(inst, Note::Monthly { n: sent }));
                    state = "stopped";
                }
            }
            break;
        }
        let mut halt = false;
        match res {
            Ok(rid) => {
                db.write(|c| store::ledger_sent(c, claim, &rid))?;
                sent += 1;
            }
            Err(SendError::Failed(e)) => {
                db.write(|c| store::ledger_failed(c, claim, &e))?;
                failed += 1;
            }
            Err(SendError::Unknown(e)) => {
                db.write(|c| store::ledger_note(c, claim, &format!("outcome unknown: {e}")))?;
                unknown += 1;
                state = "error";
                msg = Some(note(inst, Note::Unknown { to, e: &e }));
                halt = true;
            }
        }
        done += 1;
        save(done, sent, failed, unknown)?;
        if halt {
            break;
        }
    }
    let fin = matches!(state, "done" | "stopped" | "error");
    db.write(|c| {
        Ok(c.execute(
            "UPDATE mail_nl_campaign SET recipients = ?2, done = ?3, sent = ?4, failed = ?5, unknown = ?6, skipped = ?7, state = ?8, note = ?9, resume_at = ?10, finished_at = CASE WHEN ?11 THEN ?12 ELSE NULL END WHERE id = ?1",
            params![p.cid, total, done, sent, failed, unknown, skipped, state, msg, resume_at, fin, now()],
        )?)
    })?;
    Ok(json!({"campaign": p.cid, "state": state, "recipients": total, "done": done, "sent": sent, "failed": failed, "skipped": skipped, "unknown": unknown, "note": msg, "resume_at": resume_at}))
}

/// At server start: a campaign still `running` lost its process (restart, deploy) — it waits to continue at once.
pub fn recover_orphans(db: &Db, inst: &MailInstance) -> Result<usize> {
    let msg = note(inst, Note::Orphan);
    db.write(|c| {
        let n = c.execute("UPDATE mail_nl_campaign SET state = 'waiting', resume_at = ?1, note = ?2 WHERE state = 'running'", params![now(), msg])?;
        c.execute("UPDATE mail_run SET running = 0 WHERE kind = ?1", [KIND])?;
        Ok(n)
    })
}

/// The oldest waiting campaign whose time has come.
pub fn resume_due(c: &Connection) -> Result<Option<i64>> {
    Ok(c.query_row("SELECT id FROM mail_nl_campaign WHERE state = 'waiting' AND resume_at <= ?1 ORDER BY id LIMIT 1", [now()], |r| r.get(0)).optional()?)
}

/// Abbrechen of a waiting campaign: it stops (Fortsetzen can still pick it up later).
pub fn cancel(db: &Db, inst: &MailInstance, id: i64, actor: &str) -> Result<Value> {
    let msg = note(inst, Note::Cancel { user: actor });
    let n = db.write(|c| Ok(c.execute("UPDATE mail_nl_campaign SET state = 'stopped', resume_at = NULL, finished_at = ?3, note = ?2 WHERE id = ?1 AND state = 'waiting'", params![id, msg, now()])?))?;
    if n == 0 {
        return Err(conflict(note(inst, Note::NotWaiting)));
    }
    Ok(json!({"ok": true, "campaign": id}))
}

/// The send state for the page and the gears: the latest campaign (counts against the list of now unless it runs
/// or is done), whether it runs, today's count against the cap.
pub fn status(c: &Connection, inst: &MailInstance) -> Result<Value> {
    let run = store::run_status(c, KIND)?;
    let row: Option<(Value, String)> = c
        .query_row(
            "SELECT id, state, subject, recipients, done, sent, failed, skipped, unknown, note, resume_at, created_at, finished_at, content_key FROM mail_nl_campaign ORDER BY id DESC LIMIT 1",
            [],
            |r| {
                Ok((
                    json!({"id": r.get::<_, i64>(0)?, "state": r.get::<_, String>(1)?, "subject": r.get::<_, String>(2)?, "recipients": r.get::<_, i64>(3)?, "done": r.get::<_, i64>(4)?,
                           "sent": r.get::<_, i64>(5)?, "failed": r.get::<_, i64>(6)?, "skipped": r.get::<_, i64>(7)?, "unknown": r.get::<_, i64>(8)?, "note": r.get::<_, Option<String>>(9)?,
                           "resume_at": r.get::<_, Option<String>>(10)?, "created_at": r.get::<_, String>(11)?, "finished_at": r.get::<_, Option<String>>(12)?}),
                    r.get::<_, String>(13)?,
                ))
            },
        )
        .optional()?;
    let campaign = match row {
        None => Value::Null,
        Some((mut v, key)) => {
            let state = v["state"].as_str().unwrap_or("").to_string();
            match state.as_str() {
                "running" => v["remaining"] = json!(v["recipients"].as_i64().unwrap_or(0) - v["done"].as_i64().unwrap_or(0)),
                "done" => v["remaining"] = json!(0),
                _ => {
                    let list = recipients(c, inst)?.list;
                    let had = ledger_keys(c, &format!("nl-{key}"))?;
                    let remaining = list.iter().filter(|(e, _)| !had.contains(&format!("nl:{e}"))).count() as i64;
                    v["recipients"] = json!(list.len());
                    v["done"] = json!(list.len() as i64 - remaining);
                    v["remaining"] = json!(remaining);
                }
            }
            v
        }
    };
    let running = campaign["state"] == "running";
    Ok(json!({"running": running, "since": if running { run["started_at"].clone() } else { Value::Null }, "campaign": campaign,
              "daily": {"limit": inst.newsletter_daily_limit, "sent_today": sent_today(c)?, "next_reset": next_reset(Utc::now())}}))
}

/// HEAD-check each item's link: a page answering 404/410 loses its link; any other answer keeps it. One note per item
/// with a link that is not 2xx: `{id, code, url, status|error, dropped|unchecked}`. ≤ MAX_FEATURED threads at once.
pub fn verify_links_with(feats: &mut [Feature], probe: impl Fn(&str) -> Result<u16, String> + Sync) -> Vec<Value> {
    let urls: Vec<Option<String>> = feats.iter().map(|f| f.url.clone()).collect();
    let codes: Vec<Option<Result<u16, String>>> = std::thread::scope(|s| {
        let hs: Vec<_> = urls.iter().map(|u| u.as_ref().map(|u| s.spawn(|| probe(u)))).collect();
        hs.into_iter().map(|h| h.map(|h| h.join().unwrap_or_else(|_| Err("probe panicked".into())))).collect()
    });
    let mut notes = vec![];
    for (f, code) in feats.iter_mut().zip(codes) {
        let (Some(url), Some(code)) = (f.url.clone(), code) else { continue };
        match code {
            Ok(c) if (200..300).contains(&c) => {}
            Ok(c @ (404 | 410)) => {
                f.url = None;
                notes.push(json!({"id": f.item.id, "code": f.item.code, "url": url, "status": c, "dropped": true}));
            }
            Ok(c) => notes.push(json!({"id": f.item.id, "code": f.item.code, "url": url, "status": c, "unchecked": true})),
            Err(e) => notes.push(json!({"id": f.item.id, "code": f.item.code, "url": url, "error": e, "unchecked": true})),
        }
    }
    notes
}

/// [`verify_links_with`] over HTTP: HEAD (redirects followed, 6 s), each answer cached 10 min. Never call it inside
/// a DB transaction.
pub fn verify_links(feats: &mut [Feature]) -> Vec<Value> {
    static CACHE: std::sync::Mutex<BTreeMap<String, (Instant, u16)>> = std::sync::Mutex::new(BTreeMap::new());
    verify_links_with(feats, |url| {
        if let Some((at, code)) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).get(url).copied()
            && at.elapsed() < Duration::from_secs(600)
        {
            return Ok(code);
        }
        let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(6))).http_status_as_error(false).build().into();
        let code = agent.head(url).header("User-Agent", "tower-mod-mail/0.1 (+https://zeitwerk-home.de)").call().map(|r| r.status().as_u16()).map_err(|e| e.to_string())?;
        CACHE.lock().unwrap_or_else(|e| e.into_inner()).insert(url.to_string(), (Instant::now(), code));
        Ok(code)
    })
}

/// Ask the running newsletter run to stop before its next mail.
pub fn request_stop(db: &Db) -> Result<()> {
    db.write(|c| store::setting_set(c, STOP_KEY, "1"))
}

// ── the writer ──────────────────────────────────────────────────────────────────────────────────

pub fn status_path(data: &Path) -> PathBuf {
    data.join("mail").join("newsletter-writer.json")
}

fn write_status(data: &Path, v: &Value) -> Result<()> {
    let p = status_path(data);
    std::fs::create_dir_all(p.parent().unwrap())?;
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(v)?)?;
    std::fs::rename(tmp, p)?;
    Ok(())
}

/// The writer's status file (`{state: idle|running|done|error|stopped, agent, …}`); a `running` older than the cap
/// reads as error.
pub fn writer_status(data: &Path) -> Value {
    let v: Value = std::fs::read(status_path(data)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| json!({"state": "idle"}));
    // a run this process does not hold outlived its process: the server restarted mid-run (the service's cgroup went)
    if v["state"] == "running" && !writers().contains_key(&status_path(data)) {
        let mut x = v.clone();
        x["state"] = json!("error");
        x["error"] = json!("the writer ended with a server restart");
        return x;
    }
    v
}

fn epoch_s() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// One writer lane: the three headless agents the Tower runs, keyed like zwerk's Enrich lane. `model` = the Claude
/// model id (`claude -p`); `None` = Hermes, the local Qwen behind tw-gate.
pub struct Agent {
    pub key: &'static str,
    pub model: Option<&'static str>,
}
pub const AGENTS: &[Agent] = &[Agent { key: "sonnet", model: Some("claude-sonnet-5-5") }, Agent { key: "opus", model: Some("claude-opus-5-5") }, Agent { key: "qwen", model: None }];
pub const DEFAULT_AGENT: &str = "sonnet";

/// The agent for `key` (empty = [`DEFAULT_AGENT`]); an unknown key is an error.
pub fn agent(key: &str) -> Result<&'static Agent> {
    let k = if key.trim().is_empty() { DEFAULT_AGENT } else { key.trim() };
    AGENTS.iter().find(|a| a.key == k).ok_or_else(|| anyhow!("unknown writer agent {k:?} (known: {})", AGENTS.iter().map(|a| a.key).collect::<Vec<_>>().join(", ")))
}

/// A tool binary: `<env>` if set, else `~/.local/bin/<name>` (Arch install), else PATH.
fn local_bin(env: &str, name: &str) -> String {
    if let Some(b) = std::env::var_os(env).filter(|b| !b.is_empty()) {
        return b.to_string_lossy().into();
    }
    match std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/bin").join(name)) {
        Some(p) if p.is_file() => p.display().to_string(),
        _ => name.into(),
    }
}

/// The `claude` binary for a skill writer: `CLAUDE_BIN`, else `~/.local/bin/claude`, else PATH.
pub fn claude_bin() -> String {
    local_bin("CLAUDE_BIN", "claude")
}

/// The `hermes` binary for the Qwen lane: `HERMES_BIN`, else `~/.local/bin/hermes`, else PATH.
pub fn hermes_bin() -> String {
    local_bin("HERMES_BIN", "hermes")
}

/// Env names a Hermes child must not inherit (they would bind it to the server's own Hermes session).
const HERMES_ENV: &[&str] = &["HERMES_DELEGATED_CHILD_CONTEXT", "HERMES_PROFILE", "HERMES_HOME"];

/// The prompt for a skill writer (verbatim intent of `nl_generate.build_prompt`).
pub fn skill_prompt(skill: &Path, brief: &str) -> String {
    format!(
        "Run the /generate-newsletter skill defined in this file:\n{}\n\nRead that file and follow it exactly, including the brand context it tells you to load.\n\nReturn ONLY the finished newsletter as plain text: first three to five lines `Betreff: <subject candidate>` (`Subject:` for an English newsletter), the best one first, each from a different angle; then one blank line, then the newsletter text. No preamble, no commentary, no markdown fences, no headings, no explanation of what you did.\n\nBRIEF:\n{}\n",
        skill.display(),
        brief.trim()
    )
}

/// The brief as the writer gets it: the operator's words, then the featured items as facts it may use, with the
/// rule for the grid's place (the `{products}` line).
pub fn writer_brief(inst: &MailInstance, brief: &str, items: &[crate::FeaturedItem]) -> String {
    if items.is_empty() {
        return brief.trim().to_string();
    }
    let head = inst.lang.t(
        "PRODUKTE IM NEWSLETTER\nDiese Produkte erscheinen im Newsletter als Raster mit Bild, Name und Eckdaten. Setze die Zeile {products} allein an die Stelle im Text, an der das Raster stehen soll; ohne diese Zeile steht es unter dem Text. Nenne über diese Produkte nur Fakten, die hier stehen.",
        "PRODUCTS IN THE NEWSLETTER\nThese products appear in the newsletter as a grid with picture, name and key facts. Put the line {products} on its own where the grid belongs; without that line it follows the text. State only facts about them that are listed here.",
    );
    let list: Vec<String> = items.iter().map(|i| format!("- {}", std::iter::once(i.title.as_str()).chain(std::iter::once(i.code.as_str())).chain(i.lines.iter().map(String::as_str)).chain(i.price.as_deref()).filter(|s| !s.trim().is_empty()).collect::<Vec<_>>().join(" · "))).collect();
    format!("{}\n\n{head}\n{}", brief.trim(), list.join("\n"))
}

/// One writer process: the command, its stdin, and (Hermes) the file the agent writes the draft into.
pub struct WriterRun {
    pub cmd: Command,
    pub input: String,
    pub out_file: Option<PathBuf>,
}

/// The writer process for a spec and an agent. A `.md` spec is a Claude Code skill, run where the skill's `.claude`
/// tree lives: a Claude agent is `claude -p --dangerously-skip-permissions --model <id>` with the prompt on stdin;
/// the Qwen agent is a one-shot Hermes chat with the prompt in `<dir>/prompt.txt` that writes the draft to
/// `<dir>/draft.txt` (stdout is the fallback). Anything else is `<program> [args…]` with the brief on stdin and the
/// agent key in `MAIL_WRITER_AGENT`. Every child loses the API keys and runs in its own process group (Stop and the
/// time cap end its children too).
pub fn writer_command(spec: &str, brief: &str, agent: &Agent, dir: &Path) -> Result<WriterRun> {
    let spec = spec.trim();
    let mut run = if spec.ends_with(".md") {
        let skill = PathBuf::from(spec);
        anyhow::ensure!(skill.is_file(), "newsletter skill not found: {spec}");
        let prompt = skill_prompt(&skill, brief);
        let mut run = match agent.model {
            Some(model) => {
                let mut c = Command::new(claude_bin());
                c.args(["-p", "--dangerously-skip-permissions", "--model", model]);
                WriterRun { cmd: c, input: prompt, out_file: None }
            }
            None => {
                std::fs::create_dir_all(dir)?;
                let (q, out) = (dir.join("prompt.txt"), dir.join("draft.txt"));
                let _ = std::fs::remove_file(&out);
                std::fs::write(&q, format!("{prompt}\nWrite the finished newsletter text, exactly as you would return it, into the file {} (UTF-8, overwrite it), then reply DONE.\n", out.display()))?;
                let mut c = Command::new(hermes_bin());
                c.args(["-p", "default", "chat", "--query-file"]).arg(&q).args(["--oneshot", "-Q", "-t", "file,terminal", "--yolo", "--max-turns", "60"]);
                for k in HERMES_ENV {
                    c.env_remove(k);
                }
                WriterRun { cmd: c, input: String::new(), out_file: Some(out) }
            }
        };
        if let Some(root) = skill.ancestors().find(|a| a.join(".claude").is_dir()) {
            run.cmd.current_dir(root);
        }
        run
    } else {
        let mut parts = spec.split_whitespace();
        let prog = parts.next().ok_or_else(|| anyhow!("writer command is empty"))?;
        let mut c = Command::new(prog);
        c.args(parts).env("MAIL_WRITER_AGENT", agent.key);
        WriterRun { cmd: c, input: brief.to_string(), out_file: None }
    };
    for k in STRIPPED_ENV {
        run.cmd.env_remove(k);
    }
    run.cmd.env("PYTHONIOENCODING", "utf-8");
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut run.cmd, 0);
    Ok(run)
}

/// Strip a wrapping markdown fence (as `nl_generate.clean`).
pub fn clean_draft(t: &str) -> String {
    let t = t.trim();
    if !t.starts_with("```") {
        return t.to_string();
    }
    let mut lines: Vec<&str> = t.lines().collect();
    if lines.first().is_some_and(|l| l.starts_with("```")) {
        lines.remove(0);
    }
    if lines.last().is_some_and(|l| l.trim().starts_with("```")) {
        lines.pop();
    }
    lines.join("\n").trim().to_string()
}

/// The writer's leading `Betreff:` / `Subject:` lines — 3 to 5 candidates, best first (numbered or bulleted lines too,
/// wrapping quotes stripped, repeats dropped, at most [`drafts::MAX_SUBJECTS`]) — and the text after them. Blank lines
/// between them are fine; the first other line starts the text, so a `Betreff:` line inside the text is never taken.
pub fn split_subjects(draft: &str) -> (Vec<String>, String) {
    let re = regex::Regex::new(r"(?i)^\s*(?:[-*•]\s*|\d+[.)]\s*)?(?:betreff|subject)\s*\d*\s*:\s*(.*)$").unwrap();
    let lines: Vec<&str> = draft.lines().collect();
    let mut subjects: Vec<String> = vec![];
    let mut i = 0;
    while i < lines.len() {
        if !lines[i].trim().is_empty() {
            let Some(m) = re.captures(lines[i]) else { break };
            let s = m[1].trim().trim_matches(|c: char| matches!(c, '"' | '„' | '“' | '”' | '\'' | '‚' | '‘' | '’' | '«' | '»')).trim().to_string();
            if !s.is_empty() && s.chars().count() <= crate::render::MAX_SUBJECT && !subjects.contains(&s) && subjects.len() < drafts::MAX_SUBJECTS {
                subjects.push(s);
            }
        }
        i += 1;
    }
    (subjects, lines[i..].join("\n").trim().to_string())
}

/// The writers this process runs, by status file; `true` = Stop was asked. Keyed by data dir, so runs of two hosts
/// (or two tests) never stop or vouch for each other.
static WRITERS: std::sync::Mutex<std::collections::BTreeMap<PathBuf, bool>> = std::sync::Mutex::new(std::collections::BTreeMap::new());

fn writers() -> std::sync::MutexGuard<'static, std::collections::BTreeMap<PathBuf, bool>> {
    WRITERS.lock().unwrap_or_else(|e| e.into_inner())
}

/// A run's entry in [`WRITERS`], removed when the run returns — after its last status write.
struct LiveWriter(PathBuf);

impl Drop for LiveWriter {
    fn drop(&mut self) {
        writers().remove(&self.0);
    }
}

/// Stop the running writer (the running one ends its process group at its next poll). `false` = none is running.
pub fn request_writer_stop(data: &Path) -> bool {
    writers().get_mut(&status_path(data)).map(|stop| *stop = true).is_some()
}

/// End a writer and every process it started (its own group), then reap it.
fn end_writer(child: &mut std::process::Child) {
    #[cfg(unix)]
    let _ = Command::new("kill").args(["-TERM", "--", &format!("-{}", child.id())]).stdout(Stdio::null()).stderr(Stdio::null()).status();
    let _ = child.kill();
    let _ = child.wait();
}

/// Why a writer gave no draft: its last stderr line, else its last stdout line (`claude -p` prints a failed login
/// there), else the exit code.
fn writer_error(code: Option<i32>, err: &str, out: &str) -> String {
    let last = |s: &str| s.lines().rev().map(str::trim).find(|l| !l.is_empty()).map(str::to_string);
    last(err).or_else(|| last(out)).unwrap_or_else(|| format!("writer exited {} with no output", code.unwrap_or(-1)))
}

/// Run the writer to completion (blocking): status `running` (with the agent and the process id) BEFORE the draft
/// can arrive, then `done` (with the draft), `error` or `stopped` — each with the run's start, so a page tells this
/// run's end from an earlier one. Ended at `timeout` or on Stop.
pub fn run_writer(db: &Db, inst: &MailInstance, data: &Path, brief: &str, items: &[crate::FeaturedItem], agent_key: &str, timeout: Duration) -> Result<Value> {
    let brief = clean_text(brief, MAX_BRIEF, "brief")?;
    let Some(spec) = inst.newsletter.writer.clone() else {
        bail!("{}", inst.lang.t("kein Newsletter-Schreiber für diese Instanz konfiguriert", "no newsletter writer is configured for this instance"));
    };
    let agent = agent(agent_key)?;
    let key = status_path(data);
    let _live = {
        let mut w = writers();
        if w.contains_key(&key) {
            bail!("{}", inst.lang.t("der Schreiber läuft bereits", "the writer is already running"));
        }
        w.insert(key.clone(), false);
        LiveWriter(key.clone())
    };
    let mut st = json!({"state": "running", "agent": agent.key, "started_at": now(), "started_epoch": epoch_s(), "brief_chars": brief.chars().count(), "featured": items.len()});
    write_status(data, &st)?;
    let (started_at, started_epoch) = (st["started_at"].clone(), st["started_epoch"].clone());
    let end = |mut v: Value| -> Result<Value> {
        v["agent"] = json!(agent.key);
        v["started_at"] = started_at.clone();
        v["started_epoch"] = started_epoch.clone();
        v["finished_at"] = json!(now());
        write_status(data, &v)?;
        Ok(v)
    };
    let WriterRun { mut cmd, input, out_file } = match writer_command(&spec, &writer_brief(inst, &brief, items), agent, &data.join("mail").join("writer")) {
        Ok(r) => r,
        Err(e) => return end(json!({"state": "error", "error": e.to_string()})),
    };
    let mut child = match cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
        Ok(c) => c,
        Err(e) => return end(json!({"state": "error", "error": format!("could not start the writer: {e}")})),
    };
    st["pid"] = json!(child.id());
    write_status(data, &st)?;
    if let Some(mut si) = child.stdin.take() {
        let _ = si.write_all(input.as_bytes());
    }
    let mut so = child.stdout.take().unwrap();
    let mut se = child.stderr.take().unwrap();
    let out_t = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = so.read_to_string(&mut s);
        s
    });
    let err_t = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = se.read_to_string(&mut s);
        s
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait()? {
            Some(s) => break Ok(s),
            None if writers().get(&key).copied().unwrap_or(false) => {
                end_writer(&mut child);
                break Err("stopped");
            }
            None if start.elapsed() > timeout => {
                end_writer(&mut child);
                break Err("timeout");
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    let out = out_t.join().unwrap_or_default();
    let err = err_t.join().unwrap_or_default();
    let status = match status {
        Ok(s) => s,
        Err("stopped") => return end(json!({"state": "stopped", "seconds": start.elapsed().as_secs()})),
        Err(_) => return end(json!({"state": "error", "error": format!("writer timed out after {}s", timeout.as_secs())})),
    };
    let from_file = out_file.and_then(|p| std::fs::read_to_string(p).ok()).map(|t| clean_draft(&t)).filter(|t| !t.is_empty());
    let text = from_file.unwrap_or_else(|| clean_draft(&out));
    if !status.success() || text.is_empty() {
        return end(json!({"state": "error", "error": writer_error(status.code(), &err, &out)}));
    }
    let (subjects, text) = split_subjects(&text);
    if text.is_empty() {
        return end(json!({"state": "error", "error": inst.lang.t("der Schreiber lieferte nur einen Betreff, keinen Text", "the writer returned a subject but no text")}));
    }
    let ids: Vec<i64> = items.iter().map(|i| i.id).collect();
    let mut v = json!({"state": "done", "subject": subjects.first(), "subjects": subjects, "text": text, "chars": text.chars().count(), "seconds": start.elapsed().as_secs()});
    // stored with no page open: a writer result is never lost
    match db.write(|c| drafts::insert_writer(c, agent.key, &brief, &subjects, &text, &ids)) {
        Ok(id) => v["draft_id"] = json!(id),
        Err(e) => v["draft_error"] = json!(e.to_string()),
    }
    end(v)
}

/// Every `cid:` picture of `html` as a data URI (the preview frame cannot reach inline parts).
fn inline_cids(mut html: String, parts: &[crate::OutAttachment]) -> String {
    use base64::Engine;
    for p in parts {
        let Some(cid) = &p.content_id else { continue };
        let mime = if cid.to_lowercase().ends_with(".png") { "image/png" } else { "image/jpeg" };
        html = html.replace(&format!("cid:{cid}"), &format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(&p.content)));
    }
    html
}

/// The e-mail preview: the real mail (frame with logo, featured grid, footer, opt-out line), its inline pictures as
/// data URIs. Without a subject yet it stands in as „(ohne Betreff)“, so the frame shows while the copy is written.
pub fn preview(c: &Connection, inst: &MailInstance, d: &Draft) -> Result<Value> {
    let d = if d.subject.trim().is_empty() { Draft { subject: inst.lang.t("(ohne Betreff)", "(no subject)").into(), ..d.clone() } } else { d.clone() };
    let (ident, r) = render_for(c, inst, &d)?;
    let html = inline_cids(r.html, &inline_parts(inst, &ident, &d));
    Ok(json!({"ok": true, "html": html, "subject": r.subject, "from": ident.from, "chars": d.text.chars().count(), "lang": inst.lang}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;
    use std::sync::Arc;

    #[test]
    fn csv_reader_and_counts_from_an_export_folder() {
        let t = testutil::db();
        let dir = t.dir().join("nl");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("subscribed_email_audience_export_a1.csv"), "\u{feff}\"Email Addresse*\",Vorname*,Nachname*,TAGS\r\nfenke@gmx.de,,,\r\nanna@x.de,Anna,\"Müller, geb. \"\"X\"\"\",\"a\nb\"\r\n").unwrap();
        std::fs::write(dir.join("cleaned_email_audience_export_a1.csv"), "\"Email Addresse*\"\r\nx@y.de\r\n").unwrap();
        let s = subscribers(Some(&dir));
        assert_eq!((s["subscribed"].as_i64(), s["counts"]["cleaned"].as_i64(), s["total"].as_i64()), (Some(2), Some(1), Some(3)));
        assert_eq!(s["missing"], json!(["unsubscribed", "nonsubscribed"]));
        assert_eq!(s["samples"][1], json!({"name": "Anna Müller, geb. \"X\"", "email": "anna@x.de"}));
        assert_eq!(s["samples"][0]["name"], "");
        let none = subscribers(None);
        assert_eq!((none["configured"].as_bool(), none["subscribed"].as_i64()), (Some(false), Some(0)));
    }


    fn list_dir(t: &testutil::TempDb) -> PathBuf {
        let dir = t.dir().join("nl");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("subscribed_email_audience_export_a1.csv"),
            "\"Email Addresse*\",Vorname*,Nachname*\r\nAnna@X.de,Anna,Müller\r\nanna@x.de,,\r\nbob@y.de,,\r\nkaputt,,\r\ngone@z.de,,\r\ncarl@w.de,Carl,\r\n",
        )
        .unwrap();
        std::fs::write(dir.join("unsubscribed_email_audience_export_a1.csv"), "\"Email Addresse*\"\r\nGONE@z.de\r\n").unwrap();
        dir
    }

    fn draft() -> Draft {
        Draft { subject: "Herbst {neu}".into(), text: "Liebe Freunde,\n\nneu im Laden: {nichts}.\n\nHerzliche Grüße aus Berlin\nPhilip Drozd".into(), identity: None, featured: vec![] }
    }

    #[test]
    fn recipient_list_filters_and_dedupes() {
        let t = testutil::db();
        let mut inst = testutil::zeitwerk();
        inst.newsletter.subscriber_source = Some(list_dir(&t));
        t.db.write(|c| unsub_set(c, "Carl@W.de", false, "philip", Some("Antwort Abmelden"))).unwrap();
        let rl = t.db.read(|c| recipients(c, &inst)).unwrap();
        assert_eq!(rl.list.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), vec!["anna@x.de", "bob@y.de"]);
        assert_eq!(rl.excluded, json!({"invalid": 1, "duplicate": 1, "opted_out": 1, "blocked": 1}));
        t.db.write(|c| unsub_set(c, "carl@w.de", true, "philip", None)).unwrap();
        assert_eq!(t.db.read(|c| recipients(c, &inst)).unwrap().list.len(), 3);
        assert!(t.db.write(|c| unsub_set(c, "nope", false, "philip", None)).is_err());
    }

    #[test]
    fn campaign_sends_once_per_address_with_footer_and_digest() {
        let t = testutil::db();
        let mut inst = crate::send::tests::live();
        inst.newsletter.subscriber_source = Some(list_dir(&t));
        let f = crate::transport::FakeTransport::new();
        let d = draft();
        let ck = t.db.read(|c| check(c, &inst, &d)).unwrap();
        assert_eq!((ck["recipients"].as_i64(), ck["to_send"].as_i64()), (Some(3), Some(3)), "{ck}");
        let dg = ck["digest"].as_str().unwrap().to_string();
        // a stale or missing digest is refused before anything is sent
        assert!(run_campaign(&t.db, &inst, &f, &d, "nope", "philip", Duration::ZERO).unwrap_err().to_string().contains("stale"));
        let changed = Draft { text: format!("{} ", d.text) + "x", ..d.clone() };
        assert!(run_campaign(&t.db, &inst, &f, &changed, &dg, "philip", Duration::ZERO).is_err());
        assert_eq!(f.sent_count(), 0);
        let r = run_campaign(&t.db, &inst, &f, &d, &dg, "philip", Duration::ZERO).unwrap();
        assert_eq!((r["sent"].as_i64(), r["state"].as_str()), (Some(3), Some("done")), "{r}");
        let sent = f.sent.lock().unwrap().clone();
        assert_eq!(sent[0].to, "anna@x.de");
        assert_eq!(sent[0].subject, "Herbst {neu}", "copy braces are values, never tokens");
        assert!(sent[0].text.contains("neu im Laden: {nichts}.") && sent[0].text.contains("Abmelden"), "{}", sent[0].text);
        assert!(sent[0].headers.iter().any(|(k, v)| k == "List-Unsubscribe" && v.contains("mailto:philip@zeitwerk-home.de")));
        assert!(sent.iter().all(|m| m.cc.is_empty() && m.bcc.is_empty()), "one recipient per mail, never a shared list");
        // the same newsletter again: the ledger skips everyone
        let ck2 = t.db.read(|c| check(c, &inst, &d)).unwrap();
        assert_eq!(ck2["to_send"].as_i64(), Some(0));
        let r2 = run_campaign(&t.db, &inst, &f, &d, ck2["digest"].as_str().unwrap(), "philip", Duration::ZERO).unwrap();
        assert_eq!((r2["sent"].as_i64(), r2["skipped"].as_i64()), (Some(0), Some(3)));
        assert_eq!(f.sent_count(), 3);
        let h = t.db.read(history).unwrap();
        assert_eq!((h["history_count"].as_i64(), h["sent_total"].as_i64()), (Some(2), Some(3)));
        let so: i64 = t.db.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM mail_send WHERE kind = 'newsletter' AND status = 'sent'", [], |r| r.get(0))?)).unwrap();
        assert_eq!(so, 3, "every newsletter mail is a Sent Out row");
    }

    #[test]
    fn the_frame_wraps_the_copy_with_logo_sender_links_and_the_opt_out_line() {
        let t = testutil::db();
        let mut inst = crate::send::tests::live();
        inst.newsletter.subscriber_source = Some(list_dir(&t));
        let logo = t.dir().join("wordmark@2x.png");
        std::fs::write(&logo, b"\x89PNG wordmark").unwrap();
        inst.newsletter.logo = Some(logo);
        inst.newsletter.accent = Some("#9b2929".into());
        inst.newsletter.footer = vec!["Zeitwerk Home".into(), "Suarezstraße 61 · 14057 Berlin".into()];
        inst.newsletter.links = vec![crate::FooterLink { label: "Impressum".into(), url: "https://shop.example/impressum?a=1&b=2".into() }];
        inst.newsletter.button = Some(crate::FooterLink { label: "Zum Shop".into(), url: "https://shop.example/".into() });
        let d = Draft { text: "Liebe Freunde,\n \n\n\nneu im Laden.\n\nHerzliche Grüße\nPhilip".into(), ..draft() };
        let ck = t.db.read(|c| check(c, &inst, &d)).unwrap();
        let f = crate::transport::FakeTransport::new();
        run_campaign(&t.db, &inst, &f, &d, ck["digest"].as_str().unwrap(), "philip", Duration::ZERO).unwrap();
        let m = f.sent.lock().unwrap()[0].clone();
        let html = m.html.clone().unwrap();
        // header: the frame's own logo (not the identity's), sent inline first
        assert_eq!(m.attachments.iter().map(|a| a.content_id.as_deref()).collect::<Vec<_>>(), vec![Some("wordmark@2x.png")]);
        let (logo_at, copy_at) = (html.find("src=\"cid:wordmark@2x.png\"").expect("logo"), html.find("<p style=\"margin:0 0 16px\">neu im Laden.</p>").unwrap());
        // footer under the copy: sender (first line bold), links, then the opt-out line with its mailto link
        let (sender_at, link_at, unsub_at) = (html.find("<b style=\"color:#222222\">Zeitwerk Home</b><br>Suarezstraße 61").expect("sender"), html.find("href=\"https://shop.example/impressum?a=1&amp;b=2\"").expect("link"), html.find("href=\"mailto:philip@zeitwerk-home.de?subject=Abmelden\"").expect("opt-out link"));
        // the subject heads the copy; the button closes it, in the accent
        let (head_at, button_at) = (html.find(">Herbst {neu}</h1>").expect("headline"), html.find("<a href=\"https://shop.example/\" style=\"display:inline-block;background:#9b2929;color:#ffffff").expect("button"));
        assert!(logo_at < head_at && head_at < copy_at && copy_at < button_at && button_at < sender_at && sender_at < link_at && link_at < unsub_at, "{html}");
        assert!(html.contains("border-bottom:3px solid #9b2929") && html.contains("font-size:11px"), "{html}");
        assert!(m.text.contains("Philip\n\nZum Shop: https://shop.example/\n\n—\n\n"), "{}", m.text);
        // blank lines with spaces still part paragraphs; the first one is the inbox preview line
        assert!(html.contains("<p style=\"margin:0 0 16px\">Liebe Freunde,</p>") && html.contains(">neu im Laden.</div>"), "{html}");
        // the text part carries the same footer
        let tail = m.text.split("\n\n—\n\n").nth(1).expect("footer");
        assert_eq!(tail, "Zeitwerk Home\nSuarezstraße 61 · 14057 Berlin\n\nImpressum: https://shop.example/impressum?a=1&b=2\n\nSie erhalten diesen Newsletter, weil Sie sich bei uns angemeldet oder bei uns gekauft haben. Abmelden: antworten Sie einfach mit „Abmelden“ an philip@zeitwerk-home.de.");
        // no frame config: the copy and the opt-out line only, never an empty footer block
        let (_, bare) = t.db.read(|c| render_for(c, &crate::send::tests::live(), &d)).unwrap();
        assert!(!bare.html.contains("<img") && !bare.html.contains("font-size:13px") && !bare.html.contains("padding:14px 32px") && bare.html.contains("subject=Abmelden"), "{}", bare.html);
        // the preview frames the copy before there is a subject
        let pv = t.db.read(|c| preview(c, &inst, &Draft { subject: " ".into(), ..d.clone() })).unwrap();
        assert_eq!(pv["subject"], "(ohne Betreff)");
        assert!(pv["html"].as_str().unwrap().contains("data:image/png;base64,"));
    }

    /// A host list (ADR 0034): two mailable contacts (one duplicated, one invalid) + an unsubscribe that knows `bob`.
    struct Host {
        unsubbed: std::sync::Mutex<Vec<(String, String)>>,
    }
    impl crate::NewsletterSource for Host {
        fn recipients(&self, _c: &Connection) -> Result<Vec<crate::NewsletterRecipient>> {
            let gone = self.unsubbed.lock().unwrap().iter().map(|x| x.0.clone()).collect::<Vec<_>>();
            Ok([("Anna@X.de", "Anna"), ("anna@x.de", ""), ("bob@y.de", "Bob"), ("kaputt", "")]
                .into_iter()
                .filter(|(e, _)| !gone.contains(&e.to_lowercase()))
                .map(|(e, n)| crate::NewsletterRecipient { email: e.into(), name: n.into() })
                .collect())
        }
        fn unsubscribe(&self, _db: &Db, email: &str, actor: &str) -> Result<(usize, Option<i64>)> {
            if email != "bob@y.de" {
                return Ok((0, None));
            }
            self.unsubbed.lock().unwrap().push((email.into(), actor.into()));
            Ok((1, None))
        }
        fn counts(&self, _c: &Connection) -> Result<Vec<(String, i64)>> {
            Ok(vec![("Abonniert".into(), 2), ("Abgemeldet".into(), 1)])
        }
        fn label(&self) -> String {
            "Kunden".into()
        }
    }

    #[test]
    fn host_source_replaces_the_csv_and_takes_the_unsubscribe() {
        let t = testutil::db();
        let host = Arc::new(Host { unsubbed: Default::default() });
        let mut inst = crate::send::tests::live().with_newsletter_source(host.clone());
        // a CSV folder is configured too: the host list wins, the CSV is never read
        inst.newsletter.subscriber_source = Some(list_dir(&t));
        let rl = t.db.read(|c| recipients(c, &inst)).unwrap();
        assert_eq!(rl.list, vec![("anna@x.de".to_string(), "Anna".to_string()), ("bob@y.de".to_string(), "Bob".to_string())]);
        assert_eq!(rl.excluded, json!({"invalid": 1, "duplicate": 1, "opted_out": 0, "blocked": 0}));
        let ov = t.db.read(|c| overview(c, &inst, &t.dir())).unwrap();
        assert_eq!((ov["subscribers"]["host"].as_bool(), ov["subscribers"]["subscribed"].as_i64(), ov["recipients"]["count"].as_i64()), (Some(true), Some(4), Some(2)), "raw host rows vs. the cleaned list");
        assert_eq!(ov["subscribers"]["counts"], json!({"Abonniert": 2, "Abgemeldet": 1}));
        // Abmelden of a known contact goes to the host, not to the local list
        let r = unsubscribe(&t.db, &inst, " Bob@Y.de ", false, "philip", None).unwrap();
        assert_eq!((r["host"].as_i64(), r["changed"].as_bool()), (Some(1), Some(true)));
        assert_eq!(host.unsubbed.lock().unwrap().clone(), vec![("bob@y.de".to_string(), "philip".to_string())]);
        assert!(t.db.read(unsub_list).unwrap().is_empty());
        // an address the host does not know is blocked locally — and a local opt-out also removes a host recipient
        let r = unsubscribe(&t.db, &inst, "anna@x.de", false, "philip", Some("Antwort")).unwrap();
        assert_eq!((r["host"].as_i64(), r["changed"].as_bool()), (Some(0), Some(true)));
        let rl = t.db.read(|c| recipients(c, &inst)).unwrap();
        assert!(rl.list.is_empty(), "{:?}", rl.list);
        assert_eq!(rl.excluded["opted_out"].as_i64(), Some(2), "both anna rows (the duplicate too) are opted out");
        // a campaign over a host list mails only host recipients
        unsubscribe(&t.db, &inst, "anna@x.de", true, "philip", None).unwrap();
        let f = crate::transport::FakeTransport::new();
        let d = draft();
        let ck = t.db.read(|c| check(c, &inst, &d)).unwrap();
        let r = run_campaign(&t.db, &inst, &f, &d, ck["digest"].as_str().unwrap(), "philip", Duration::ZERO).unwrap();
        assert_eq!(r["sent"].as_i64(), Some(1));
        assert_eq!(f.sent.lock().unwrap()[0].to, "anna@x.de");
        // an instance without a host list keeps the old local behaviour
        let plain = crate::send::tests::live();
        let r = unsubscribe(&t.db, &plain, "carl@w.de", false, "philip", None).unwrap();
        assert_eq!(r["host"].as_i64(), Some(0));
        assert_eq!(t.db.read(unsub_list).unwrap().len(), 1);
    }


    #[test]
    fn writer_strips_keys_writes_running_first_and_times_out() {
        let t = testutil::db();
        let mut inst = testutil::zeitwerk();
        // no writer configured → says so instead of failing obscurely
        assert!(run_writer(&t.db, &inst, &t.dir(), "brief", &[], "", Duration::from_secs(5)).unwrap_err().to_string().contains("kein Newsletter-Schreiber"));
        let script = t.dir().join("w.sh");
        // the fake writer: echoes the brief, reports whether the API keys leaked, the agent, and that the status said running
        std::fs::write(&script, format!("#!/bin/sh\nread b\necho \"DRAFT:$b key=${{ANTHROPIC_API_KEY:-none}} tok=${{ANTHROPIC_AUTH_TOKEN:-none}} agent=$MAIL_WRITER_AGENT\"\ngrep -q running {}\n", status_path(&t.dir()).display())).unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        inst.newsletter.writer = Some(script.display().to_string());
        // SAFETY: test-only vars; the writer must never see them
        unsafe {
            std::env::set_var("ANTHROPIC_API_KEY", "sk-test");
            std::env::set_var("ANTHROPIC_AUTH_TOKEN", "tok-test");
        }
        assert!(run_writer(&t.db, &inst, &t.dir(), "x", &[], "gpt", Duration::from_secs(5)).unwrap_err().to_string().contains("unknown writer agent"));
        let r = run_writer(&t.db, &inst, &t.dir(), "Herbst-Auktion", &[], "opus", Duration::from_secs(20)).unwrap();
        assert_eq!(r["state"], "done", "{r}");
        assert_eq!(r["text"], "DRAFT:Herbst-Auktion key=none tok=none agent=opus");
        assert_eq!((writer_status(&t.dir())["state"].as_str(), writer_status(&t.dir())["agent"].as_str()), (Some("done"), Some("opus")));
        let slow = t.dir().join("slow.sh");
        std::fs::write(&slow, "#!/bin/sh\nsleep 5\necho late\n").unwrap();
        std::fs::set_permissions(&slow, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        inst.newsletter.writer = Some(slow.display().to_string());
        let r = run_writer(&t.db, &inst, &t.dir(), "x", &[], "", Duration::from_millis(300)).unwrap();
        assert!(r["error"].as_str().unwrap().contains("timed out"), "{r}");
        // Stop ends the run and the processes it started (its own group): the grandchild never writes its file
        let late = t.dir().join("late.txt");
        let stoppable = t.dir().join("stop.sh");
        std::fs::write(&stoppable, format!("#!/bin/sh\n(sleep 2; touch {}) &\nsleep 30\n", late.display())).unwrap();
        std::fs::set_permissions(&stoppable, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        inst.newsletter.writer = Some(stoppable.display().to_string());
        let (r, t0) = std::thread::scope(|s| {
            let h = s.spawn(|| run_writer(&t.db, &inst, &t.dir(), "x", &[], "qwen", Duration::from_secs(60)).unwrap());
            let t0 = Instant::now();
            while writer_status(&t.dir())["pid"].is_null() && t0.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(request_writer_stop(&t.dir()));
            (h.join().unwrap(), t0)
        });
        assert_eq!((r["state"].as_str(), r["agent"].as_str()), (Some("stopped"), Some("qwen")), "{r}");
        assert!(t0.elapsed() < Duration::from_secs(5), "Stop does not wait for the run");
        std::thread::sleep(Duration::from_millis(2500));
        assert!(!late.exists(), "the writer's children end with it");
        assert!(!request_writer_stop(&t.dir()), "nothing running → nothing to stop");
        // a running status no run of this process holds (the server restarted mid-run) reads as an error
        write_status(&t.dir(), &json!({"state": "running", "agent": "opus", "started_epoch": epoch_s(), "pid": 1})).unwrap();
        assert_eq!((writer_status(&t.dir())["state"].as_str(), request_writer_stop(&t.dir())), (Some("error"), false));
        // a failed agent reports its own words, even when it prints them on stdout (claude -p: an expired login)
        let fail = t.dir().join("fail.sh");
        std::fs::write(&fail, "#!/bin/sh\necho 'Failed to authenticate: OAuth session expired and could not be refreshed'\nexit 1\n").unwrap();
        std::fs::set_permissions(&fail, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        inst.newsletter.writer = Some(fail.display().to_string());
        let r = run_writer(&t.db, &inst, &t.dir(), "x", &[], "", Duration::from_secs(10)).unwrap();
        assert_eq!((r["state"].as_str(), r["error"].as_str()), (Some("error"), Some("Failed to authenticate: OAuth session expired and could not be refreshed")));
        assert_eq!(writer_error(Some(2), "", " \n"), "writer exited 2 with no output");
        assert_eq!(clean_draft("```text\nHallo\n```"), "Hallo");
        // the writer's first line is the subject; a draft without one keeps its text whole
        assert_eq!(split_subjects("Betreff: „Neu aus Italien“\n\nLiebe Freunde,\n\nGrüße"), (vec!["Neu aus Italien".to_string()], "Liebe Freunde,\n\nGrüße".to_string()));
        assert_eq!(split_subjects("subject: Autumn\nHello"), (vec!["Autumn".to_string()], "Hello".to_string()));
        assert_eq!(split_subjects("Liebe Freunde,\nBetreff: x"), (vec![], "Liebe Freunde,\nBetreff: x".to_string()));
        let (s, t2) = split_subjects("Betreff: „Wassily Chair von Gavina“\n1. Betreff: Zehn Prozent bis Heiligabend\n\n- Subject 3: 'Neu im Showroom'\nBetreff: Zehn Prozent bis Heiligabend\n\nLiebe Freunde,\n\nBetreff: kein Kandidat");
        assert_eq!((s, t2.as_str()), (vec!["Wassily Chair von Gavina".to_string(), "Zehn Prozent bis Heiligabend".into(), "Neu im Showroom".into()], "Liebe Freunde,\n\nBetreff: kein Kandidat"));
        assert_eq!(split_subjects(&((1..=7).map(|i| format!("Betreff: K{i}")).collect::<Vec<_>>().join("\n") + "\n\nText")).0.len(), 5);
        let subj = t.dir().join("subj.sh");
        std::fs::write(&subj, "#!/bin/sh\nprintf 'Betreff: Winter\\n\\nLiebe Freunde,\\nneu.\\n'\n").unwrap();
        std::fs::set_permissions(&subj, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        inst.newsletter.writer = Some(subj.display().to_string());
        let r = run_writer(&t.db, &inst, &t.dir(), "x", &[], "", Duration::from_secs(10)).unwrap();
        assert_eq!((r["subject"].as_str(), r["text"].as_str()), (Some("Winter"), Some("Liebe Freunde,\nneu.")), "{r}");
        assert_eq!((r["subjects"].clone(), r["draft_id"].is_i64()), (json!(["Winter"]), true), "{r}");
        assert_eq!(t.db.read(|c| drafts::get(c, r["draft_id"].as_i64().unwrap())).unwrap().unwrap().source, "writer");
        // a skill writer: claude -p with the prompt on stdin, run in the skill's project root
        std::fs::create_dir_all(t.dir().join("proj/.claude/skills/gn")).unwrap();
        let skill = t.dir().join("proj/.claude/skills/gn/SKILL.md");
        std::fs::write(&skill, "x").unwrap();
        let dir = t.dir().join("run");
        let run = writer_command(&skill.display().to_string(), "Herbst", agent("sonnet").unwrap(), &dir).unwrap();
        assert!(run.cmd.get_program().to_string_lossy().ends_with("claude"));
        assert_eq!(run.cmd.get_args().collect::<Vec<_>>(), vec!["-p", "--dangerously-skip-permissions", "--model", "claude-sonnet-5-5"]);
        assert_eq!(run.cmd.get_current_dir(), Some(t.dir().join("proj").as_path()));
        assert!(run.input.contains("SKILL.md") && run.input.ends_with("BRIEF:\nHerbst\n") && run.out_file.is_none());
        assert!(run.cmd.get_envs().any(|(k, v)| k == "ANTHROPIC_API_KEY" && v.is_none()), "key removed from the child env");
        // the Qwen lane: a one-shot Hermes chat over a prompt file; the draft comes back in a file
        let run = writer_command(&skill.display().to_string(), "Herbst", agent("qwen").unwrap(), &dir).unwrap();
        assert!(run.cmd.get_program().to_string_lossy().ends_with("hermes"));
        let args: Vec<_> = run.cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args[..4], ["-p", "default", "chat", "--query-file"]);
        let prompt = std::fs::read_to_string(&args[4]).unwrap();
        assert!(prompt.contains("BRIEF:\nHerbst") && prompt.contains(&dir.join("draft.txt").display().to_string()), "{prompt}");
        assert_eq!(run.out_file, Some(dir.join("draft.txt")));
        assert!(run.cmd.get_envs().any(|(k, v)| k == "HERMES_HOME" && v.is_none()));
        assert!(writer_command("/nope/SKILL.md", "b", agent("").unwrap(), &dir).is_err());
    }

    struct Shop;
    impl crate::FeaturedSource for Shop {
        fn label(&self) -> String {
            "Produkte".into()
        }
        fn search(&self, _c: &Connection, _q: &str, _limit: usize) -> Result<Vec<crate::FeaturedItem>> {
            Ok(vec![])
        }
        fn items(&self, _c: &Connection, ids: &[i64]) -> Result<Vec<crate::FeaturedItem>> {
            let sha = "ab".repeat(32);
            Ok(ids
                .iter()
                .filter(|i| **i < 100)
                .map(|i| crate::FeaturedItem { id: *i, title: format!("Stuhl <{i}>"), code: format!("AD-{i}"), lines: vec!["Kalkstein".into(), String::new()], price: (*i == 3).then(|| "1.250 €".into()), image: (*i == 7).then(|| format!("{sha}.jpg")) })
                .collect())
        }
    }

    #[test]
    fn featured_items_render_as_a_picture_grid_where_the_writer_put_them() {
        let t = testutil::db();
        let mut inst = crate::send::tests::live().with_featured_source(Arc::new(Shop));
        inst.newsletter.subscriber_source = Some(list_dir(&t));
        // the 640 px thumbnail of item 7's cover in the kernel file store
        std::fs::create_dir_all(t.dir().join("thumbs")).unwrap();
        std::fs::write(t.dir().join("thumbs").join(format!("{}_640.jpg", "ab".repeat(32))), b"\xff\xd8JPEG").unwrap();
        // the pick: saved, repeats and unknown ids dropped, order kept
        t.db.write(|c| drafts::create(c, None, Some(drafts::Content { featured: vec![7, 3], ..Default::default() }))).unwrap();
        let feats = t.db.read(|c| load_features(c, &inst, &t.dir(), &[7, 3, 7, 500])).unwrap();
        assert_eq!(feats.iter().map(|f| f.item.id).collect::<Vec<_>>(), vec![7, 3]);
        assert_eq!((feats[0].jpeg.as_deref(), feats[1].jpeg.as_deref()), (Some(&b"\xff\xd8JPEG"[..]), None));
        let ov = t.db.read(|c| overview(c, &inst, &t.dir())).unwrap();
        assert_eq!((ov["featured"]["label"].as_str(), ov["featured"]["items"][0]["code"].as_str(), ov["agents"][2].as_str()), (Some("Produkte"), Some("AD-7"), Some("qwen")));
        // the writer's {products} line marks the place: text above, grid, text below
        let d = Draft { text: "Oben.\n\n{products}\n\nUnten.\n{products}".into(), featured: feats.clone(), ..draft() };
        let (_, r) = t.db.read(|c| render_for(c, &inst, &d)).unwrap();
        assert!(r.text.contains("Oben.\n\nStuhl <7>\nAD-7\nKalkstein\n\nStuhl <3>\nAD-3\nKalkstein\n1.250 €\n\nUnten."), "{}", r.text);
        assert!(!r.text.contains("products") && !r.text.contains("@@"), "{}", r.text);
        let grid = r.html.find("class=\"nl-grid\"").expect("grid");
        assert!(r.html.find("Oben.").unwrap() < grid && grid < r.html.find("Unten.").unwrap(), "{}", r.html);
        assert!(r.html.contains("src=\"cid:feat-7.jpg\" alt=\"Stuhl &lt;7&gt;\"") && !r.html.contains("cid:feat-3.jpg"), "{}", r.html);
        assert_eq!(r.html[grid..].split("</table>").next().unwrap().matches("<tr>").count(), 1, "two items = one row of two cells");
        assert!(r.html.contains("font-weight:700;color:#222222;margin-top:4px\">1.250 €</div></td>"), "the price closes its cell, in the accent: {}", r.html);
        // no {products} line: the grid follows the text; the picture travels inline
        let d2 = Draft { featured: feats.clone(), ..draft() };
        let ck = t.db.read(|c| check(c, &inst, &d2)).unwrap();
        let f = crate::transport::FakeTransport::new();
        run_campaign(&t.db, &inst, &f, &d2, ck["digest"].as_str().unwrap(), "philip", Duration::ZERO).unwrap();
        let m = f.sent.lock().unwrap()[0].clone();
        assert!(m.text.find("Philip Drozd").unwrap() < m.text.find("Stuhl <7>").unwrap(), "{}", m.text);
        assert_eq!(m.attachments.iter().map(|a| (a.filename.as_str(), a.content_id.as_deref())).collect::<Vec<_>>(), vec![("feat-7.jpg", Some("feat-7.jpg"))]);
        // another pick is another newsletter (new content key → nobody is skipped as "already sent")
        assert_ne!(ck["content_key"], t.db.read(|c| check(c, &inst, &draft())).unwrap()["content_key"]);
        // the preview shows the pictures (data URIs: the frame cannot reach inline parts)
        let pv = t.db.read(|c| preview(c, &inst, &d2)).unwrap();
        let html = pv["html"].as_str().unwrap();
        assert!(html.contains("src=\"data:image/jpeg;base64,/9hKUEVH\"") && !html.contains("cid:"), "{html}");
        // the writer gets the items as facts plus the {products} rule
        let b = writer_brief(&inst, " Herbst ", &feats.iter().map(|f| f.item.clone()).collect::<Vec<_>>());
        assert!(b.starts_with("Herbst\n\nPRODUKTE IM NEWSLETTER") && b.contains("{products}") && b.ends_with("- Stuhl <3> · AD-3 · Kalkstein · 1.250 €"), "{b}");
        assert_eq!(writer_brief(&inst, "Herbst", &[]), "Herbst");
        // zero picks is a newsletter without products: a {products} line the text still has leaves no trace
        let none = Draft { text: "Oben.\n\n{products}\n\nUnten.".into(), ..draft() };
        let (_, r) = t.db.read(|c| render_for(c, &inst, &none)).unwrap();
        assert!(r.text.contains("Oben.\n\nUnten.") && !r.text.contains("products") && !r.html.contains("products"), "{}", r.text);
        // without a featured source there is no picker and no grid
        let plain = crate::send::tests::live();
        assert!(t.db.read(|c| featured_items(c, &plain, &[7])).unwrap().is_empty());
        assert!(t.db.read(|c| overview(c, &plain, &t.dir())).unwrap()["featured"].is_null());
    }

    fn rows(t: &testutil::TempDb) -> (i64, i64, i64) {
        t.db.read(|c| Ok(c.query_row("SELECT COUNT(*), COUNT(DISTINCT recipient_key), COALESCE(SUM(status = 'pending'), 0) FROM mail_send WHERE kind = 'newsletter'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?)).unwrap()
    }

    fn digest_of(t: &testutil::TempDb, inst: &MailInstance, d: &Draft) -> String {
        t.db.read(|c| check(c, inst, d)).unwrap()["digest"].as_str().unwrap().to_string()
    }

    #[test]
    fn campaign_daily_429_waits_and_resume_continues_the_same_row() {
        use crate::transport::{FakeTransport, SendError};
        let t = testutil::db();
        let mut inst = crate::send::tests::live();
        inst.newsletter.subscriber_source = Some(list_dir(&t));
        let d = draft();
        let f = FakeTransport::new();
        f.then(Ok("r1".into())).then(Err(SendError::Unknown("HTTP 429: {\"name\":\"daily_quota_exceeded\"}".into())));
        let r = run_campaign(&t.db, &inst, &f, &d, &digest_of(&t, &inst, &d), "philip", Duration::ZERO).unwrap();
        assert_eq!((r["sent"].as_i64(), r["state"].as_str(), r["resume_at"].as_str()), (Some(1), Some("waiting"), Some(next_reset(Utc::now()).as_str())), "{r}");
        assert_eq!(rows(&t), (1, 1, 0), "the refused address was released");
        assert!(run_campaign(&t.db, &inst, &f, &d, &digest_of(&t, &inst, &d), "philip", Duration::ZERO).unwrap_err().to_string().contains("wartet"));
        let id = r["campaign"].as_i64().unwrap();
        let f2 = FakeTransport::new();
        let r = resume_campaign(&t.db, &inst, &t.dir(), &f2, id, Duration::ZERO).unwrap();
        assert_eq!((r["campaign"].as_i64(), r["state"].as_str(), r["sent"].as_i64(), r["done"].as_i64()), (Some(id), Some("done"), Some(3), Some(3)), "{r}");
        assert_eq!(f2.sent_count(), 2, "only the two not mailed yet");
        assert_eq!(rows(&t), (3, 3, 0));
        assert_eq!(t.db.read(history).unwrap()["history_count"].as_i64(), Some(1), "one campaign row across both passes");
    }

    #[test]
    fn campaign_rate_429_waits_a_minute_monthly_stops_unknown_errors() {
        use crate::transport::{FakeTransport, SendError};
        let t = testutil::db();
        let mut inst = crate::send::tests::live();
        inst.newsletter.subscriber_source = Some(list_dir(&t));
        let d = draft();
        let f = FakeTransport::new();
        f.then(Err(SendError::Unknown("HTTP 429: {\"name\":\"rate_limit_exceeded\"}".into())));
        let r = run_campaign(&t.db, &inst, &f, &d, &digest_of(&t, &inst, &d), "philip", Duration::ZERO).unwrap();
        let id = r["campaign"].as_i64().unwrap();
        assert_eq!((r["state"].as_str(), r["sent"].as_i64()), (Some("waiting"), Some(0)), "{r}");
        assert!(r["resume_at"].as_str().unwrap() > now().as_str(), "{r}");
        let f2 = FakeTransport::new();
        f2.then(Ok("r1".into())).then(Err(SendError::Unknown("HTTP 429: {\"name\":\"monthly_quota_exceeded\"}".into())));
        let r = resume_campaign(&t.db, &inst, &t.dir(), &f2, id, Duration::ZERO).unwrap();
        assert_eq!((r["state"].as_str(), r["sent"].as_i64()), (Some("stopped"), Some(1)), "{r}");
        let f3 = FakeTransport::new();
        f3.then(Err(SendError::Unknown("network: timeout".into())));
        let r = resume_campaign(&t.db, &inst, &t.dir(), &f3, id, Duration::ZERO).unwrap();
        assert_eq!((r["state"].as_str(), r["unknown"].as_i64()), (Some("error"), Some(1)), "{r}");
        assert_eq!(rows(&t), (2, 2, 1), "the unknown one keeps its pending claim");
        let r = resume_campaign(&t.db, &inst, &t.dir(), &FakeTransport::new(), id, Duration::ZERO).unwrap();
        assert_eq!((r["state"].as_str(), r["sent"].as_i64()), (Some("done"), Some(2)), "the pending address is never retried: {r}");
    }

    #[test]
    fn campaign_own_cap_counts_every_kind() {
        let t = testutil::db();
        let mut inst = crate::send::tests::live().with_newsletter_daily_limit(Some(2));
        inst.newsletter.subscriber_source = Some(list_dir(&t));
        t.db.write(|c| {
            let id = store::ledger_claim(c, "x:1", None, "custom", "m1", "zeitwerk", "x@y.de", "S")?.unwrap();
            store::ledger_sent(c, id, "re_1")
        })
        .unwrap();
        let d = draft();
        let f = crate::transport::FakeTransport::new();
        let r = run_campaign(&t.db, &inst, &f, &d, &digest_of(&t, &inst, &d), "philip", Duration::ZERO).unwrap();
        assert_eq!((r["sent"].as_i64(), r["state"].as_str()), (Some(1), Some("waiting")), "a custom mail today counts: {r}");
        assert!(r["note"].as_str().unwrap().contains("Tageslimit von 2"), "{r}");
        t.db.write(|c| Ok(c.execute("UPDATE mail_send SET created_at = '2000-01-01T00:00:00', sent_at = '2000-01-01T00:00:00'", [])?)).unwrap();
        let r = resume_campaign(&t.db, &inst, &t.dir(), &f, r["campaign"].as_i64().unwrap(), Duration::ZERO).unwrap();
        assert_eq!((r["sent"].as_i64(), r["state"].as_str(), f.sent_count()), (Some(3), Some("done"), 3), "{r}");
    }

    #[test]
    fn campaign_resume_rereads_the_list_and_uses_the_snapshot() {
        let t = testutil::db();
        let mut inst = crate::send::tests::live().with_featured_source(Arc::new(Shop)).with_newsletter_daily_limit(Some(1));
        inst.newsletter.subscriber_source = Some(list_dir(&t));
        let feats = t.db.read(|c| load_features(c, &inst, &t.dir(), &[3])).unwrap();
        let d = Draft { featured: feats, ..draft() };
        let f = crate::transport::FakeTransport::new();
        let r = run_campaign(&t.db, &inst, &f, &d, &digest_of(&t, &inst, &d), "philip", Duration::ZERO).unwrap();
        assert_eq!(r["state"].as_str(), Some("waiting"), "{r}");
        // overnight: bob opts out; the cap's day is over
        t.db.write(|c| unsub_set(c, "bob@y.de", false, "philip", None)).unwrap();
        t.db.write(|c| Ok(c.execute("UPDATE mail_send SET created_at = '2000-01-01T00:00:00', sent_at = '2000-01-01T00:00:00'", [])?)).unwrap();
        let inst2 = { let mut i = inst.clone(); i.newsletter_daily_limit = None; i };
        let r = resume_campaign(&t.db, &inst2, &t.dir(), &f, r["campaign"].as_i64().unwrap(), Duration::ZERO).unwrap();
        assert_eq!((r["state"].as_str(), r["recipients"].as_i64()), (Some("done"), Some(2)), "{r}");
        let to: Vec<String> = f.sent.lock().unwrap().iter().map(|m| m.to.clone()).collect();
        assert_eq!(to, vec!["anna@x.de", "carl@w.de"], "bob opted out overnight");
        assert!(f.sent.lock().unwrap()[1].text.contains("1.250 €"), "the resumed mail carries the items as sent");
    }

    #[test]
    fn campaign_orphan_running_becomes_waiting_and_resumes() {
        let t = testutil::db();
        let mut inst = crate::send::tests::live();
        inst.newsletter.subscriber_source = Some(list_dir(&t));
        let d = draft();
        let (p, _) = start_campaign(&t.db, &inst, &d, &digest_of(&t, &inst, &d), "philip").unwrap();
        t.db.write(|c| store::ledger_claim(c, "nl:anna@x.de", None, KIND, &p.reff, "zeitwerk", "anna@x.de", "S")).unwrap();
        drop(p); // the process died mid-pass: row running, lock held, anna claimed (pending)
        assert_eq!(recover_orphans(&t.db, &inst).unwrap(), 1);
        let id = t.db.read(resume_due).unwrap().expect("due at once");
        let f = crate::transport::FakeTransport::new();
        let r = resume_campaign(&t.db, &inst, &t.dir(), &f, id, Duration::ZERO).unwrap();
        assert_eq!((r["state"].as_str(), f.sent_count()), (Some("done"), 2), "the in-flight address is never mailed twice: {r}");
    }

    #[test]
    fn campaign_cancel_stops_a_waiting_one() {
        use crate::transport::{FakeTransport, SendError};
        let t = testutil::db();
        let mut inst = crate::send::tests::live();
        inst.newsletter.subscriber_source = Some(list_dir(&t));
        let d = draft();
        let f = FakeTransport::new();
        f.then(Err(SendError::Unknown("HTTP 429: {\"name\":\"daily_quota_exceeded\"}".into())));
        let id = run_campaign(&t.db, &inst, &f, &d, &digest_of(&t, &inst, &d), "philip", Duration::ZERO).unwrap()["campaign"].as_i64().unwrap();
        assert_eq!(t.db.read(|c| status(c, &inst)).unwrap()["campaign"]["remaining"].as_i64(), Some(3));
        cancel(&t.db, &inst, id, "philip").unwrap();
        let s = t.db.read(|c| status(c, &inst)).unwrap();
        assert_eq!((s["campaign"]["state"].as_str(), s["running"].as_bool()), (Some("stopped"), Some(false)));
        assert!(cancel(&t.db, &inst, id, "philip").unwrap_err().to_string().contains("wartet nicht"));
        let off = testutil::zeitwerk();
        assert!(resume_campaign(&t.db, &off, &t.dir(), &f, id, Duration::ZERO).unwrap_err().to_string().contains("switched off"));
    }

    #[test]
    fn legacy_campaign_key_guard() {
        let t = testutil::db();
        let mut inst = crate::send::tests::live().with_featured_source(Arc::new(Shop));
        inst.newsletter.subscriber_source = Some(list_dir(&t));
        let feats = t.db.read(|c| load_features(c, &inst, &t.dir(), &[3])).unwrap();
        let d = Draft { featured: feats, ..draft() };
        let f = crate::transport::FakeTransport::new();
        f.then(Ok("r1".into())).then(Err(crate::transport::SendError::Unknown("network: timeout".into())));
        let id = run_campaign(&t.db, &inst, &f, &d, &digest_of(&t, &inst, &d), "philip", Duration::ZERO).unwrap()["campaign"].as_i64().unwrap();
        t.db.write(|c| Ok(c.execute("UPDATE mail_nl_campaign SET featured = '[]' WHERE id = ?", [id])?)).unwrap(); // a row from before 004
        t.db.write(|c| drafts::create(c, None, Some(drafts::Content { featured: vec![7], ..Default::default() }))).unwrap();
        assert!(resume_campaign(&t.db, &inst, &t.dir(), &f, id, Duration::ZERO).unwrap_err().to_string().contains("vor dem Update"));
        t.db.write(|c| drafts::create(c, None, Some(drafts::Content { featured: vec![3], ..Default::default() }))).unwrap();
        let r = resume_campaign(&t.db, &inst, &t.dir(), &f, id, Duration::ZERO).unwrap();
        assert_eq!(r["state"].as_str(), Some("done"), "{r}");
        let snap: String = t.db.read(|c| Ok(c.query_row("SELECT featured FROM mail_nl_campaign WHERE id = ?", [id], |r| r.get(0))?)).unwrap();
        assert!(snap.contains("AD-3"), "{snap}");
    }

    #[test]
    fn next_reset_is_the_next_0005_utc() {
        use chrono::TimeZone;
        let local = |y, m, d, h, mi| Utc.with_ymd_and_hms(y, m, d, h, mi, 0).unwrap().with_timezone(&Local).format("%Y-%m-%dT%H:%M:%S").to_string();
        assert_eq!(next_reset(Utc.with_ymd_and_hms(2026, 12, 21, 17, 35, 0).unwrap()), local(2026, 12, 22, 0, 5));
        assert_eq!(next_reset(Utc.with_ymd_and_hms(2026, 12, 22, 0, 2, 0).unwrap()), local(2026, 12, 22, 0, 5));
        assert_eq!(next_reset(Utc.with_ymd_and_hms(2026, 12, 31, 23, 59, 0).unwrap()), local(2027, 1, 1, 0, 5));
        assert_eq!(utc_day_start(Utc.with_ymd_and_hms(2026, 12, 21, 17, 35, 0).unwrap()), local(2026, 12, 21, 0, 0));
    }

    #[test]
    fn provider_limit_reads_the_429_name() {
        let e = |n: &str| format!("HTTP 429: {{\"statusCode\":429,\"name\":\"{n}\",\"message\":\"x\"}}");
        assert_eq!(provider_limit(&e("daily_quota_exceeded")), Some(Limit::Daily));
        assert_eq!(provider_limit(&e("monthly_quota_exceeded")), Some(Limit::Monthly));
        assert_eq!(provider_limit(&e("rate_limit_exceeded")), Some(Limit::Rate));
        assert_eq!(provider_limit(&e("daily_search_quota_exceeded")), Some(Limit::Rate));
        assert_eq!(provider_limit("HTTP 429: too many"), Some(Limit::Rate));
        assert_eq!(provider_limit("HTTP 422: {\"name\":\"daily_quota_exceeded\"}"), None);
    }

    #[test]
    fn links_verify_and_render() {
        let mk = |id: i64, url: Option<&str>| Feature { item: crate::FeaturedItem { id, title: format!("Stuhl {id}"), code: format!("AD-{id}"), ..Default::default() }, jpeg: None, url: url.map(str::to_string) };
        let mut f = vec![mk(1, Some("https://shop/ok")), mk(2, Some("https://shop/gone")), mk(3, Some("https://shop/err")), mk(4, None)];
        let notes = verify_links_with(&mut f, |u| match u {
            "https://shop/ok" => Ok(200),
            "https://shop/gone" => Ok(404),
            _ => Err("timeout".into()),
        });
        assert_eq!(f.iter().map(|x| x.url.is_some()).collect::<Vec<_>>(), vec![true, false, true, false]);
        assert_eq!((notes.len(), notes[0]["dropped"].as_bool(), notes[1]["unchecked"].as_bool()), (2, Some(true), Some(true)));
        let html = features_html(&f[..2], "#a00", "Im Shop ansehen");
        assert!(html.contains("<a href=\"https://shop/ok\" style=\"color:#111111;text-decoration:none\">Stuhl 1</a>") && html.contains(">Im Shop ansehen</a>"), "{html}");
        assert!(!html.contains("https://shop/gone"), "{html}");
        assert!(features_text_mail(&f[..1], "Im Shop ansehen").ends_with("Im Shop ansehen: https://shop/ok"));
        assert_eq!(preheader("Liebe Freunde,\n\nneu im Laden."), "neu im Laden.");
        assert_eq!(preheader("Liebe Freunde,\nneu im Laden."), "neu im Laden.");
        assert_eq!(preheader("Neu im Laden, sehr schön."), "Neu im Laden, sehr schön.");
    }

    #[test]
    fn split_subjects_edge() {
        assert_eq!(split_subjects("").0.len(), 0);
    }
}
