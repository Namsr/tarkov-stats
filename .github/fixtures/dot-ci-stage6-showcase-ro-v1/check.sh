#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C CARGO_TERM_COLOR=never
file=rust/backend/src/showcase.rs
base=a2b014501fea27ac4389bbd23fbdce26fa52c3bf
preimage=1cfff8c920d8ab0795fccd7dde74456f4becc315
postimage=f74b8c2baf4405670d09ffe87f83bb3b78a6730f
manifest=rust/backend/Cargo.toml
lock=rust/backend/Cargo.lock
assert_equal() {
  if [[ "$1" != "$2" ]]; then
    printf '%s\n' "HOLD: $3" >&2
    exit 1
  fi
}
assert_equal "$(git rev-parse --show-prefix)" "" 'run from checkout root'
assert_equal "$(git rev-parse --verify HEAD)" "$base" 'wrong base'
assert_equal "$(git rev-parse --verify "HEAD:$file")" "$preimage" 'wrong original file'
assert_equal "$(git hash-object --no-filters -- "$file")" "$postimage" 'wrong patch bytes'
assert_equal "$(git hash-object --no-filters -- "$manifest")" 18152713bf4b2efd691b7277f34100ae40bd0a8b 'wrong Cargo.toml'
assert_equal "$(git hash-object --no-filters -- "$lock")" 525925041204681ddd1c00d78cf47f31c30b24bc 'wrong Cargo.lock'
assert_equal "$(git --no-optional-locks status --porcelain=v1 --untracked-files=all --ignored=matching)" " M $file" 'only one unstaged source patch in fresh checkout permitted'
assert_equal "$(git diff --no-ext-diff --summary HEAD)" "" 'mode/rename/deletion drift'
git diff --no-ext-diff --check HEAD
scratch="$(mktemp -d)"
trap 'rm -rf -- "$scratch"' EXIT
export CARGO_HOME="$scratch/cargo" RUSTUP_HOME="$scratch/rustup"
export CARGO_TARGET_DIR="$scratch/target"
mkdir "$scratch/tmp"
export TMPDIR="$scratch/tmp"
command -v rustup >/dev/null
command -v cc >/dev/null
timeout --signal=TERM --kill-after=10s 8m \
  rustup toolchain install 1.98.1 --profile minimal --component rustfmt --no-self-update
assert_equal "$(rustc +1.98.1 -Vv | sed -n 's/^host: //p')" x86_64-unknown-linux-gnu 'wrong Rust host target'
assert_equal "$(rustc +1.98.1 -Vv | sed -n 's/^release: //p')" 1.98.1 'wrong Rust release'
fmt_status=0
rustfmt +1.98.1 --edition 2024 --check "$file" || fmt_status=$?
if (( fmt_status == 0 )); then
  printf '%s\n' 'SHOWCASE_FMT_PASS'
else
  printf '%s\n' 'HOLD: showcase formatting differs (do not rewrite the pinned patch here)' >&2
fi
CARGO_NET_OFFLINE=false timeout --signal=TERM --kill-after=10s 8m \
  cargo +1.98.1 fetch --locked --manifest-path "$manifest" --target x86_64-unknown-linux-gnu
export CARGO_NET_OFFLINE=true
timeout --signal=TERM --kill-after=10s 30m \
  cargo +1.98.1 test --offline --locked --target x86_64-unknown-linux-gnu \
  --manifest-path "$manifest" --bin tarkov-backend \
  showcase::tests:: -- --test-threads=1 --color=never \
  | tee "$scratch/showcase-test.log"
grep -Fx 'running 14 tests' "$scratch/showcase-test.log"
grep -Ex 'test result: ok\. 14 passed; 0 failed; 0 ignored; 0 measured; [0-9]+ filtered out; finished in [0-9.]+s' "$scratch/showcase-test.log"
sed -nE 's/^test (showcase::tests::[a-z0-9_]+) \.\.\. ok$/\1/p' "$scratch/showcase-test.log" | sort >"$scratch/actual"
diff -u - "$scratch/actual" <<'EXPECTED'
showcase::tests::active_group_uses_lowest_id_enabled_items_and_sort_aid_order
showcase::tests::all_modes_and_unknown_legacy_mode_keep_public_fallback
showcase::tests::empty_and_inactive_groups_return_the_same_empty_contract
showcase::tests::empty_initialized_store_includes_ready_seasonal_cycle
showcase::tests::failed_open_is_backed_off_then_recovers_and_creates_missing_parent
showcase::tests::failed_schema_initialization_is_backed_off_then_repaired
showcase::tests::legacy_mode_migration_preserves_rows_and_is_idempotent
showcase::tests::legacy_numeric_and_nickname_conversion_preserves_node_sqlite_json
showcase::tests::numeric_text_outside_safe_integer_range_still_uses_number_conversion
showcase::tests::queue_overflow_uses_public_fallback_without_seasonal_cycle
showcase::tests::read_error_rolls_back_and_next_request_reopens_and_repairs_schema
showcase::tests::read_lock_is_bounded_and_recovers_after_release
showcase::tests::read_only_store_preserves_absent_and_legacy_files_and_reads_ready_data
showcase::tests::unsafe_integer_item_aid_and_unused_group_columns_fail_closed
EXPECTED
printf '%s\n' 'SHOWCASE_TEST_ONLY_PASS_14'
if (( fmt_status != 0 )); then
  exit "$fmt_status"
fi
printf '%s\n' 'SHOWCASE_PACKET_PASS'
