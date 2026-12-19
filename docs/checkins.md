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
