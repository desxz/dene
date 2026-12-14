#!/usr/bin/env bash
# Reproducible performance harness. Generates a synthetic tree with
# unique file contents (so content-addressed capture cannot dedupe),
# then times the hot paths that matter: run, first/warm checkpoint,
# hammer throughput, and the persistent store footprint.
#
#   scripts/bench.sh                 # print table + CSV
#   scripts/bench.sh --check         # fail if a default-size ceiling regresses
#   scripts/bench.sh --files 100000  # custom tree size
#
# Requires: python3, the dene binary at target/release/dene (or $DENE).
set -euo pipefail

exec python3 - "$@" <<'PY'
import argparse, hashlib, json, os, shutil, statistics, subprocess, sys, tempfile, time

ROOT = os.getcwd()
DENE = os.environ.get("DENE") or os.path.join(ROOT, "target", "release", "dene")

# Ceilings are for the default 10k-file tree on the development machine
# (Apple silicon, APFS). They guard against regressions, not absolute speed.
CEILINGS = {
    "run_apply_s": 0.60,
    "run_no_change_s": 0.50,
    "checkpoint_first_s": 2.00,
    "checkpoint_warm_s": 0.20,
    "hammer_per_run_s": 0.20,
}


def make_tree(base, files):
    """Unique 195-byte contents: hash(d-f) repeated, in 100 dirs."""
    per_dir = max(1, files // 100)
    made = 0
    for d in range(100):
        sub = os.path.join(base, f"pkg{d:03d}")
        os.makedirs(sub, exist_ok=True)
        for f in range(per_dir):
            if made >= files:
                return
            content = hashlib.sha256(f"{d}-{f}".encode()).hexdigest() * 3 + "\n"
            with open(os.path.join(sub, f"f{f:03d}.txt"), "w") as fh:
                fh.write(content)
            made += 1


def timed(cmd, cwd, env, reps=3):
    times = []
    for _ in range(reps):
        start = time.perf_counter()
        res = subprocess.run(cmd, cwd=cwd, env=env, capture_output=True, text=True)
        times.append(time.perf_counter() - start)
        if res.returncode != 0:
            sys.exit(f"command failed ({res.returncode}): {' '.join(cmd)}\n{res.stderr}")
    return statistics.median(times), times


def store_mb(path):
    """(manifests, blobs) logical MB under the checkpoint store."""
    manifests = blobs = 0
    for dirpath, _, names in os.walk(path):
        for name in names:
            try:
                size = os.path.getsize(os.path.join(dirpath, name))
            except OSError:
                continue
            if name.endswith(".json"):
                manifests += size
            elif "blobs" in dirpath:
                blobs += size
    return round(manifests / 1048576, 2), round(blobs / 1048576, 2)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--files", type=int, default=10000)
    ap.add_argument("--check", action="store_true")
    args = ap.parse_args()
    if args.check and args.files != 10000:
        sys.exit("--check is calibrated for --files 10000")

    if not os.path.exists(DENE):
        sys.exit(f"dene binary not found: {DENE} (cargo build --release --locked)")

    base = tempfile.mkdtemp(prefix="dene-bench-")
    ws = os.path.join(base, "ws")
    tmp = os.path.join(base, "tmp")
    os.makedirs(ws); os.makedirs(tmp)
    make_tree(ws, args.files)
    env = dict(os.environ, TMPDIR=tmp)
    results = {}

    try:
        results["run_apply_s"], _ = timed(
            [DENE, "run", "--apply", "--", "sh", "-c", "echo x >> pkg000/f000.txt"], ws, env)
        results["run_no_change_s"], _ = timed(
            [DENE, "run", "--no-retain", "--", "true"], ws, env)
        # Fresh store per repetition: the first capture hashes everything.
        first = []
        for i in range(2):
            shutil.rmtree(os.path.join(tmp, "dene_workspaces"), ignore_errors=True)
            start = time.perf_counter()
            subprocess.run([DENE, "checkpoint", "create", f"first{i}"], cwd=ws, env=env,
                           check=True, capture_output=True)
            first.append(time.perf_counter() - start)
        results["checkpoint_first_s"] = statistics.median(first)
        warm = []
        for i in range(3):
            with open(os.path.join(ws, "pkg001", "f001.txt"), "a") as fh:
                fh.write(f"warm{i}\n")
            start = time.perf_counter()
            subprocess.run([DENE, "checkpoint", "create", f"warm{i}"], cwd=ws, env=env,
                           check=True, capture_output=True)
            warm.append(time.perf_counter() - start)
        results["checkpoint_warm_s"] = statistics.median(warm)
        # Twenty checkpoints for the store footprint.
        for i in range(20):
            with open(os.path.join(ws, "pkg002", "f002.txt"), "a") as fh:
                fh.write(f"store{i}\n")
            subprocess.run([DENE, "checkpoint", "create", f"store{i}"], cwd=ws, env=env,
                           check=True, capture_output=True)
        store = os.path.join(tmp, "dene_workspaces", "checkpoints")
        results["store_manifest_mb"], results["store_blob_mb"] = store_mb(store)
        results["store_logical_mb"] = round(int(subprocess.run(
            ["du", "-sk", store], capture_output=True, text=True).stdout.split()[0]) / 1024, 2)

        n = 8
        start = time.perf_counter()
        subprocess.run([DENE, "hammer", "-n", str(n), "-j", "4", "--", "true"],
                       cwd=ws, env=env, check=True, capture_output=True)
        results["hammer_per_run_s"] = (time.perf_counter() - start) / n

        for key, value in results.items():
            print(f"{key}={value:.3f}" if isinstance(value, float) else f"{key}={value}")
        print()
        print("| scenario | seconds |")
        print("|---|---|")
        for key, value in results.items():
            if key.endswith("_s"):
                print(f"| {key[:-2]} | {value:.3f} |")
        print(f"| store manifests | {results['store_manifest_mb']} MB |")
        print(f"| store blob contents (logical) | {results['store_blob_mb']} MB |")
        print(f"| store logical (du) | {results['store_logical_mb']} MB |")
        print()

        if args.check:
            failed = {k: v for k, v in CEILINGS.items() if results.get(k, 0) > v}
            if failed:
                for key, ceiling in failed.items():
                    print(f"REGRESSION {key}={results[key]:.3f}s > {ceiling:.2f}s")
                sys.exit(1)
            print("bench --check: within ceilings")
    finally:
        shutil.rmtree(base, ignore_errors=True)


if __name__ == "__main__":
    main()
PY
