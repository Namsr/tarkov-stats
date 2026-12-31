import hashlib
import io
import json
from pathlib import Path
import runpy
import tarfile
import tempfile
import unittest
from unittest.mock import patch
import zipfile

D=runpy.run_path(str(Path(__file__).with_name("host.py")))
M=D["promote"].__globals__
SHA="a"*40

def fixture(extra=None):
    data={"REVISION":(SHA+"\n").encode(),"bin/tarkov-backend":b"backend","bin/tarkov-cohort-worker":b"worker",
          "public/_rust/client/home/manifest.json":b"{}"}
    if extra:data.update(extra)
    buf=io.BytesIO()
    with tarfile.open(fileobj=buf,mode="w:gz") as t:
        for name,body in data.items():
            n=tarfile.TarInfo(name);n.size=len(body);t.addfile(n,io.BytesIO(body))
    raw=buf.getvalue(); z=io.BytesIO(); name=f"tarkovstats-{SHA}-linux-x86_64.tar.gz"
    with zipfile.ZipFile(z,mode="w") as a:
        a.writestr(name,raw); a.writestr(name+".sha256",f"{hashlib.sha256(raw).hexdigest()}  {name}\n")
    return z.getvalue()

class Deploy(unittest.TestCase):
    def test_artifact_layout(self):
        with tempfile.TemporaryDirectory() as d:
            root=Path(d);D["extract"](fixture(),SHA,root)
            self.assertEqual((root/"tarkov-backend").read_bytes(),b"backend")
            self.assertTrue((root/"public/_rust/client/home/manifest.json").is_file())
            self.assertEqual(json.loads((root/".host-release.json").read_bytes()),
                             {"revision":SHA,"binary_sha256":hashlib.sha256(b"backend").hexdigest()})
    def test_artifact_cannot_supply_host_receipt(self):
        with tempfile.TemporaryDirectory() as d,self.assertRaises(D["Invalid"]):
            D["extract"](fixture({".host-release.json":b"{}"}),SHA,Path(d))
    def test_retention_pin_is_not_pruned(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp);pin=root/"live.json";archive=root/("b"*40);stale=root/("c"*40)
            old=root/("d"*40);new=root/SHA
            for d in (old,new,archive,stale):d.mkdir()
            (root/"current").symlink_to(old,target_is_directory=True)
            with patch.dict(M,BASE=root,APP_CONFIG=pin,verify=lambda p:None,checked_restart=lambda p:None):
                self.assertIsNone(D["app_archive_release"]())
                pin.write_text('{"binary":"/tmp/tarkov-backend"}')
                with self.assertRaises(OSError):D["app_archive_release"]()
                pin.write_text(json.dumps({"binary":str(archive/"tarkov-backend")}))
                self.assertEqual(D["app_archive_release"](),archive)
                with patch("shutil.rmtree") as remove:
                    D["promote"](SHA)
                    self.assertNotIn(archive,[call.args[0] for call in remove.call_args_list])
                    if stale.stat().st_uid==0:remove.assert_called_once_with(stale)
    def test_active_intake_must_survive_restart(self):
        import urllib.error
        with tempfile.TemporaryDirectory() as tmp,patch.dict(M,APP_APPROVAL=Path(tmp)/"approval"), \
             patch("urllib.request.build_opener") as client:
            D["verify_app_intake"]()
            client.assert_not_called()
            M["APP_APPROVAL"].touch()
            send=client.return_value.open
            for code in (404,503,401,403):
                send.side_effect=urllib.error.HTTPError("http://localhost/",code,"",{},None)
                if code==403:D["verify_app_intake"]()
                else:
                    with self.assertRaises(D["Invalid"]):D["verify_app_intake"]()
            send.side_effect=None
            with self.assertRaises(D["Invalid"]):D["verify_app_intake"]()
    def test_bad_path_rejected(self):
        with tempfile.TemporaryDirectory() as d,self.assertRaises(D["Invalid"]):
            D["extract"](fixture({"../not-an-app-file":b"x"}),SHA,Path(d))
    def test_trusted_origin_required(self):
        run={"id":5,"run_attempt":1,"head_sha":SHA,"head_branch":"main","path":".github/workflows/rust-site-archive.yml",
             "workflow_id":456961501,"event":"push","repository":{"id":1271225508},"head_repository":{"id":123}}
        with patch.dict(M,metadata=lambda p:{} if p.startswith("actions/artifacts/") else run),self.assertRaises(D["Invalid"]):
            D["validate"]([5,1,7])
    def test_failed_release_returns_previous_and_verifies_it(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp);old=root/"original";old.mkdir();new=root/SHA;new.mkdir()
            (root/"current").symlink_to(old,target_is_directory=True)
            restarts=[]
            def restart(target):
                self.assertEqual((root/"current").resolve(),target);restarts.append(target)
                if target==new:raise RuntimeError("health failure")
            with patch.dict(M,BASE=root,ORIGINAL=old,verify=lambda p:None,checked_restart=restart):
                with self.assertRaises(RuntimeError):D["promote"](SHA)
                self.assertEqual(restarts,[new,old]);self.assertEqual((root/"current").resolve(),old)
                self.assertFalse((root/"pending.json").exists())
                self.assertEqual(json.loads((root/"last-rollback.json").read_text())["candidate"],SHA)
    def test_pruning_failure_does_not_misreport_verified_release(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp);old=root/"original";old.mkdir();new=root/SHA;new.mkdir()
            (root/"current").symlink_to(old,target_is_directory=True)
            lock=root/"lock";lock.touch()
            data=b"fixture"
            (root/"incoming").write_bytes(b"[1,2,3]\n"+data)
            original_iterdir=Path.iterdir
            def unavailable_prune(path):
                if path == root and (root/"current").resolve() == new:
                    raise OSError("fixture: cannot enumerate stale releases")
                return original_iterdir(path)
            with patch.dict(M,BASE=root,ORIGINAL=old,QUEUE=root,LOCK=lock,APP_CONFIG=root/"not-enabled",
                quiet_window=lambda:None,verify=lambda p:None,checked_restart=lambda p:None,
                validate=lambda ids:(SHA,hashlib.sha256(data).hexdigest(),len(data)),
                metadata=lambda path:{"object":{"sha":SHA}}),patch.object(Path,"iterdir",unavailable_prune):
                D["apply"]()
            self.assertEqual((root/"current").resolve(),new)
            self.assertFalse((root/"pending.json").exists())
            self.assertEqual(json.loads((root/"last-success.json").read_text())["candidate"],SHA)
            self.assertEqual(json.loads((root/"processed.json").read_text())["result"],"success")
    def test_installer_preserves_real_data_mount_and_verifies_it(self):
        src=Path(__file__).with_name("install.sh").read_text()
        reset=src.index("'BindReadOnlyPaths='")
        rebind=src.index("'BindPaths=/var/lib/tarkovstats/players:/data'",reset)
        validate=src.index("systemctl show -p BindPaths --value tarkovstats-host-web.service",rebind)
        self.assertLess(rebind,validate)
        self.assertIn("web.service",src[reset:rebind])

    def test_blocks_near_night(self):
        import time
        def run(*a,**kw):
            return "active" if "ActiveState" in a else (str(int(time.time())+15) if a[0]=="date" else "date")
        with patch.dict(M,run=run),self.assertRaises(D["Deferred"]):D["quiet_window"]()
    def test_active_night_keeps_its_lock(self):
        import fcntl
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp);lock=root/"lock";lock.touch();(root/"incoming").touch()
            with lock.open("r") as fd,patch.dict(M,BASE=root,QUEUE=root,LOCK=lock,quiet_window=lambda:None):
                fcntl.flock(fd,fcntl.LOCK_SH|fcntl.LOCK_NB)
                with self.assertRaises(D["Deferred"]):D["apply"]()

if __name__=="__main__":unittest.main()
