# Monit agents

Monit agents push their status to Monarch over Monit's native M/Monit
protocol. No agent changes are needed beyond a `set mmonit` line. To have
Monarch poll an agent instead, see [pull mode](pull-mode.md).

## Pointing Monit at Monarch

Add this to each agent's `monitrc`:

```
set mmonit https://USER:PASSWORD@monarch.example.com/collector

# Optional, but needed for start/stop/restart from the UI. Monit sends these
# credentials along with each report ("register credentials" is the default).
set httpd port 2812
  allow monit:changeme
```

`USER:PASSWORD` is any Monarch account. A dedicated account with the
`collector` role (it cannot sign in to the UI) is recommended. Monit supports
several `set mmonit` lines, so Monarch can run next to an existing M/Monit
while you try it out.

To limit which agents may report, use `collector_allowlist` and
`collector_denylist` in the [configuration file](configuration.md).

## Service actions

For start, stop, restart, monitor, unmonitor and remonitor, Monarch connects to
the address Monit announces for its HTTP interface (or to the address the
report came from when Monit listens on all interfaces).

If that is not reachable (NAT, agents reachable only over a VPN such as
Tailscale), set an *action URL template* under *Settings → Hosts*, for example
`http://{short_hostname}.tailnet.ts.net:{port}`. Placeholders: `{hostname}`,
`{short_hostname}`, `{scheme}`, `{port}`, `{address}`. The template can also be
pinned with `action_url_template` in the config file.

A per-host URL and credential override (*Settings → Hosts*, or the host's
settings) takes precedence over the template.

## Program check metrics

A `check program` script can report numbers for Monarch to chart by ending
the first line of its output with Nagios-style performance data:

```text
1 running, 0 waiting | running=1 waiting=0 kv=72%;90;95;0;100 gen=18tok/s
```

Everything after the first `|` on the first line is a space-separated list of
`label=value[unit][;warn[;crit[;min[;max]]]]`; quote a label with spaces as
`'gen rate'=18`. The unit may be any letters, `%` and `/` (`ms`, `s`, `B`,
`%`, `tok/s`). Each label becomes a series (`perf:<label>`) with the same
history and downsampling as the built-in metrics. The service page draws one
chart per unit, and the service row shows the first two values.

At most 24 entries per check are kept, labels are limited to 64 characters
and entries that do not parse are skipped. Monit itself does not look at the
performance data: alert on the script's exit status as usual.


## Allowing only declared services

By default a host may report any service. With the `whitelist` policy of the [rules file](rules.md#service-policy-open-and-whitelist)
only the services named by `expect service` (and the system service) are stored; the others are turned away with a
deduplicated `failed` event, while the report is still accepted (`200`, with the rejected names in the body and the
`X-Monarch-Rejected` header). A declared service that stops being reported raises an event too.
