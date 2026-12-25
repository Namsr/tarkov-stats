import unittest
from unittest.mock import patch
import night


class Receipts(unittest.TestCase):
    def test_index_304_needs_new_poll(self):
        result = (10, {"dryRun": False, "unchanged": True})
        meta = {"last_status": "unchanged", "last_poll_at": 9, "synced_at": 3}
        with patch.object(night, "execute", return_value=result), \
             patch.object(night, "metadata", return_value=meta), \
             patch.object(night, "query", return_value=[(1,)]), patch.object(night, "event"):
            with self.assertRaises(RuntimeError):
                night.index("regular", ())
            meta["last_poll_at"] = 11
            night.index("regular", ())

    def test_stalled_tail_is_a_failure_and_only_known_modes_are_reported(self):
        import json
        report = {"collectors": {"reason": "stalled_single_profile", "modes": {
            "regular": {"stalledSingleRounds": 3}, "arena": {"stalledSingleRounds": 1},
            "other": {"stalledSingleRounds": 9}}}}
        with patch.object(night, "guard"), patch.object(night, "event") as event, \
             patch.object(night.subprocess, "Popen") as popen:
            process = popen.return_value.__enter__.return_value
            process.returncode = 75
            process.communicate.return_value = (json.dumps(report).encode(), b"private upstream body")
            with self.assertRaisesRegex(RuntimeError, "native phase failed: profiles"):
                night.execute("profiles", [], {}, set(), "fingerprint")
            event.assert_called_with("profiles", state="failure", exit=75, tags=[],
                                     collector_reason="stalled_single_profile", stalled_modes=["regular"])

    def test_rank_receipt_matches_committed_current_and_generation(self):
        import sqlite3
        from contextlib import closing
        scopes = ["arena:" + m + suffix for m in ("teamFight", "lastHero", "checkpoint",
                  "shootOutDuo", "blastGang:initial") for suffix in ("", ":after-pve")]
        pair = {"generation": 44, "generatedAt": 51}
        arena = [{"scope": scope, **pair} for scope in scopes]
        rows = [{"scope": m, "status": "published", "report": pair.copy()} for m in night.MODES[:2]]
        rows.append({"scope": "arena", "status": "published", "report": {"scopes": arena}})
        args = ({"TARKOVSTATS_NATIVE_ARENA_ARP_SEASON": "initial"},)
        with closing(sqlite3.connect(":memory:")) as db:
            for table in ("leaderboard_current", "leaderboard_generations"):
                db.execute(f"CREATE TABLE {table}(scope TEXT,generation INTEGER,generated_at INTEGER)")
                db.executemany(f"INSERT INTO {table} VALUES (?,44,30)", [(s,) for s in [*night.MODES[:2], *scopes]])

            def run(break_history=False, replay=False):
                for table in ("leaderboard_current", "leaderboard_generations"):
                    db.execute(f"UPDATE {table} SET generated_at=?", (51 if replay else 30,))

                def publish(*args):
                    db.execute("UPDATE leaderboard_current SET generated_at=51")
                    db.execute("UPDATE leaderboard_generations SET generated_at=51")
                    if break_history:
                        db.execute("UPDATE leaderboard_generations SET generated_at=50 WHERE scope='pve'")
                    return 40, {"ok": True, "scopes": rows}

                with patch.object(night, "execute", side_effect=publish), patch.object(night, "event") as event, \
                     patch.object(night, "query", side_effect=lambda path, sql: db.execute(sql).fetchall()):
                    night.ranks(args)
                    self.assertEqual(event.call_args.kwargs["published"], {s: pair for s in [*night.MODES[:2], *scopes]})

            run()  # valid incremental: only the timestamp changed
            for kwargs in ({"break_history": True}, {"replay": True}):
                with self.assertRaisesRegex(RuntimeError, "pointer mismatch"):
                    run(**kwargs)
            for record, field, wrong in ((rows[0]["report"], "generation", 43),
                                         (arena[0], "generatedAt", 50),
                                         (arena[-1], "scope", "arena:blastGang:retired:after-pve"),
                                         (rows[1], "status", "skipped")):
                with self.subTest(field=field), patch.dict(record, {field: wrong}), self.assertRaises(RuntimeError):
                    run()
            arena.append(arena[0])
            with self.assertRaisesRegex(RuntimeError, "Arena scopes"):
                run()

    def test_publications_match_receipts_and_preserve_distinct_nonpublications(self):
        from copy import deepcopy
        average = [{"scope": mode, "status": "skipped"} for mode in night.MODES]
        baseline = [{"mode": mode, "status": "skipped"} for mode in night.MODES[:2]]
        progress = [{"mode": mode, "cycleId": "persistent", "status": "skipped"} for mode in night.MODES[:2]]
        phases = [{"phase": name, "status": "completed", "report": {key: rows}} for name, key, rows in (
            ("averages", "scopes", average), ("achievementBaselines", "modes", baseline),
            ("progression", "scopes", progress))]
        before = {"average": {m: (9, 20) for m in night.MODES}, "baseline": {m: (9, 20) for m in night.MODES[:2]},
                  "progress": {m + ":persistent": (9, 20) for m in night.MODES[:2]}}
        after = deepcopy(before)

        def run():
            with patch.object(night, "execute", return_value=(40, {"ok": True, "phases": phases})), \
                 patch.object(night, "pointers", side_effect=[before, after]), patch.object(night, "event") as event, \
                 patch.object(night, "query", return_value=[(52, 4)]):
                night.publications(())
                return {call.args[0]: call.kwargs["published"] for call in event.call_args_list}

        self.assertEqual(run(), {"average": {}, "baseline": {}, "progress": {}})  # legitimate not-due skips leave the old serving pointers alone
        for key, row, name in (("average", average[2], "arena"), ("baseline", baseline[1], "pve"),
                               ("progress", progress[0], "regular:persistent")):
            after[key][name] = (10, 52)
            with self.assertRaisesRegex(RuntimeError, "previous publication"):
                run()  # a skip may not take credit for a changed pointer
            receipt = {"generation": 10, "generatedAt": 52}
            if key == "baseline":
                receipt["mode"] = name
            row.update(status="published", publication=receipt)
            run()
            for field, wrong in (("generatedAt", 51), ("generation", 11), ("generation", True)):
                with patch.dict(receipt, {field: wrong}), self.assertRaisesRegex(RuntimeError, "pointer mismatch"):
                    run()
        owner = {"mode": "regular", "generatedAt": 52, "total": 4, "owners": 1}
        baseline[0].update(status="owners_rebuilt", publication=owner)
        self.assertEqual(run(), {key: {scope: {"generation": 10, "generatedAt": 52}}
                                 for key, scope in (("average", "arena"), ("baseline", "pve"),
                                                    ("progress", "regular:persistent"))})
        for row, field, wrong in ((owner, "generatedAt", 51), (progress[1], "cycleId", "retired"),
                                  (average[0], "publication", {}), (phases[1], "status", "deferred")):
            with patch.dict(row, {field: wrong}), self.assertRaises(RuntimeError):
                run()

    def test_seasonal_pointer_drift_blocks_next_stage(self):
        with patch.object(night, "sources", return_value={1}), \
             patch.object(night, "seasonal", return_value="changed"), \
             patch.object(night.subprocess, "check_output", return_value="inactive\n" * 3), \
             patch.object(night.Path, "read_text", return_value=""):
            with self.assertRaisesRegex(RuntimeError, "Seasonal"):
                night.guard({1}, "before")


if __name__ == "__main__":
    unittest.main()
