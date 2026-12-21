//! Newsletter (both instances): the recipient list (host list, else a Mailchimp export folder), the writer, the one
//! saved template, the featured items (host picker → 2-column picture grid in the mail), the frame around the copy
//! (header logo, footer with sender, links and the opt-out line) and the real send with digest and ledger.
//!
//! Writer contract (module-contract way): the status file `<data>/mail/newsletter-writer.json` is written
//! `running` (agent, pid) BEFORE the draft can arrive; the brief carries the featured items as facts; the agent is
//! one of [`AGENTS`] (Claude Sonnet / Opus via `claude -p`, Qwen via Hermes); API keys (`ANTHROPIC_API_KEY`,
//! `ANTHROPIC_AUTH_TOKEN`) are stripped so the run bills the subscription; Stop and the hard cap (900 s) end the
//! whole process group; a failed run reports the agent's own last line (stderr, else stdout).

use crate::render::Rendered;
use crate::store;
use crate::transport::{OutMail, SendError, Transport};
use crate::MailInstance;
use anyhow::{Result, anyhow, bail};
use tower_core::Db;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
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
pub const TEMPLATE_NAME: &str = "newsletter";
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

/// `mail_setting` key of the saved newsletter subject (the template row holds the body).
pub const SUBJECT_KEY: &str = "newsletter_subject";

/// The saved template `{saved, text, subject, saved_at, chars}`.
pub fn template(c: &Connection) -> Result<Value> {
    let subject = store::setting_get(c, SUBJECT_KEY)?;
    Ok(match store::get_template(c, KIND, TEMPLATE_NAME)? {
        Some(t) => json!({"saved": true, "text": t.text, "subject": subject, "chars": t.text.chars().count(), "saved_at": t.updated_at, "prev_text": t.prev_text}),
        None => json!({"saved": false, "text": null, "subject": subject}),
    })
}

/// Save the subject line (empty = cleared).
pub fn save_subject(c: &Connection, subject: &str) -> Result<()> {
    let s = subject.trim();
    anyhow::ensure!(!s.contains('\n') && s.chars().count() <= crate::render::MAX_SUBJECT, "subject must be one line");
    store::setting_set(c, SUBJECT_KEY, s)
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

/// Overwrite the one newsletter template (previous text kept in `prev_text`).
pub fn save_template(c: &Connection, text: &str) -> Result<Value> {
    let t = clean_text(text, MAX_TEXT, "text")?;
    c.execute(
        "INSERT INTO mail_template (kind, name, text, prev_text, updated_at) VALUES ('newsletter', ?1, ?2, NULL, ?3)
         ON CONFLICT(kind, name) DO UPDATE SET prev_text = mail_template.text, text = excluded.text, updated_at = excluded.updated_at",
        params![TEMPLATE_NAME, t, now()],
    )?;
    Ok(json!({"ok": true, "chars": t.chars().count(), "saved_at": now()}))
}

/// Campaign history `{history_count, recent[…], last_send, open_rate_pct, legacy_log}`. Opens/clicks come from
/// the provider events Sent Out already verifies (`last_event` of the campaign's ledger rows).
pub fn history(c: &Connection) -> Result<Value> {
    let count: i64 = c.query_row("SELECT COUNT(*) FROM mail_nl_campaign", [], |r| r.get(0))?;
    let legacy: i64 = c.query_row("SELECT COUNT(*) FROM mail_newsletter_log", [], |r| r.get(0))?;
    let mut s = c.prepare(
        "SELECT k.id, k.created_at, k.subject, k.identity, k.recipients, k.sent, k.failed, k.skipped, k.unknown, k.state, k.finished_at, k.note,
                (SELECT COUNT(*) FROM mail_send m WHERE m.kind = 'newsletter' AND m.ref = 'nl-' || k.content_key AND m.last_event IN ('opened', 'clicked'))
         FROM mail_nl_campaign k ORDER BY k.id DESC LIMIT 20",
    )?;
    let recent: Vec<Value> = s
        .query_map([], |r| {
            Ok(json!({"id": r.get::<_, i64>(0)?, "sent_at": r.get::<_, String>(1)?, "subject": r.get::<_, String>(2)?, "identity": r.get::<_, String>(3)?,
                      "recipients": r.get::<_, i64>(4)?, "sent": r.get::<_, i64>(5)?, "failed": r.get::<_, i64>(6)?, "skipped": r.get::<_, i64>(7)?,
                      "unknown": r.get::<_, i64>(8)?, "state": r.get::<_, String>(9)?, "finished_at": r.get::<_, Option<String>>(10)?,
                      "note": r.get::<_, Option<String>>(11)?, "opens": r.get::<_, i64>(12)?}))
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
    v["template"] = template(c)?;
    v["writer_configured"] = json!(inst.newsletter.writer.is_some());
    v["writer"] = writer_status(data);
    v["agents"] = json!(AGENTS.iter().map(|a| a.key).collect::<Vec<_>>());
    v["featured"] = match &inst.featured_source {
        Some(src) => json!({"label": src.label(), "max": MAX_FEATURED, "items": featured_items(c, inst, &featured_ids(c)?)?}),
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
/// `mail_nl_unsub` row instead, so it is blocked either way. `remove` only drops a local opt-out.
pub fn unsubscribe(db: &Db, inst: &MailInstance, email: &str, remove: bool, actor: &str, note: Option<&str>) -> Result<Value> {
    let e = email.trim().to_lowercase();
    anyhow::ensure!(crate::render::valid_addr(&e), "invalid address: {email:?}");
    if !remove && let Some(src) = &inst.newsletter_source {
        let (n, batch) = src.unsubscribe(db, &e, actor)?;
        if n > 0 {
            return Ok(json!({"ok": true, "email": e, "changed": true, "host": n, "batch": batch}));
        }
    }
    let mut v = db.write(|c| unsub_set(c, &e, remove, actor, note))?;
    v["host"] = json!(0);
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

/// `mail_setting` key of the picked items (a JSON id list in grid order).
pub const FEATURED_KEY: &str = "newsletter_featured";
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

/// The saved pick.
pub fn featured_ids(c: &Connection) -> Result<Vec<i64>> {
    Ok(store::setting_get(c, FEATURED_KEY)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default())
}

/// Save the pick (order = grid order).
pub fn save_featured(c: &Connection, ids: &[i64]) -> Result<()> {
    anyhow::ensure!(ids.len() <= MAX_FEATURED, "at most {MAX_FEATURED} items");
    store::setting_set(c, FEATURED_KEY, &serde_json::to_string(ids)?)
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

/// [`featured_items`] with each item's 640 px thumbnail from the kernel file store under `data`.
pub fn load_features(c: &Connection, inst: &MailInstance, data: &Path, ids: &[i64]) -> Result<Vec<Feature>> {
    let files = tower_files::Store::new(data);
    Ok(featured_items(c, inst, ids)?
        .into_iter()
        .map(|item| {
            let jpeg = item
                .image
                .as_deref()
                .and_then(|n| n.split_once('.'))
                .filter(|(sha, _)| sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit()))
                .and_then(|(sha, _)| std::fs::read(files.thumb_path(sha, FEATURE_PX)).ok());
            Feature { item, jpeg }
        })
        .collect())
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

/// The grid as HTML: two cells per row, picture over title over small print over the price in the accent (table
/// layout: mail clients).
fn features_html(f: &[Feature], accent: &str) -> String {
    use crate::render::esc;
    let cell = |x: &Feature, pad: &str| {
        let img = if x.jpeg.is_some() {
            format!("<img src=\"cid:{}\" alt=\"{}\" width=\"256\" style=\"display:block;width:100%;max-width:256px;height:auto;border:0;margin:0 0 10px\">", x.cid(), esc(&x.item.title))
        } else {
            String::new()
        };
        let small = x.small().iter().map(|s| esc(s)).collect::<Vec<_>>().join("<br>");
        let price = x.item.price.as_deref().map(str::trim).filter(|p| !p.is_empty()).map(|p| format!("<div style=\"font-size:15px;line-height:1.5;font-weight:700;color:{accent};margin-top:4px\">{}</div>", esc(p))).unwrap_or_default();
        format!(
            "<td width=\"50%\" valign=\"top\" style=\"width:50%;padding:{pad};vertical-align:top\">{img}<div style=\"font-weight:700;font-size:15px;line-height:1.4\">{}</div>{}{price}</td>",
            esc(&x.item.title),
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
fn body_html(body: &str, f: &[Feature], accent: &str) -> String {
    use crate::render::esc;
    body.split("\n\n")
        .map(|b| b.trim_matches('\n'))
        .filter(|b| !b.trim().is_empty())
        .map(|b| if b.trim() == PRODUCTS_MARK { features_html(f, accent) } else { format!("<p style=\"margin:0 0 16px\">{}</p>", esc(b).replace('\n', "<br>")) })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The inbox preview line: the copy's first paragraph, cut at ~140 characters.
fn preheader(body: &str) -> String {
    let p = body.split("\n\n").map(str::trim).find(|b| !b.is_empty() && *b != PRODUCTS_MARK).unwrap_or("").replace('\n', " ");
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
    let mut text = body.replace(PRODUCTS_MARK, &features_text(&d.featured)).trim().to_string();
    if let Some(b) = &inst.newsletter.button {
        text = format!("{text}\n\n{}: {}", b.label, b.url);
    }
    let text = format!("{text}\n\n{}", footer_text(inst, &reply));
    let html = frame_html(inst, &ident, &subject, &body_html(&body, &d.featured, accent(inst)), &preheader(&body), &reply);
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
    let done: std::collections::HashSet<String> = c
        .prepare("SELECT recipient_key FROM mail_send WHERE kind = 'newsletter' AND ref = ?")?
        .query_map([&reff], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<_>>()?;
    // only addresses still on the list count (an address that opted out after its mail is not "to skip")
    let already = addrs.iter().filter(|a| done.contains(&format!("nl:{a}"))).count() as i64;
    Ok(json!({"ok": true, "digest": digest, "content_key": key, "recipients": addrs.len(), "already_sent": already, "to_send": (addrs.len() as i64 - already).max(0),
              "excluded": rl.excluded, "identity": ident.key, "from": ident.from, "subject": sample.subject, "html": sample.html,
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

/// Synchronous pre-check of a send (the route answers 4xx from it): flag on, no run going, list not empty,
/// digest current. Returns the fresh check.
pub fn precheck(db: &Db, inst: &MailInstance, d: &Draft, digest: &str) -> Result<Value> {
    crate::send::require_send_enabled(inst)?;
    db.read(|c| {
        anyhow::ensure!(store::run_status(c, KIND)?["running"] != json!(true), "a newsletter run is already in progress");
        let ck = check(c, inst, d)?;
        anyhow::ensure!(ck["recipients"].as_i64().unwrap_or(0) > 0, "{}", inst.lang.t("keine Empfänger", "no recipients"));
        anyhow::ensure!(!digest.trim().is_empty() && ck["digest"].as_str() == Some(digest.trim()), "confirmation is stale: text, sender or recipient list changed - check again before sending");
        Ok(ck)
    })
}

/// Send one newsletter to the current list under the `newsletter` run lock: VALIDATE → CONFIRM (digest) →
/// per recipient CLAIM (`nl:<addr>`, `newsletter`, `nl-<content key>`) → SEND → RECORD. Never retried; an
/// ambiguous outcome leaves its claim pending and STOPS the run (it is usually a quota/rate 429).
pub fn run_campaign(db: &Db, inst: &MailInstance, transport: &dyn Transport, d: &Draft, digest: &str, actor: &str, pace: Duration) -> Result<Value> {
    let ck = precheck(db, inst, d, digest)?;
    let run_id = format!("newsletter-{}-{}", std::process::id(), now());
    anyhow::ensure!(db.write(|c| store::run_acquire(c, KIND, &run_id))?, "a newsletter run is already in progress");
    db.write(|c| store::setting_set(c, STOP_KEY, "0"))?;
    let res = campaign_inner(db, inst, transport, d, &ck, actor, pace);
    let stored = match &res {
        Ok(v) => v.clone(),
        Err(e) => json!({"error": e.to_string()}),
    };
    db.write(|c| store::run_finish(c, KIND, &run_id, &stored))?;
    res
}

fn campaign_inner(db: &Db, inst: &MailInstance, transport: &dyn Transport, d: &Draft, ck: &Value, actor: &str, pace: Duration) -> Result<Value> {
    let (ident, subject, body) = db.read(|c| clean_draft_parts(c, inst, d))?;
    let (_, r) = db.read(|c| render_for(c, inst, d))?;
    let key = ck["content_key"].as_str().unwrap_or_default().to_string();
    let reff = format!("nl-{key}");
    let list = db.read(|c| recipients(c, inst))?.list;
    let cid = db.write(|c| {
        c.execute(
            "INSERT INTO mail_nl_campaign (created_at, created_by, identity, content_key, subject, body, digest, recipients, state) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'running')",
            params![now(), actor, ident.key, key, subject, body, ck["digest"].as_str().unwrap_or(""), list.len() as i64],
        )?;
        Ok(c.last_insert_rowid())
    })?;
    let (mut sent, mut failed, mut skipped, mut unknown) = (0i64, 0i64, 0i64, 0i64);
    let mut state = "done";
    let mut note: Option<String> = None;
    let mut first = true;
    let save = |sent: i64, failed: i64, skipped: i64, unknown: i64, state: &str, note: Option<&str>, fin: bool| {
        db.write(|c| {
            c.execute(
                "UPDATE mail_nl_campaign SET sent = ?2, failed = ?3, skipped = ?4, unknown = ?5, state = ?6, note = ?7, finished_at = CASE WHEN ?8 THEN ?9 ELSE finished_at END WHERE id = ?1",
                params![cid, sent, failed, skipped, unknown, state, note, fin, now()],
            )?;
            Ok(())
        })
    };
    for (i, (to, name)) in list.iter().enumerate() {
        if db.read(|c| store::setting_get(c, STOP_KEY))?.as_deref() == Some("1") {
            state = "stopped";
            note = Some(format!("stopped before {} of {}", i + 1, list.len()));
            break;
        }
        let claim = db.write(|c| store::ledger_claim(c, &format!("nl:{to}"), (!name.is_empty()).then_some(name.as_str()), KIND, &reff, &ident.key, to, &r.subject))?;
        let Some(claim) = claim else {
            skipped += 1;
            continue;
        };
        if !first && !pace.is_zero() {
            std::thread::sleep(pace);
        }
        first = false;
        match transport.send(&out_mail(inst, &ident, d, to, &r)) {
            Ok(rid) => {
                db.write(|c| store::ledger_sent(c, claim, &rid))?;
                sent += 1;
            }
            // Resend documents a quota/rate 429 as "not sent, not queued": release the claim so a later run (after
            // the reset) mails this address, and stop — every further call would hit the same wall.
            Err(SendError::Failed(e) | SendError::Unknown(e)) if is_quota(&e) => {
                db.write(|c| Ok(c.execute("DELETE FROM mail_send WHERE id = ? AND status = 'pending'", [claim])?))?;
                state = "stopped";
                note = Some(format!("provider limit reached after {sent} mails ({}) - start the same newsletter again after the reset; only the rest get it", e.chars().take(160).collect::<String>()));
                break;
            }
            Err(SendError::Failed(e)) => {
                db.write(|c| store::ledger_failed(c, claim, &e))?;
                failed += 1;
            }
            Err(SendError::Unknown(e)) => {
                db.write(|c| store::ledger_note(c, claim, &format!("outcome unknown: {e}")))?;
                unknown += 1;
                state = "error";
                note = Some(format!("stopped: outcome unknown for {to} ({e}) - the claim stays pending, nothing is retried"));
                break;
            }
        }
        if (sent + failed) % 10 == 0 {
            save(sent, failed, skipped, unknown, "running", None, false)?;
        }
    }
    save(sent, failed, skipped, unknown, state, note.as_deref(), true)?;
    Ok(json!({"campaign": cid, "state": state, "recipients": list.len(), "sent": sent, "failed": failed, "skipped": skipped, "unknown": unknown, "note": note}))
}

/// A provider answer that documents "quota / rate limit, nothing sent" (Resend 429 names).
pub fn is_quota(e: &str) -> bool {
    e.starts_with("HTTP 429") && (e.contains("quota_exceeded") || e.contains("rate_limit_exceeded"))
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
        "Run the /generate-newsletter skill defined in this file:\n{}\n\nRead that file and follow it exactly, including the brand context it tells you to load.\n\nReturn ONLY the finished newsletter as plain text: the first line is `Betreff: <the subject line>` (`Subject:` for an English newsletter), then one blank line, then the newsletter text. No preamble, no commentary, no markdown fences, no headings, no explanation of what you did.\n\nBRIEF:\n{}\n",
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

/// Split the writer's `Betreff: …` / `Subject: …` first line off its draft → (subject, text). A draft without one
/// stays whole with no subject.
pub fn split_subject(draft: &str) -> (Option<String>, String) {
    let t = draft.trim_start();
    let (first, rest) = t.split_once('\n').unwrap_or((t, ""));
    let lower = first.trim().to_lowercase();
    for tag in ["betreff:", "subject:"] {
        if lower.starts_with(tag) {
            let s = first.trim()[tag.len()..].trim().trim_matches(|c| c == '"' || c == '„' || c == '“').trim().to_string();
            return ((!s.is_empty()).then_some(s), rest.trim().to_string());
        }
    }
    (None, draft.trim().to_string())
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
pub fn run_writer(inst: &MailInstance, data: &Path, brief: &str, items: &[crate::FeaturedItem], agent_key: &str, timeout: Duration) -> Result<Value> {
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
    let (subject, text) = split_subject(&text);
    if text.is_empty() {
        return end(json!({"state": "error", "error": inst.lang.t("der Schreiber lieferte nur einen Betreff, keinen Text", "the writer returned a subject but no text")}));
    }
    end(json!({"state": "done", "subject": subject, "text": text, "chars": text.chars().count(), "seconds": start.elapsed().as_secs()}))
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
        let dir = t.dir.join("nl");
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

    #[test]
    fn template_and_subject_are_saved() {
        let t = testutil::db();
        assert_eq!(t.db.read(template).unwrap()["saved"], false);
        t.db.write(|c| save_template(c, "Liebe Freunde,\n\nneu im Laden.")).unwrap();
        t.db.write(|c| save_template(c, "Version 2")).unwrap();
        t.db.write(|c| save_subject(c, "Herbst bei Zeitwerk")).unwrap();
        let tp = t.db.read(template).unwrap();
        assert_eq!((tp["text"].as_str(), tp["prev_text"].as_str(), tp["subject"].as_str()), (Some("Version 2"), Some("Liebe Freunde,\n\nneu im Laden."), Some("Herbst bei Zeitwerk")));
        assert!(t.db.write(|c| save_template(c, "  ")).is_err());
        assert!(t.db.write(|c| save_subject(c, "a\nb")).is_err());
    }

    fn list_dir(t: &testutil::TempDb) -> PathBuf {
        let dir = t.dir.join("nl");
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
        let logo = t.dir.join("wordmark@2x.png");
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
        let (logo_at, copy_at) = (html.find("src=\"cid:wordmark@2x.png\"").expect("logo"), html.find("neu im Laden.").unwrap());
        // footer under the copy: sender (first line bold), links, then the opt-out line with its mailto link
        let (sender_at, link_at, unsub_at) = (html.find("<b style=\"color:#222222\">Zeitwerk Home</b><br>Suarezstraße 61").expect("sender"), html.find("href=\"https://shop.example/impressum?a=1&amp;b=2\"").expect("link"), html.find("href=\"mailto:philip@zeitwerk-home.de?subject=Abmelden\"").expect("opt-out link"));
        // the subject heads the copy; the button closes it, in the accent
        let (head_at, button_at) = (html.find(">Herbst {neu}</h1>").expect("headline"), html.find("<a href=\"https://shop.example/\" style=\"display:inline-block;background:#9b2929;color:#ffffff").expect("button"));
        assert!(logo_at < head_at && head_at < copy_at && copy_at < button_at && button_at < sender_at && sender_at < link_at && link_at < unsub_at, "{html}");
        assert!(html.contains("border-bottom:3px solid #9b2929") && html.contains("font-size:11px"), "{html}");
        assert!(m.text.contains("Philip\n\nZum Shop: https://shop.example/\n\n—\n\n"), "{}", m.text);
        // blank lines with spaces still part paragraphs; the first one is the inbox preview line
        assert!(html.contains("<p style=\"margin:0 0 16px\">Liebe Freunde,</p>") && html.contains(">Liebe Freunde,</div>"), "{html}");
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
        let ov = t.db.read(|c| overview(c, &inst, &t.dir)).unwrap();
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
    fn quota_stops_and_releases_unknown_stops_and_keeps() {
        use crate::transport::{FakeTransport, SendError};
        let t = testutil::db();
        let mut inst = crate::send::tests::live();
        inst.newsletter.subscriber_source = Some(list_dir(&t));
        let d = draft();
        let f = FakeTransport::new();
        f.then(Ok("r1".into())).then(Err(SendError::Unknown("HTTP 429: {\"name\":\"daily_quota_exceeded\"}".into())));
        let dg = t.db.read(|c| check(c, &inst, &d)).unwrap()["digest"].as_str().unwrap().to_string();
        let r = run_campaign(&t.db, &inst, &f, &d, &dg, "philip", Duration::ZERO).unwrap();
        assert_eq!((r["sent"].as_i64(), r["state"].as_str()), (Some(1), Some("stopped")), "{r}");
        // the quota-refused address was released: the next run mails it and the rest, never anna again
        let ck = t.db.read(|c| check(c, &inst, &d)).unwrap();
        assert_eq!(ck["to_send"].as_i64(), Some(2));
        let f2 = FakeTransport::new();
        f2.then(Err(SendError::Unknown("network: timeout".into())));
        let r = run_campaign(&t.db, &inst, &f2, &d, ck["digest"].as_str().unwrap(), "philip", Duration::ZERO).unwrap();
        assert_eq!((r["unknown"].as_i64(), r["state"].as_str(), r["skipped"].as_i64()), (Some(1), Some("error"), Some(1)), "{r}");
        assert_eq!(t.db.read(|c| check(c, &inst, &d)).unwrap()["to_send"].as_i64(), Some(1), "an unknown outcome keeps its claim (no second mail)");
        // an address that opts out after its mail leaves the list and the skip count alike
        t.db.write(|c| unsub_set(c, "anna@x.de", false, "philip", None)).unwrap();
        let ck = t.db.read(|c| check(c, &inst, &d)).unwrap();
        assert_eq!((ck["recipients"].as_i64(), ck["already_sent"].as_i64(), ck["to_send"].as_i64()), (Some(2), Some(1), Some(1)), "{ck}");
        // sending off → refused, nothing sent
        let off = testutil::zeitwerk();
        assert!(send_test(&t.db, &off, &f2, &d, "me@example.com").unwrap_err().to_string().contains("switched off"));
    }

    #[test]
    fn writer_strips_keys_writes_running_first_and_times_out() {
        let t = testutil::db();
        let mut inst = testutil::zeitwerk();
        // no writer configured → says so instead of failing obscurely
        assert!(run_writer(&inst, &t.dir, "brief", &[], "", Duration::from_secs(5)).unwrap_err().to_string().contains("kein Newsletter-Schreiber"));
        let script = t.dir.join("w.sh");
        // the fake writer: echoes the brief, reports whether the API keys leaked, the agent, and that the status said running
        std::fs::write(&script, format!("#!/bin/sh\nread b\necho \"DRAFT:$b key=${{ANTHROPIC_API_KEY:-none}} tok=${{ANTHROPIC_AUTH_TOKEN:-none}} agent=$MAIL_WRITER_AGENT\"\ngrep -q running {}\n", status_path(&t.dir).display())).unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        inst.newsletter.writer = Some(script.display().to_string());
        // SAFETY: test-only vars; the writer must never see them
        unsafe {
            std::env::set_var("ANTHROPIC_API_KEY", "sk-test");
            std::env::set_var("ANTHROPIC_AUTH_TOKEN", "tok-test");
        }
        assert!(run_writer(&inst, &t.dir, "x", &[], "gpt", Duration::from_secs(5)).unwrap_err().to_string().contains("unknown writer agent"));
        let r = run_writer(&inst, &t.dir, "Herbst-Auktion", &[], "opus", Duration::from_secs(20)).unwrap();
        assert_eq!(r["state"], "done", "{r}");
        assert_eq!(r["text"], "DRAFT:Herbst-Auktion key=none tok=none agent=opus");
        assert_eq!((writer_status(&t.dir)["state"].as_str(), writer_status(&t.dir)["agent"].as_str()), (Some("done"), Some("opus")));
        let slow = t.dir.join("slow.sh");
        std::fs::write(&slow, "#!/bin/sh\nsleep 5\necho late\n").unwrap();
        std::fs::set_permissions(&slow, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        inst.newsletter.writer = Some(slow.display().to_string());
        let r = run_writer(&inst, &t.dir, "x", &[], "", Duration::from_millis(300)).unwrap();
        assert!(r["error"].as_str().unwrap().contains("timed out"), "{r}");
        // Stop ends the run and the processes it started (its own group): the grandchild never writes its file
        let late = t.dir.join("late.txt");
        let stoppable = t.dir.join("stop.sh");
        std::fs::write(&stoppable, format!("#!/bin/sh\n(sleep 2; touch {}) &\nsleep 30\n", late.display())).unwrap();
        std::fs::set_permissions(&stoppable, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        inst.newsletter.writer = Some(stoppable.display().to_string());
        let (i2, d2) = (inst.clone(), t.dir.clone());
        let h = std::thread::spawn(move || run_writer(&i2, &d2, "x", &[], "qwen", Duration::from_secs(60)).unwrap());
        let t0 = Instant::now();
        while writer_status(&t.dir)["pid"].is_null() && t0.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(request_writer_stop(&t.dir));
        let r = h.join().unwrap();
        assert_eq!((r["state"].as_str(), r["agent"].as_str()), (Some("stopped"), Some("qwen")), "{r}");
        assert!(t0.elapsed() < Duration::from_secs(5), "Stop does not wait for the run");
        std::thread::sleep(Duration::from_millis(2500));
        assert!(!late.exists(), "the writer's children end with it");
        assert!(!request_writer_stop(&t.dir), "nothing running → nothing to stop");
        // a running status no run of this process holds (the server restarted mid-run) reads as an error
        write_status(&t.dir, &json!({"state": "running", "agent": "opus", "started_epoch": epoch_s(), "pid": 1})).unwrap();
        assert_eq!((writer_status(&t.dir)["state"].as_str(), request_writer_stop(&t.dir)), (Some("error"), false));
        // a failed agent reports its own words, even when it prints them on stdout (claude -p: an expired login)
        let fail = t.dir.join("fail.sh");
        std::fs::write(&fail, "#!/bin/sh\necho 'Failed to authenticate: OAuth session expired and could not be refreshed'\nexit 1\n").unwrap();
        std::fs::set_permissions(&fail, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        inst.newsletter.writer = Some(fail.display().to_string());
        let r = run_writer(&inst, &t.dir, "x", &[], "", Duration::from_secs(10)).unwrap();
        assert_eq!((r["state"].as_str(), r["error"].as_str()), (Some("error"), Some("Failed to authenticate: OAuth session expired and could not be refreshed")));
        assert_eq!(writer_error(Some(2), "", " \n"), "writer exited 2 with no output");
        assert_eq!(clean_draft("```text\nHallo\n```"), "Hallo");
        // the writer's first line is the subject; a draft without one keeps its text whole
        assert_eq!(split_subject("Betreff: „Neu aus Italien“\n\nLiebe Freunde,\n\nGrüße"), (Some("Neu aus Italien".into()), "Liebe Freunde,\n\nGrüße".into()));
        assert_eq!(split_subject("subject: Autumn\nHello"), (Some("Autumn".into()), "Hello".into()));
        assert_eq!(split_subject("Liebe Freunde,\nBetreff: x"), (None, "Liebe Freunde,\nBetreff: x".into()));
        let subj = t.dir.join("subj.sh");
        std::fs::write(&subj, "#!/bin/sh\nprintf 'Betreff: Winter\\n\\nLiebe Freunde,\\nneu.\\n'\n").unwrap();
        std::fs::set_permissions(&subj, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        inst.newsletter.writer = Some(subj.display().to_string());
        let r = run_writer(&inst, &t.dir, "x", &[], "", Duration::from_secs(10)).unwrap();
        assert_eq!((r["subject"].as_str(), r["text"].as_str()), (Some("Winter"), Some("Liebe Freunde,\nneu.")), "{r}");
        // a skill writer: claude -p with the prompt on stdin, run in the skill's project root
        std::fs::create_dir_all(t.dir.join("proj/.claude/skills/gn")).unwrap();
        let skill = t.dir.join("proj/.claude/skills/gn/SKILL.md");
        std::fs::write(&skill, "x").unwrap();
        let dir = t.dir.join("run");
        let run = writer_command(&skill.display().to_string(), "Herbst", agent("sonnet").unwrap(), &dir).unwrap();
        assert!(run.cmd.get_program().to_string_lossy().ends_with("claude"));
        assert_eq!(run.cmd.get_args().collect::<Vec<_>>(), vec!["-p", "--dangerously-skip-permissions", "--model", "claude-sonnet-5-5"]);
        assert_eq!(run.cmd.get_current_dir(), Some(t.dir.join("proj").as_path()));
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
        std::fs::create_dir_all(t.dir.join("thumbs")).unwrap();
        std::fs::write(t.dir.join("thumbs").join(format!("{}_640.jpg", "ab".repeat(32))), b"\xff\xd8JPEG").unwrap();
        // the pick: saved, repeats and unknown ids dropped, order kept
        t.db.write(|c| save_featured(c, &[7, 3])).unwrap();
        assert_eq!(t.db.read(featured_ids).unwrap(), vec![7, 3]);
        assert!(t.db.write(|c| save_featured(c, &[1; 9])).is_err());
        let feats = t.db.read(|c| load_features(c, &inst, &t.dir, &[7, 3, 7, 500])).unwrap();
        assert_eq!(feats.iter().map(|f| f.item.id).collect::<Vec<_>>(), vec![7, 3]);
        assert_eq!((feats[0].jpeg.as_deref(), feats[1].jpeg.as_deref()), (Some(&b"\xff\xd8JPEG"[..]), None));
        let ov = t.db.read(|c| overview(c, &inst, &t.dir)).unwrap();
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
        assert!(t.db.read(|c| overview(c, &plain, &t.dir)).unwrap()["featured"].is_null());
    }
}
