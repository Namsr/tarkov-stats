# Proposed continuous native AXIS ownership

This is an isolated source proposal, not a Compose installation or a Caddy
change. The writer is absent in the default project. A profile enables its
definition only; do not start it from an ordinary site upgrade, a daemon
restart, or a scheduler. The role has no host ports, no provider credentials
from the web role, no Node binary and no dynamic command dispatch.

Use only the same verified immutable local OCI as the native site, the
pre-existing approved data volume, and an explicitly verified external
egress bridge. Check the actual background slice and its 512 MiB/256 MiB
limits; declaring a cgroup parent name is not proof the intended slice
is active. The installed legacy deployment caps AXIS TLS at 1.2; the
native role intentionally does not assume this is needed or change its own
TLS defaults. Before activation, test actual VPS egress with the approved
exact image under `run-axis-worker --once --dry-run` against a private
restored scratch copy. Dry-run is an operator probe, not the configured
continuous command. If actual failure is in TLS negotiation, explicitly
review the smallest AXIS-only transport correction and retest that digest;
never weaken certificate or hostname verification. Do not reset lease
timestamps because `state=ok` can mean a recent-cooldown skip; require due
standings/archive publication or an explained authoritative unchanged
response and new observed cycle evidence.

Before changing write authority, stop the old AXIS container and fence
Compose/manual/restart paths, confirm no other writer lease, and capture
its immutable rollback identity and effective configuration. Do not hold
the general data-sync flock forever. The native role uses the established
internal transaction/lease limits and does not replace backup fencing.
Stop it before a coherent backup or rollback, confirm it actually exited,
and verify public AXIS reads from its last-good storage through both Caddy
zones. Do not switch old writers back onto newly mutated SQLite without a
verified scratch compatibility/restore decision. The separate Discord bot
is outside this role and is not activated.
