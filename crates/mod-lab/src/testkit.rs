//! Test fixtures: an app-neutral registry (this module + a gated module with two generic entities: `gadgets`
//! with an image strip, `notes` with documents only), a temp DB + file store removed on drop with a user who
//! may see everything and one who may not see the fixture module, and wire-run builders.

use lab_engine::wire::{Run, RunStatus, Subject};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use tower_core::module::{Module, init_registry};
use tower_core::schema::{Entity, Kind, col};
use tower_core::{Db, Migration, now, write};
use tower_files::Store;

use crate::{Caller, CodedError, LabInstance, LabModule, RunOut, SubjectAction};

pub const APP: &str = "app-a";
/// Role `*`: sees every entity.
pub const TESTER: Caller<'static> = Caller { actor: "tester", user: Some("tester") };
/// No role: the fixture module (permission `fixture`) is hidden from this user.
pub const GUEST: &str = "guest";

/// The lab code an error carries.
pub fn code(e: &anyhow::Error) -> Option<String> {
    e.downcast_ref::<CodedError>().map(|c| c.0.code.clone())
}

/// A subject action on gadgets: appends the result to the row as its own undo batch and answers its
/// `args.name` back.
fn stamp(db: &Db, data: &std::path::Path, actor: &str, out: &RunOut, args: &Value) -> anyhow::Result<Value> {
    let s = out.run.subject.clone().expect("subject");
    db.write(|c| {
        let tx = c.transaction()?;
        let b = write::new_batch(&tx, actor, "stamp")?;
        let st = Store::new(data).put(&tx, &out.bytes, Some("stamp.jpg"), None)?;
        write::add_row_image(&tx, b, actor, &s.entity, s.row, st.id, None)?;
        tx.commit()?;
        Ok(json!({"entity": s.entity, "id": s.row, "batch": b, "name": args["name"]}))
    })
}

pub static ACTIONS: [SubjectAction; 1] = [SubjectAction { id: "stamp", entity: "gadgets", label_key: "lab.tool.freisteller", tools: &["freisteller"], run: stamp }];
pub const INST: LabInstance = LabInstance { app: APP, env_prefix: "MODLAB_TEST", permission: None, subject_actions: &ACTIONS };

struct Rows;
const MIG: &[Migration] = &[Migration {
    name: "001_fixture",
    sql: "CREATE TABLE gadgets (id INTEGER PRIMARY KEY, version INTEGER NOT NULL DEFAULT 1, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
            deleted_at TEXT, name TEXT NOT NULL DEFAULT '');
          CREATE TABLE gadget_images (id INTEGER PRIMARY KEY, gadget_id INTEGER NOT NULL, file_id INTEGER NOT NULL,
            position INTEGER NOT NULL DEFAULT 0, alt TEXT, notion_block_id TEXT, created_at TEXT NOT NULL);
          CREATE TABLE notes (id INTEGER PRIMARY KEY, version INTEGER NOT NULL DEFAULT 1, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
            deleted_at TEXT, name TEXT NOT NULL DEFAULT '');",
}];
fn ents() -> &'static [Entity] {
    static E: OnceLock<Vec<Entity>> = OnceLock::new();
    E.get_or_init(|| {
        let e = |key, label, singular, table, images: Option<(&'static str, &'static str)>| Entity {
            key, label, singular, table, title_tpl: "{a}.name", title_field: "name", icon: "", fields: vec![col("name", "Name", Kind::Title)],
            has_images: images.is_some(), image_table: images, searchable: true, tool_args: &[], tip_fields: &[],
        };
        vec![e("gadgets", "Gadgets", "Gadget", "gadgets", Some(("gadget_images", "gadget_id"))), e("notes", "Notes", "Note", "notes", None)]
    })
}
impl Module for Rows {
    fn id(&self) -> &'static str {
        "fixture"
    }
    fn label(&self) -> &'static str {
        "Fixture"
    }
    fn entities(&self) -> &'static [Entity] {
        ents()
    }
    fn migrations(&self) -> &'static [Migration] {
        MIG
    }
    fn permission(&self) -> Option<&'static str> {
        Some("fixture")
    }
}

/// Register this module + the fixture module (idempotent, any thread).
pub fn init() {
    let mods: Vec<Arc<dyn Module>> = vec![Arc::new(LabModule::new(INST)), Arc::new(Rows)];
    init_registry(&mods).unwrap();
}

/// A tiny distinct PNG per seed.
pub fn png(seed: &[u8]) -> Vec<u8> {
    let d = Sha256::digest(seed);
    let img = image::RgbaImage::from_fn(2, 2, |x, y| image::Rgba([d[(x + 2 * y) as usize], d[4], d[5], 255]));
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Png).unwrap();
    buf.into_inner()
}

pub fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// A done run of this app on `entity #row` made from `source_sha`.
pub fn done_run(id: i64, entity: &str, row: i64, source_sha: &str) -> Run {
    Run {
        id,
        app: APP.into(),
        actor: "tester".into(),
        subject: Some(Subject { entity: entity.into(), row, label: "x".into() }),
        image_pos: 0,
        source_sha: source_sha.into(),
        tool: "freisteller".into(),
        engine: "echo".into(),
        recipe: "echo".into(),
        recipe_version: "1".into(),
        params: json!({}),
        status: RunStatus::Done,
        phase: None,
        error: None,
        outputs: vec![],
        group: None,
        from_run: None,
        attempts: 1,
        legacy_ref: None,
        created_at: now(),
        started_at: None,
        finished_at: None,
        deleted_at: None,
        readonly: false,
    }
}

/// A temp DB + file store (removed on drop).
pub struct Fixture {
    pub db: Arc<Db>,
    pub dir: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Fixture {
    pub fn new(tag: &str) -> Fixture {
        init();
        let dir = std::env::temp_dir().join(format!("mod-lab-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Db::open(&dir.join("t.db")).unwrap());
        db.write(|c| Ok(c.execute("INSERT INTO users (name, pw_hash, created_at, role) VALUES ('tester', '', '', '*'), (?1, '', '', '')", [GUEST])?)).unwrap();
        Fixture { db, dir }
    }

    fn row(&self, table: &str, name: &str) -> i64 {
        self.db
            .write(|c| {
                c.execute(&format!("INSERT INTO {table} (created_at, updated_at, name) VALUES (?1, ?1, ?2)"), rusqlite::params![now(), name])?;
                Ok(c.last_insert_rowid())
            })
            .unwrap()
    }

    /// A gadget with one strip picture per seed.
    pub fn gadget(&self, name: &str, pics: &[&[u8]]) -> i64 {
        let id = self.row("gadgets", name);
        let store = Store::new(&self.dir);
        self.db
            .write(|c| {
                for (i, p) in pics.iter().enumerate() {
                    let st = store.put(c, &png(p), None, None)?;
                    c.execute("INSERT INTO gadget_images (gadget_id, file_id, position, created_at) VALUES (?, ?, ?, ?)", rusqlite::params![id, st.id, i as i64, now()])?;
                }
                Ok(())
            })
            .unwrap();
        id
    }

    /// A note with image documents (`pics`) and PDF documents (`docs`).
    pub fn note(&self, name: &str, pics: &[&[u8]], docs: &[&[u8]]) -> i64 {
        let id = self.row("notes", name);
        let store = Store::new(&self.dir);
        self.db
            .write(|c| {
                let files: Vec<(Vec<u8>, &str)> = pics
                    .iter()
                    .map(|p| (png(p), "pic.png"))
                    .chain(docs.iter().map(|d| ([b"%PDF-1.4\n".as_slice(), d].concat(), "doc.pdf")))
                    .collect();
                for (i, (bytes, name)) in files.iter().enumerate() {
                    let st = store.put_document(c, bytes, Some(name))?;
                    c.execute(
                        "INSERT INTO documents (entity, row_id, file_id, name, position, created_at, created_by) VALUES ('notes', ?, ?, ?, ?, ?, 'tester')",
                        rusqlite::params![id, st.id, name, i as i64, now()],
                    )?;
                }
                Ok(())
            })
            .unwrap();
        id
    }

    /// An uploaded picture in the store; returns its sha.
    pub fn upload(&self, seed: &[u8]) -> String {
        let store = Store::new(&self.dir);
        self.db.write(|c| Ok(store.put(c, &png(seed), Some("up.png"), None)?.sha)).unwrap()
    }

    pub fn trash(&self, table: &str, id: i64) {
        self.db.write(|c| Ok(c.execute(&format!("UPDATE {table} SET deleted_at = ? WHERE id = ?"), rusqlite::params![now(), id])?)).unwrap();
    }

    /// The gadget's strip as file shas, in order.
    pub fn strip(&self, _entity: &str, id: i64) -> Vec<String> {
        self.db
            .read(|c| {
                let mut s = c.prepare("SELECT f.sha256 FROM gadget_images pi JOIN files f ON f.id = pi.file_id WHERE pi.gadget_id = ? ORDER BY pi.position, pi.id")?;
                Ok(s.query_map([id], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?)
            })
            .unwrap()
    }

    pub fn orig_name(&self, sha: &str) -> Option<String> {
        self.db.read(|c| Ok(c.query_row("SELECT orig_name FROM files WHERE sha256 = ?", [sha], |r| r.get(0))?)).unwrap()
    }

    pub fn documents(&self, entity: &str, id: i64) -> Vec<String> {
        self.db
            .read(|c| {
                let mut s = c.prepare("SELECT name FROM documents WHERE entity = ? AND row_id = ? AND deleted_at IS NULL AND name LIKE '%-lab-%' ORDER BY id")?;
                Ok(s.query_map(rusqlite::params![entity, id], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?)
            })
            .unwrap()
    }

    pub fn undo(&self, batch: i64) {
        self.db.write(|c| write::undo(c, "tester", batch).map(drop)).unwrap();
    }
}
