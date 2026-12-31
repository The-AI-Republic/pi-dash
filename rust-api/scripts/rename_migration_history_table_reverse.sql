-- OPENDASH-523 rollback for the OSS migration-history table rename (manual).
--
-- Restores `opendash_schema_migrations` back to `pidash_schema_migrations`
-- so an older binary that only knows the legacy table name can read history
-- and run `migrate check` / `migrate up` without re-applying anything.
--
-- Idempotent: does nothing if `pidash_schema_migrations` already exists or
-- `opendash_schema_migrations` is absent.
--
-- Forward script: rust-api/scripts/rename_migration_history_table.sql
--
-- Usage: psql "$MIGRATOR_DATABASE_URL" -v ON_ERROR_STOP=1 \
--          -f rust-api/scripts/rename_migration_history_table_reverse.sql

BEGIN;

DO $$
BEGIN
    IF to_regclass('public.pidash_schema_migrations') IS NULL
       AND to_regclass('public.opendash_schema_migrations') IS NOT NULL THEN
        ALTER TABLE public.opendash_schema_migrations RENAME TO pidash_schema_migrations;
    END IF;
END
$$;

SELECT
    to_regclass('public.pidash_schema_migrations') IS NOT NULL AS legacy_table_present,
    to_regclass('public.opendash_schema_migrations') IS NOT NULL AS new_table_present;

COMMIT;
