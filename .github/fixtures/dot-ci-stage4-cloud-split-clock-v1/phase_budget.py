"""Prototype: split fixture boot from unchanged test workload budgets.

Only use with the live observer that pins the current child, serial stream and
QMP peer/capability ACK. A clock receipt is never application readiness.
"""
import re

BOOT_SETUP_NS = 315_000_000_000
APP_READY_NS = 240_000_000_000
TERMINAL_NS = 65_000_000_000
TOTAL_NS = BOOT_SETUP_NS + APP_READY_NS + TERMINAL_NS
PAIR_TOTAL_NS = 2 * TOTAL_NS
HANDOFF = ("runner_entry", "engine_before", "engine_scope_ok", "engine_manifest_ok")


class Hold(ValueError):
    pass


class LiveClock:
    def __init__(self, challenge, launched_ns, available_ns):
        if not isinstance(challenge, str) or not re.fullmatch(r"[a-f0-9]{64}", challenge) or challenge == "0" * 64:
            raise Hold("challenge")
        if type(launched_ns) is not int or launched_ns < 0:
            raise Hold("launch")
        if type(available_ns) is not int or not TERMINAL_NS < available_ns <= TOTAL_NS:
            raise Hold("total")
        self.challenge = challenge
        self.start = self.last = launched_ns
        self.total = available_ns
        self.steps = 0
        self.scope = self.ready = self.hold = None

    def refuse(self, code):
        if self.hold is None:
            self.hold = code
        raise Hold(self.hold)

    def verify_time(self, at):
        if self.hold is not None:
            raise Hold(self.hold)
        if type(at) is not int or at < self.last:
            self.refuse("clock_regression")
        self.last = at
        delta = at - self.start
        if delta >= self.total:
            self.refuse("total_deadline")
        if self.scope is None:
            if delta >= BOOT_SETUP_NS:
                self.refuse("setup_deadline")
        elif self.ready is None:
            if at - self.scope >= APP_READY_NS:
                self.refuse("app_deadline")
        elif at - self.ready >= TERMINAL_NS:
            self.refuse("shutdown_deadline")

    def progress(self, name, challenge, at, *, qmp_peer_caps):
        self.verify_time(at)
        if name not in HANDOFF:
            return
        if (challenge != self.challenge or qmp_peer_caps is not True
                or self.steps >= len(HANDOFF) or name != HANDOFF[self.steps]):
            self.refuse("fixture_handoff")
        self.steps += 1
        if self.steps == len(HANDOFF):
            self.scope = at

    def mark_ready(self, challenge, at, *, qmp_peer_caps, exact_receipt_seen):
        self.verify_time(at)
        if (challenge != self.challenge or qmp_peer_caps is not True
                or exact_receipt_seen is not True or self.scope is None or self.ready is not None):
            self.refuse("app_receipt")
        self.ready = at

    def verified_before_terminal(self, proof):
        # The independent exact Terminal validator must already say PASS.
        if self.hold is not None:
            raise Hold(self.hold)
        timing = proof.get("relative_monotonic_ns") if type(proof) is dict else None
        if (self.scope is None or self.ready is None or type(timing) is not dict
                or set(timing) != {"ready", "kernel_powerdown", "qmp_shutdown", "process_exit"}
                or proof.get("result") != "PASS" or proof.get("hold") is not None
                or not all(type(v) is int and 0 <= v < self.total for v in timing.values())):
            self.refuse("terminal_proof")
        if not (0 <= self.scope - self.start < BOOT_SETUP_NS
                and self.scope <= self.ready <= self.start + timing["ready"]
                and self.start + timing["ready"] - self.scope < APP_READY_NS
                and timing["ready"] <= min(timing["kernel_powerdown"], timing["qmp_shutdown"])
                and max(timing["kernel_powerdown"], timing["qmp_shutdown"]) <= timing["process_exit"]
                and self.start + timing["process_exit"] - self.ready < TERMINAL_NS):
            self.refuse("terminal_timing")
        return {"setup_ns": self.scope - self.start, "app_ns": timing["ready"] + self.start - self.scope,
                "terminal_ns": timing["process_exit"] + self.start - self.ready}
