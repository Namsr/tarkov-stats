# Native host Caddy rehearsal (not an installation)

`ops/Caddyfile.rust-site-host-staging` is an independent, loopback-only Caddy
candidate. It does not replace either `ops/Caddyfile` or
`ops/Caddyfile.rust-site-staging`. The two local upstreams must be separate
Rust web and Rust profile-admission processes in the same network namespace.
There is no legacy selector, fallback, or proxy in the error handlers. A
failed admission request is final; public requests never reach the private
admission endpoints. The incumbent refused-dial retry is not carried over:
an unavailable web upstream returns an explicit 502 without retry.

The candidate retains the four public hostnames, HTTPS redirects, trusted
Cloudflare IP policy, compression and privacy-filtered profile access logs.
It listens on high loopback TCP ports only, with no HTTP/3 listener or admin
endpoint. Ports can be selected with the `TARKOVSTATS_HOST_STAGE_*_PORT`
variables shown in the config. Automatic certificate issuance and renewal
are disabled, including when running the unmodified Caddyfile directly.
The required `TARKOVSTATS_HOST_STAGE_{RU,ONLINE}_TLS_{CERT,KEY}` variables
point to explicitly provisioned certificate/key file pairs; each certificate
must cover both the apex and `www` name of its zone. Keep the private key
files accessible only to the staging account, under private staging state,
and use a dedicated `TARKOVSTATS_HOST_STAGE_STORAGE_ROOT`. Do not use live
certificate storage or production credentials. Keep the separate derived admission tag in the
private process environment (`TARKOVSTATS_HOST_STAGE_PROXY_TAG`), never in the
Caddyfile or in an environment dump. The Rust gate rejects missing/wrong tags.

Use the pinned Caddy build for the rehearsal (verified on stock 2.11.2 with
the standard proxy, logging and TLS modules), Python 3, and OpenSSL:

    python3 tests/native-host-caddy.test.py /absolute/path/to/caddy

The test adapts, validates and runs the actual Caddyfile, supplying temporary
synthetic certificates for the four SNI names. It proves the untouched graph
disables certificate automation and loads only those explicit files, and
checks that missing keys fail validation. It connects only to loopback and
uses two synthetic upstreams, not the site, credentials or a public CA.
It checks redirect/TLS/headers, admission and failure isolation, oversized
bodies, IP/header handling, and log redaction. It does not validate the
actual host's ports, public trust chain, production certificate lifecycle or storage restore,
Cloudflare network behavior or native service/data readiness. The high-port
TLS fixture also does not exercise the standard-port browser Turnstile POST
or provider Origin checks. For deployment, a separate authorized port
ownership, live TLS state, and rollback rehearsal is required.
