import unittest
from unittest.mock import patch
import night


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

    def test_wrong_rank_generation_is_rejected(self):
        modes = ["teamFight", "lastHero", "checkpoint", "shootOutDuo", "blastGang:initial"]
        rows = [{"scope": "arena:" + m + suffix, "generation": 44}
                for m in modes for suffix in ("", ":after-pve")]
        reports = [{"scope": m, "report": {"generation": 44}} for m in ("regular", "pve")]
        reports.append({"scope": "arena", "report": {"scopes": rows}})
        args = ({"TARKOVSTATS_NATIVE_ARENA_ARP_SEASON": "initial"},)
        db = {"rank": {r["scope"]: (44, 44) for r in rows + reports[:2]}}
        with patch.object(night, "execute", return_value=(40, {"ok": True, "scopes": reports})), \
             patch.object(night, "pointers", return_value=db), patch.object(night, "event"):
            night.ranks(args)
            db["rank"]["regular"] = (43, 44)
            with self.assertRaises(RuntimeError):
                night.ranks(args)

    def test_seasonal_pointer_drift_blocks_next_stage(self):
        with patch.object(night, "sources", return_value={1}), \
             patch.object(night, "seasonal", return_value="changed"), \
             patch.object(night.subprocess, "check_output", return_value="inactive\n" * 3), \
             patch.object(night.Path, "read_text", return_value=""):
            with self.assertRaisesRegex(RuntimeError, "Seasonal"):
                night.guard({1}, "before")


if __name__ == "__main__":
    unittest.main()
