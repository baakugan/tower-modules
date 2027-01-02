//! `dossier` as a data table the module provisions on its own `dossier` table (ADR 0063 amendment, plan 467).
//! Its own test binary: the registry is process-wide and these tests rebuild its data tables.

use mod_dossier::{DOSSIER, DossierInstance, DossierModule, ID, Lang, tables, tools};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex, MutexGuard};
use tower_core::dyn_schema as ds;
use tower_core::module::{Module, init_registry};
use tower_core::schema::registry;
use tower_core::testkit::TempDb;
use tower_core::{Db, Kind, write};

/// The tests take turns (one registry); the process runs the private (English) instance.
fn lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    let g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mods: Vec<Arc<dyn Module>> = vec![Arc::new(DossierModule::new(DossierInstance::private()))];
    init_registry(&mods).unwrap();
    g
}

fn n(c: &Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn rev(db: &Db) -> String {
    db.read(|c| Ok(c.query_row("SELECT value FROM meta WHERE key = 'schema_rev'", [], |r| r.get(0))?)).unwrap()
}

/// The cover the old `cover` formula showed: the first decodable picture of `dossier_images`.
const OLD_COVER: &str = "SELECT d.id, (SELECT f.sha256 || '.' || f.ext FROM dossier_images di JOIN files f ON f.id = di.file_id \
     WHERE di.dossier_id = d.id AND f.width IS NOT NULL ORDER BY di.position, di.id LIMIT 1) FROM dossier d ORDER BY d.id";

fn covers(c: &Connection, sql: &str) -> Vec<(i64, Option<String>)> {
    c.prepare(sql).unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<rusqlite::Result<_>>().unwrap()
}

/// A database from before plan 467: `dossier` a module entity (no `_entities` row), its pictures in `dossier_images`
/// (several per dossier, out of order, one undecodable first), a parent chain, facts, events, documents, a board
/// without preview, a gallery on the cover, and a `kind` option of the user's.
fn old_db(path: &std::path::Path) {
    let c = Connection::open(path).unwrap();
    let id: i64 = n(&c, "SELECT id FROM _entities WHERE key = 'dossier'");
    c.execute_batch(&format!(
        "DROP TABLE u_{id}_images;
         DELETE FROM _fields WHERE entity_id = {id};
         DELETE FROM _entities WHERE id = {id};
         DELETE FROM _migrations WHERE module = 'dossier' AND name = '005_images_to_strip';
         {old_images}
         DELETE FROM views WHERE entity = 'dossier';
         INSERT INTO views (entity, name, type, config, created_at, updated_at) VALUES
           ('dossier', 'By kind', 'board', '{{\"board_by\":\"kind\"}}', '', ''),
           ('dossier', 'Gallery', 'gallery', '{{\"preview\":\"cover\"}}', '', ''),
           ('dossier', 'All', 'table', '{{}}', '', '');
         INSERT INTO prop_options (entity, field, name, color, position) VALUES ('dossier', 'kind', 'vehicle', 'red', 9);
         INSERT INTO dossier (id, created_at, updated_at, name, slug, kind, parent_row, opens, note_md) VALUES
           (1, '2026-01-01', '2026-01-02', 'Philip', 'philip', 'person', NULL, NULL, '# Philip'),
           (2, '2026-01-01', '2026-01-01', 'Quintlabs', 'quintlabs', 'company', 1, NULL, ''),
           (3, '2026-01-01', '2026-01-01', 'Hardware', 'hardware', 'device', 2, '#e=parts', '');
         INSERT INTO files (id, sha256, ext, mime, bytes, width, created_at) VALUES
           (1, 's1', 'pdf', 'application/pdf', 1, NULL, 'x'), (2, 's2', 'jpg', 'image/jpeg', 1, NULL, 'x'),
           (3, 's3', 'jpg', 'image/jpeg', 1, 10, 'x'), (4, 's4', 'png', 'image/png', 1, 10, 'x'), (5, 's5', 'webp', 'image/webp', 1, 10, 'x');
         INSERT INTO dossier_images (id, dossier_id, file_id, position, alt, created_at) VALUES
           (10, 1, 3, 1, 'second', 'x'), (11, 1, 4, 0, 'first', 'x'), (12, 1, 5, 2, NULL, 'x'),
           (13, 2, 2, 0, 'broken', 'x'), (14, 2, 5, 0, NULL, 'x'), (15, 2, 3, 1, NULL, 'x');
         INSERT INTO documents (entity, row_id, file_id, name, position, created_at) VALUES ('dossier', 1, 1, 'pass.pdf', 0, 'x');
         INSERT INTO dossier_fact (created_at, updated_at, value, dossier_row, key_row, valid_from)
           SELECT 'x', 'x', 'a@example.com', 1, id, '2026-01-01' FROM dossier_key WHERE key = 'email';
         INSERT INTO dossier_event (created_at, updated_at, title, dossier_row, at, type) VALUES ('x', 'x', 'Moved in', 1, '2026-05-01', 'note');",
        old_images = include_str!("../migrations/004_images.sql"),
    ))
    .unwrap();
}

fn ch(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

#[test]
fn dossier_is_a_provisioned_table_with_its_pictures_moved() {
    let _g = lock();
    let (db, path, _dir) = TempDb::new("dossier-provisioned").into_parts();
    drop(db);
    let inst = DossierInstance::private();
    old_db(&path);
    // what the old code showed: the MCP page of each dossier, the covers, the pictures in their order
    let (before_pages, before_covers, before_imgs) = {
        let c = Connection::open(&path).unwrap();
        let pages: Vec<Value> = ["philip", "quintlabs", "hardware"].iter().map(|s| tools::dossier(&c, &inst, &json!({"entity": s})).unwrap()).collect();
        let imgs: Vec<(i64, i64, i64, i64, Option<String>)> = c
            .prepare("SELECT id, dossier_id, file_id, position, alt FROM dossier_images ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        (pages, covers(&c, OLD_COVER), imgs)
    };
    assert_eq!(before_covers, [(1, Some("s4.png".into())), (2, Some("s5.webp".into())), (3, None)]);

    let db = Db::open(&path).unwrap();
    let e = registry().get(DOSSIER).unwrap();
    assert_eq!((e.owner.as_deref(), e.table.as_str(), e.tool_args.clone()), (Some(ID), "dossier", vec!["entity".to_string()]));
    let (strip, owner) = e.image_table.clone().unwrap();
    assert_eq!(owner, "row_id");
    for k in ["name", "slug", "kind", "opens"] {
        let f = e.field(k).unwrap_or_else(|| panic!("{k}"));
        assert_eq!((f.owner.as_deref(), f.locked), (Some(ID), true), "{k} is the module's, locked");
    }
    for k in ["created", "edited"] {
        let f = e.field(k).unwrap();
        assert_eq!((f.owner.as_deref(), f.locked), (None, false), "{k} is the user's");
    }
    for k in ["parent", "children", "facts", "events", "last_event"] {
        let f = e.field(k).unwrap_or_else(|| panic!("{k}"));
        assert_eq!((f.owner.as_deref(), f.locked), (Some(ID), true), "{k} is a code field");
    }
    let labels: Vec<&str> = ["name", "slug", "kind", "opens", "parent", "created"].iter().map(|k| e.field(k).unwrap().label.as_str()).collect();
    assert_eq!(labels, ["Name", "Slug", "Kind", "Opens", "Parent", "Created"]);
    assert_eq!((e.field("kind").unwrap().kind, e.field("cover").unwrap().kind), (Kind::Select, Kind::Image));

    db.read(|c| {
        // the pictures: same ids, rows, files, positions and alt texts; the old table gone; the move recorded
        let imgs: Vec<(i64, i64, i64, i64, Option<String>)> = c
            .prepare(&format!("SELECT id, row_id, file_id, position, alt FROM {strip} ORDER BY id"))?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
            .collect::<rusqlite::Result<_>>()?;
        assert_eq!(imgs, before_imgs);
        assert_eq!(n(c, "SELECT COUNT(*) FROM sqlite_master WHERE name = 'dossier_images'"), 0);
        assert_eq!(n(c, "SELECT COUNT(*) FROM _migrations WHERE module = 'dossier' AND name = '005_images_to_strip'"), 1);
        // the kernel cover is the old cover
        assert_eq!(covers(c, &format!("SELECT d.id, (SELECT {} FROM dossier t WHERE t.id = d.id) FROM dossier d ORDER BY d.id", e.field("cover").unwrap().expr)), before_covers);
        // views: the board without preview gets none, the gallery keeps its cover, the table is untouched
        let views: Vec<(String, String)> =
            c.prepare("SELECT name, config FROM views WHERE entity = 'dossier' ORDER BY id")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        assert_eq!(views, [("By kind".into(), r#"{"board_by":"kind","preview":"none"}"#.into()), ("Gallery".into(), r#"{"preview":"cover"}"#.into()), ("All".into(), "{}".into())]);
        // the options the DB had stay (the user's included), none seeded over them
        let opts: Vec<String> =
            c.prepare("SELECT name FROM prop_options WHERE entity = 'dossier' AND field = 'kind' ORDER BY position")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        assert_eq!(opts.len(), mod_dossier::KINDS.len() + 1);
        // the MCP page reads as before
        let after: Vec<Value> = ["philip", "quintlabs", "hardware"].iter().map(|s| tools::dossier(c, &inst, &json!({"entity": s})).unwrap()).collect();
        assert_eq!(after, before_pages);
        Ok(())
    })
    .unwrap();
    let row = db.read(|c| tower_core::query::get_row(c, &e, 3)).unwrap().unwrap();
    assert_eq!((row["values"]["opens"].clone(), row["values"]["parent"].clone()), (json!("#e=parts"), json!([{"id": 2, "t": "Quintlabs"}])));
    assert_eq!(db.read(|c| tower_core::query::get_row(c, &e, 1)).unwrap().unwrap()["values"]["children"], json!([{"id": 2, "t": "Quintlabs"}]));

    // the rules still hold on the data table
    let err = db.write(|c| write::update(c, "test", DOSSIER, 2, None, &ch(json!({"slug": "ql"})))).unwrap_err().to_string();
    assert!(err.contains("slug is fixed after create"), "{err}");
    let err = db.write(|c| write::update(c, "test", DOSSIER, 1, None, &ch(json!({"parent": [3]})))).unwrap_err().to_string();
    assert!(err.contains("cycle"), "{err}");
    // a user property never takes the parent's column
    let (k, _) = db.write(|c| ds::add_field(c, "test", DOSSIER, &ds::NewProp::new("Parent row", Kind::Text))).unwrap();
    assert_ne!(k, "parent_row");
    // the module's fields and the table refuse what would break the module
    let err = db.write(|c| ds::trash_field(c, "test", DOSSIER, "slug")).unwrap_err().to_string();
    assert!(err.contains("owned by module dossier"), "{err}");
    let err = db.write(|c| ds::trash_field(c, "test", DOSSIER, "parent")).unwrap_err().to_string();
    assert!(err.contains("owned by module dossier"), "{err}");
    let err = db.write(|c| ds::trash_entity(c, "test", DOSSIER)).unwrap_err().to_string();
    assert!(err.contains("provisioned by module dossier"), "{err}");

    // a deleted option stays deleted; a second open changes nothing
    db.write(|c| Ok(c.execute("DELETE FROM prop_options WHERE entity = 'dossier' AND field = 'kind' AND name = 'animal'", [])?)).unwrap();
    let r = rev(&db);
    drop(db);
    let db = Db::open(&path).unwrap();
    assert_eq!(rev(&db), r, "a second open changes nothing");
    let animal: Option<i64> = db
        .read(|c| Ok(c.query_row("SELECT 1 FROM prop_options WHERE entity = 'dossier' AND field = 'kind' AND name = 'animal'", [], |r| r.get(0)).optional()?))
        .unwrap();
    assert_eq!(animal, None, "the deleted option is not seeded again");
}

#[test]
fn fresh_db_gets_an_empty_strip_and_seeded_kinds() {
    let _g = lock();
    let t = TempDb::new("dossier-fresh");
    t.db.read(|c| {
        assert_eq!(n(c, "SELECT COUNT(*) FROM sqlite_master WHERE name = 'dossier_images'"), 0, "004 made it, 005 dropped it");
        assert_eq!(n(c, "SELECT COUNT(*) FROM _migrations WHERE module = 'dossier' AND name = '005_images_to_strip'"), 1);
        let opts: Vec<(String, String)> = c
            .prepare("SELECT name, color FROM prop_options WHERE entity = 'dossier' AND field = 'kind' ORDER BY position")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        assert_eq!(opts.iter().map(|o| o.0.as_str()).collect::<Vec<_>>(), mod_dossier::KINDS);
        assert_eq!(opts[0].1, "blue");
        Ok(())
    })
    .unwrap();
    let (strip, _) = registry().get(DOSSIER).unwrap().image_table.clone().unwrap();
    assert_eq!(t.db.read(|c| Ok(n(c, &format!("SELECT COUNT(*) FROM {strip}")))).unwrap(), 0);
}

/// The German instance provisions the same table with German labels (zwerk).
#[test]
fn german_instance_labels() {
    let _g = lock();
    let t = TempDb::new("dossier-de");
    t.db
        .write(|c| {
            c.execute_batch("DELETE FROM _fields WHERE entity_id = (SELECT id FROM _entities WHERE key = 'dossier'); DELETE FROM _entities WHERE key = 'dossier';")?;
            let tx = c.unchecked_transaction()?;
            assert!(ds::provision(&tx, ID, tables(Lang::De))?);
            let labels: Vec<(String, String)> = tx
                .prepare("SELECT f.key, f.label FROM _fields f JOIN _entities e ON e.id = f.entity_id WHERE e.key = 'dossier' ORDER BY f.position")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let want = [("name", "Name"), ("slug", "Kürzel"), ("kind", "Art"), ("opens", "Öffnet"), ("created", "Erstellt"), ("edited", "Bearbeitet")];
            assert_eq!(labels, want.map(|(k, l)| (k.to_string(), l.to_string())));
            tx.rollback()?;
            Ok(())
        })
        .unwrap();
    let code: Vec<(&str, &str)> = (tables(Lang::De)[0].computed)().iter().map(|f| (f.key, f.label)).collect();
    assert_eq!(code, [("parent", "Übergeordnet"), ("children", "Untergeordnet"), ("facts", "Aktuelle Fakten"), ("events", "Ereignisse"), ("last_event", "Letztes Ereignis")]);
    assert_eq!(tables(Lang::De)[0].tool_args, ["entity"]);
}
