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


def feature_matrix(manifests):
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
    interactions = [{
        "name": "pair-" + "--".join(f"{package}-{feature}" for package, feature in pair),
        "flags": "--workspace --no-default-features --features "
                 + ",".join(f"{package}/{feature}" for package, feature in pair),
    } for pair in combinations(units, 2)]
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
    matrices = feature_matrix(manifests)
    if not matrices["singletons"]:
        raise ValueError("feature discovery unexpectedly found no singletons")
    if destination := os.environ.get("GITHUB_OUTPUT"):
        with open(destination, "a", encoding="utf-8") as output:
            for name, value in matrices.items():
                output.write(f"{name}={json.dumps(value, separators=(',', ':'))}\n")
    print(json.dumps(matrices, indent=2))


if __name__ == "__main__":
    main()
