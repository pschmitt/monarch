-- Hosts without a Monit agent, watched through their check-ins only.
ALTER TABLE hosts ADD COLUMN agentless INTEGER NOT NULL DEFAULT 0;

-- Dead man's switch: a job pings /ping/<token> and Monarch alerts when it reports a
-- failure or stays silent. Each check-in is mirrored as a service of its host.
CREATE TABLE checkins (
    id INTEGER PRIMARY KEY,
    host_id INTEGER NOT NULL REFERENCES hosts(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    token_hash TEXT NOT NULL UNIQUE,
    -- seconds between expected pings, and how long to wait beyond that
    period INTEGER NOT NULL,
    grace INTEGER NOT NULL,
    last_ping INTEGER,
    last_start INTEGER,
    -- 'ok' | 'fail'
    last_result TEXT,
    last_body TEXT,
    created_at INTEGER NOT NULL,
    UNIQUE (host_id, name)
);
