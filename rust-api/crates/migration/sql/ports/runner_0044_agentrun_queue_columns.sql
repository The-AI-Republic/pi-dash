-- Forward port of Django runner/0044_agentrun_queue_columns.py (NEWPIDASH-372).
--
-- Pre-decision Django-authored tail (NEWPIDASH-380): the migrator applies
-- this DDL on fresh databases, imports the Django row without rerunning it
-- on adopted databases, and stamps the Django row after applying it.
-- Statement order and text follow the Django SeparateDatabaseAndState
-- database_operations exactly (which match cloud native_runner_0040.sql),
-- including the trailing SET DEFAULTs Django emits after the ADD COLUMNs.
ALTER TABLE "agent_run" ADD COLUMN IF NOT EXISTS "assignment_token" uuid NULL;
ALTER TABLE "agent_run" ADD COLUMN IF NOT EXISTS "assignment_protocol" smallint NOT NULL DEFAULT 0;
ALTER TABLE "agent_run" ADD COLUMN IF NOT EXISTS "capacity_wait" jsonb NULL;
ALTER TABLE "runner_session" ADD COLUMN IF NOT EXISTS "capabilities" jsonb NOT NULL DEFAULT '[]';
DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'agent_run_assignment_protocol_check'
    ) THEN
        ALTER TABLE "agent_run"
            ADD CONSTRAINT "agent_run_assignment_protocol_check"
            CHECK ("assignment_protocol" IN (0, 1));
    END IF;
END
$$;
ALTER TABLE "agent_run" ALTER COLUMN "assignment_protocol" SET DEFAULT 0;
ALTER TABLE "runner_session" ALTER COLUMN "capabilities" SET DEFAULT '[]';
