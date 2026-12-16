#!/usr/bin/env python3
"""Read-only TarkovStats host snapshot; explicit opt-in private delivery."""
import argparse
from collections import Counter
import datetime as dt
import json
import math
import os
from pathlib import Path
import re
import statistics
import subprocess
import tempfile
import time
import urllib.error
import urllib.request

UNITS = ("daily-cycle", "regular-index-sync", "pve-index-sync", "arena-index-sync",
         "seasonal-index-sync", "index-sync", "profile-queue", "leaderboard-materialize",
         "publications", "backup", "deploy")
TAGS = ("tarkovstats-web", "tarkovstats-caddy", "tarkovstats-profile-challenge",
        "tarkovstats-background", "tarkovstats-axis-discord")
ERRORS = (("out_of_memory", r"out of memory|oom.kill|oomkilled"),
          ("disk_full", r"no space left|enospc"),
          ("sqlite_busy", r"sqlite[_ ](?:busy|locked)|database is locked"),
          ("permission", r"permission denied|eacces"),
          ("rate_limited", r"rate.limit|too many requests"),
          ("timeout", r"timed out|timeout|deadline exceeded"),
          ("connection", r"connection refused|connection reset|econnrefused|econnreset"),
          ("failed", r"\b(error|fatal|failed|panic|exception)\b"))
ERRORS = tuple((name, re.compile(pattern, re.I)) for name, pattern in ERRORS)


def run(args, timeout=8):
    try:
        p = subprocess.run(args, text=True, errors="replace", capture_output=True,
                           timeout=timeout, env={**{k: v for k, v in os.environ.items()
                                   if k not in {"TARKOVSTATS_REPORT_GITHUB_TOKEN", "TARKOVSTATS_REPORT_CF_TOKEN"}}, "LC_ALL": "C"})
        return p.stdout, p.returncode
    except (OSError, subprocess.TimeoutExpired):
        return "", None


def records(data):
    for line in data.splitlines():
        try:
            value = json.loads(line)
            if isinstance(value, dict):
                yield value
        except ValueError:
            continue


def utc(timestamp):
    return dt.datetime.fromtimestamp(timestamp, dt.timezone.utc).isoformat()


def cpu():
    line = Path("/proc/stat").read_text().splitlines()[0].split()[1:9]
    values = list(map(int, line))
    return sum(values), sum(values[3:5])


def host():
    t0, i0 = cpu()
    time.sleep(0.35)
    t1, i1 = cpu()
    mem = {}
    for line in Path("/proc/meminfo").read_text().splitlines():
        name, _, value = line.partition(":")
        if name in {"MemTotal", "MemAvailable", "SwapTotal", "SwapFree"}:
            mem[name] = int(value.split()[0]) * 1024
    load = Path("/proc/loadavg").read_text().split()[:3]
    return {"cpu_logical": os.cpu_count(), "cpu_busy_percent_sample": (
        round(100 * (1 - (i1 - i0) / (t1 - t0)), 1) if t1 > t0 else None),
            "load_avg_1_5_15": [float(x) for x in load], "memory_bytes": mem,
            "network_bytes_since_boot": network(),
            "uptime_seconds": int(float(Path("/proc/uptime").read_text().split()[0]))}


def network():
    stats = {}
    for line in Path("/proc/net/dev").read_text().splitlines()[2:]:
        name, _, data = line.partition(":")
        fields = data.split()
        if name.strip() != "lo" and len(fields) >= 16:
            stats[name.strip()] = {"received": int(fields[0]), "sent": int(fields[8])}
    return stats


def health(port):
    if port is None:
        return None
    status, code = run(["curl", "--silent", "--noproxy", "*", "--output", "/dev/null",
                        "--write-out", "%{http_code}", "--max-time", "3",
                        f"http://127.0.0.1:{port}/healthz"], timeout=4)
    return {"ok": code == 0 and status == "200",
            "http_status": int(status) if status.isdigit() and status != "000" else None}


def filesystems(inodes=False):
    mode = "-Pi" if inodes else "-PB1"
    output, code = run(["df", mode, "-l", "-x", "tmpfs", "-x", "devtmpfs", "-x", "overlay"])
    rows = []
    for line in output.splitlines()[1:]:
        fields = line.split(maxsplit=5)
        if len(fields) != 6:
            continue
        _, total, used, available, percent, mount = fields
        if all(x.isdigit() for x in (total, used, available)) and percent.rstrip("%").isdigit():
            rows.append({"mount": mount, "total": int(total), "used": int(used),
                         "available": int(available), "used_percent": int(percent.rstrip("%"))})
    return {"complete": code == 0, "rows": rows}


def directory_sizes(roots, timeout):
    results = []
    for root in roots:
        output, code = run(["nice", "-n", "19", "du", "-ax", "-B1", "--max-depth=1", "--", root],
                           timeout=timeout)
        sizes = [(int(size), path) for row in output.splitlines()
                 for size, sep, path in [row.partition("\t")] if sep and size.isdigit()]
        results.append({"root": root, "complete": code == 0,
                        "total_bytes": next((size for size, path in sizes if path == root), None),
                        "largest_children": [{"path": path, "bytes": size}
                                             for size, path in sorted(sizes, reverse=True) if path != root][:12]})
    return results


def units():
    keys = ("LoadState", "ActiveState", "SubState", "Result", "ExecMainStatus",
            "ExecMainExitTimestamp")
    rows = []
    for unit in UNITS:
        name = f"tarkovstats-{unit}.service"
        output, code = run(["systemctl", "show", f"--property={','.join(keys)}", name], timeout=2)
        props = {k: v for row in output.splitlines() for k, sep, v in [row.partition("=")]
                 if sep and k in keys}
        rows.append({"unit": name, "available": bool(props) and props.get("LoadState") != "not-found",
                     **props} if props else {"unit": name, "available": False,
                                             "reason": "systemctl_unavailable" if code is None else "unreadable"})
    return rows


def journal(filters, start, end, limit):
    body, code = run(["journalctl", "--no-pager", "--quiet", "-o", "json",
                      f"--since=@{start}", f"--until=@{end}", "-n", str(limit),
                      "--output-fields=MESSAGE,PRIORITY,SYSLOG_IDENTIFIER,_SYSTEMD_UNIT,__REALTIME_TIMESTAMP",
                      *filters], timeout=12)
    rows = list(records(body))
    # journalctl may exit 0 for an empty selection even with insufficient permissions.
    access = os.geteuid() == 0 or bool(output_journal_access())
    return rows, code == 0 and access, len(rows) >= limit


def output_journal_access():
    import grp
    names = {group.gr_name for group in grp.getgrall() if group.gr_gid in os.getgroups()}
    return names.intersection({"systemd-journal", "adm", "wheel"})


def errors(rows):
    counts, recent = Counter(), []
    for row in rows:
        msg = row.get("MESSAGE", "")
        if not isinstance(msg, str):
            continue
        # A proxy's access JSON is HTTP telemetry, not a process error.
        for log in records(msg):
            if isinstance(log.get("status"), int) and isinstance(log.get("request"), dict):
                break
        else:
            severity = str(row.get("PRIORITY", ""))
            kind = next((name for name, pattern in ERRORS if pattern.search(msg)), None)
            if kind is None and severity not in {"0", "1", "2", "3"}:
                continue
            unit = row.get("_SYSTEMD_UNIT")
            tag = row.get("SYSLOG_IDENTIFIER")
            names = tuple(f"tarkovstats-{u}.service" for u in UNITS)
            source = unit if unit in names else tag if tag in TAGS else "kernel_or_systemd"
            kind = kind or "journal_error"
            counts[(source, kind)] += 1
            ts = str(row.get("__REALTIME_TIMESTAMP", ""))
            if ts.isdigit() and 0 < int(ts) < 10**17:
                recent.append({"at_utc": utc(int(ts) / 1e6), "source": source, "category": kind})
    return {"counts": [{"source": s, "category": k, "count": n}
                       for (s, k), n in counts.most_common()],
            "latest": sorted(recent, key=lambda x: x["at_utc"], reverse=True)[:12]}


def traffic(rows, start, end, step=300):
    counts = {}
    seen = 0
    for row in rows:
        msg = row.get("MESSAGE", "")
        if not isinstance(msg, str):
            continue
        for log in records(msg):
            if not isinstance(log.get("request"), dict):
                continue
            t, status = log.get("ts"), log.get("status")
            if type(t) not in (int, float) or not math.isfinite(t) or not start <= t < end:
                continue
            if type(status) is not int or not 100 <= status <= 599:
                continue
            seen += 1
            bucket = counts.setdefault(int(t) // step * step, Counter())
            bucket["requests"] += 1
            bucket[f"{status // 100}xx"] += 1
            if status in {429, 503}:
                bucket[str(status)] += 1
    buckets = [{"at_utc": utc(t), "requests": c["requests"], "4xx": c["4xx"],
                "5xx": c["5xx"], "429": c["429"], "503": c["503"]}
               for t, c in sorted(counts.items())]
    # Compare only observed nonempty 5-minute buckets. Empty or rotated-out logs
    # are not evidence of zero traffic, and partial/capped runs cannot flag spikes.
    hist = [b["requests"] for b in buckets]
    median = statistics.median(hist) if len(hist) >= 6 else None
    spikes = [b for b in buckets if median is not None and b["requests"] >= max(20, 2 * median)]
    return {"source": "Caddy logged requests (not visits or unique users)",
            "observed_requests": seen, "bucket_seconds": step, "observed_bucket_median": median,
            "buckets": buckets, "spikes": spikes}


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


CF_QUERY = """
query Traffic($zone: string, $start: Time, $end: Time) {
  viewer { zones(filter: {zoneTag: $zone}) {
    series: httpRequestsAdaptiveGroups(limit: 48, orderBy: [datetimeHour_ASC],
      filter: {datetime_geq: $start, datetime_lt: $end, requestSource: "eyeball"}) {
      count
      dimensions { datetimeHour }
      avg { sampleInterval }
      sum { visits }
    }
  } }
}
"""


def cloudflare_rows(payload):
    if payload.get("errors"):
        raise ValueError("cloudflare_query_error")
    zones = payload["data"]["viewer"]["zones"]
    if len(zones) != 1:
        raise ValueError("cloudflare_zone_unavailable")
    rows = []
    for row in zones[0]["series"]:
        hour = dt.datetime.fromisoformat(row["dimensions"]["datetimeHour"].replace("Z", "+00:00"))
        count, visits, sample = row["count"], row["sum"]["visits"], row["avg"]["sampleInterval"]
        if any(type(x) not in (int, float) or not math.isfinite(x) or x < 0
               for x in (count, visits, sample)):
            raise ValueError("invalid_cloudflare_metrics")
        rows.append({"at_utc": hour.astimezone(dt.timezone.utc).isoformat(),
                     "requests": count, "visits": visits, "sample_interval": sample})
    return sorted(rows, key=lambda x: x["at_utc"])


def cloudflare_traffic(zones, token, now):
    # Skip the most recent complete hour to allow for Cloudflare's ingest delay.
    end = int(now) // 3600 * 3600 - 3600
    start = end - 24 * 3600
    output = {"from_utc": utc(start), "to_utc_exclusive": utc(end),
              "source": "Cloudflare HTTP analytics, visits are not unique people", "zones": []}
    opener = urllib.request.build_opener(NoRedirect)
    for label, zone in zones:
        body = {"query": CF_QUERY, "variables": {"zone": zone,
                "start": utc(start).replace("+00:00", "Z"), "end": utc(end).replace("+00:00", "Z")}}
        req = urllib.request.Request("https://api.cloudflare.com/client/v4/graphql",
                                     data=json.dumps(body).encode(),
                                     headers={"Authorization": f"Bearer {token}",
                                              "Content-Type": "application/json"})
        try:
            with opener.open(req, timeout=10) as res:
                buckets = cloudflare_rows(json.load(res))
            med = statistics.median([b["visits"] for b in buckets]) if len(buckets) >= 6 else None
            output["zones"].append({"name": label, "available": True, "hourly": buckets,
                                    "visit_spikes": [b for b in buckets
                                                     if med is not None and b["visits"] >= max(10, 2 * med)]})
        except (ValueError, KeyError, IndexError, TypeError, OSError):
            output["zones"].append({"name": label, "available": False, "reason": "analytics_unavailable"})
    return output


def github(path, token, body=None):
    req = urllib.request.Request("https://api.github.com" + path,
                                 data=None if body is None else json.dumps(body).encode(),
                                 method="GET" if body is None else "PATCH",
                                 headers={"Authorization": f"Bearer {token}",
                                          "Accept": "application/vnd.github+json",
                                          "Content-Type": "application/json",
                                          "User-Agent": "tarkovstats-vps-report"})
    with urllib.request.build_opener(NoRedirect).open(req, timeout=12) as res:
        return json.load(res)


def publish(repo, issue, report, token):
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repo) or issue < 1:
        raise ValueError("Invalid snapshot destination")
    path = "/repos/" + repo
    dest = github(path, token)
    if dest.get("private") is not True or dest.get("visibility") != "private":
        raise ValueError("Refusing to publish: destination must be a private GitHub repository")
    issue_path = f"{path}/issues/{issue}"
    target = github(issue_path, token)
    if "pull_request" in target or target.get("title") != "TarkovStats VPS report":
        raise ValueError("Refusing to overwrite an issue other than TarkovStats VPS report")
    # JSON is readable in GitHub and usable from a connector. No raw log fields.
    body = "Latest read-only host snapshot. Request counts are not unique visitors.\n\n"
    body += "````json\n" + json.dumps(report, indent=2, ensure_ascii=True) + "\n````"
    if len(body.encode()) > 60_000:
        raise ValueError("Snapshot is too large to publish; reduce the report window")
    github(issue_path, token, {"body": body})


def collect(args):
    end = int(time.time()) // 300 * 300
    start = end - args.hours * 3600
    system, sys_ok, sys_cap = journal(
        [x for unit in UNITS for x in ("-u", f"tarkovstats-{unit}.service")],
        start, end, args.log_limit)
    docker, dock_ok, dock_cap = journal(
        [f"SYSLOG_IDENTIFIER={tag}" for tag in TAGS], start, end, args.log_limit)
    caddy, caddy_ok, caddy_cap = journal(
        ["SYSLOG_IDENTIFIER=tarkovstats-caddy"], start, end, args.log_limit)
    stats = traffic(caddy, start, end)
    if caddy_cap or not caddy_ok:
        stats["spikes"] = []
    return {"schema_version": 1, "generated_utc": utc(time.time()),
            "window": {"from_utc": utc(start), "to_utc_exclusive": utc(end)},
            "host": host(), "disk_bytes": filesystems(), "disk_inodes": filesystems(True),
            "directories": directory_sizes(args.du_root, args.du_timeout),
            "services": units(), "loopback_healthz": health(args.health_port),
            "errors": {**errors([*system, *docker]), "system_journal_available": sys_ok,
                       "container_journal_available": dock_ok, "limit_reached": sys_cap or dock_cap},
            "traffic": {**stats, "journal_available": caddy_ok, "limit_reached": caddy_cap}}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--hours", type=int, choices=range(1, 25), default=6)
    parser.add_argument("--log-limit", type=int, default=12000)
    parser.add_argument("--du-root", action="append", default=[], metavar="ABSOLUTE_PATH")
    parser.add_argument("--du-timeout", type=int, default=15)
    parser.add_argument("--health-port", type=int, help="Optional port serving local /healthz")
    parser.add_argument("--cf-zone", action="append", default=[], metavar="LABEL=ZONE_ID",
                        help="Optional Cloudflare zone with a read-only Analytics token")
    parser.add_argument("--out", type=Path, help="Atomically write a mode-0600 JSON file instead of stdout")
    parser.add_argument("--publish-repo", help="Opt-in private OWNER/REPO; never the public app repo")
    parser.add_argument("--publish-issue", type=int)
    args = parser.parse_args()
    if not 100 <= args.log_limit <= 25000 or not 1 <= args.du_timeout <= 60:
        parser.error("log-limit must be 100–25000 and du-timeout 1–60 seconds")
    if len(args.du_root) > 5 or any(not Path(p).is_absolute() for p in args.du_root):
        parser.error("use at most five absolute paths for du-root")
    if args.health_port is not None and not 1 <= args.health_port <= 65535:
        parser.error("health-port must be 1–65535")
    args.du_root = [os.path.normpath(p) for p in args.du_root]
    token = os.environ.get("TARKOVSTATS_REPORT_GITHUB_TOKEN")
    if bool(args.publish_repo) != bool(args.publish_issue) or (args.publish_repo and not token):
        parser.error("publishing requires both destination flags and a read/write Issues token")
    if args.out is not None and (args.out.is_symlink() or
                                 (args.out.exists() and not args.out.is_file())):
        parser.error("output must be a regular file, not a symlink")
    zones = [spec.split("=", 1) for spec in args.cf_zone]
    cf_token = os.environ.get("TARKOVSTATS_REPORT_CF_TOKEN")
    if len(zones) > 2 or any(len(z) != 2 or not re.fullmatch(r"[a-zA-Z0-9.-]{1,60}", z[0])
                             or not re.fullmatch(r"[a-fA-F0-9]{32}", z[1]) for z in zones):
        parser.error("use at most two Cloudflare destinations in LABEL=ZONE_ID format")
    if zones and not cf_token:
        parser.error("Cloudflare analytics requires a read-only Analytics token")
    report = collect(args)
    if zones:
        report["edge_traffic"] = cloudflare_traffic(zones, cf_token, time.time())
    payload = json.dumps(report, ensure_ascii=True, indent=2) + "\n"
    if args.out:
        with tempfile.NamedTemporaryFile(mode="w", dir=args.out.parent, delete=False) as handle:
            name = Path(handle.name)
            try:
                handle.write(payload)
                handle.flush()
                os.replace(name, args.out)
            finally:
                name.unlink(missing_ok=True)
    else:
        print(payload, end="")
    if args.publish_repo:
        try:
            publish(args.publish_repo, args.publish_issue, report, token)
        except (ValueError, OSError, urllib.error.URLError) as exc:
            detail = str(exc) if isinstance(exc, ValueError) else (
                f"HTTP {exc.code}" if isinstance(exc, urllib.error.HTTPError) else "network error")
            parser.exit(1, f"Private delivery failed: {detail}\n")


if __name__ == "__main__":
    main()
