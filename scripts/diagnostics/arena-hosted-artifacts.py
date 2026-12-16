"""Diagnostic-only verification of two immutable CI artifacts from run 49900846783."""
from contextlib import closing
from hashlib import sha256
import os
from pathlib import Path
import shutil
import sys
import tarfile
import tempfile
from urllib.error import HTTPError
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler, Request, build_opener
from zipfile import ZipFile

REPO = "Namsr/tarkov-stats"
ARENA = "public/_rust/arena/"
UI_HASH = "554e2a5f5914bd09f28acadd2b0a96e9010cd3e5b15c83de8c175fea958a1e36"
ASSETS = ("tarkov_ui.css", "tarkov_ui.js", "tarkov_ui_bg.wasm")
SPECS = (
    (17048062521, 140019731, "f1fbcbdb04a5526a247d51aeb56f9a2347b184c8afa7dcddabe81aee61ae0039",
     "native.tar", 2_000_000_000, {
         "rust/backend/target/release/tarkov-backend": ("bin/tarkov-backend", 60_000_000),
         "rust/cohort-worker/target/release/tarkov-cohort-worker": ("bin/tarkov-cohort-worker", 20_000_000),
     }),
    (17046672854, 783116, "54cf083be44f6b61981bcefec4adad26e53c38de26bd2f9d90dbebb799f0c2c3",
     "ui.tar", 30_000_000, {
         ARENA + "manifest.json": (ARENA + "manifest.json", 16_384),
         **{ARENA + UI_HASH + "/" + name: (ARENA + UI_HASH + "/" + name, 8_000_000)
            for name in ASSETS},
     }),
)


class DiagnosticError(Exception):
    pass


def require(condition, reason):
    if not condition:
        raise DiagnosticError(reason)


class DirectOnly(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def fetch(opener, token, spec, path):
    ident, length, digest, *_ = spec
    url = f"https://api.github.com/repos/{REPO}/actions/artifacts/{ident}/zip"
    try:
        with opener.open(Request(url, headers={
            "Authorization": f"Bearer {token}", "Accept": "application/vnd.github+json",
        }), timeout=20):
            raise DiagnosticError("expected authenticated artifact redirect")
    except HTTPError as redirect:
        with closing(redirect):
            require(redirect.code == 302, f"artifact {ident}: expected API redirect, got HTTP {redirect.code}")
            signed = redirect.headers.get("Location") or ""
    target = urlsplit(signed)
    require(target.scheme == "https" and target.hostname is not None and
            (target.hostname.endswith(".blob.core.windows.net") or
             target.hostname.endswith(".actions.githubusercontent.com")) and
            target.username is None and target.password is None and target.port in (None, 443),
            "unexpected signed storage destination")
    # No auth header here; no automatic redirects on either request.
    h = sha256()
    count = 0
    with opener.open(Request(signed), timeout=20) as incoming, path.open("xb") as out:
        while block := incoming.read(1024 * 1024):
            count += len(block)
            require(count <= length, f"artifact {ident}: ZIP exceeds fixed byte count")
            h.update(block)
            out.write(block)
    require(count == length and h.hexdigest() == digest, f"artifact {ident}: ZIP identity mismatch")
    print(f"ARENA_ARTIFACT_OK id={ident} zip_bytes={length} zip_sha256={digest}", flush=True)


def extract(path, spec, root):
    _, _, _, entry, limit, allow = spec
    with ZipFile(path) as arc:
        infos = arc.infolist()
        require([item.filename for item in infos] == [entry], "unexpected ZIP contents")
        require(0 < infos[0].file_size <= limit, "unexpected tar size")
        found = set()
        with arc.open(infos[0]) as stream, tarfile.open(fileobj=stream, mode="r|") as tar:
            for item in tar:
                if item.name not in allow:
                    continue
                name, ceiling = allow[item.name]
                require(item.name not in found and item.isfile() and 0 < item.size <= ceiling,
                        "allowlisted tar input is not a bounded unique regular file")
                destination = root / name
                destination.parent.mkdir(parents=True, exist_ok=True)
                src = tar.extractfile(item)
                assert src is not None
                with src, destination.open("xb") as out:
                    shutil.copyfileobj(src, out, 1024 * 1024)
                found.add(item.name)
                if found == allow.keys():
                    break  # debug executable follows release backend; never extract it
        require(found == allow.keys(), "missing allowlisted tar input")


def main():
    require(len(sys.argv) == 2, "expected output directory")
    token = os.environ.pop("ARENA_ARTIFACT_TOKEN")
    require(bool(token), "missing artifact token")
    root = Path(sys.argv[1])
    root.mkdir()
    root.chmod(0o700)
    opener = build_opener(DirectOnly)
    with tempfile.TemporaryDirectory(dir=root.parent) as tmp:
        for spec in SPECS:
            path = Path(tmp) / f"{spec[0]}.zip"
            fetch(opener, token, spec, path)
            extract(path, spec, root)
            path.unlink()


if __name__ == "__main__":
    try:
        main()
    except DiagnosticError as failure:
        sys.exit(str(failure))
    except (OSError, KeyError, tarfile.TarError):
        sys.exit("Arena artifact download or extraction failed")
    except Exception:
        sys.exit("Arena artifact validation failed")
