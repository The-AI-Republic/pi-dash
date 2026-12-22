-- Forward port of Django db/0184_paused_state_is_hidden.py (NEWPIDASH-417).
--
-- Pre-decision Django-authored tail (NEWPIDASH-380): the migrator applies
-- this file on fresh databases, imports the Django row without running it
-- on adopted databases, and stamps the Django row after applying it.
-- IF NOT EXISTS keeps the DDL idempotent; the resulting column is identical
-- to Django's (boolean DEFAULT false NOT NULL).
ALTER TABLE "states" ADD COLUMN IF NOT EXISTS "is_hidden" boolean DEFAULT false NOT NULL;

-- Data back-fill mirroring the migration's RunPython
-- (backfill_paused_and_hide_todo): one Paused state per project, skipping
-- projects that already have a live one (the live name-per-project
-- uniqueness is respected), then hide every live Todo state, triage group
-- included. (The RunPython reads through the migration's historical
-- model, whose manager is plain — the default manager's triage/hidden
-- exclusions do not apply there — so every live Todo is hidden.
-- Verified head-to-head against Django on a fixture database.)
-- Re-running inserts nothing new.
--
-- Ids are deterministic (md5 of a constant plus the project id) rather
-- than random: a port file is static SQL with no client to mint uuids,
-- and determinism keeps the back-fill idempotent and testable. Fresh
-- installs have no projects, so the back-fill inserts nothing there —
-- exactly like Django's own fresh migrate.
INSERT INTO "states"
  (created_at, updated_at, id, name, description, color, slug,
   created_by_id, project_id, updated_by_id, workspace_id,
   sequence, "group", "default", external_id, external_source,
   is_triage, is_hidden, deleted_at)
SELECT now(), now(),
  (md5('paused-state|' || p.id::text))::uuid,
  'Paused', '', '#DC2626', '',
  NULL, p.id, NULL, p.workspace_id,
  30000.0, 'unstarted', false, NULL, NULL,
  false, false, NULL
FROM projects p
WHERE NOT EXISTS (
  SELECT 1 FROM states s
  WHERE s.name = 'Paused' AND s.project_id = p.id AND s.deleted_at IS NULL
);
UPDATE states SET is_hidden = true
WHERE name = 'Todo' AND deleted_at IS NULL;
