-- mod-mail 004: newsletter drafts + campaigns that continue across days. Append-only: never edit, add 005_….
-- A draft = one stored state of subject + text + pick. `writer` rows are what a writer returned (never changed);
-- `edit` rows are the operator's states (the newest live one is the working copy, autosaved in place; a save more
-- than 30 min after the row's last save forks a new row); `import` rows come from the old single template.
CREATE TABLE mail_nl_draft (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL,
    source      TEXT NOT NULL,              -- writer · edit · import
    agent       TEXT,                       -- writer rows: sonnet · opus · qwen
    brief       TEXT,                       -- writer rows: the brief as typed
    subject     TEXT NOT NULL DEFAULT '',
    subjects    TEXT NOT NULL DEFAULT '[]', -- subject candidates, best first (JSON string list)
    text        TEXT NOT NULL DEFAULT '',
    featured    TEXT NOT NULL DEFAULT '[]', -- picked item ids in grid order (JSON)
    parent_id   INTEGER,                    -- edit rows: the draft it was taken from
    deleted_at  TEXT                        -- soft delete (undo); purged 30 days later
);
CREATE INDEX ix_mail_nl_draft_live ON mail_nl_draft (deleted_at, updated_at);

-- A campaign continues across days: `waiting` until resume_at (a quota); `done` = list progress of the current
-- pass; `featured` = the items as sent ([{item, url}]) so every later pass mails the identical newsletter.
ALTER TABLE mail_nl_campaign ADD COLUMN featured TEXT NOT NULL DEFAULT '[]';
ALTER TABLE mail_nl_campaign ADD COLUMN done INTEGER NOT NULL DEFAULT 0;
ALTER TABLE mail_nl_campaign ADD COLUMN resume_at TEXT;
-- a row still `running` belongs to a process from before this update: never resume it on its own
UPDATE mail_nl_campaign SET state = 'stopped',
       finished_at = COALESCE(finished_at, strftime('%Y-%m-%dT%H:%M:%S', 'now', 'localtime')),
       note = TRIM(COALESCE(note || ' · ', '') || 'interrupted before the update (004)')
 WHERE state = 'running';

-- the old single template → drafts: its previous text as an `import` row, the saved text + subject + pick as
-- the working copy (`edit`); then the old stores go
INSERT INTO mail_nl_draft (created_at, updated_at, source, text)
SELECT COALESCE(updated_at, strftime('%Y-%m-%dT%H:%M:%S', 'now', 'localtime')),
       COALESCE(updated_at, strftime('%Y-%m-%dT%H:%M:%S', 'now', 'localtime')), 'import', prev_text
  FROM mail_template WHERE kind = 'newsletter' AND name = 'newsletter' AND TRIM(COALESCE(prev_text, '')) <> '';
INSERT INTO mail_nl_draft (created_at, updated_at, source, subject, text, featured)
SELECT n, n, 'edit',
       COALESCE((SELECT value FROM mail_setting WHERE key = 'newsletter_subject'), ''),
       COALESCE((SELECT text FROM mail_template WHERE kind = 'newsletter' AND name = 'newsletter'), ''),
       COALESCE((SELECT value FROM mail_setting WHERE key = 'newsletter_featured'), '[]')
  FROM (SELECT strftime('%Y-%m-%dT%H:%M:%S', 'now', 'localtime') AS n)
 WHERE EXISTS (SELECT 1 FROM mail_template WHERE kind = 'newsletter' AND name = 'newsletter')
    OR EXISTS (SELECT 1 FROM mail_setting WHERE key IN ('newsletter_subject', 'newsletter_featured'));
DELETE FROM mail_setting WHERE key IN ('newsletter_subject', 'newsletter_featured');
DELETE FROM mail_template WHERE kind = 'newsletter';