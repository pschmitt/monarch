# Check-ins

A check-in is a dead man's switch, like the ones of
[healthchecks.io](https://healthchecks.io). A job reports to Monarch when it
runs, and Monarch raises an event and notifies your channels when the job
reports a failure or does not report in time. Use it for hosts without a Monit
agent (laptops) and for jobs Monit cannot see, such as backups.

## Create a check-in

```sh
monarchctl checkin create laptop backup --period 1d --grace 1d
```

This prints a ping URL such as `https://monarch.example.com/ping/<token>`. It is
shown **only once**; `monarchctl checkin rotate <id>` issues a new one. Without a
host called `laptop`, Monarch creates an agent-less host of that name: it is never
marked offline, and its health is its check-ins. A host that has a Monit agent
can have check-ins too.

`--period` is how often the job should report, `--grace` how long to wait beyond
that before alerting. The check-in alerts when neither a success nor a failure
arrived within `period + grace`. It also works through the API:
[`POST /api/checkins`](API.md#check-ins).

## Report from a job

```sh
curl -fsS -m 10 --retry 5 -X POST --data-binary @backup.log \
  https://monarch.example.com/ping/<token>
```

| URL | Meaning |
| --- | --- |
| `/ping/<token>` | The job succeeded |
| `/ping/<token>/start` | The job started (only the start time is recorded) |
| `/ping/<token>/fail` | The job failed |
| `/ping/<token>/log` | Attach a log, no state change |
| `/ping/<token>/<status>` | Exit status: `0` succeeded, anything else failed |

GET and POST both work. The optional body, at most the last 10 KB, is shown on
the check-in's service page.

## Ping log

Every ping is also written to a log: time, kind (`start`, `success`, `fail`, `log`, `meta`),
exit status if the URL had one, the body (the same last 10 KB as above) and the address it
came from (the first `X-Forwarded-For` entry behind a reverse proxy). The newest 100 pings
per check-in are kept; change that with `ping_log_keep` in the
[configuration](configuration.md). The log raises no events and no notifications: events
remain state transitions (failed, recovered, overdue).

```sh
monarchctl checkin log backup --host laptop -n 20
```

The service page of a check-in shows the same table to admins, with the duration from the
matching `start` when there is one, and the body expandable per row. See
[`GET /api/checkins/:id/pings`](API.md#check-ins).

## Declared check-ins and ping keys

Check-ins can be declared in the [rules file](rules.md): they are then managed (read-only
in the API, CLI and web UI), may share their token with the client through a token file, and
can raise failures from the body of a ping. A host with the `open` policy can also hand out a
per-host **ping key**: `POST /ping/k/<key>/<name>` creates the check-in `<name>` on its first
ping. With the `whitelist` policy an undeclared name answers `403`. Optionally, ping routes can
require HTTP basic auth (`ping_auth`). All of it is described in [rules](rules.md).

## monarch-ping

`monarch-ping` is a small client in the spirit of runitor. It wraps a command: it pings
`/start`, runs the command, then pings `/<exit code>` with the last 10 KB of its output.
It exits with the command's exit code and passes the output through.

```sh
monarch-ping --url-file /run/secrets/backup-ping -- restic backup /srv
```

Without a command it sends one ping:

```sh
monarch-ping --url-file /run/secrets/backup-ping                       # success
monarch-ping --url-file /run/secrets/backup-ping --fail --body-file x.log
monarch-ping --url-file /run/secrets/backup-ping --exit-code 2
```

| Option | Meaning |
| --- | --- |
| `--url URL` | The ping URL. It is a secret and shows up in the process list; prefer the next two |
| `--url-file FILE` | Read the URL from a file, such as a secret's path |
| `MONARCH_PING_URL` | The URL from the environment (used when neither flag is given) |
| `--meta`, `MONARCH_PING_META=1` | Also send the host's platform, see below. Off by default |
| `--no-meta` | Do not send it, even when `MONARCH_PING_META` is set |
| `--user NAME`, `--password-file FILE` | HTTP basic auth for servers with `ping_auth = "basic"`; also `MONARCH_PING_USER`, `MONARCH_PING_PASSWORD_FILE`, or `https://user:password@host/ping/...`. The password is never printed |
| `--timeout SECS` | Timeout of each request, default 10 |
| `--retries N` | Retries after a network error or a 5xx answer, default 3 |
| `--fail`, `--exit-code N`, `--body-file F` | For the form without a command; `-` reads the body from stdin |

A failing ping or metadata upload only prints a warning: it never changes the exit code of
the wrapped command. The token, a ping key and the password are not printed in warnings; the reason an answer gave (for example the 403 of a `whitelist` host) is. Used without a command, an
unreachable server is an error (exit status 2).

Build it with `nix build .#monarch-ping`, a package that holds just this binary
(`cargo build --release` in `ping/` works too).

## Platform of agent-less hosts

Hosts with a Monit agent get their platform from its reports. For an agent-less host it is
empty, and entirely optional: check-ins and their status never depend on it. When set, the
host page shows it, in the same columns as for Monit hosts.

| Field | Holds | Example |
| --- | --- | --- |
| `os_name` | Kernel name, `uname -s` | `Linux` |
| `os_release` | **Kernel release**, `uname -r` | `6.12.1` |
| `os_version` | Kernel build string, `uname -v` | `#1-NixOS SMP PREEMPT_DYNAMIC ...` |
| `machine` | Architecture, `uname -m` | `x86_64` |
| `distro` | Distribution (agent-less hosts only), `PRETTY_NAME` of os-release | `NixOS 25.11 (Xantusia)` |
| `cpu_count` | Number of CPUs | `8` |
| `mem_total_kb`, `swap_total_kb` | Memory and swap in KiB, as in `/proc/meminfo` | `16314388` |

Every field is optional. Absent fields stay as they are; `null` or an empty string clears
one. Text is at most 256 characters without control characters, `cpu_count` is 1 to
100000, memory and swap are non-negative. Unknown fields are rejected, so typos do not go
unnoticed.

A host that has a Monit agent is never changed: both ways below answer `409 Conflict`, and
the agent's data stays.

### From the host

`POST /ping/<token>/meta` with a JSON body. It is not a ping: the check-in's state, last
ping and deadline do not change, and it does not count as a sign of life. Answers: `200`,
`400` for an invalid body, `404` for an unknown token, `409` for a host with an agent.

`monarch-ping --meta` does it for you. By hand, on Linux:

```sh
URL=https://monarch.example.com/ping/<token>
. /etc/os-release
jq -n \
  --arg distro "${PRETTY_NAME:-$NAME $VERSION}" \
  --arg os_name "$(uname -s)" \
  --arg os_release "$(uname -r)" \
  --arg os_version "$(uname -v)" \
  --arg machine "$(uname -m)" \
  --argjson cpu_count "$(nproc)" \
  --argjson mem_total_kb "$(awk '/^MemTotal:/ {print $2}' /proc/meminfo)" \
  --argjson swap_total_kb "$(awk '/^SwapTotal:/ {print $2}' /proc/meminfo)" \
  '$ARGS.named' |
  curl -fsS -m 10 --retry 3 -H 'Content-Type: application/json' --data @- "$URL/meta"
```

### By an admin

Set the same fields once, without any script:

```sh
monarchctl platform nas --distro "Debian 12 (bookworm)" --kernel 6.1.0-18 --os-name Linux \
  --machine aarch64 --cpus 4 --mem-kb 4000000
```

See [monarchctl](cli.md#platform-of-agent-less-hosts) and
[`PATCH /api/hosts/:id`](API.md#hosts).

## What you see

Every check-in is a service of type *Check-in* on its host, so host pages, the
services list, events, per-check alert settings and notifications work as for
any Monit service. It is `init` until the first ping, `ok` after a success and
`failed` after a failure or when overdue. The next success raises a recovery
event.

## Migrate from healthchecks.io

1. Create a check-in for each check, with the period and grace of the old one.
2. In your scripts, replace the base URL and the UUID with the new ping URL. The
   `/start`, `/fail`, `/log` and exit status variants keep working.
3. Run each job once, or wait for it, and check that the service turns `ok`.

Make sure `public_url` is set (see [configuration](configuration.md)), or the
printed ping URL is built from the address you used to reach the API.
The `/ping/` path must be reachable from the jobs; see
[reverse proxy](reverse-proxy.md).
