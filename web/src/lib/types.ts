// Types mirroring docs/API.md — keep in sync with the backend contract.

export type Role = "admin" | "operator" | "viewer" | "collector";

export interface User {
  id: number;
  username: string;
  role: Role;
  created_at: number;
  last_login: number | null;
  auth_source: "local" | "oidc";
  /** Has a single sign-on identity (SSO account, or a local one linked to it). */
  sso: boolean;
  email: string | null;
  /** Uploaded profile picture version (unix time of the last change), 0 for
   * a Gravatar, null: none. */
  avatar: number | null;
}

export interface Me {
  user: User | null;
  setup_required: boolean;
  version: string;
  /** Single sign-on provider, when configured. */
  oidc: { name: string } | null;
  /** Whether username/password sign-in is offered. */
  password_login: boolean;
}

export type ServiceType =
  | "filesystem"
  | "directory"
  | "file"
  | "process"
  | "host"
  | "system"
  | "fifo"
  | "program"
  | "net"
  | "checkin"
  | "platform";

/** One row of a check-in's ping log (`GET /api/checkins/{id}/pings`). */
export interface CheckinPing {
  id: number;
  ts: number;
  kind: "start" | "success" | "fail" | "log" | "meta";
  exit_code: number | null;
  body: string | null;
  remote: string | null;
  /** Seconds since the matching start, when the log has it. */
  duration: number | null;
}

export type ServiceState = "ok" | "failed" | "unmonitored" | "pending" | "init";
export type HostState = "ok" | "degraded" | "offline";
export type EventState = "succeeded" | "failed" | "changed" | "changed_not" | "init";

export interface ServiceCounts {
  total: number;
  ok: number;
  failed: number;
  unmonitored: number;
  pending: number;
}

export interface HostSystem {
  uptime: number | null;
  cpu: number | null;
  cpu_user: number | null;
  cpu_system: number | null;
  cpu_wait: number | null;
  mem_percent: number | null;
  mem_kb: number | null;
  swap_percent: number | null;
  swap_kb: number | null;
  load: [number, number, number] | null;
}

export interface HostSummary {
  id: number;
  monit_id: string;
  hostname: string;
  display_name: string | null;
  description: string | null;
  state: HostState;
  online: boolean;
  ignored: boolean;
  /** No Monit agent: the host exists for its check-ins only. */
  agentless: boolean;
  last_seen: number;
  first_seen: number;
  poll: number;
  monit_version: string | null;
  monit_uptime: number | null;
  os: { name: string | null; release: string | null; version: string | null; machine: string | null; distro: string | null };
  /** When an agent-less host's platform was last set (check-in metadata or an admin). */
  platform_updated_at: number | null;
  cpu_count: number | null;
  mem_total_kb: number | null;
  swap_total_kb: number | null;
  hostgroups: string[];
  services: ServiceCounts;
  system: HostSystem;
  sparkline: { cpu: number[]; mem: number[] };
  failing: string[];
  muted_services: string[];
  muted_until: number | "forever" | null;
  can_act: boolean;
  source: "push" | "pull";
  target_id: number | null;
}

// NOTE: API.md declares `HostDetail extends HostSummary` but redefines
// `services` as Service[]; the detail payload therefore carries the service
// list instead of the counts (counts are derived client-side).
/** A service or check-in turned away by a `whitelist` policy. */
export interface RejectedItem {
  kind: "service" | "checkin";
  name: string;
  since: number;
}

export interface RulesHost {
  name: string;
  policy: "open" | "whitelist" | null;
  ping_auth: "off" | "basic" | null;
  expect: string[];
  platform: string[];
}

export interface RulesCheckin {
  host: string;
  name: string;
  period: number;
  grace: number;
  token_file: boolean;
  body: string[];
  platform: string[];
}

/** `GET /api/rules`: the active rules file. */
export interface RulesInfo {
  file: string | null;
  source: string | null;
  loaded_at: number | null;
  error: string | null;
  error_at: number | null;
  policy: "open" | "whitelist";
  ping_auth: "off" | "basic";
  hosts: RulesHost[];
  checkins: RulesCheckin[];
}

export interface HostDetail extends Omit<HostSummary, "services"> {
  policy: "open" | "whitelist";
  policy_source: "default" | "global" | "host";
  ping_auth: "off" | "basic";
  ping_key_set: boolean;
  rejected: RejectedItem[];
  controlfile: string | null;
  incarnation: number | null;
  startdelay: number | null;
  httpd: { address: string | null; port: number | null; ssl: boolean; unixsocket: string | null } | null;
  remote_addr: string | null;
  monit_url: string | null;
  monit_url_source: UrlSource | null;
  override_url: string | null;
  override_username: string | null;
  has_override_password: boolean;
  override_ssh: { destination: string; port: number | null } | null;
  has_reported_credentials: boolean;
  tls_skip_verify: boolean;
  servicegroups: Record<string, string[]>;
  services: Service[];
}

/** How the action URL was decided (see `HostRow::monit_url`). */
export type UrlSource = "override" | "template" | "reported" | "remote_addr";

/** Settings → Hosts row: how Monarch reaches a host's Monit HTTP interface. */
export interface HostAccess {
  id: number;
  hostname: string;
  display_name: string | null;
  online: boolean;
  source: "push" | "pull";
  target_id: number | null;
  httpd: HostDetail["httpd"];
  remote_addr: string | null;
  monit_url: string | null;
  monit_url_source: UrlSource | null;
  override_url: string | null;
  override_username: string | null;
  has_override_password: boolean;
  override_ssh: { destination: string; port: number | null } | null;
  has_reported_credentials: boolean;
  tls_skip_verify: boolean;
  replacement_of: number | null;
  replacement_hostname: string | null;
}

export interface Port {
  hostname: string;
  port: number;
  protocol: string;
  type: string;
  request: string | null;
  response_ms: number | null;
  cert_valid_days: number | null;
}

export interface UnixSocket {
  path: string;
  protocol: string;
  response_ms: number | null;
}

// ServiceData is type dependent; every field is optional.
export type ServiceData = Record<string, any>;

export interface Service {
  id: number;
  host_id: number;
  name: string;
  type: ServiceType;
  type_id: number;
  state: ServiceState;
  status_text: string;
  status: number;
  monitor: number;
  monitor_mode: "active" | "passive";
  pending_action: string | null;
  every: string | null;
  collected_at: number;
  state_since: number | null;
  groups: string[];
  events: number;
  data: ServiceData;
}

export interface ServiceDetail extends Service {
  host: HostSummary;
  recent_events: MonarchEvent[];
}

export interface MonarchEvent {
  id: number;
  host_id: number | null;
  host: string | null;
  service: string | null;
  service_type: ServiceType | null;
  kind: string;
  kind_label: string;
  state: EventState;
  action: string | null;
  message: string;
  created_at: number;
  source: "monit" | "monarch";
  acked_by: string | null;
  acked_at: number | null;
}

export interface ServiceRef {
  host_id: number;
  host: string;
  service: string;
  type: ServiceType;
  status_text: string;
  since: number | null;
}

export interface ProcessRef {
  host_id: number;
  host: string;
  service: string;
  cpu: number | null;
  mem_kb: number | null;
  mem_percent: number | null;
}

export interface FilesystemRef {
  host_id: number;
  host: string;
  service: string;
  percent: number;
  used_mb: number;
  total_mb: number;
}

export interface Overview {
  hosts: { total: number; online: number; offline: number; degraded: number };
  services: ServiceCounts;
  events_24h: number;
  failing: ServiceRef[];
  unmonitored: ServiceRef[];
  top_cpu: ProcessRef[];
  top_mem: ProcessRef[];
  filesystems: FilesystemRef[];
  recent_events: MonarchEvent[];
  activity: { ts: number; ok: number; failed: number }[];
}

export type MetricPoint = [number, number, number | null, number | null];

export interface MetricsResponse {
  resolution: number;
  series: { metric: string; points: MetricPoint[] }[];
}

export interface EventsResponse {
  events: MonarchEvent[];
  has_more: boolean;
}

export type ChannelKind = "webhook" | "ntfy" | "gotify" | "slack" | "discord" | "telegram" | "email" | "apprise" | "webpush" | "exec";

export interface ChannelFilter {
  hosts: string | null;
  services: string | null;
  states: EventState[];
  include_heartbeat: boolean;
  /** Event kinds this channel receives; null = all. */
  events: string[] | null;
  /** Collection window in minutes; null = the global setting. */
  group_minutes: number | null;
}

export interface Channel {
  id: number;
  name: string;
  kind: ChannelKind;
  enabled: boolean;
  /** Receives the events no other channel claims. */
  default: boolean;
  config: Record<string, string>;
  filter: ChannelFilter;
  last_status: string | null;
  last_sent_at: number | null;
  created_at: number;
}

export interface Settings {
  public_url: string;
  retention: { raw_hours: number; rollup_5m_days: number; rollup_1h_days: number; events_days: number };
  heartbeat_grace: number;
  /** Event kinds that never trigger notifications. */
  disabled_events: string[];
  /** Notifications are collected into one message for this many minutes (0 = off). */
  group_minutes: number;
  /** e.g. `http://{short_hostname}.tailnet.ts.net:{port}`; empty = unset. */
  action_url_template: string;
  /** Pinned by the configuration file (read only). */
  action_url_template_managed: boolean;
  /** Fall back to Gravatar (proxied by the server) for users with an email. */
  gravatar: boolean;
  /** How to handle a new Monit ID after a host has been silent long enough. */
  host_deduplication: "auto" | "confirm" | "off";
  /** Minutes a host must be silent before it can be considered replaced. */
  host_deduplication_delay_minutes: number;
  collector_url: string;
}

export interface ServiceListItem {
  host_id: number;
  host: string;
  host_state: HostState;
  name: string;
  type: ServiceType;
  type_id: number;
  state: ServiceState;
  /** The host is offline, so `state` is from its last report. */
  stale: boolean;
  status_text: string;
  state_since: number | null;
  pending_action: string | null;
}

export interface ServicesResponse {
  services: ServiceListItem[];
  /** Per state (offline hosts' services under "stale"), ignoring the state filter (for tab badges). */
  counts: Partial<Record<ServiceState | "stale", number>>;
}

export interface CheckAlert {
  host_id: number;
  host?: string | null;
  service: string;
  muted: boolean;
  /** Event kinds that notify for this check; null = follow the global settings. */
  events: string[] | null;
  /** Channel ids that receive this check's events; null = normal routing. */
  channels: number[] | null;
  updated_at: number | null;
}

export interface EventKind {
  kind: string;
  failed: string;
  succeeded: string;
}

export interface PushSubscriptionInfo {
  id: number;
  endpoint: string;
  user_agent: string | null;
  created_at: number;
  last_ok: number | null;
}

export type StreamMessage =
  | { type: "host"; host: HostSummary }
  | { type: "host_removed"; id: number }
  | { type: "event"; event: MonarchEvent }
  | { type: "target"; target: Target }
  | { type: "ping"; ts: number };

export type ServiceAction = "start" | "stop" | "restart" | "monitor" | "unmonitor" | "remonitor";

export interface Target {
  id: number;
  name: string;
  url: string;
  username: string | null;
  has_password: boolean;
  ssh: { destination: string; port: number | null } | null;
  interval: number;
  tls_skip_verify: boolean;
  enabled: boolean;
  managed: boolean;
  host_id: number | null;
  last_status: string | null;
  last_polled_at: number | null;
  created_at: number;
}

export interface TargetInput {
  name: string;
  url: string;
  username?: string | null;
  password?: string | null;
  ssh?: { destination: string; port?: number | null } | null;
  interval?: number;
  tls_skip_verify?: boolean;
  enabled?: boolean;
}

export interface TargetTestResult {
  ok: boolean;
  message: string;
  hostname: string | null;
  monit_version: string | null;
  services: number | null;
  latency_ms: number | null;
}

export interface ApiToken {
  id: number;
  name: string;
  prefix: string;
  created_at: number;
  last_used: number | null;
  expires_at: number | null;
  managed: boolean;
}
