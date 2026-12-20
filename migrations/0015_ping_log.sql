-- One row per received ping, newest `ping_log_keep` kept per check-in. Not an event
-- source: events stay state transitions only.
CREATE TABLE checkin_pings (
    id INTEGER PRIMARY KEY,
    checkin_id INTEGER NOT NULL REFERENCES checkins(id) ON DELETE CASCADE,
    ts INTEGER NOT NULL,
    -- 'start' | 'success' | 'fail' | 'log' | 'meta'
    kind TEXT NOT NULL,
    exit_code INTEGER,
    body TEXT,
    remote TEXT
);
CREATE INDEX checkin_pings_by_checkin ON checkin_pings (checkin_id, id DESC);
