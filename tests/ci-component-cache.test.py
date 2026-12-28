import importlib.util
import json
from pathlib import Path
import subprocess
import tempfile
import unittest

SPEC = importlib.util.spec_from_file_location("component_cache", Path(__file__).resolve().parents[1] / "scripts/ci/component-cache.py")
assert SPEC and SPEC.loader
cache = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(cache)


class DependencyCacheTests(unittest.TestCase):
    def test_exact_projection_changes_only_when_dependency_input_changes(self):
        with tempfile.TemporaryDirectory() as directory:
            repo = Path(directory)
            def git(*args):
                subprocess.run(["git", *args], cwd=repo, check=True, stdout=subprocess.DEVNULL)
            def commit(path, content):
                target = repo / path
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text(content, encoding="utf-8")
                git("add", "--", path)
                git("commit", "-qm", "fixture")
                return cache.projected_tree(repo)
            git("init", "-q")
            git("config", "user.name", "CI cache fixture")
            git("config", "user.email", "fixture@example.test")
            (repo / "rust/backend/src").mkdir(parents=True)
            (repo / "rust/backend/src/main.rs").write_text("fn main() {}\n")
            git("add", "rust/backend/src/main.rs")
            git("commit", "-qm", "backend fixture")
            first = commit("rust/ui/src/lib.rs", "pub fn value() -> u8 { 1 }\n")
            self.assertEqual(first, commit("rust/backend/src/main.rs", "fn main() { println!(\"new backend\"); }\n"))
            self.assertEqual(first, commit("rust/backend/src/new_module.rs", "pub fn new() {}\n"))
            second = commit("rust/ui/src/new_module.rs", "pub fn new() {}\n")
            self.assertNotEqual(first, second)
            third = commit("lib/i18n/messages.json", '{"en":"new"}\n')
            self.assertNotEqual(second, third)
            fourth = commit("rust/backend/Cargo.lock", "# lock change\n")
            self.assertNotEqual(third, fourth)
            fifth = commit(".github/workflows/test.yml", "# workflow change\n")
            self.assertNotEqual(fourth, fifth)

    def test_no_backend_or_unsafe_paths_in_dependency_cache(self):
        for path in ("release", "release/deps/libtarkov_ui-abc.rlib", "release/deps/libtarkov_ui.so", ".rustc_info.json"):
            self.assertTrue(cache.safe_archive_path(path), path)
        for path in ("release/tarkov-backend", "release/deps/tarkov_backend-abc", "release/.fingerprint/tarkov-backend-abc/bin-tarkov-backend",
                     "release/build/tarkov-backend-abc/out", "/release/lib.so", "release/../outside", "../release/lib.so", "source/main.rs"):
            self.assertFalse(cache.safe_archive_path(path), path)

    def test_fresh_backend_is_required_even_with_a_dependency_cache_hit(self):
        def artifact(name, kind, fresh, executable=None):
            return {"reason": "compiler-artifact", "target": {"name": name, "kind": [kind]}, "fresh": fresh, "executable": executable}
        with tempfile.TemporaryDirectory() as directory:
            file = Path(directory) / "build.jsonl"
            entries = [artifact("tarkov-backend", "bin", False, "release/tarkov-backend"),
                       artifact("tarkov_ui", "rlib", True), artifact("axis_probability", "rlib", True)]
            file.write_text("\n".join(map(json.dumps, entries)))
            self.assertEqual(cache.verify_cargo_json(file), {"backend_fresh": False, "tarkov_ui_fresh": True, "axis_probability_fresh": True})
            entries[0]["fresh"] = True
            file.write_text("\n".join(map(json.dumps, entries)))
            with self.assertRaises(AssertionError):
                cache.verify_cargo_json(file)
            file.write_text(json.dumps(entries[1]))
            with self.assertRaises(AssertionError):
                cache.verify_cargo_json(file)

    def test_clean_backend_artifacts_preserves_dependency_files(self):
        with tempfile.TemporaryDirectory() as directory:
            release = Path(directory)
            keep = [release / "deps/libtarkov_ui.so", release / ".fingerprint/tarkov-ui-abc/invoked.timestamp"]
            remove = [release / "tarkov-backend", release / "deps/tarkov_backend-abc", release / ".fingerprint/tarkov-backend-abc/bin-tarkov-backend", release / "build/tarkov-backend-abc/out"]
            for path in keep + remove:
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(b"fixture")
            cache.clean_backend_artifacts(release)
            self.assertTrue(all(path.is_file() for path in keep))
            self.assertTrue(all(not path.exists() for path in remove))

    def test_dependency_manifest_must_not_include_backend_source(self):
        with tempfile.TemporaryDirectory() as directory:
            release = Path(directory)
            deps = release / "deps"
            deps.mkdir()
            self.assertFalse(cache.no_excluded_dependency_inputs(release))
            (deps / "axis_probability-abc.d").write_text("lib.rlib: /repo/rust/axis-probability/src/lib.rs\n")
            (deps / "tarkov_ui-abc.d").write_text("lib.rlib: /repo/rust/ui/src/lib.rs /repo/lib/i18n/messages.json\n")
            self.assertTrue(cache.no_excluded_dependency_inputs(release))
            (deps / "tarkov_ui-abc.d").write_text("lib.rlib: /repo/rust/ui/src/lib.rs /repo/rust/backend/src/main.rs\n")
            self.assertFalse(cache.no_excluded_dependency_inputs(release))


if __name__ == "__main__":
    unittest.main()
