-- Forward port of Django license/0007_instance_setup_proof.py (PDASHOSS01-390).
--
-- The one-time setup proof ships with a Django half (the frozen fallback
-- still reads the shared database), so it lands as a port, not a native
-- migration: the migrator applies this DDL on fresh databases, imports the
-- Django row without rerunning it on adopted databases, and stamps the
-- Django row after applying it. Statement text follows Django's
-- `sqlmigrate license 0007` output.
ALTER TABLE "instances" ADD COLUMN IF NOT EXISTS "setup_proof_hash" varchar(64) NULL;
ALTER TABLE "instances" ADD COLUMN IF NOT EXISTS "setup_proof_issued_at" timestamp with time zone NULL;
