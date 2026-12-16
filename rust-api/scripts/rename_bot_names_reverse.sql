-- Rollback for the bot-name rename (manual).
--
-- Undoes the native migration rust/0004_bot_names_open_dash, which renames
-- the bot rows still named "Pi Dash" to "Open Dash" on deploy: the agent
-- system user's first name, and every workspace-seed bot's first and
-- display name. Migrations are forward-only, so this script is the way
-- back: run by a person only if that rename must be rolled back, test
-- first, then prod, never from CI. Row selection is the exact name +
-- is_bot only, like the migration.
--
-- Roll back together with the code: a server that has the migration still
-- creates new bots as "Open Dash". To re-apply the rename afterwards,
-- delete the migration's history row and run the migrator again:
--   DELETE FROM pidash_schema_migrations
--     WHERE version = 'm000001_native_000002_rust_0004_bot_names_open_dash';
--   pidash-api migrate up
--
-- This cannot tell renamed rows from bots created as "Open Dash" after the
-- deploy: every bot with the new name goes back to "Pi Dash", as does any
-- other bot that happens to carry exactly that name.
--
-- The agent system user's display name ("Open Dash Bot") is a separate
-- migration with its own script: rename_bot_display_name_reverse.sql.
-- Idempotent: re-running updates zero rows.
--
-- Usage: psql "$DATABASE_URL" -v ON_ERROR_STOP=1 \
--          -f rust-api/scripts/rename_bot_names_reverse.sql

BEGIN;

UPDATE users SET first_name = 'Pi Dash' WHERE first_name = 'Open Dash' AND is_bot IS TRUE;
UPDATE users SET display_name = 'Pi Dash' WHERE display_name = 'Open Dash' AND is_bot IS TRUE;

-- Verification (the last two counts must be zero).
SELECT count(*) AS first_names_restored FROM users WHERE first_name = 'Pi Dash' AND is_bot IS TRUE;
SELECT count(*) AS display_names_restored FROM users WHERE display_name = 'Pi Dash' AND is_bot IS TRUE;
SELECT count(*) AS first_names_still_new FROM users WHERE first_name = 'Open Dash' AND is_bot IS TRUE;
SELECT count(*) AS display_names_still_new FROM users WHERE display_name = 'Open Dash' AND is_bot IS TRUE;

COMMIT;
