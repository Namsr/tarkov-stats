import sqlite3
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch
import night
import promote_untar as switch


class Receipts(unittest.TestCase):
    def test_index_receipt_binds_poll_and_optional_publication_to_this_mode(self):
        for unchanged in (False, True):
            with self.subTest(unchanged=unchanged):
                report = {"mode": "regular", "cycleId": None, "dryRun": False, "unchanged": unchanged,
                          "lastPollAt": 17, "publishedAt": None if unchanged else 12, "inserted": 4}
                meta = {"last_status": "unchanged" if unchanged else "updated", "last_poll_at": "17",
                        "synced_at": "3" if unchanged else "12"}
                with patch.object(night, "execute", return_value=(10, report)), \
                     patch.object(night, "metadata", return_value=meta), \
                     patch.object(night, "query", return_value=[(1,)]), patch.object(night, "event") as event:
                    night.index("regular", ())
                    self.assertEqual(event.call_args.kwargs["published_at"], report["publishedAt"])
                    for field, wrong in (("mode", "pve"), ("cycleId", "old"), ("dryRun", True),
                                         ("lastPollAt", 16), ("lastPollAt", True),
                                         ("publishedAt", 3 if unchanged else 11)):
                        with self.subTest(field=field, wrong=wrong), patch.dict(report, {field: wrong}):
                            with self.assertRaises(RuntimeError):
                                night.index("regular", ())
                    for field in ("publishedAt", "cycleId"):
                        with patch.dict(report):
                            del report[field]
                            with self.assertRaises(RuntimeError):
                                night.index("regular", ())
                    with patch.dict(report, lastPollAt=9), patch.dict(meta, last_poll_at="9"):
                        with self.assertRaises(RuntimeError):
                            night.index("regular", ())

    def test_profile_receipts_bind_last_attempt_to_saved_summary_not_total_writes(self):
        import json
        modes = {mode: {"complete": True, "cycleId": None, "feedHttpStatus": 304, "summaryAt": 12 + i,
                        "code": 0, "interrupted": False, "errors": 0, "backlog": 0,
                        "lastAttempted": i, "lastCompleted": i} for i, mode in enumerate(night.MODES)}
        meta = {mode + "_profile_sync_meta": {
            "last_backlog": "0", "last_errors": "0", "last_feed_http_status": "304", "last_poll_at": "10",
            "last_summary": json.dumps({"feedHttpStatus": 304, "polledAt": 10, "backlog": 0, "errors": 0, "at": row["summaryAt"], "attempted": row["lastAttempted"],
                                        "completed": row["lastCompleted"]})} for mode, row in modes.items()}
        report = {"ok": True, "collectors": {"modes": modes, "rounds": 2,
                                              "collectorsComplete": True, "reason": "collectors_complete"},
                  "legacyParserRefresh": {"stopped": False, "processed": 0}}
        args = ({}, set(), "frozen")
        with patch.object(night, "execute", return_value=(10, report)), \
             patch.object(night, "metadata", side_effect=meta.__getitem__), patch.object(night, "event") as event:
            night.profiles(args)
            self.assertEqual(event.call_args.kwargs["modes"]["regular"],
                             {"summaryAt": 12, "lastAttempted": 0, "lastCompleted": 0, "lastPollAt": 10, "feedHttpStatus": 304})
            regular = modes["regular"]
            metadata = meta["regular_profile_sync_meta"]
            for observed in (200, 304):
                for summarized in (200, 304):
                    for stored in (200, 304):
                        summary = {**json.loads(metadata["last_summary"]), "feedHttpStatus": summarized}
                        with self.subTest(observed=observed, summarized=summarized, stored=stored), \
                             patch.dict(regular, feedHttpStatus=observed), \
                             patch.dict(metadata, last_summary=json.dumps(summary), last_feed_http_status=str(stored)):
                            if observed == summarized == stored:
                                night.profiles(args)
                            else:
                                with self.assertRaisesRegex(RuntimeError, "feed HTTP status mismatch"):
                                    night.profiles(args)
            for field, bad in (("errors", 9), ("backlog", 9), ("errors", False), ("code", 75),
                               ("code", False), ("interrupted", True), ("complete", 1)):
                with self.subTest(field=field), patch.dict(regular, {field: bad}):
                    with self.assertRaises(RuntimeError):
                        night.profiles(args)
            for field, bad in (("errors", 1), ("backlog", False), ("polledAt", 11)):
                wrong = {**json.loads(metadata["last_summary"]), field: bad}
                with self.subTest(saved_field=field), patch.dict(metadata,last_summary=json.dumps(wrong)):
                    with self.assertRaises(RuntimeError):
                        night.profiles(args)
            for field, bad in (("collectorsComplete", False), ("reason", "signal")):
                with self.subTest(field=field), patch.dict(report["collectors"], {field: bad}):
                    with self.assertRaises(RuntimeError):
                        night.profiles(args)
            for field, bad in (("summaryAt", 11), ("lastAttempted", 1), ("lastCompleted", False),
                               ("cycleId", "archived")):
                with self.subTest(field=field), patch.dict(modes["regular"], {field: bad}):
                    with self.assertRaises(RuntimeError):
                        night.profiles(args)
            with patch.dict(modes, {"seasonal": modes["regular"]}):
                with self.assertRaises(RuntimeError):
                    night.profiles(args)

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


class Untar(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        path = Path(tmp.name).resolve() / "progression.db"
        self.enterContext(patch.object(night, "PROGRESS", path))
        self.enterContext(patch.object(night, "now", return_value=night.START + 500))
        self.enterContext(patch.object(night, "event"))
        self.db = sqlite3.connect(path)
        self.addCleanup(self.db.close)
        self.db.executescript("""
            CREATE TABLE season_cycles(mode,cycle_id,starts_at,ends_at,enabled,upstream_contract,
                                       PRIMARY KEY(mode,cycle_id));
            INSERT INTO season_cycles VALUES('seasonal','kord-breach-s1',10,NULL,1,'direct_profile');
            CREATE TABLE seasonal_modifier_catalogs(cycle_id PRIMARY KEY,source_id,starts_at,ends_at);
            INSERT INTO seasonal_modifier_catalogs VALUES('kord-breach-s1','aaaaaaaaaaaaaaaaaaaaaaaa',10,20);
            CREATE TABLE seasonal_player_index(cycle_id);
            CREATE TABLE seasonal_profile_sync_meta(cycle_id,key,value);
            CREATE TABLE seasonal_player_index_meta(cycle_id,key,value);
        """)
        self.probe = dict(ready=True, cycle=night.UNTAR, catalog="6ae4930d8814ccf1cd045e5b",
                          start=1791204695000, end=1814346000000)
        self.env = {night.SAMPLE: "30", "TARKOVSTATS_NATIVE_RANK_ACTIVITY_CUTOFF_MS": "1"}
        self.pointers = self.enterContext(patch.object(night, "pointers", return_value={
            "rank": {"seasonal:kord-breach-s1": (12, 45)}}))

    def test_waiting_touches_no_cycle_and_runs_no_writer(self):
        with patch.object(night, "execute", return_value=(1, {"ready": False})) as run:
            night.collect_untar(self.env, {}, night.seasonal())
            self.assertEqual(run.call_count, 1)
        self.assertEqual(self.db.execute("SELECT COUNT(*) FROM season_cycles").fetchone(), (1,))

    def test_rejects_repeated_catalog_dates_and_conflicting_rows(self):
        for conflict in [dict(catalog="a"*24), dict(cycle="kord-breach-s1"),
                         dict(start=night.START+1), dict(start=0), dict(end=night.START+500)]:
            with self.assertRaises(RuntimeError):
                night.register_untar(self.probe | conflict, commit=True)
        night.register_untar(self.probe, commit=True)
        night.register_untar(self.probe, commit=True)
        self.assertEqual(self.db.execute("SELECT starts_at FROM season_cycles WHERE cycle_id=?",
                                         (night.UNTAR,)).fetchone(), (1798232400000,))
        self.db.execute("UPDATE season_cycles SET enabled=0 WHERE cycle_id=?", (night.UNTAR,))
        self.db.commit()
        with self.assertRaises(RuntimeError):
            night.register_untar(self.probe, commit=True)
        self.assertEqual(self.db.execute("SELECT enabled FROM season_cycles WHERE cycle_id=?",
                                         (night.UNTAR,)).fetchone(), (0,))

    def test_publication_requires_completed_queue_and_matching_catalog(self):
        calls = []
        report = dict(cycleId=night.UNTAR, at=10, stopped=False, errors=0, backlog=1, current=7)
        def execute(name, command, env, *_):
            calls.append(name)
            if name == "probe":
                return 1, self.probe
            if name == "index-seasonal":
                self.db.execute("INSERT INTO seasonal_player_index VALUES(?)", (night.UNTAR,))
                self.db.commit()
                return 1, dict(mode="seasonal", cycleId=night.UNTAR, dryRun=False, lastPollAt=3)
            if name == "profiles-seasonal":
                self.assertEqual(env["SEASONAL_CATALOG_ID"], self.probe["catalog"])
                return 4, report
            if name == "seasonal-journal":
                return 11, {"journalRevision": 1}
            self.assertEqual(command[1], night.UNTAR)
            self.pointers.return_value["rank"]["seasonal:"+night.UNTAR] = (1, 13)
            return 12, dict(generation=1, generatedAt=13)

        with patch.object(night, "execute", side_effect=execute):
            night.collect_untar(self.env, {}, night.seasonal())
            self.assertEqual(calls[-1], "profiles-seasonal")
            report["backlog"] = 0
            with self.assertRaisesRegex(RuntimeError, "modifiers"):
                night.collect_untar(self.env, {}, night.seasonal())
            self.db.execute("INSERT INTO seasonal_modifier_catalogs VALUES(:cycle,:catalog,:start,:end)", self.probe)
            self.db.commit()
            before = night.seasonal(night.UNTAR)
            night.collect_untar(self.env, {}, night.seasonal())
            self.assertEqual(calls[-1], "seasonal-ranking")
            self.assertEqual(before, night.seasonal(night.UNTAR))
            self.pointers.return_value["rank"]["seasonal:kord-breach-s1"] = (13, 61)
            self.assertNotEqual(before, night.seasonal(night.UNTAR))
        self.assertEqual(self.db.execute("SELECT starts_at,ends_at,enabled FROM season_cycles WHERE cycle_id='kord-breach-s1'").fetchone(), (10,None,1))


class Promotion(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.enterContext(patch.object(switch, "STATE", self.root))
        self.now = switch.START + 500
        self.end = self.now + 1000
        self.enterContext(patch.object(switch.time, "time_ns", return_value=self.now * 1000000))
        self.profiles = sqlite3.connect(self.root / "progression.db")
        self.ranks = sqlite3.connect(self.root / "leaderboards.db")
        self.addCleanup(self.profiles.close)
        self.addCleanup(self.ranks.close)
        self.profiles.executescript("""
            CREATE TABLE season_cycles(mode,cycle_id,starts_at,ends_at,enabled,upstream_contract);
            INSERT INTO season_cycles VALUES('seasonal','kord-breach-s1',1,NULL,1,'direct_profile');
            CREATE TABLE seasonal_modifier_catalogs(cycle_id,starts_at,ends_at,source_id);
            CREATE TABLE seasonal_profile_sync_meta(cycle_id,key,value);
            CREATE TABLE player_profiles(mode,cycle_id,aid,profile_updated_at,confirmed_banned);
            CREATE TABLE progression_snapshots(mode,cycle_id,aid,profile_updated_at);
        """)
        self.ranks.executescript("""
            CREATE TABLE leaderboard_current(scope,generation,generated_at);
            CREATE TABLE leaderboard_generations(scope,generation,generated_at,ranked_count);
            CREATE TABLE leaderboard_members(scope,generation,aid,status);
            CREATE TABLE leaderboard_order(scope,generation,aid,sort,ordinal);
        """)

    def test_requires_matching_profile_snapshot_and_nonempty_committed_ranking(self):
        def candidate():
            return switch.candidate(self.root, self.now)
        self.assertIsNone(candidate())
        cycle, start = switch.NEW, switch.START
        summary = dict(cycleId=cycle, at=self.now-1, stopped=False, errors=0, backlog=0, current=1)
        with self.profiles as db:
            db.execute("INSERT INTO season_cycles VALUES('seasonal',?,?,?,1,'direct_profile')",
                       (cycle, start, self.end))
            db.execute("INSERT INTO seasonal_modifier_catalogs VALUES(?,?,?,?)",
                       (cycle, 1791204695000, self.end, night.UNTAR_CATALOG))
            db.execute("INSERT INTO seasonal_profile_sync_meta VALUES(?,'last_summary',?)",
                       (cycle, switch.json.dumps(summary)))
            db.execute("INSERT INTO player_profiles VALUES('seasonal',?,1,?,0)", (cycle, start))
        self.assertIsNone(candidate())
        scope = "seasonal:" + cycle
        with self.ranks as db:
            db.execute("INSERT INTO leaderboard_current VALUES(?,2,?)", (scope,self.now))
            db.execute("INSERT INTO leaderboard_generations VALUES(?,2,?,1)", (scope,self.now))
            db.execute("INSERT INTO leaderboard_members VALUES(?,2,1,'ranked')", (scope,))
            db.execute("INSERT INTO leaderboard_order VALUES(?,2,1,'primary',1)", (scope,))
        self.assertIsNone(candidate())
        with self.profiles as db:
            db.execute("INSERT INTO progression_snapshots VALUES('seasonal',?,1,?)", (cycle,start))
        self.assertEqual(candidate(), [self.end, 2])
        with self.profiles as db:
            db.execute("UPDATE seasonal_modifier_catalogs SET source_id='69e232a764dfe95549003f0f'")
        self.assertIsNone(candidate())
        with self.profiles as db:
            db.execute("UPDATE seasonal_modifier_catalogs SET source_id=?", (night.UNTAR_CATALOG,))
            db.execute("UPDATE player_profiles SET profile_updated_at=?", (start-1,))
            db.execute("UPDATE progression_snapshots SET profile_updated_at=?", (start-1,))
        self.assertIsNone(candidate())
        with self.profiles as db:
            db.execute("UPDATE player_profiles SET profile_updated_at=?", (start,))
            db.execute("UPDATE progression_snapshots SET profile_updated_at=?", (start,))
        self.assertEqual(candidate(), [self.end, 2])
        for sql in ["UPDATE leaderboard_generations SET ranked_count=0",
                    "UPDATE leaderboard_current SET generation=3",
                    "UPDATE leaderboard_order SET ordinal=2"]:
            with self.ranks as db:
                db.execute(sql)
            self.assertIsNone(candidate())
            with self.ranks as db:
                db.execute("UPDATE leaderboard_generations SET ranked_count=1")
                db.execute("UPDATE leaderboard_current SET generation=2")
                db.execute("UPDATE leaderboard_order SET ordinal=1")
        for change in (dict(stopped=True), dict(errors=1), dict(backlog=1), dict(at=self.now+1)):
            with self.profiles as db:
                db.execute("UPDATE seasonal_profile_sync_meta SET value=?", (switch.json.dumps(summary | change),))
            self.assertIsNone(candidate())

    def test_verified_switch_happens_once(self):
        with patch.object(switch.subprocess, "run") as reader, patch.object(switch, "visible", return_value=True), \
                patch.object(switch, "restart") as restart:
            reader.return_value.stdout = switch.json.dumps([self.end, 2])
            switch.promote()
            switch.promote()
            restart.assert_called_once_with(switch.NEW, 2)
            self.assertEqual((self.root / "active").read_text(), str(self.end))
            self.assertEqual((self.root / "confirmed").read_text(), "2")

    def test_failed_switch_restores_previous_default(self):
        with patch.object(switch.subprocess, "run") as reader, patch.object(switch, "visible", return_value=True), \
                patch.object(switch, "restart", side_effect=[RuntimeError("missing archive"), None]) as restart:
            reader.return_value.stdout = switch.json.dumps([self.end, 2])
            with self.assertRaisesRegex(RuntimeError, "missing archive"):
                switch.promote()
            self.assertEqual(restart.call_args.args, (switch.OLD,))
            self.assertFalse((self.root / "active").exists())
            self.assertFalse((self.root / "confirmed").exists())

    def test_archive_and_generation_must_both_be_visible(self):
        cycles = [{"cycleId":switch.NEW},{"cycleId":switch.OLD}]
        new = {"meta":{"cycleId":switch.NEW,"generation":2},"top":[{}]}
        old = {"meta":{"cycleId":switch.OLD},"top":[{}]}
        for generation, archive, expected in [(2,old,True),(1,old,False),(2,new,False)]:
            with patch.object(switch, "api", side_effect=[cycles,new,archive]):
                self.assertEqual(switch.visible(switch.NEW,generation),expected)


if __name__ == "__main__":
    unittest.main()
