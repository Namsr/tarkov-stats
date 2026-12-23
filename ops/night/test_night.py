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
