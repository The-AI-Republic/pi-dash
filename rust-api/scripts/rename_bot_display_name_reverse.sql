-- NEWPIDASH-455 launch-day data update (reverse).
--
-- Undoes rename_bot_display_name_forward.sql: renames the reserved agent
-- system user's display name "Open Dash Bot" back to "Pi Dash Bot".
-- Run by a person only if the launch-day forward update must be rolled
-- back (NEWPIDASH-456). Same handling as the forward script: test first,
-- then prod, never from CI. Row selection is display_name + is_bot only,
-- for the same frozen-identifier reason documented in the forward script.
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
