# Nightly publications rehearsal

This is a **manual one-shot for a disposable Linux fixture**, not a production
unit. It is not connected to a timer, deploy, Docker, or any other site service.
Do not use the live data volume, an alias/mount of it, or a copy with another
writer. This template does not configure any public service or network access.

Use the staging daemon verifier in `scripts/native-daemons/launch.py`. In
the isolated guest, place that verifier and `publish.py` under the same
root-controlled `/opt/tarkovstats-native-daemons` directory; attest and unpack
an independently pinned Rust archive using the verifier's documented procedure.
The unit instance is the exact `REVISION.SHA256` of that archive. Neither a
self-reported executable revision nor the presence of a binary is sufficient.

Under a root-owned `/var/lib/tarkovstats-native-publications-rehearsal`, prepare:
- `COPY.RECEIPT`: root-owned, 0644 regular file with exactly two
  newline-terminated lines, `REHEARSAL-ONLY` and that same instance;
- `writer.lock`: one root-owned empty regular file readable by the unit's
  private user. Keep its inode unchanged while the fixture is in use;
- `copy/`: a private 0700 directory owned by the dedicated
  `ts-stage-publish` user. Seed or independently restore three separate
  SQLite databases, `players.db`, `progression.db` and
  `average-publications.db`, with no external mounts, other writers, links,
  or unrelated files. The copy and its control files must be on the guest's
  root filesystem, not separately mounted. Only this persistent data directory is writable
  by the unit.

The unit executes the verified Rust role with `--without-tempo` and fixed
paths, a clean environment, and a nonblocking lock shared across release
instances. systemd sends TERM to the Rust controller first, then caps
termination of the entire cgroup. Start it manually only in the isolated
fixture. Lock contention exits **75** before Rust starts; Rust can also exit
**75** on deferral or deadline. A nonzero status means the run was incomplete,
not rolled back: some scopes may already have committed. After every exit,
check the phase reports and stored generations before retrying. A successful
repeat can skip generation. This rehearsal does not establish the identity,
consistency, writer fencing or operational readiness of any production database.
