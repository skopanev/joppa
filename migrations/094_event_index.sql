-- Narrow index table for joppa.events so History pages and filtered totals use
-- Index Only Scans instead of visiting the large JSONB heap of joppa.events.
DO $$
BEGIN
    IF to_regclass('joppa.event_index') IS NULL THEN
        CREATE TABLE joppa.event_index (
            workspace text NOT NULL,
            position bigint NOT NULL,
            alias text,
            op text,
            raw_address text,
            raw_kind text,
            PRIMARY KEY (workspace, position)
        ) WITH (
            autovacuum_vacuum_insert_scale_factor = 0.02,
            autovacuum_vacuum_insert_threshold = 500
        );
    END IF;
    IF to_regclass('joppa.event_index_op') IS NULL THEN
        CREATE INDEX event_index_op
            ON joppa.event_index (workspace, op, position);
    END IF;
    IF to_regclass('joppa.event_index_alias') IS NULL THEN
        CREATE INDEX event_index_alias
            ON joppa.event_index (workspace, alias, position) WHERE alias IS NOT NULL;
    END IF;
    IF to_regclass('joppa.event_index_address') IS NULL THEN
        CREATE INDEX event_index_address
            ON joppa.event_index (workspace, raw_address, position) WHERE raw_address IS NOT NULL;
    END IF;
    IF to_regclass('joppa.event_index_kind') IS NULL THEN
        CREATE INDEX event_index_kind
            ON joppa.event_index (workspace, raw_kind, position) WHERE raw_kind IS NOT NULL;
    END IF;
    IF NOT EXISTS (
        SELECT 1 FROM pg_trigger
        WHERE tgname = 'events_event_index_sync'
          AND tgrelid = 'joppa.events'::regclass
    ) THEN
        CREATE OR REPLACE FUNCTION joppa.event_index_sync() RETURNS trigger LANGUAGE plpgsql AS $fn$
        DECLARE
            addr text;
        BEGIN
            addr := joppa.event_raw_address(NEW.command);
            INSERT INTO joppa.event_index(workspace, position, alias, op, raw_address, raw_kind)
            VALUES (
                NEW.workspace,
                NEW.position,
                NEW.alias,
                NEW.command->>'op',
                addr,
                NULLIF(split_part(addr, ':', 1), '')
            )
            ON CONFLICT (workspace, position) DO NOTHING;
            RETURN NULL;
        END $fn$;

        CREATE TRIGGER events_event_index_sync
            AFTER INSERT ON joppa.events
            FOR EACH ROW EXECUTE FUNCTION joppa.event_index_sync();
    END IF;
END $$;

-- Backfill only missing tail positions per workspace so repeat migrations stay fast.
DO $$
DECLARE
    ws text;
    ev_max bigint;
    idx_max bigint;
    did_backfill boolean := false;
BEGIN
    FOR ws IN SELECT id FROM joppa.workspaces LOOP
        SELECT max(position) INTO ev_max FROM joppa.events WHERE workspace = ws;
        SELECT max(position) INTO idx_max FROM joppa.event_index WHERE workspace = ws;
        IF ev_max IS NOT NULL AND (idx_max IS NULL OR idx_max < ev_max) THEN
            INSERT INTO joppa.event_index(workspace, position, alias, op, raw_address, raw_kind)
            SELECT e.workspace,
                   e.position,
                   e.alias,
                   e.command->>'op',
                   a.addr,
                   NULLIF(split_part(a.addr, ':', 1), '')
            FROM joppa.events e
            CROSS JOIN LATERAL (SELECT joppa.event_raw_address(e.command) AS addr) a
            WHERE e.workspace = ws AND e.position > COALESCE(idx_max, 0)
            ON CONFLICT (workspace, position) DO NOTHING;
            did_backfill := true;
        END IF;
    END LOOP;
    IF did_backfill THEN
        ANALYZE joppa.event_index;
    END IF;
END $$;
