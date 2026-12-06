CREATE TABLE IF NOT EXISTS joppa.mcp_session_contracts (
    session_key TEXT PRIMARY KEY,
    contract_revision INTEGER NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
