-- NEWPIDASH-455 launch-day data update (forward).
--
-- Renames the reserved agent system user's display name "Pi Dash Bot" to
-- "Open Dash Bot". Run by a person on launch day (NEWPIDASH-456) AFTER the
-- NEWPIDASH-455 code ships, against test first, then prod. Do NOT run from
-- CI and do NOT run before the release that carries the new
-- AGENT_DISPLAY_NAME constant is live: new code creates the row with the
-- new name, so running this early would miss it.
--
-- Row selection is display_name + is_bot only, deliberately without the
-- reserved username: that username is a frozen identifier (B2), so no
-- rename PR may change its occurrence count. The predicate is still
-- precise: the ONLY writer of display name "Pi Dash Bot" is the agent
-- system-user creation path (AGENT_DISPLAY_NAME), and workspace-seed bots
-- carry display name "Pi Dash", so they never match. Existing comments,
-- labels and history stay as they are. Email, first/last names and every
-- other column are untouched, as is updated_at (a pure display rename,
-- not a user edit).
--
-- The statement below is frozen verbatim in
-- docs/rename/frozen-identifiers.md (B8) so no later text phase can
-- rewrite its WHERE clause; keep the SET/WHERE fragments byte-identical.
-- Idempotent: re-running updates zero rows.
--
-- Usage: psql "$DATABASE_URL" -v ON_ERROR_STOP=1 \
--          -f rust-api/scripts/rename_bot_display_name_forward.sql

BEGIN;

UPDATE users SET display_name = 'Open Dash Bot' WHERE display_name = 'Pi Dash Bot' AND is_bot IS TRUE;

-- Verification (the second count must be zero; the first is normally one).
SELECT count(*) AS renamed_to_open_dash FROM users WHERE display_name = 'Open Dash Bot' AND is_bot IS TRUE;
SELECT count(*) AS still_on_old_name FROM users WHERE display_name = 'Pi Dash Bot' AND is_bot IS TRUE;

COMMIT;
