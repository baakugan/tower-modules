//! mod-lab — 🎨 Image Lab, the app frontend of the machine-wide lab engine (ADR 0066).
//!
//! One daemon on the machine (`tower-labd`, crate `lab-engine`) runs every Image Lab job; each app mounts
//! this crate as its thin frontend: it resolves **subjects** (any row of an entity with an image strip, or
//! with image documents — [`subjects`]), applies results back to that row through the kernel's generic image
//! writes ([`apply`]), proxies `/api/m/lab/*` to labd with the app and the user filled in ([`proxy`]), carries
//! the MCP tools ([`mcp`]), the one persistent page `#lab` (`ui/lab.js`) and the one-shot import of the old
//! per-app run table ([`legacy`]). Nothing here starts, stops or talks to an engine.
//!
//! App-neutral: no app, entity or business word lives in this crate (the purity rule of the shared crates);
//! an app-only extra on a result (a colour variant of a row, …) is a [`SubjectAction`] the app registers.
//!
//! Decisions: tw-doc/decisions/0066-one-lab-engine-daemon-subject-agnostic-runs.md (supersedes 0026 §4–5,
//! amends 0037) · recipe: tw-doc/platform/new-module.md.

pub mod apply;
pub mod legacy;
mod mcp;
#[cfg(feature = "web")]
mod proxy;
pub mod runs;
pub mod subjects;

use lab_engine::client::{ClientError, LabClient};
use lab_engine::wire::{Coded, Run};
use serde_json::Value;
use std::sync::{Arc, OnceLock};
use tower_core::module::{ActionKind, ActionScope, McpTool, Module, RowAction, UiCss};
use tower_core::Migration;

/// Stable module id: URL segment `/api/m/lab`, `_migrations.module`, `ui.registerModule({id})`, page `#lab`.
pub const ID: &str = "lab";

/// labd's loopback address when the app sets no `<PREFIX>_LAB_URL`.
pub const DEFAULT_LAB_URL: &str = "http://127.0.0.1:8790";

/// The two doors into the lab from any row with images: the row (or the lightbox image) and a table selection.
/// `entity: "*"` = every entity with an image strip, data tables included; the kernel hides them where
/// `has_images` does not hold. UI handler keys = action ids.
pub const ROW_ACTIONS: &[RowAction] = &[
    RowAction {
        id: "lab",
        module: ID,
        entity: RowAction::ANY_IMAGED,
        scope: ActionScope::Row,
        icon: "🎨",
        label: "Image Lab",
        title: "Image Lab",
        kind: ActionKind::Ui,
        target: "lab-open",
        permission: None,
        visible_if: Some("live,has_images"),
        group: false,
        hidden: false,
        params: &[],
    },
    RowAction {
        id: "lab-set",
        module: ID,
        entity: RowAction::ANY_IMAGED,
        scope: ActionScope::Selection,
        icon: "🎨",
        label: "Image Lab ({n})",
        title: "Image Lab",
        kind: ActionKind::Ui,
        target: "lab-open-set",
        permission: None,
        visible_if: Some("live,has_images"),
        group: false,
        hidden: false,
        params: &[],
    },
];

/// A finished run handed to a [`SubjectAction`]: the run as labd reports it and its primary output as the
/// JPEG a row stores (flattened on white).
pub struct RunOut {
    pub run: Run,
    pub bytes: Vec<u8>,
}

/// Who asks: the audit-log actor, and the signed-in user whose entity gate applies (ADR 0052 §5: an entity
/// of a module the user may not see answers like a missing one, `subject_gone`). An MCP session has no
/// user — the kernel's MCP tools do not gate entities either.
#[derive(Debug, Clone, Copy)]
pub struct Caller<'a> {
    pub actor: &'a str,
    pub user: Option<&'a str>,
}

impl<'a> Caller<'a> {
    /// A signed-in user of the web UI: actor and gate.
    pub fn user(name: &'a str) -> Self {
        Caller { actor: name, user: Some(name) }
    }
    /// An MCP session (`mcp:<role>`): ungated.
    pub fn mcp(actor: &'a str) -> Self {
        Caller { actor, user: None }
    }
    /// May this caller see `entity`?
    pub fn sees(&self, c: &rusqlite::Connection, entity: &str) -> bool {
        self.user.is_none_or(|u| tower_core::module::entity_permitted(c, u, entity))
    }
    /// `subject_gone` unless this caller may see `entity`.
    pub fn gate(&self, c: &rusqlite::Connection, entity: &str) -> anyhow::Result<()> {
        if self.sees(c, entity) { Ok(()) } else { Err(CodedError::bare("subject_gone")) }
    }
}

/// An app-registered extra on a finished run whose subject is a row of `entity` (e.g. a new row made from
/// the result). `run` writes inside its own transaction / undo batch and returns a JSON object; when it
/// carries `{"entity", "id", "batch"}` the HTTP route emits the live refresh and the page offers the undo
/// step and opens that record. Errors may carry a [`CodedError`] (rendered as `lab.err.<code>`).
#[derive(Clone, Copy)]
pub struct SubjectAction {
    /// Stable id; the URL segment of `POST /api/m/lab/runs/{run}/action/{id}` and MCP `lab_action {action}`.
    pub id: &'static str,
    /// The subject entity this action is offered on.
    pub entity: &'static str,
    /// i18n key of the button label.
    pub label_key: &'static str,
    /// The tools whose results it is offered on (e.g. `&["umfaerben"]`); empty = every tool.
    pub tools: &'static [&'static str],
    /// `(db, data dir, actor, run, args)` → result object; `args` = the caller's JSON object (`{}` when none).
    pub run: fn(&tower_core::Db, &std::path::Path, &str, &RunOut, &Value) -> anyhow::Result<Value>,
}

/// One app's configuration of the module.
#[derive(Clone, Copy)]
pub struct LabInstance {
    /// The app's name (`run.app` at labd; pipette tokens `@<app>/<entity>:<id>`).
    pub app: &'static str,
    /// Env prefix of the one switch this crate reads: `<PREFIX>_LAB_URL` (default [`DEFAULT_LAB_URL`]).
    pub env_prefix: &'static str,
    /// Permission a user needs to see Image Lab at all (ADR 0052 §3); `None` = everyone.
    pub permission: Option<&'static str>,
    /// The app's extras on finished runs.
    pub subject_actions: &'static [SubjectAction],
}

impl LabInstance {
    /// labd's base URL for this app: `<PREFIX>_LAB_URL`, else [`DEFAULT_LAB_URL`].
    pub fn lab_url(&self) -> String {
        std::env::var(format!("{}_LAB_URL", self.env_prefix)).ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| DEFAULT_LAB_URL.to_string())
    }
    pub fn client(&self) -> LabClient {
        LabClient::new(&self.lab_url())
    }
    /// Run the subject action `id` with `args` on a finished run: the caller must see the run's subject
    /// entity (`subject_gone` otherwise), the action must be declared for it (plain error naming the
    /// available ones otherwise) and offered for the run's tool (code `tool_input_mismatch` otherwise).
    pub fn run_action(&self, db: &tower_core::Db, data: &std::path::Path, who: Caller, id: &str, out: &RunOut, args: &Value) -> anyhow::Result<Value> {
        let entity = out.run.subject.as_ref().map(|s| s.entity.as_str()).unwrap_or_default();
        anyhow::ensure!(args.is_object(), "action args must be a JSON object");
        db.read(|c| who.gate(c, entity))?;
        let a = self.subject_actions.iter().find(|a| a.id == id && a.entity == entity).ok_or_else(|| {
            let have: Vec<&str> = self.subject_actions.iter().filter(|x| x.entity == entity).map(|x| x.id).collect();
            anyhow::anyhow!("no action '{id}' on {entity} runs (available: {})", if have.is_empty() { "none".to_string() } else { have.join(", ") })
        })?;
        if !a.offered_for(&out.run.tool) {
            return Err(CodedError::bare("tool_input_mismatch").context(format!("action '{id}' is offered only on runs of: {}", a.tools.join(", "))));
        }
        (a.run)(db, data, who.actor, out, args)
    }
}

impl SubjectAction {
    /// Is the action offered on a result of `tool`?
    pub fn offered_for(&self, tool: &str) -> bool {
        self.tools.is_empty() || self.tools.contains(&tool)
    }
}

/// The instance this process mounted — the MCP tools are plain fn pointers and read it from here.
static INSTANCE: OnceLock<LabInstance> = OnceLock::new();

pub(crate) fn instance() -> anyhow::Result<&'static LabInstance> {
    INSTANCE.get().ok_or_else(|| anyhow::anyhow!("Image Lab module is not mounted"))
}

/// A lab error with a code from `lab_engine::codes` and its args: the UI renders `lab.err.<code>`.
#[derive(Debug, Clone)]
pub struct CodedError(pub Coded);

impl CodedError {
    pub fn err(code: &str, args: Value) -> anyhow::Error {
        anyhow::Error::new(CodedError(Coded::new(code, args)))
    }
    pub fn bare(code: &str) -> anyhow::Error {
        anyhow::Error::new(CodedError(Coded::bare(code)))
    }
}

impl std::fmt::Display for CodedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0.args {
            Value::Object(m) if m.is_empty() => write!(f, "{}", self.0.code),
            Value::Null => write!(f, "{}", self.0.code),
            a => write!(f, "{} {a}", self.0.code),
        }
    }
}

impl std::error::Error for CodedError {}

/// A labd client failure as a lab error: labd's own code, or `engine_unreachable`.
pub(crate) fn lab_err(e: ClientError) -> anyhow::Error {
    match e {
        ClientError::Api(a) => anyhow::Error::new(CodedError(a.error)),
        ClientError::Unreachable(m) => {
            tracing::warn!("lab: engine unreachable: {m}");
            CodedError::bare("engine_unreachable")
        }
    }
}

/// Run an async labd call from sync code (the MCP tools, a startup thread): its own current-thread runtime
/// on a scoped thread, so it works whether or not the caller sits inside a runtime.
pub(crate) fn block<T: Send>(f: impl Future<Output = T> + Send) -> T {
    std::thread::scope(|s| {
        s.spawn(|| tokio::runtime::Builder::new_current_thread().enable_all().build().expect("lab runtime").block_on(f))
            .join()
            .expect("lab call thread")
    })
}

/// The module: `LabModule::new(LabInstance { … })` in the app's server and MCP module lists.
pub struct LabModule {
    pub inst: Arc<LabInstance>,
}

impl LabModule {
    pub fn new(inst: LabInstance) -> LabModule {
        let _ = INSTANCE.set(inst);
        LabModule { inst: Arc::new(inst) }
    }
}

impl Module for LabModule {
    fn id(&self) -> &'static str {
        ID
    }
    fn label(&self) -> &'static str {
        "Image Lab"
    }
    fn permission(&self) -> Option<&'static str> {
        self.inst.permission
    }
    fn pages(&self) -> &'static [&'static str] {
        &[ID]
    }
    fn crate_dir(&self) -> Option<&'static str> {
        Some("../tower-modules/crates/mod-lab")
    }
    /// The old per-app run table's migrations stay registered (existing DBs record them); [`legacy`] imports
    /// and drops the table at startup.
    fn migrations(&self) -> &'static [Migration] {
        legacy::MIGRATIONS
    }
    /// Mounted at `/api/m/lab`. Also the mount hook: the one-shot legacy import runs here (server only).
    #[cfg(feature = "web")]
    fn routes(&self, host: Arc<tower_core::module::Host>) -> Option<axum::Router> {
        Some(proxy::routes(host, self.inst.clone()))
    }
    fn row_actions(&self) -> &'static [RowAction] {
        ROW_ACTIONS
    }
    fn mcp_tools(&self) -> Vec<McpTool> {
        mcp::tools()
    }
    fn ui_js(&self) -> Option<&'static str> {
        Some(include_str!("../ui/lab.js"))
    }
    fn ui_css(&self) -> Option<UiCss> {
        Some(UiCss { prefix: "lab", css: include_str!("../ui/lab.css") })
    }
}

#[cfg(test)]
pub(crate) mod testkit;

#[cfg(test)]
mod instance_tests {
    use super::*;

    /// ADR 0060 §7: the module's UI (`ui_css()` under its prefix, `ui_js()`) passes the UI lint.
    #[test]
    fn ui_lint() {
        let m = LabModule::new(testkit::INST);
        if let Some(r) = tower_core::css_lint::report(m.id(), &tower_core::css_lint::lint_module(&m)) {
            panic!("UI lint (ADR 0060):\n{r}");
        }
        if let Some(r) = tower_core::css_lint::report(m.id(), &tower_core::js_lint::lint_js_keys(m.ui_js().unwrap_or(""))) {
            panic!("Key-listener lint (ADR 0068):\n{r}");
        }
    }

    /// The frontend reads one env var, `<PREFIX>_LAB_URL`, and falls back to labd's loopback port.
    #[test]
    fn lab_url_comes_from_the_app_prefix() {
        let inst = LabInstance { app: "a", env_prefix: "MODLAB_URL_TEST", permission: None, subject_actions: &[] };
        assert_eq!(inst.lab_url(), DEFAULT_LAB_URL);
        // SAFETY: this test alone reads or writes this variable.
        unsafe { std::env::set_var("MODLAB_URL_TEST_LAB_URL", "http://127.0.0.1:1") };
        assert_eq!(inst.lab_url(), "http://127.0.0.1:1");
        unsafe { std::env::remove_var("MODLAB_URL_TEST_LAB_URL") };
    }

    /// The kernel's `tower-web/ui/i18n.js` (found through this workspace's `tower-core` path dependency):
    /// both bundles.
    fn i18n_bundles() -> (String, String) {
        let ws = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let toml = std::fs::read_to_string(ws.join("Cargo.toml")).unwrap();
        let line = toml.lines().find(|l| l.trim_start().starts_with("tower-core = ")).expect("tower-core dependency");
        let path = line.split("path = \"").nth(1).and_then(|s| s.split('"').next()).expect("tower-core path");
        let js = std::fs::read_to_string(ws.join(path).join("../tower-web/ui/i18n.js")).unwrap();
        let de = js.split_once("\n  de: {").expect("de bundle").1.split_once("\n  en: {").expect("en bundle");
        let en = de.1.split_once("\n};").expect("end of I18N").0;
        (de.0.to_string(), en.to_string())
    }

    /// AC-12: every error and phase code of the lab engine has its message in both languages, and every
    /// arg the contract names appears as a `{placeholder}`.
    #[test]
    fn i18n_codes() {
        let (de, en) = i18n_bundles();
        let mut missing = Vec::new();
        for (lang, b) in [("de", &de), ("en", &en)] {
            let entry = |key: &str| b.split_once(&format!("'{key}': ")).map(|(_, r)| r.split_once("',").or_else(|| r.split_once("'\n")).map(|x| x.0).unwrap_or(r).to_string());
            for (kind, codes) in [("err", lab_engine::codes::ERRORS), ("phase", lab_engine::codes::PHASES)] {
                for c in codes {
                    let key = format!("lab.{kind}.{c}");
                    match entry(&key) {
                        None => missing.push(format!("{lang} {key}")),
                        Some(text) if kind == "err" => {
                            for a in lab_engine::codes::error_arg_keys(c) {
                                if !text.contains(&format!("{{{a}}}")) {
                                    missing.push(format!("{lang} {key}: no {{{a}}}"));
                                }
                            }
                        }
                        Some(_) => {}
                    }
                }
            }
        }
        assert!(missing.is_empty(), "lab i18n keys missing in tower-web/ui/i18n.js:\n{}", missing.join("\n"));
    }

    /// The two doors are wildcard actions shown only on live rows with images.
    #[test]
    fn row_actions_are_wildcards_on_rows_with_images() {
        assert_eq!(ROW_ACTIONS.iter().map(|a| a.id).collect::<Vec<_>>(), ["lab", "lab-set"]);
        for a in ROW_ACTIONS {
            assert_eq!(a.entity, RowAction::ANY_IMAGED);
            assert_eq!(a.visible_if, Some("live,has_images"));
        }
    }
}
