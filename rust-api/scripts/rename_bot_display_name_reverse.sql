-- NEWPIDASH-456 rollback (manual).
--
-- Undoes the native migration rust/0003_agent_display_name_open_dash, which
-- renames the reserved agent system user's display name "Pi Dash Bot" to
-- "Open Dash Bot" on deploy. Migrations are forward-only, so this script is
-- the way back: run by a person only if that rename must be rolled back,
-- test first, then prod, never from CI. Row selection is display_name +
-- is_bot only, like the migration: the reserved username is a frozen
-- identifier (B2).
--
-- The statement below is frozen verbatim in
-- docs/rename/frozen-identifiers.md (B8) so no later text phase can
-- rewrite its WHERE clause; keep the SET/WHERE fragments byte-identical.
-- Idempotent: re-running updates zero rows.
--
-- Usage: psql "$DATABASE_URL" -v ON_ERROR_STOP=1 \
--          -f rust-api/scripts/rename_bot_display_name_reverse.sql

BEGIN;

UPDATE users SET display_name = 'Pi Dash Bot' WHERE display_name = 'Open Dash Bot' AND is_bot IS TRUE;

-- Verification (the second count must be zero; the first is normally one).
SELECT count(*) AS restored_to_pi_dash FROM users WHERE display_name = 'Pi Dash Bot' AND is_bot IS TRUE;
SELECT count(*) AS still_on_new_name FROM users WHERE display_name = 'Open Dash Bot' AND is_bot IS TRUE;

COMMIT;
