# Rules file

Monarch reads an optional declarative rules file in a small monitrc-like syntax. With it you
can

- declare check-ins in code (they become read-only *managed* check-ins),
- choose per host whether anything may report (`open`) or only what is declared
  (`whitelist`),
- name the Monit services an agent must report (`expect service`),
- raise failures from the content of a ping body or from the platform data of a host,
- require HTTP basic auth on the ping routes.

Without a rules file nothing changes: every host is `open`, no check-in is managed.

## Where the file comes from

| | |
| --- | --- |
| `rules_file`, `MONARCH_RULES_FILE` | Path of the file |
| startup | The file is read; an invalid file makes the start fail |
| `SIGHUP` | Reloads it (`systemctl reload monarch`) |
| `POST /api/rules/reload` | Reloads it (admin), also `monarchctl rules reload` and the Reload button in Settings, Rules |
| `monarch check-rules FILE` | Checks a file and exits 0 or 1; errors are printed as `line:column: message`. Nothing else is touched, no configuration or database is needed |

A reload that fails (syntax error, unreadable token file, a name clash with a Monit service)
changes nothing: the previous rules stay active, the error is logged, returned by the API
and shown in Settings, Rules.

## Syntax

Keywords are case-insensitive. `#` starts a comment, to the end of the line. Strings are in
double quotes; inside, `\"` and `\\` are escapes and every other backslash is literal (so a
regular expression like `"repo\s+locked"` needs no doubling). Durations are a number and a unit
(`30 minutes`, `2 days`, `1 hour`, units in singular or plural: `seconds`, `minutes`, `hours`,
`days`, `weeks`) or glued (`30m`, `2d`). Statements are one per line; a `check` line opens a
block that runs to the next `check` or `set` line. Indentation is free.

```
set policy open|whitelist                 # global default, default: open

check host NAME
  policy open|whitelist                   # per-host override
  ping auth basic|off                     # per-host override of ping_auth
  expect service "NAME"                   # repeatable
  if FIELD matches "REGEX" then alert     # platform rule
  if FIELD != "TEXT" then alert

check checkin "NAME" on HOST
  every DURATION [grace DURATION]         # grace defaults to 1 hour
  grace DURATION                          # or on a line of its own
  with token file "/absolute/path"        # optional
  if failed then alert                    # the default, may be omitted
  if body matches "REGEX" then alert
  if FIELD matches "REGEX" then alert     # platform rule, also allowed here
  if FIELD != "TEXT" then alert
```

`FIELD` is one of `distro`, `os_name`, `os_release` (same as `kernel`), `os_version`,
`machine`: the platform fields of the host, see [check-ins](checkins.md#platform-of-agent-less-hosts).

Limits: a period is 60 seconds to 366 days, a grace 0 to 366 days. A check-in name has at
most 128 characters and no `/`. A host, a check-in per host, a token file, a `policy`, an
`every` and an `expect service` may each be given once. The path of a token file must be
absolute and different for every check-in.

### Example

```
set policy open

check host gk4
  policy whitelist
  expect service "restic backup status"
  if distro matches "NixOS" then alert

check checkin "restic backup" on gk4
  every 2 days grace 1 day
  with token file "/run/secrets/monarch/checkins/gk4-restic"
  if body matches "repo locked" then alert
```

## Managed check-ins

`check checkin "NAME" on HOST` declares a check-in. On reload Monarch

- creates it, or updates the period and grace of an existing one;
- **adopts** an existing unmanaged check-in with the same host and name: it keeps its token
  (so deployed ping URLs keep working) unless a token file is given;
- creates a host that does not exist yet, as an agent-less host;
- deletes managed check-ins that are no longer declared, with an informational event
  (`rule`, "removed from the rules file"). An agent-less host that is left without any
  check-in and is not named in the rules disappears with the last one. Unmanaged check-ins
  are never touched.

Without a rules file at all (or with an empty one), managed check-ins are deleted at the next
start, the same way provisioned API tokens go when they are no longer configured.

**Tokens.**

- With `with token file`, the token is read from that file **on the server** at every reload.
  A change of the file changes the token. It must be 20 to 256 URL-safe characters
  (`A-Z a-z 0-9 - _ .`; trailing whitespace is ignored). This lets a secrets manager share one
  secret between the server and the client: the client builds the URL
  `https://monarch.example.com/ping/<contents of the file>`. An unreadable or invalid file
  fails the reload; the message names the file, never the token.
- Without it, a token is generated at the first reload. Monarch stores only a hash, so it
  cannot show it: an admin gets a URL with `monarchctl checkin rotate` (or the web UI).
  Later reloads keep the token.

**Read-only.** The API refuses to change or delete a managed check-in (`409`, "declared in
the rules file"). The only exception is rotating the token of one that has no token file. The
web UI and `monarchctl checkin` show them as managed.

## Body rules

`if body matches "REGEX" then alert` on a check-in: a success ping (`/ping/<token>`,
`/<token>/0`) whose body matches the regular expression (Rust regex syntax, matched against
the kept tail of the body) counts as a failure. The check-in fails with an event that names
the rule; the next clean success recovers it. The ping log still records what was received
(kind `success`). `fail` and non-zero exit pings fail anyway.

## Platform rules

`if distro != "NixOS 25.11" then alert` or `if os_release matches "^5\." then alert`, in a
`check host` or `check checkin` block, are evaluated whenever the platform data of the host
changes: an upload to `/meta`, an admin update, a Monit report. `matches` alerts when the regex
matches, `!=` alerts when the value is different from the text. A field without a value never
violates a rule.

All platform rules of a host are checked together on a synthetic service called `platform`
(type `platform`, `type_id` 101) of that host. A violation fails it, with an event that names
the rule; when all rules hold again it recovers. The service goes away with the rules.

## Service policy: open and whitelist

The policy of a host is its `policy` line, else `set policy`, else `open`.

**open** is how Monarch always worked: Monit agents may report any service, and (with the host's
ping key, below) jobs may create check-ins on the fly.

**whitelist**: only declared things count.

- A Monit service that is neither named by `expect service` nor a check-in is **not stored**.
  The `system` service of the agent (type system) is always allowed.
- Events of rejected services are dropped.
- For every rejected service name Monarch writes **one** event with state `failed`, so it
  alerts through the usual notification channels, and not one per report. It recovers (a
  `succeeded` event) when the service is declared or the agent stops reporting it. The host
  page lists what is being turned away.
- The agent is **not** told with an error status. The collector still answers `200` with a
  plain-text body that names the rejected services, and a header `X-Monarch-Rejected`. The
  reason: Monit treats a non-2xx answer from `set mmonit` as a failed delivery, logs it and
  queues the events for retry; a 4xx for a report that was otherwise fine would make every
  agent retry and log noise forever, and the whole ingest would look broken. Whether this Monit
  version writes the body of a 2xx answer to its log was not verified. The visible places are
  the event, the host page and the `X-Monarch-Rejected` header (`curl -i`).
- A ping on the host's ping key for a check-in that is not declared answers **403** with a
  plain-text reason, for example
  `check-in 'foo' is not declared for host gk4 (policy whitelist)`. `monarch-ping` prints it as
  a warning (never changing the exit code of the wrapped command). It writes the same
  deduplicated `failed` event, at most 50 distinct names per host.

**Expected services (both policies).** For a host with a Monit agent, a service named by
`expect service` that is absent from a report raises a failed event
`expected service "X" missing`, once, and a `succeeded` event when it is reported again. Hosts
without an agent have no reports to compare, so they are not checked.

## Ping keys

In an `open` host, jobs create their own check-in. An admin creates a **ping key** for the
host (`monarchctl host ping-key gk4`, `POST /api/hosts/:id/ping-key`, shown once, rotated with
`--rotate`). Then

```
POST /ping/k/<ping_key>/<slug>             success
POST /ping/k/<ping_key>/<slug>/start
POST /ping/k/<ping_key>/<slug>/fail
POST /ping/k/<ping_key>/<slug>/<exit code>
POST /ping/k/<ping_key>/<slug>/meta
```

(`GET` works as well, except for `/meta`) creates the check-in `<slug>` on that host at the first
ping, with the default period and grace (`autocreate_period`, default `1d`, and
`autocreate_grace`, default `1h`), and then behaves like a normal check-in with its own token
(rotate it to get a plain URL). A slug is `[a-z0-9][a-z0-9._-]{0,63}`; `start`, `fail`, `log` and
`meta` are reserved. `400` for an invalid slug, `404` for an unknown key, `409` if a Monit
service of that name exists on the host.

The shape cannot be mistaken for a normal ping: it starts with the literal segment `k`, keys
start with `mpk_`, and tokens that come from a token file must be 20 or more URL-safe characters
and are looked up only in `/ping/<token>[/<kind>]` (a one-segment token and a second segment from
the kind list). Use `monarch-ping --url https://host/ping/k/<key>/<slug>` in a wrapper.

## Basic auth on the ping routes

`ping_auth = "off"` (default) or `"basic"` in the configuration, overridable per host with
`ping auth basic|off`. When on, every `/ping/...` route of that host (token and ping key routes,
including `/meta`) also needs HTTP basic auth of a Monarch user with the `collector` or `admin`
role; otherwise the answer is `401` with `WWW-Authenticate: Basic realm="monarch ping"`. An
unknown token is challenged the same way, so nothing can be probed anonymously. With the
default (`off`) nothing changes.

`monarch-ping` takes `--user NAME` and `--password-file FILE` (or `MONARCH_PING_USER`,
`MONARCH_PING_PASSWORD_FILE`); credentials in the URL (`https://user:password@host/ping/...`)
work as well. The password is never printed. Put a user and its password in the file with
`ensure_users` on NixOS.

## NixOS

```nix
services.monarch = {
  rules = [
    ''
      check host gk4
        policy whitelist
        expect service "restic backup status"
    ''
    ''
      check checkin "restic backup" on gk4
        every 2 days grace 1 day
        with token file "/run/credentials/monarch.service/gk4-restic"
    ''
  ];
  # The secret is a runtime path; the unit (a dynamic user) gets a copy as a credential.
  rulesCredentials.gk4-restic = config.sops.secrets."monarch/checkins/gk4-restic".path;
};
```

- `services.monarch.rules`: list of strings, joined by newlines (default empty).
- `services.monarch.rulesFile`: a file instead; the default is generated from `rules`, or null when
  that is empty. It is checked with `monarch check-rules` when the system is built, so an invalid
  file never gets deployed.
- `services.monarch.rulesCredentials`: `name = path` of runtime secrets to hand to the service as
  systemd credentials, available as `/run/credentials/monarch.service/<name>`.

The file is installed as `/etc/monarch/rules` and set as `rules_file`. A change of the rules
reloads the unit (`ExecReload` sends `SIGHUP`) instead of restarting it. Token files are read at
runtime and never end up in the Nix store.
