# Monarch HTTP API

All native endpoints live under `/api` and speak JSON. Authentication uses a
session cookie (`monarch_session`, HttpOnly, SameSite=Lax) obtained through
`POST /api/auth/login`. Unauthenticated requests get `401 {"error": "..."}`;
insufficient privileges get `403`.

Timestamps are **unix seconds** (integers, or floats where sub-second precision
matters). Sizes are documented per field.

Roles: `admin` (everything), `operator` (read + service actions + ack events),
`viewer` (read only), `collector` (may only post to `/collector`).

## Auth

| Method | Path | Body | Response |
| --- | --- | --- | --- |
| GET | `/api/auth/me` | – | `{"user": User \| null, "setup_required": bool, "version": "0.1.0", "oidc": {"name": string} \| null, "password_login": bool}` (never 401) |
| POST | `/api/auth/setup` | `{"username","password"}` | `User` – only allowed while no user exists; logs in |
| POST | `/api/auth/login` | `{"username","password"}` | `User` + cookie |
| POST | `/api/auth/logout` | – | `204` |
| GET | `/api/auth/oidc/login?next=/path` | – | redirect to the identity provider (single sign-on, when `oidc` is set) |
| GET | `/api/auth/oidc/callback` | – | provider redirects back here; on success sets the cookie and redirects to `next`, on failure to `/login?sso_error=<message>` |

```ts
type Role = "admin" | "operator" | "viewer" | "collector";
interface User { id: number; username: string; role: Role; created_at: number; last_login: number | null; auth_source: "local" | "oidc"; sso: boolean; email: string | null; avatar: number | null }
```

## Overview

`GET /api/overview`

```ts
interface Overview {
  hosts: { total: number; online: number; offline: number; degraded: number };
  services: { total: number; ok: number; failed: number; unmonitored: number; pending: number }; // online hosts only
  events_24h: number;               // number of events in the last 24h
  failing: ServiceRef[];            // failed services of online hosts, longest-failing first
  unmonitored: ServiceRef[];        // services of online hosts whose Monit checks are disabled
  top_cpu: ProcessRef[];            // top 8 processes by cpu percent (online hosts)
  top_mem: ProcessRef[];            // top 8 processes by memory kB
  filesystems: FilesystemRef[];     // top 8 filesystems by space percent
  recent_events: Event[];           // latest 15 events
  activity: { ts: number; ok: number; failed: number }[]; // 24 hourly buckets of event counts (state succeeded vs failed)
}
interface ServiceRef { host_id: number; host: string; service: string; type: ServiceType; status_text: string; since: number | null }
interface ProcessRef { host_id: number; host: string; service: string; cpu: number | null; mem_kb: number | null; mem_percent: number | null }
interface FilesystemRef { host_id: number; host: string; service: string; percent: number; used_mb: number; total_mb: number }
```

## Hosts

`GET /api/hosts` → `HostSummary[]`

```ts
type HostState = "ok" | "degraded" | "offline";
interface HostSummary {
  id: number;
  monit_id: string;
  hostname: string;            // as reported by monit (localhostname)
  display_name: string | null; // user override
  description: string | null;
  state: HostState;
  online: boolean;
  last_seen: number;
  first_seen: number;
  poll: number;                // monit poll interval in seconds
  monit_version: string | null;
  monit_uptime: number | null; // seconds
  os: { name: string | null; release: string | null; version: string | null; machine: string | null };
  cpu_count: number | null;
  mem_total_kb: number | null;
  swap_total_kb: number | null;
  hostgroups: string[];
  services: { total: number; ok: number; failed: number; unmonitored: number; pending: number };
  system: {                    // latest values of the System service, null if not reported
    uptime: number | null;     // seconds
    cpu: number | null;        // total cpu usage percent (user+system+nice+wait+...)
    cpu_user: number | null; cpu_system: number | null; cpu_wait: number | null;
    mem_percent: number | null; mem_kb: number | null;
    swap_percent: number | null; swap_kb: number | null;
    load: [number, number, number] | null;
  };
  sparkline: { cpu: number[]; mem: number[] }; // last ~60 raw samples, oldest first
  failing: string[];           // names of failed services
  muted_services: string[];    // checks whose notifications are muted
  muted_until: number | "forever" | null;
  ignored: boolean;
  can_act: boolean;            // true when we know how to reach the monit httpd
}
```

`GET /api/services?state=&q=&host=` → `{"services": ServiceListItem[], "counts": {state: n}}`, every service of
every host, worst first (failed, pending, init, unmonitored, ok, stale). Services of offline hosts are
`stale`: they keep their last reported `state` but are counted and filtered (`state=stale`) only as `stale`.
`counts` ignores `state` so tabs can show totals; `q` matches service or host names.

```ts
interface ServiceListItem {
  host_id: number; host: string; host_state: HostState;
  name: string; type: ServiceType; type_id: number;
  state: ServiceState; stale: boolean; status_text: string; state_since: number | null; pending_action: string | null;
}
```

`GET /api/hosts/:id` → `HostDetail`

```ts
interface HostDetail extends HostSummary {
  controlfile: string | null;
  incarnation: number | null;
  startdelay: number | null;
  httpd: { address: string | null; port: number | null; ssl: boolean; unixsocket: string | null } | null;
  remote_addr: string | null;          // ip the collector request came from
  monit_url: string | null;            // effective URL used for actions
  monit_url_source: "override" | "template" | "reported" | "remote_addr" | null;
  override_url: string | null;
  override_username: string | null;
  has_override_password: boolean;
  override_ssh: { destination: string; port: number | null } | null;
  has_reported_credentials: boolean;
  tls_skip_verify: boolean;
  servicegroups: Record<string, string[]>; // group name -> service names
  services: Service[];
}
```

`PATCH /api/hosts/:id` (admin) body (all optional):
`{"display_name","description","override_url","override_username","override_password","override_ssh","tls_skip_verify","muted_until","ignored"}`
where `override_ssh` is `{"destination","port"?}` or `null` (tunnels actions through `ssh -W` using Monarch's SSH key; requires an `http://` URL),
and, for hosts without a Monit agent only, the platform fields `distro`, `os_name`,
`os_release` (the kernel release), `os_version`, `machine`, `cpu_count`, `mem_total_kb`, `swap_total_kb`
(see [check-ins](checkins.md#platform-of-agent-less-hosts); `400` if invalid, `409` for a host with an agent)
→ `HostDetail`. `ignored` excludes the host from fleet health and notifications while retaining its status and events. Empty string clears a field. `muted_until: null` unmutes; `"forever"` silences notifications until manually unmuted.

`DELETE /api/hosts/:id` (admin) → `204`.

`GET /api/hosts/access` (admin) → one entry per host with how Monarch reaches
its Monit HTTP interface: `id`, `hostname`, `display_name`, `online`, `source`,
`target_id`, `httpd`, `remote_addr`, `monit_url`, `monit_url_source`,
`override_url`, `override_username`, `has_override_password`, `override_ssh`,
`has_reported_credentials`, `tls_skip_verify`, `replacement_of`, and
`replacement_hostname`. The last two fields identify a host awaiting
replacement confirmation; otherwise they are `null`.

The action URL is, in order: the host's `override_url`; the
`action_url_template` setting with `{hostname}`, `{short_hostname}`,
`{scheme}`, `{port}` and `{address}` filled in (needs an httpd TCP port); the
reported httpd address; the address the agent pushed from. Pulled hosts use
their connection instead.

`POST /api/hosts/:id/test` (operator) → `{"ok": bool, "message": string, "latency_ms": number | null}` –
tries `GET <monit_url>/_status?format=xml` with the configured credentials.

## Services

```ts
type ServiceType = "filesystem" | "directory" | "file" | "process" | "host" | "system" | "fifo" | "program" | "net";
type ServiceState = "ok" | "failed" | "unmonitored" | "pending" | "init";
interface Service {
  id: number;
  host_id: number;
  name: string;
  type: ServiceType;
  type_id: number;
  state: ServiceState;
  status_text: string;      // e.g. "Running", "Does not exist", "Status failed", "Not monitored"
  status: number;           // raw monit error bitmask
  monitor: number;          // raw monit monitor bitmask
  monitor_mode: "active" | "passive";
  pending_action: string | null; // "restart", ... or null
  every: string | null;     // human readable schedule if not every cycle
  collected_at: number;     // float seconds
  state_since: number | null; // when the current state started
  groups: string[];
  events: number;           // number of stored events for this service
  data: ServiceData;
}
```

`ServiceData` depends on `type` (all fields optional / nullable):

```ts
// system
{ uptime, boottime, load: [l1,l5,l15], cpu: {user,system,nice,wait,hardirq,softirq,steal,guest,guestnice,total},
  memory: {percent, kb}, swap: {percent, kb}, fd: {allocated, unused, maximum} }
// process
{ pid, ppid, uid, euid, gid, uptime, threads, children,
  cpu: {percent, percent_total}, memory: {percent, percent_total, kb, kb_total},
  fd: {open, open_total, soft, hard}, io: {read_bps, write_bps, read_ops, write_ops},
  ports: Port[], unix: UnixSocket[] }
// filesystem
{ fstype, flags, mode, uid, gid, space: {percent, used_mb, total_mb}, inodes: {percent, used, total} | null,
  io: {read_bps, write_bps, read_ops, write_ops}, servicetime: {read, write, wait, run} | null }
// file / directory / fifo
{ mode, uid, gid, size, hardlinks, timestamps: {access, change, modify}, checksum: {type, value} | null }
// net
{ link: {state: number /* 1 up, 0 down, -1 n/a */, speed /* bit/s */, duplex /* 1 full */},
  download: {packets, bytes, errors, packets_total, bytes_total, errors_total},   // per second + totals
  upload:   {packets, bytes, errors, packets_total, bytes_total, errors_total} }
// host
{ icmp: {type, response_ms /* null = failed */}[], ports: Port[], unix: UnixSocket[] }
// program
{ started, exit_status, output, perfdata: PerfData[] }

interface Port { hostname: string; port: number; protocol: string; type: string; request: string | null; response_ms: number | null; cert_valid_days: number | null }
interface UnixSocket { path: string; protocol: string; response_ms: number | null }
// parsed from the output, see "Program check metrics" in agents.md
interface PerfData { label: string; metric: string; value: number; unit: string; warn: number | null; crit: number | null; min: number | null; max: number | null }
```

`GET /api/hosts/:id/services/:name` → `Service & {"host": HostSummary, "recent_events": Event[]}`
(`:name` is URL-encoded service name).

`POST /api/hosts/:id/services/:name/action` (operator) body `{"action": "start"|"stop"|"restart"|"monitor"|"unmonitor"|"remonitor"}`
(`remonitor` unmonitors and then monitors again, resetting the check)
→ `{"ok": true}` or `502 {"error": "..."}`.

`POST /api/hosts/:id/action` (operator) body `{"action": ..., "services": string[]}` → bulk variant.

## Metrics

`GET /api/metrics?host=<id>&service=<name>&metrics=<k1,k2>&from=<ts>&to=<ts>`

`from` defaults to now-6h, `to` to now. Resolution is chosen automatically
(raw < 6h, 5 min buckets < 7d, 1 h buckets otherwise).

```ts
interface MetricsResponse {
  resolution: number; // seconds per point, 0 = raw
  series: { metric: string; points: [number, number, number | null, number | null][] }[]; // [ts, avg, min, max]
}
```

Metric keys:

- system: `load1 load5 load15 cpu cpu_user cpu_system cpu_wait cpu_nice cpu_steal mem_percent mem_kb swap_percent swap_kb`
- process: `cpu cpu_total mem_percent mem_kb mem_kb_total threads children fd_open read_bps write_bps port_ms`
- filesystem: `space_percent space_used_mb inode_percent read_bps write_bps`
- net: `rx_bps tx_bps rx_pps tx_pps rx_errors tx_errors`
- host: `icmp_ms port_ms`
- file: `size`
- program: `exit_status`, plus `perf:<label>` for each performance data
  entry in the output (see `perfdata[].metric`)

## Events

`GET /api/events?host=<id>&service=<name>&state=<failed|succeeded|changed|changed_not>&q=<text>&unacked=1&limit=100&before=<event id>`
→ `{"events": Event[], "has_more": bool}` (newest first).

```ts
type EventState = "succeeded" | "failed" | "changed" | "changed_not" | "init";
interface Event {
  id: number;
  host_id: number | null;
  host: string | null;          // display name of the host
  service: string | null;
  service_type: ServiceType | null;
  kind: string;                 // e.g. "nonexist", "connection", "resource", "status", "heartbeat", "instance", "action"
  kind_label: string;           // e.g. "Does not exist"
  state: EventState;
  action: string | null;        // "alert", "restart", ...
  message: string;
  created_at: number;           // float seconds
  source: "monit" | "monarch";
  acked_by: string | null;
  acked_at: number | null;
}
```

`POST /api/events/:id/ack` (operator) → `Event`. `POST /api/events/ack` body `{"ids": number[]}` → `204`.

## Live updates

`GET /api/stream` – Server-Sent Events. Each message is a JSON object on the
default event name:

```ts
type StreamMessage =
  | { type: "host"; host: HostSummary }   // host received a report / changed state
  | { type: "host_removed"; id: number }
  | { type: "event"; event: Event }
  | { type: "ping"; ts: number };
```

## Users (admin)

- `GET /api/users` → `User[]`
- `POST /api/users` `{"username","password","role"}` → `User`
- `PATCH /api/users/:id` `{"username"?, "password"?, "role"?}` → `User` (users may change their own username and password via `PATCH /api/users/me {"username"?, "password"?, "current_password"?}`; `current_password` is required with `password`; usernames of SSO accounts cannot be changed)
- `DELETE /api/users/:id` → `204`
- `GET /api/users/:id/avatar` (any signed-in user) → the profile picture (`404` without one). `avatar` in
  `User` is the time the uploaded picture last changed (use it as cache buster, `?v=<avatar>`; cached for
  good), `0` when it falls back to Gravatar (setting `gravatar`, user has an email; fetched and cached by
  the server, so browsers never contact gravatar.com), `null` without a picture.
- `PUT /api/users/me/avatar` with the image as body (PNG, JPEG, WebP or GIF, at most 512 KiB; the web UI
  crops and scales to 256×256 first) → `User`; `DELETE /api/users/me/avatar` → `User`. Admins can do the
  same for any account via `/api/users/:id/avatar` (e.g. collector accounts, which never sign in).
- `GET /api/tokens` → `{id, name, prefix, created_at, last_used, expires_at, managed}[]` (your own API tokens)
- `POST /api/tokens` `{"name", "expires_days"?}` → the token info plus `token` (shown once)
- `DELETE /api/tokens/:id` → `204`; `409` for a managed token

Users also have an optional `email` (`PATCH /api/users/:id` or `/me` with `{"email": ""}` clears it;
SSO accounts get theirs from the identity provider).

API tokens (`mnr_…`) authenticate every endpoint as their owner (same role) via
`Authorization: Bearer <token>`. They can only be managed from a browser session.

**Managed tokens** are provisioned from the configuration file (`api_tokens` of an
`[[ensure_users]]` entry, see [configuration](configuration.md)). They are listed with
`managed: true`, never expire, cannot be revoked via the API or UI, and are deleted at
startup once they are removed from the configuration.

## Notification channels (admin)

```ts
type ChannelKind = "webhook" | "ntfy" | "gotify" | "slack" | "discord" | "telegram" | "email" | "apprise" | "webpush" | "exec";
interface Channel {
  id: number; name: string; kind: ChannelKind; enabled: boolean;
  config: Record<string, string>;   // secrets are returned as "********"
  filter: { hosts: string | null; services: string | null; states: EventState[]; include_heartbeat: boolean; events: string[] }; // hosts/services are regexes
  last_status: string | null; last_sent_at: number | null; created_at: number;
}
```

Config keys per kind:

- webhook: `url`, `method` (POST), `headers` (one `Key: value` per line)
- ntfy: `url` (e.g. `https://ntfy.sh/topic`), `token`
- gotify: `url`, `token`
- slack / discord: `url` (incoming webhook)
- telegram: `token`, `chat_id`
- email: `format` (`html`, the default, sends a styled multipart message with graphs; `text` plain only), `smtp_url` (`smtps://user:pass@host:465`), `from`, `to` (comma separated) and/or `to_roles` (comma separated roles; mails every user of those roles that has an email)
- apprise: `apprise_url` (an Apprise API notify URL), optional `tag`
- webpush: optional `users` (comma separated usernames); browsers enrol with `POST /api/push/subscriptions`
- exec: `command` (run with `/bin/sh -c` on the server; needs `allow_exec_channels`). Event in `MONARCH_*` env vars and JSON on stdin

`filter.events` limits a channel to event kinds (`GET /api/events/kinds`); empty = all. Kinds in
`settings.disabled_events` (`PATCH /api/settings`) never notify.

A channel with `default: true` (at most one; `PATCH` it onto another to move it) receives the events no
other enabled channel's filter claims. `filter.events: null` means all kinds, `[]` none.
`filter.group_minutes` overrides the global `settings.group_minutes` (default 10; 0 = send at once):
events for a channel are collected for that long and sent as one message.

Per-check overrides (beat the generic settings; admin to change). Setting `muted: true` silences that check until it is manually unmuted:
`GET /api/checks/alerts` lists them, `GET|PUT|DELETE /api/hosts/:id/services/:name/alerts`
with `{"muted": bool, "events": string[]|null, "channels": number[]|null}`.

Endpoints: `GET /api/channels`, `POST /api/channels`, `PATCH /api/channels/:id`,
`DELETE /api/channels/:id`, `POST /api/channels/:id/test` → `{"ok": bool, "message": string}`.

## Connections (pull mode, admin)

Besides agents pushing to `/collector`, Monarch can **pull** from a Monit
agent's HTTP interface (`GET <url>/_status2?format=xml&level=full`), directly
or tunnelled through SSH (`ssh -W host:port <destination>`, so the agent's
httpd may listen on localhost only). Service actions for pulled hosts use the
same path. Since pulled documents contain no events, Monarch derives events
from state changes between polls.

```ts
interface Target {
  id: number;
  name: string;                 // label, e.g. "rofl-10"
  url: string;                  // monit httpd base URL as seen from the SSH host (or from Monarch when direct), e.g. "http://127.0.0.1:2812"
  username: string | null;      // monit httpd credentials
  has_password: boolean;
  ssh: { destination: string; port: number | null } | null; // e.g. {"destination": "root@rofl-10.example.com", "port": 22}
  interval: number;             // seconds between polls (default 30, min 5)
  tls_skip_verify: boolean;
  enabled: boolean;
  managed: boolean;             // declared in the config file / NixOS module – read only in the UI
  host_id: number | null;       // host created from this connection once polled
  last_status: string | null;   // "ok" or an error message
  last_polled_at: number | null;
  created_at: number;
}
```

- `GET /api/targets` → `Target[]`
- `POST /api/targets` body `{"name","url","username"?,"password"?,"ssh"?: {"destination","port"?} | null,"interval"?,"tls_skip_verify"?,"enabled"?}` → `Target` (polled immediately)
- `PATCH /api/targets/:id` same fields, partial; `"password": "********"` or omitted keeps the stored one → `Target`
- `DELETE /api/targets/:id` → `204` (the host and its history stay; delete the host separately)
- `POST /api/targets/test` body like `POST /api/targets` (or `{"id": n}` to test a stored one) → `{"ok": bool, "message": string, "hostname": string | null, "monit_version": string | null, "services": number | null, "latency_ms": number | null}` – fetches once without storing anything
- `POST /api/targets/:id/poll` → `Target` – poll now

`HostSummary` gains `"source": "push" | "pull"` and `"target_id": number | null`.

## Check-ins

A check-in is a dead man's switch for jobs and hosts without a Monit agent; see
[check-ins](checkins.md). Each one shows up as a service of type `checkin`
(`type_id` 100) on its host, and the events it raises use the event kind
`checkin`. The `data` of that service holds `period`, `grace`, `last_ping`,
`last_start`, `last_result` (`"ok"`, `"fail"` or `null`), `last_body` and
`deadline`. `HostSummary` gains `"agentless": bool`.

### Ping endpoint

No session and no `/api` prefix: the token in the path is the credential. The
URL shape is the one of healthchecks.io.

| Method | Path | Effect |
| --- | --- | --- |
| GET, POST | `/ping/:token` | Success: the check-in is `ok` |
| GET, POST | `/ping/:token/start` | Records the start time only |
| GET, POST | `/ping/:token/fail` | Failure: the check-in is `failed` |
| GET, POST | `/ping/:token/log` | Stores the body only, no state change |
| GET, POST | `/ping/:token/:status` | Exit status: `0` is a success, any other number a failure |
| POST | `/ping/:token/meta` | JSON platform data of the host, see below; not a ping |

The request body is optional; the last 10 KB of it are kept as text and shown on
the service page. The answer is `200 OK` with the body `OK`, or `404` for an
unknown token. A failure or a missing ping (no success or failure within
`period + grace`) raises an event with state `failed`; the next success raises
one with state `succeeded`.

`POST /ping/:token/meta` takes a JSON object (body at most 16 KB) with any of
`distro`, `os_name`, `os_release`, `os_version`, `machine` (strings, at most 256
characters), `cpu_count` (1 to 100000), `mem_total_kb` and `swap_total_kb`
(non-negative integers). All are optional; absent fields stay as they are, `null`
or `""` clears one, unknown fields are rejected. `os_name`, `os_release` and
`os_version` mean what Monit reports as `platform.name`, `release` and `version`:
kernel name, kernel release (the kernel version) and kernel build string. It does
not change the check-in's state, last ping or deadline. Answers `200 OK`, `400`
(invalid body), `404` (unknown token) or `409` when the host has a Monit agent,
whose reported data is never overwritten. The same fields exist in `os`,
`cpu_count`, `mem_total_kb` and `swap_total_kb` of the host payload, where `os.distro`
and `platform_updated_at` (unix time of the last such update, or `null`) are set only
for agent-less hosts. Example, with `jq` and `curl`: see [check-ins](checkins.md#from-the-host).

### Ping key routes

Created by an admin with `POST /api/hosts/:id/ping-key`, see [rules](rules.md#ping-keys).

| Method | Path | Effect |
| --- | --- | --- |
| GET, POST | `/ping/k/:key/:slug` | Success; creates the check-in on first use |
| GET, POST | `/ping/k/:key/:slug/start`, `/fail`, `/log`, `/:status` | As above |
| POST | `/ping/k/:key/:slug/meta` | Platform data, as for tokens |

Answers: `200`, `400` (invalid slug or body), `401` (basic auth required), `403` with a
plain-text reason (`whitelist` host, undeclared slug), `404` (unknown key), `409` (a Monit
service has that name).

With `ping_auth = "basic"` (globally or for a host through the rules) every `/ping/...` route also
needs HTTP basic auth of a `collector` or `admin` user: `401` and `WWW-Authenticate: Basic
realm="monarch ping"` otherwise.

### Management (admin)

- `GET /api/checkins` → `Checkin[]`
- `POST /api/checkins` body `{"host","name","period","grace"?}` → `Checkin` with
  `ping_url` and `token`, **shown only once**. `host` is a hostname; when no host
  has it, an agent-less host is created. `period` and `grace` are seconds or text
  such as `"30m"`, `"26h"`, `"1d"` (`grace` defaults to one hour; `period` is at
  least 60 seconds). `409` when the host already has a service or check-in with
  that name.
- `PATCH /api/checkins/:id` body `{"period"?,"grace"?}` → `Checkin`
- `DELETE /api/checkins/:id` → `204`; also deletes its service, and the
  agent-less host when it was the last check-in
- `POST /api/checkins/:id/token` → `Checkin` with a new `ping_url` and `token`;
  the old URL stops working
- `GET /api/checkins/:id/pings?limit=50` → `Ping[]`, newest first (`limit` 1 to 1000,
  at most `ping_log_keep` rows exist, default 100). Every ping, including `meta`
  uploads, is logged; none of them raises an event.

```ts
interface Ping {
  id: number; ts: number;                        // unix time
  kind: "start" | "success" | "fail" | "log" | "meta";
  exit_code: number | null;                      // from /ping/:token/:status
  body: string | null;                           // last 10 KB
  remote: string | null;                         // client address (X-Forwarded-For aware)
  duration: number | null;                       // seconds since the matching start, if logged
}
```

```ts
interface Checkin {
  id: number; host_id: number; host: string; name: string;
  period: number; grace: number;                 // seconds
  state: "init" | "ok" | "failed";               // init: no ping yet
  last_ping: number | null; last_start: number | null;
  last_result: "ok" | "fail" | null; last_body: string | null;
  deadline: number;                              // alerts when no ping arrived by then
  created_at: number;
  managed: boolean;                              // declared in the rules file: read-only
  token_from_file: boolean;                      // `with token file`: cannot be rotated
}
```

`PATCH` and `DELETE` of a managed check-in answer `409`, and so does `POST .../token` when it has
a token file. Its service `data` has `checkin_id` and `managed`.

`ping_url` is built from the public URL (`public_url`, see
[configuration](configuration.md)). While that is still the local default, the
`Host` and `X-Forwarded-Host`/`X-Forwarded-Proto` headers of the request are
used instead.

Service actions (start, stop, restart, ...) refuse check-ins with `409`.

## Rules and policy (admin)

See [rules](rules.md).

- `GET /api/rules` → the active rules: `{file, source, loaded_at, error, error_at, policy,
  ping_auth, hosts: [{name, policy, ping_auth, expect, platform}], checkins: [{host, name, period,
  grace, token_file, body, platform}]}`. `error` is the message of the last failed reload, whose
  rules are not active.
- `POST /api/rules/reload` → the same; `422` with the `line:column: message` error when the file
  is invalid (the previous rules stay), `400` when no rules file is configured.
- `POST /api/hosts/:id/ping-key` body `{"rotate"?: bool}` → `{key, ping_url}`, shown only once;
  `409` when a key exists and `rotate` is not set.
- `DELETE /api/hosts/:id/ping-key` → `204`.

`GET /api/hosts/:id` also returns `policy` (`"open"`, `"whitelist"`), `policy_source`
(`"default"`, `"global"`, `"host"`), `ping_auth`, `ping_key_set` and
`rejected: [{kind: "service"|"checkin", name, since}]`, what a `whitelist` host turned away.
Services of type `platform` (`type_id` 101) are made by Monarch for platform rules.

## Settings

`GET /api/settings` (admin) →

```ts
interface Settings {
  public_url: string;                     // used for the monitrc snippet + links in notifications
  retention: { raw_hours: number; rollup_5m_days: number; rollup_1h_days: number; events_days: number };
  heartbeat_grace: number;                // multiples of the poll interval before a host is offline
  disabled_events: string[];
  group_minutes: number;
  action_url_template: string;            // "" = unset, see GET /api/hosts/access
  action_url_template_managed: boolean;   // pinned by the config file, read only
  gravatar: boolean;                      // Gravatar fallback for profile pictures (default: true)
  host_deduplication: "auto" | "confirm" | "off"; // default: auto
  host_deduplication_delay_minutes: number; // default: 60; range: 1–10080
  collector_url: string;                  // e.g. https://monarch.example.com/collector
}
```

`PATCH /api/settings` (admin) with the same shape (partial) → `Settings`.
`POST /api/hosts/:id/replace` (admin) confirms a pending replacement and merges
it into the previous host, retaining that host's ID, history, and settings.

## M/Monit compatibility layer

So that existing tooling (e.g. the Home Assistant M/Monit integration) works
unchanged, a subset of the M/Monit HTTP API is provided:

- `POST /collector` – Monit agents (`set mmonit http://user:pass@host:port/collector`).
- `GET /index.csp`, `POST /z_security_check` (form: `z_username`, `z_password`).
- `GET /api/2/status/hosts/list`, `GET /api/2/status/hosts/get?id=`, `POST /api/2/action/service`
  (also reachable without the `/api/2` prefix).
