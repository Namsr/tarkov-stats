"""One private boot. No subprocess, socket, QMP commands, or cleanup effects.

Call ingest from a single live observer when bytes are read, never when replaying
logs. Call exit_seen with actual waitpid status normalized to returncode.
Drain both exclusive sources through EOF and only then call finish. Actual
producer, QMP handshake/source authentication and process supervision are
not part of this validator and must be frozen separately. Latch cleanup before
sending any signal, and enforce deadlines externally even without input.
"""
import json
import re
import time

POWER = re.compile(rb"(?:\[[ 0-9.]+\][ \t]+)?reboot: Power down")
MARK = b"STAGE4_APP_READY:"
CAP = {"serial": 8*1024*1024, "qmp": 256*1024}
LINE = 16384

def distinct(pairs):
    out = {}
    for k, v in pairs:
        if k in out:
            raise ValueError("duplicate key")
        out[k] = v
    return out

class Terminal:
    def __init__(self, challenge, ready_ns, shutdown_ns, total_ns, clock=time.monotonic_ns):
        if not re.fullmatch(r"[a-f0-9]{64}",challenge) or challenge == "0"*64:
            raise ValueError("challenge")
        if not all(type(x) is int and 0<x<=630_000_000_000 for x in (ready_ns,shutdown_ns,total_ns)):
            raise ValueError("budget")
        self.mark=MARK+challenge.encode("ascii")
        self.ready_budget,self.shutdown_budget,self.total=ready_ns,shutdown_ns,total_ns
        self.clock=clock
        self.start=self.last=clock()
        self.buffer={k:b"" for k in CAP}
        self.size={k:0 for k in CAP}
        self.eofs=set()
        self.evidence={}
        self.hold=None

    def fail(self, reason):
        if self.hold is None:
            self.hold=reason

    def tick(self):
        now=self.clock()
        if now<self.last:
            self.fail("clock_regression")
        self.last=now
        dt=now-self.start
        if dt>=self.total or ("ready" not in self.evidence and dt>=self.ready_budget):
            self.fail("deadline")
        if "ready" in self.evidence and dt-self.evidence["ready"]>=self.shutdown_budget:
            self.fail("shutdown_deadline")
        return dt

    def record(self, key, dt):
        if key in self.evidence or (key!="ready" and "ready" not in self.evidence):
            self.fail("duplicate_or_out_of_order")
        else:
            self.evidence[key]=dt

    def ingest(self, channel, chunk):
        dt=self.tick()
        if self.hold:
            return
        if channel not in CAP or channel in self.eofs or type(chunk) is not bytes:
            self.fail("stream")
            return
        self.size[channel]+=len(chunk)
        if self.size[channel]>CAP[channel]:
            self.fail("stream_cap")
            return
        rows=(self.buffer[channel]+chunk).split(b"\n")
        self.buffer[channel]=rows.pop()
        if len(self.buffer[channel])>LINE:
            self.fail("line_cap")
        for raw in rows:
            if self.hold:
                break
            if len(raw)>LINE:
                self.fail("line_cap")
                break
            line=raw.removesuffix(b"\r")
            if channel=="serial":
                if line.startswith(MARK):
                    if line!=self.mark:
                        self.fail("wrong_challenge")
                    else:
                        self.record("ready",dt)
                elif POWER.fullmatch(line):
                    self.record("kernel_powerdown",dt)
            else:
                try:
                    msg=json.loads(line,object_pairs_hook=distinct)
                    if type(msg) is not dict:
                        raise ValueError("shape")
                except (ValueError,RecursionError):
                    self.fail("malformed_qmp")
                    break
                event=msg.get("event")
                if event=="RESET":
                    self.fail("qmp_reset")
                if event=="SHUTDOWN":
                    data=msg.get("data")
                    if type(data) is not dict or data.get("guest") is not True or data.get("reason")!="guest-shutdown":
                        self.fail("wrong_shutdown")
                    else:
                        self.record("qmp_shutdown",dt)

    def eof(self, channel):
        self.tick()
        if channel not in CAP or channel in self.eofs or self.buffer[channel]:
            self.fail("invalid_eof")
        else:
            self.eofs.add(channel)

    def exit_seen(self, returncode):
        dt=self.tick()
        if type(returncode) is not int or returncode!=0:
            self.fail("process_exit")
        else:
            self.record("process_exit",dt)

    def cleanup_or_timeout(self):
        self.fail("cleanup_or_timeout")

    def finish(self):
        self.tick()
        required={"ready","kernel_powerdown","qmp_shutdown","process_exit"}
        if self.eofs!=set(CAP) or set(self.evidence)!=required:
            self.fail("incomplete")
        elif max(self.evidence["kernel_powerdown"],self.evidence["qmp_shutdown"])>self.evidence["process_exit"]:
            self.fail("exit_before_terminal_evidence")
        return {"result":"HOLD" if self.hold else "PASS","hold":self.hold,
                "relative_monotonic_ns":dict(self.evidence)}
