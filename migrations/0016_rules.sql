-- Declarative rules (see docs/rules.md).
-- Check-ins declared in the rules file; the API refuses to edit them.
ALTER TABLE checkins ADD COLUMN managed INTEGER NOT NULL DEFAULT 0;
-- 1 when the rules give the token as a file: it cannot be rotated through the API.
ALTER TABLE checkins ADD COLUMN token_from_file INTEGER NOT NULL DEFAULT 0;
-- Per-host key for creating check-ins on first use (POST /ping/k/<key>/<slug>); only its hash.
ALTER TABLE hosts ADD COLUMN ping_key_hash TEXT;
CREATE UNIQUE INDEX hosts_ping_key ON hosts (ping_key_hash) WHERE ping_key_hash IS NOT NULL;
-- Standing policy findings, so each is reported once:
-- 'unexpected'      a Monit service the whitelist does not allow (name = service)
-- 'unexpected_slug' an undeclared check-in slug pinged through the host's ping key
-- 'missing'         a service declared with `expect service` that is not reported
CREATE TABLE rule_state (
    host_id INTEGER NOT NULL REFERENCES hosts(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    since INTEGER NOT NULL,
    PRIMARY KEY (host_id, kind, name)
);
