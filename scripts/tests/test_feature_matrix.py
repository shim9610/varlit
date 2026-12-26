import importlib.util
from pathlib import Path
import json
import subprocess
import tempfile
import unittest

spec = importlib.util.spec_from_file_location(
    "feature_matrix", Path(__file__).resolve().parents[1] / "feature_matrix.py")
gate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gate)


class FeatureDiscoveryTests(unittest.TestCase):
    def test_cargo_implicit_optional_dependency_feature_is_discovered(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "Cargo.toml").write_text('[workspace]\nmembers=["app", "helper"]\nresolver="3"\n')
            for folder, package in [("app", "varlit"), ("helper", "helper")]:
                (root / folder / "src").mkdir(parents=True)
                (root / folder / "src/lib.rs").write_text("")
                manifest = f'[package]\nname="{package}"\nversion="0.0.0"\nedition="2024"\n'
                if folder == "app":
                    manifest += '[dependencies]\noptional-codec={package="helper",path="../helper",optional=true}\n'
                (root / folder / "Cargo.toml").write_text(manifest)
            metadata = json.loads(subprocess.check_output(
                ["cargo", "metadata", "--offline", "--no-deps", "--format-version", "1"], cwd=root, text=True))
            cases = gate.feature_matrix({package["name"]: package for package in metadata["packages"]})
            self.assertIn("varlit-optional-codec", [entry["name"] for entry in cases["singletons"]])

    def test_new_facade_and_core_only_features_join_automatically(self):
        cases = gate.feature_matrix({
            "varlit": {"features": {"default": [], "new-codec": ["varlit-core/new-codec"]}},
            "varlit-core": {"features": {"new-codec": [], "private-mode": []}},
            "varlit-macros": {"features": {"new-syntax": []}},
        })
        self.assertEqual({entry["name"] for entry in cases["singletons"]}, {
            "varlit-new-codec", "varlit-core-private-mode", "varlit-macros-new-syntax",
        })
        self.assertEqual(len(cases["checks"]), len(cases["singletons"]) + 3)

    def test_indirect_forward_does_not_silently_skip_a_core_configuration(self):
        cases = gate.feature_matrix({
            "varlit": {"features": {"all-codecs": ["varlit-core/new-codec"]}},
            "varlit-core": {"features": {"new-codec": []}},
        })
        self.assertEqual(len(cases["singletons"]), 2)

    def test_deprecated_no_op_feature_gets_no_job_and_gates_no_code(self):
        cases = gate.feature_matrix({
            "varlit": {"features": {"default": [], "integrity": [], "mmap": ["varlit-core/mmap"]}},
            "varlit-core": {"features": {"integrity": [], "mmap": []}},
        })
        self.assertEqual([entry["name"] for entry in cases["singletons"]], ["varlit-mmap"])
        self.assertEqual(cases["interactions"], [])
        self.assertEqual(gate.gated_on_no_op_feature(gate.ROOT), [])
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "crates/app/src/lib.rs"
            source.parent.mkdir(parents=True)
            source.write_text('#[cfg(feature = "integrity")]\nfn gated() {}\n')
            self.assertEqual(gate.gated_on_no_op_feature(Path(directory)), ["crates/app/src/lib.rs: integrity"])

    def test_matrix_arguments_cannot_inject_shell_commands(self):
        for name in ["a b", "a;exit", "$(id)", "a\nb"]:
            with self.subTest(name=name), self.assertRaises(ValueError):
                gate.feature_matrix({"varlit": {"features": {name: []}}})

    def test_every_new_feature_pairs_with_every_independent_feature(self):
        manifests = {
            "varlit": {"features": {"a": [], "b": [], "c": []}},
            "varlit-core": {"features": {"new-mode": []}},
        }
        pairs = gate.feature_matrix(manifests)["interactions"]
        expected = {frozenset((a, b)) for a in ["varlit/a", "varlit/b", "varlit/c", "varlit-core/new-mode"]
                    for b in ["varlit/a", "varlit/b", "varlit/c", "varlit-core/new-mode"] if a != b}
        self.assertEqual(len(pairs), 6)
        self.assertEqual({frozenset(row["flags"].split()[-1].split(",")) for row in pairs}, expected)
        self.assertTrue(all("--workspace --no-default-features" in row["flags"] for row in pairs))

    def test_a_feature_that_turns_another_on_is_not_paired_with_it(self):
        pairs = gate.feature_matrix({
            "varlit": {"features": {"mmap": [], "zero-copy": ["mmap", "varlit-core/zero-copy"], "zstd": []}},
        })["interactions"]
        self.assertEqual([row["name"] for row in pairs],
                         ["pair-varlit-mmap--varlit-zstd", "pair-varlit-zero-copy--varlit-zstd"])

    def test_a_facade_pair_runs_the_tests_that_name_either_feature(self):
        manifests = {
            "varlit": {"features": {"mmap": [], "zero-copy": ["mmap"], "zstd": []}},
            "varlit-core": {"features": {"private-mode": []}},
        }
        with tempfile.TemporaryDirectory() as directory:
            tests = Path(directory)
            (tests / "plain.rs").write_text("#[test]\nfn plain() {}\n")
            (tests / "views.rs").write_text('#![cfg(feature = "mmap")]\n')
            (tests / "packed.rs").write_text('#[cfg(feature = "zstd")]\nmod packed {}\n')
            (tests / "split.rs").write_text("mod part;\n")
            (tests / "split").mkdir()
            (tests / "split/part.rs").write_text('#[cfg(feature="zero-copy")]\nfn part() {}\n')
            pairs = {row["name"]: row for row in gate.feature_matrix(manifests, tests)["interactions"]}
        # `zero-copy` turns `mmap` on, so tests gated on `mmap` run too.
        self.assertEqual(
            pairs["pair-varlit-zero-copy--varlit-zstd"]["run"],
            "-p varlit --no-default-features --features zero-copy,zstd --lib"
            " --test packed --test split --test views")
        self.assertEqual(
            pairs["pair-varlit-mmap--varlit-zstd"]["run"],
            "-p varlit --no-default-features --features mmap,zstd --lib --test packed --test views")
        # A pair with a feature outside the facade runs everything.
        core = pairs["pair-varlit-mmap--varlit-core-private-mode"]
        self.assertEqual(core["run"], core["flags"])
        # Every pair still type-checks the whole workspace.
        self.assertTrue(all(row["flags"].startswith("--workspace --no-default-features")
                            for row in pairs.values()))
