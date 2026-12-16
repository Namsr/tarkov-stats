# TarkovStats VPS report

A read-only Linux host collector with no Python dependencies beyond the standard library
(Python 3.8+). This report is independent of the web app. It does not restart services,
change Caddy, query or write the application databases, install anything, or listen on a port.

## Start with a dry run

From a checkout on the VPS, with permissions to read the chosen journal and directories:

```sh
python3 scripts/vps-report.py --hours 6 --out /tmp/tarkovstats-vps-report.json
```

The report includes CPU utilization (brief sample), load averages, host uptime, RAM and swap,
per-interface byte counters, disk capacity and inode usage per local filesystem, recent
systemd job status and exit results, optionally local HTTP health, and categorized journal
errors. It also reports Caddy request peaks (5-minute buckets, HTTP 4xx/5xx and 429/503).
A spike means at least 20 logged requests and at least twice the median of at least six
nonempty observed buckets. The current partial bucket is excluded. Empty, inaccessible,
rotated, or capped logs are not proof of no incidents.

Add `--du-root /var/log`, and separately the real data or backups directory for a top-12 list
of files and subdirectories by **allocated bytes**. `du` is optional, low priority, stays
on one filesystem, and is time-bounded per root. Avoid scanning entire filesystems frequently.
Add `--health-port PORT` only if the existing health endpoint is available at
`http://127.0.0.1:PORT/healthz`; the collector does not publish that endpoint.

Use a dedicated local account and grant only the read access it needs. Note that journal
read groups can grant access to more than TarkovStats, even though the report filters by
known units and container tags. Check a dry-run result on the actual VPS before scheduling.
Its exporter never sends raw journal lines, headers, URLs, client IPs, or secrets from logs;
errors are classified locally and reported as category, time, source, and counts. The
report does include operational metadata such as configured directory paths.

## Requests vs visits

The committed Caddy configuration only logs profile requests and optionally selected
profile page requests; the VPS may have a different live configuration. Those numbers
are **not total site traffic or visits**. For a wider view, configure Cloudflare's
[HTTP Analytics GraphQL API](https://developers.cloudflare.com/analytics/graphql-api/migration-guides/graphql-api-analytics/).
Pass one `--cf-zone LABEL=ZONE_ID` per proxied site zone and provide
`TARKOVSTATS_REPORT_CF_TOKEN` securely, scoped to only those zones with Analytics Read.
Use a zone dedicated to the site, as the query reports zone-wide totals. The report
separately shows 24 completed hourly buckets of requests, visits, the sampling interval,
and visit spikes. It skips the most recent complete hour for ingest delay. These are
Cloudflare visit counts and can be sampled; they are not unique visitors. The collector
reports unavailable data rather than treating an API error as zero traffic.

## Optional outbound private delivery

1. Use a **dedicated private** GitHub repository accessible to you and your intended
   reader. Never use the public TarkovStats repository for operational reports.
2. Open one issue titled exactly `TarkovStats VPS report`. Use a fine-grained GitHub token
   scoped to that private repository with Issues read/write. Keep it on the VPS (e.g. in
   a mode-0600 service environment file); never put a token in the command line, repository,
   issue, or chat.
3. After the dry run and review, optionally call the same collector with
   `--publish-repo OWNER/PRIVATE-REPO --publish-issue NUMBER` and provide
   `TARKOVSTATS_REPORT_GITHUB_TOKEN` in the process environment. Use `--out` as well to
   retain the last local snapshot. Delivery checks visibility and the dedicated issue
   before replacing its body. GitHub may retain issue edit history; keep the repo private.
4. Only after a successful manual run, schedule that same command (for example every 30
   minutes), avoiding overlapping runs. A frequent disk scan is not necessary. No timer
   is installed by this change. A report reader should check `generated_utc` so stale
   reports are not mistaken for a healthy server.

Run tests with `python3 -m unittest discover -s tests -p test_vps_report.py`.
