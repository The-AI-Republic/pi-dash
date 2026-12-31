-- OPENDASH-523 forward migration-history rename (manual / pre-cutover).
--
-- Renames the OSS SeaORM migration history table from `pidash_schema_migrations`
-- to `opendash_schema_migrations` without touching its rows, so no migration
-- is re-applied. The migrator (`opendash-api migrate up`) also adopts the old
-- table automatically on first run; this script lets an operator perform the
-- rename explicitly during a planned maintenance window (or verify it ahead
-- of starting the new binary).
--
-- Idempotent: does nothing if `opendash_schema_migrations` already exists or
-- `pidash_schema_migrations` is absent. Does not alter any existing migration
-- files or rows.
--
-- Reverse script: rust-api/scripts/rename_migration_history_table_reverse.sql
--
-- Usage: psql "$MIGRATOR_DATABASE_URL" -v ON_ERROR_STOP=1 \
--          -f rust-api/scripts/rename_migration_history_table.sql

BEGIN;

DO $$
BEGIN
    IF to_regclass('public.opendash_schema_migrations') IS NULL
       AND to_regclass('public.pidash_schema_migrations') IS NOT NULL THEN
        ALTER TABLE public.pidash_schema_migrations RENAME TO opendash_schema_migrations;
    END IF;
END
$$;

SELECT
    to_regclass('public.opendash_schema_migrations') IS NOT NULL AS new_table_present,
    to_regclass('public.pidash_schema_migrations') IS NOT NULL AS legacy_table_present;

COMMIT;
