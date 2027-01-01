#!/usr/bin/env python3
"""Derive CI feature configurations from workspace manifests, never a fixed list."""
import json
from itertools import combinations
import os
from pathlib import Path
import re
import subprocess

ROOT = Path(__file__).resolve().parents[1]

# Deprecated features that enable nothing. A job for one would repeat the
# no-default job, so they get no singleton and no pair; `--all-features`
# still names them. `main` fails if code is gated on one again.
NO_OP_FEATURES = frozenset({"integrity"})


def implied(features, feature):
    """The features of the same package that `feature` turns on, itself included."""
    seen, pending = set(), [feature]
    while pending:
        name = pending.pop()
        if name in seen or name not in features:
            continue
        seen.add(name)
        pending.extend(entry for entry in features[name]
                       if "/" not in entry and not entry.startswith("dep:"))
    return seen


def gated_tests(tests, features):
    """The facade's test targets whose source names one of `features`.

    A target is `tests/<name>.rs` with the files of `tests/<name>/`, which it
    includes.
    """
    gate = re.compile(r'feature\s*=\s*"(?:' + "|".join(map(re.escape, sorted(features))) + ')"')
    found = []
    for target in sorted(tests.glob("*.rs")):
        sources = [target, *sorted((tests / target.stem).rglob("*.rs"))]
        if any(gate.search(source.read_text(encoding="utf-8")) for source in sources):
            found.append(target.stem)
    return found


def feature_matrix(manifests, tests=None):
    singletons = []
    units = []
    facade = manifests.get("varlit", {}).get("features", {})
    for package, manifest in sorted(manifests.items()):
        if not re.fullmatch(r"[A-Za-z0-9_-]+", package):
            raise ValueError(f"unsafe package name in CI arguments: {package!r}")
        for feature in sorted(manifest.get("features", {})):
            if feature == "default" or feature in NO_OP_FEATURES:
                continue
            if not re.fullmatch(r"[A-Za-z0-9_-]+", feature):
                raise ValueError(f"unsafe feature name in CI arguments: {feature!r}")
            # A direct facade forward already exercises that dependency feature.
            # Core-only and macro-only features get their own job automatically.
            if package != "varlit" and f"{package}/{feature}" in facade.get(feature, []):
                continue
            singletons.append({
                "name": f"{package}-{feature}",
                "flags": f"-p {package} --no-default-features --features {feature}",
            })
            units.append((package, feature))
    interactions = []
    for pair in combinations(units, 2):
        (first_package, first), (second_package, second) = pair
        both_facade = first_package == second_package == "varlit"
        # A feature that turns the other on is that pair already: its
        # singleton job runs the same build.
        if both_facade and (second in implied(facade, first) or first in implied(facade, second)):
            continue
        flags = ("--workspace --no-default-features --features "
                 + ",".join(f"{package}/{feature}" for package, feature in pair))
        run = flags
        if both_facade and tests is not None:
            # Each feature alone runs the whole facade suite in its singleton
            # job, and all of them together in the all-features jobs. What a
            # pair adds is the tests that name either feature, built with
            # exactly the two; every other target is still type-checked.
            names = gated_tests(tests, implied(facade, first) | implied(facade, second))
            run = (f"-p varlit --no-default-features --features {first},{second} --lib"
                   + "".join(f" --test {name}" for name in names))
        interactions.append({
            "name": "pair-" + "--".join(f"{package}-{feature}" for package, feature in pair),
            "flags": flags,
            "run": run,
        })
    return {
        "checks": [
            {"name": "no-default", "flags": "--workspace --no-default-features"},
            {"name": "default", "flags": "--workspace"},
            *singletons,
            {"name": "all-features", "flags": "--workspace --all-features"},
        ],
        "singletons": singletons,
        # Other independent features stay off. Cargo still enables mandatory
        # feature dependencies (e.g. zero-copy -> mmap); these are not all subsets.
        # `flags` is what the job type-checks, `run` what it tests.
        "interactions": interactions,
    }


def gated_on_no_op_feature(root):
    """Source files that still test a feature listed as a no-op."""
    found = []
    for name in sorted(NO_OP_FEATURES):
        gate = re.compile(r'feature\s*=\s*"' + re.escape(name) + '"')
        for source in sorted((root / "crates").rglob("*.rs")):
            if gate.search(source.read_text(encoding="utf-8")):
                found.append(f"{source.relative_to(root).as_posix()}: {name}")
    return found


def main():
    # Cargo includes implicit optional-dependency features, workspace globs and
    # renamed/inherited dependencies. Parsing only [features] would miss them.
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--offline", "--no-deps", "--format-version", "1"],
        cwd=ROOT, text=True))
    members = set(metadata["workspace_members"])
    manifests = {package["name"]: package for package in metadata["packages"]
                 if package["id"] in members}
    for name in sorted(NO_OP_FEATURES):
        for package, manifest in sorted(manifests.items()):
            if manifest["features"].get(name):
                raise ValueError(f"no-op feature {name} of {package} enables something")
    if gated := gated_on_no_op_feature(ROOT):
        raise ValueError(f"code is gated on a no-op feature: {', '.join(gated)}")
    matrices = feature_matrix(manifests, ROOT / "crates/varlit/tests")
    if not matrices["singletons"]:
        raise ValueError("feature discovery unexpectedly found no singletons")
    if destination := os.environ.get("GITHUB_OUTPUT"):
        with open(destination, "a", encoding="utf-8") as output:
            for name, value in matrices.items():
                output.write(f"{name}={json.dumps(value, separators=(',', ':'))}\n")
    print(json.dumps(matrices, indent=2))


if __name__ == "__main__":
    main()
