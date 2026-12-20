-- Platform data of agent-less hosts, set by an admin or by the host itself through
-- POST /ping/<token>/meta. Monit agents keep filling os_name, os_release, os_version,
-- machine, cpu_count, mem_total_kb and swap_total_kb from their reports.
-- `distro` is the distribution (PRETTY_NAME), which Monit does not report.
ALTER TABLE hosts ADD COLUMN distro TEXT;
-- When an agent-less host's platform was last set.
ALTER TABLE hosts ADD COLUMN platform_updated_at INTEGER;
