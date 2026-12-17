"""Only call after successful benchmark and separate no-rescue audit."""
import hashlib
import json
from pathlib import Path
import sys
import re

NATIVE = "3b64cf6b6d19cde9abbda4fb341975c5c7c7d4b9"
NATIVE_TREE = "9dba07222b23fff8a54dc3220a2274be3c9d744f"
ORACLE = "c667e781be8db3a8a3befa1c0c8a2d10ea93d47c"
ORACLE_TREE = "ed18c56cdb6d674ee21b743e34bf51f142c98846"
HEX = re.compile(r"[a-f0-9]{64}")

def check(ok, message):
    if not ok:
        raise ValueError(message)

src, report, out = map(Path, sys.argv[1:])
inputs = json.loads(src.read_bytes())
summary = json.loads(report.read_bytes())
check(inputs.get("diagnosticOnly") is True and
      (inputs["sameJobNativeBuild"], inputs["nativeTree"]) == (NATIVE, NATIVE_TREE) and
      (inputs["oracleAndDriverRevision"], inputs["oracleTree"]) == (ORACLE, ORACLE_TREE), "Mixed acceptance revisions")
for key in ("nativeArchiveSha256", "oracleNextServerSha256", "appDigest"):
    check(HEX.fullmatch(inputs[key]), "Missing identity")
check(summary["formatVersion"] == 2 and summary["benchmark"] == "hosted-seasonal-http" and
      summary["source"] == ORACLE and summary["appDigest"] == inputs["appDigest"], "Unbound benchmark source or manifest")
runs = summary["runs"]
check([(x["backend"], x["repetition"]) for x in runs] ==
      [("typescript",1),("next-rust",1),("rust",1),("rust",2),("next-rust",2),("typescript",2)],
      "Missing ordered real lanes")
check(summary["requests"] == 1566 and len(summary["comparisons"]) == 72 and
      all(x["diagnostics"]["workerJobs"] == 181 and x["diagnostics"]["requests"] == 261 and
          x["diagnostics"]["errorRequests"] == x["diagnostics"]["failedJobs"] == 0 and
          x["environment"]["sourceRevision"] == ORACLE and
          x["environment"]["envelope"]["appDigest"] == inputs["appDigest"] for x in runs), "Incomplete paired workload")
with out.open("x") as f:
    json.dump({"classification": "CI-only juxtaposed builds, not production nor OCI parity", "inputs": inputs,
               "rawSummarySha256": hashlib.sha256(report.read_bytes()).hexdigest(),
               "normalBenchmarkAndNoRescueAudit": True, "hostedSeasonal": summary}, f, indent=2)
    f.write("\n")
