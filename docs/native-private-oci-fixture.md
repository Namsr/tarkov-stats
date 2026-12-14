# Explicit private Docker proof (release preparation only)

Do not run this on the live VPS or on a workstation Docker context connected to
it. This path touches only a reviewed disposable Linux/amd64 Docker daemon and
synthetic fixtures; it does not install code, publish or transfer an image,
start production roles, or ingest a user backup. The hosted staging workflow
still takes its existing path by default; do not spoof its environment.

1. Choose a separate authorized Docker engine and checkout. Confirm the
   actual Linux Docker socket, Compose plugin, distro Docker datastore,
   capacities and exact engine ID independently before forming the receipt.
   A WSL scratch directory must be on a private filesystem enforcing Unix
   0700 / 0600; copying the *finished* archive to protected D: is separate.
   Do not assume Windows free space equals Docker capacity.
2. Build the approved source with the existing isolated branch recipe, then
   pin its actual preview image ID and source label. Do not mount credentials,
   /data or live paths to create browser or application outputs. On the
   separate daemon, independently verify/preload the known immutable current
   and rollback fixtures and the pinned Caddy package. Private test mode
   does not download/import them and does not need deploy credentials.
   No production registry tags need to be created; use verified local IDs.
3. Create an independently reviewed local file named
   native-fixture-receipt.json (0600, invoking owner) inside a real private
   0700 directory whose name starts with tarkov-private-fixtures-. It names
   scope tarkovstats-synthetic-on-private-amd64-v1, engine_id, source (exact
   clean checkout HEAD), image (image config ID), workspace (current exact
   Git root) and scratch (different 0700 external local fixture directory
   with the same prefix). Except for scope, all values are supplied by the
   reviewer/operator, never copied from CI text or fetched from the VPS.
   This receipt protects against accidental wrong-target execution; it
   is not remote attestation and cannot independently certify a hidden
   socket relay. The checker refuses remotely redirected clients and
   any daemon inventory with a production-named container/network/volume.
4. Invoke only from that root with the approved receipt path in
   TARKOVSTATS_PRIVATE_FIXTURE_ATTESTATION. Without it, refuse. The commands
   below require the separately prepared fixed immutable legacy/Caddy images.
   Each starts a new random isolated project and retires only its owned
   resources. No broad cache prune or repo tag replacement.

~~~sh
python3 scripts/private_fixture_context.py source
bash scripts/smoke-native-compose-rollback.sh --private-attested tarkovstats-native-site-preview:ci
python3 scripts/smoke-compose-rust-site-target.py --private-attested
~~~

A green outcome verifies two Compose/Caddy rehearsal matrices only. Also run
the remaining same-image packaged OCR/worker/browser/native writer/load gates
from the reviewed release recipe, and bind their outputs to the tested
image ID and bytes before archive transfer. Real Caddy startup and TLS,
durable rollback, provider egress, live writer ownership and coherent private
restore are distinct acceptance gates.

When checking durability on the authorized host, compare the effective
startup bind **inside** the exact Caddy container as well as bytes on the
host. A file-level bind can pin the old inode after an atomic rename; reload
alone is not persistence. Prepare a validated new startup file and a bounded,
explicitly authorized recreation using the exact reviewed Caddy image, old
certificate storage, and verified active routing inputs. Health on a static
route is not proof: re-read in-container config digest, actual loaded
routing, both domains' TLS/AXIS/HTML/admission and blocked-origin cases after
restart. Don't stop the old recoverable path until candidate and rollback ops
are both known; don't re-enable old mutation authority unless schema recovery
has already been proven.
