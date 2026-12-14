#!/bin/sh
# Daily, sequential refresh. A failed scope leaves the last-good generation live.
set -u
status=0
/usr/local/sbin/tarkovstats-run-background -e AVERAGE_MATERIALIZE_ONCE=true \
  worker nice -n 19 node --experimental-strip-types --experimental-sqlite \
  --experimental-loader ./scripts/ts-alias-loader.mjs scripts/materialize-average-publications.mjs || status=1
/usr/local/sbin/tarkovstats-run-background -e PROGRESSION_MATERIALIZE_ONCE=true \
  -e "RUST_PROGRESSION_AGGREGATES_ENABLED=${RUST_PROGRESSION_AGGREGATES_ENABLED:-false}" \
  -e "RUST_PROGRESSION_POPULATION_WRITER_ENABLED=${RUST_PROGRESSION_POPULATION_WRITER_ENABLED:-false}" \
  worker nice -n 19 node --experimental-strip-types --experimental-sqlite \
  scripts/materialize-progression-population.mjs || status=1
case "${RUST_ACHIEVEMENT_TEMPO_WRITER_ENABLED:-false}" in
  true)
    /usr/local/sbin/tarkovstats-run-background \
      worker nice -n 19 /app/rust/backend/target/release/tarkov-backend materialize-achievement-tempo || status=1
    ;;
  false)
    /usr/local/sbin/tarkovstats-run-background \
      worker nice -n 19 node --experimental-strip-types --experimental-sqlite \
      scripts/materialize-achievement-tempo.mjs || status=1
    ;;
  *) echo "RUST_ACHIEVEMENT_TEMPO_WRITER_ENABLED must be true or false" >&2; status=1 ;;
esac
exit "$status"
